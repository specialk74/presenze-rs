#!/usr/bin/env bash
# Gira SUL Raspberry Pi: installa una release di PresenzaApp da GitHub (creata dalla
# pipeline a ogni push su main), la verifica e, se qualcosa non va, torna da sola alla
# versione precedente (anche al vecchio servizio Python, al primo passaggio).
#
# Uso: ~/presenza-rs/install-release.sh [--auto | --release VERSIONE]
#   --auto           da cron: installa l'ultima release solo se è più nuova di quella
#                    in funzione (e non è già fallita); se non c'è niente da fare, tace
#   --release 0.1.3  quella release (anche più vecchia: per tornare indietro)
#   (nessuna)        l'ultima release, anche se è già installata
#
# Configurazione: update.env accanto a questo script (vedi tools/update.env.example).
# Il pacchetto della release porta anche la versione nuova di questo script,
# dell'unit systemd e degli script del backup (backup-db.sh, restore-db.sh): dopo
# un'installazione riuscita sostituiscono quelli attuali.
#
# Il programma Rust fa anche il lavoro di update.py e telegram_bot.py (--daily-update,
# --telegram): le loro righe nel crontab vengono commentate (copia del crontab in
# backup/), e rimesse se si torna al Python.

set -euo pipefail

DIR=$(cd "$(dirname "$0")" && pwd) # ~/presenza-rs
AUTO=0 RELEASE=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --auto) AUTO=1 ;;
        --release) RELEASE=${2#v}; shift ;;
        *) echo "Opzione sconosciuta: $1" >&2; exit 1 ;;
    esac
    shift
done

# shellcheck source=/dev/null
source "$DIR/update.env"
: "${GITHUB_REPO:?manca in update.env}"
SERVICE=${SERVICE:-presenza}
PORT=${PORT:-9096}
KEEP_BACKUPS=${KEEP_BACKUPS:-3}
NOTIFY_SUCCESS=${NOTIFY_SUCCESS:-0}
READY_TIMEOUT=${READY_TIMEOUT:-60}
# solo per i test: un altro GitHub, un'altra cartella systemd, un altro modo di
# riavviare, un altro crontab
GITHUB_API=${GITHUB_API:-https://api.github.com}
GITHUB_DOWNLOAD=${GITHUB_DOWNLOAD:-https://github.com}
# Token GitHub facoltativo, di sola lettura, comune a tutte le app del Pi: le API di GitHub
# senza token concedono 60 richieste l'ora per indirizzo, e gli script delle app (ogni 5
# minuti) le esaurivano. Con il token sono 5000. Senza token, o se GitHub lo rifiuta, la
# richiesta riparte anonima come prima.
GITHUB_TOKEN_FILE=${GITHUB_TOKEN_FILE:-$HOME/.config/github-token}
GITHUB_TOKEN=$([[ -r $GITHUB_TOKEN_FILE ]] && tr -d ' \r\n' < "$GITHUB_TOKEN_FILE" || true)
# curl verso le API di GitHub; il token passa da un file descriptor, non dagli argomenti
# (che sul Pi chiunque vede con ps)
gh_api() {
    if [[ -n $GITHUB_TOKEN ]] && curl -H @<(printf 'Authorization: Bearer %s\n' "$GITHUB_TOKEN") "$@"; then
        return 0
    fi
    curl "$@"
}
UNIT_DIR=${UNIT_DIR:-/etc/systemd/system}
SUDO=${SUDO:-sudo -n}
CRONTAB=${CRONTAB:-crontab}
TARGET=armv7-unknown-linux-musleabihf
UNIT=$UNIT_DIR/$SERVICE.service
FAILED_FILE=$DIR/.release-fallita
# le righe del crontab che il programma Rust sostituisce
PY_CRON='/Presenza/(update|telegram_bot)\.py'
CRON_MARK='#presenza-rs# '

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*"; }

# Telegram (TELEGRAM_CONFIG: un config.ini con TELEGRAM_TOKEN e TELEGRAM_CHAT_ID)
telegram() {
    [[ -n ${TELEGRAM_CONFIG:-} && -f $TELEGRAM_CONFIG ]] || return 0
    local token chat
    token=$(sed -n 's/^ *TELEGRAM_TOKEN *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    chat=$(sed -n 's/^ *TELEGRAM_CHAT_ID *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    [[ -n $token && -n $chat ]] || return 0
    curl -s -m 20 -o /dev/null "https://api.telegram.org/bot$token/sendMessage" \
        --data-urlencode "chat_id=$chat" --data-urlencode "text=$1" || true
}

# uno alla volta (cron ogni 5 minuti, oppure un'installazione a mano nel frattempo)
exec 9>"$DIR/.install-release.lock"
if ! flock -n 9; then
    [[ $AUTO == 1 ]] && exit 0
    echo "Un altro aggiornamento è in corso" >&2; exit 1
fi

# versione in funzione: /version (il vecchio servizio Python non ce l'ha → vuota)
running=$(curl -s -m 10 "http://127.0.0.1:$PORT/version" | grep -E '^[0-9]+\.[0-9]+\.[0-9]+' | head -1 || true)

# --- quale release ------------------------------------------------------------
api=$GITHUB_API/repos/$GITHUB_REPO/releases
if [[ -n $RELEASE ]]; then
    info=$(gh_api -fsS -m 30 "$api/tags/v$RELEASE") || { log "release v$RELEASE non trovata"; exit 1; }
else
    info=$(gh_api -fsS -m 30 "$api/latest") || { [[ $AUTO == 1 ]] && exit 0; log "GitHub non risponde"; exit 1; }
fi
VERSION=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"].lstrip("v"))' <<<"$info")

if [[ $AUTO == 1 ]]; then
    [[ $VERSION == "$running" ]] && exit 0
    # solo versioni più nuove
    newest=$(printf '%s\n%s\n' "$VERSION" "${running:-0}" | sort -V | tail -1)
    [[ $newest == "$VERSION" ]] || exit 0
    # una release fallita non viene ritentata ogni 5 minuti: si aspetta la prossima
    [[ -f $FAILED_FILE && $(cat "$FAILED_FILE") == "$VERSION" ]] && exit 0
fi

log "installo v$VERSION (in funzione: ${running:-?})"
pkg=presenza-$VERSION-$TARGET
work=$DIR/.release-$VERSION
rm -rf "$work"; mkdir -p "$work"
trap 'rm -rf "$work"' EXIT
for f in "$pkg.tar.gz" "$pkg.tar.gz.sha256"; do
    curl -fsSL -m 300 -o "$work/$f" "$GITHUB_DOWNLOAD/$GITHUB_REPO/releases/download/v$VERSION/$f"
done
(cd "$work" && sha256sum -c --quiet "$pkg.tar.gz.sha256") || { log "checksum sbagliato: non installo"; exit 1; }
tar -C "$work" -xzf "$work/$pkg.tar.gz"
new=$work/$pkg
[[ $("$new/presenza" --version) == "presenza $VERSION" ]] || { log "il programma non dice di essere la versione $VERSION"; exit 1; }
[[ -f $new/presenza.service ]] || { log "manca presenza.service nel pacchetto"; exit 1; }

# --- backup ---------------------------------------------------------------------
stamp=$(date +%Y%m%d-%H%M%S)
mkdir -p "$DIR/backup"
old_bin="" old_unit="" old_cron=""
if [[ -f $DIR/presenza ]]; then
    old_bin=$DIR/backup/presenza-prima-$stamp
    cp -p "$DIR/presenza" "$old_bin"
fi
if [[ -f $UNIT ]]; then
    old_unit=$DIR/backup/unit-prima-$stamp
    cp -p "$UNIT" "$old_unit"
fi

# --- installazione ----------------------------------------------------------------
install_unit() { # $1 unit da mettere in $UNIT (se diversa)
    cmp -s "$1" "$UNIT" 2>/dev/null && return 0
    $SUDO cp "$1" "$UNIT.tmp" && $SUDO mv "$UNIT.tmp" "$UNIT"
    $SUDO systemctl daemon-reload
    systemctl is-enabled --quiet "$SERVICE" 2>/dev/null || $SUDO systemctl enable --quiet "$SERVICE"
}
restart() {
    $SUDO systemctl restart "$SERVICE" 9>&- # senza il lock: il server avviato non deve tenerlo
    local start=$SECONDS
    sleep 1
    # il server apre il database prima di ascoltare: sulla scheda SD può volerci un po'
    until curl -s -m 5 -o /dev/null "http://127.0.0.1:$PORT/presenza"; do
        (( SECONDS - start < READY_TIMEOUT )) || { log "  la porta $PORT non risponde dopo $READY_TIMEOUT s"; return 0; }
        sleep 1
    done
    (( SECONDS - start <= 3 )) || log "  il servizio risponde dopo $(( SECONDS - start )) s"
}
# commenta le righe di update.py e telegram_bot.py (copia del crontab in backup/)
disable_python_cron() {
    local current
    current=$($CRONTAB -l 2>/dev/null || true)
    grep -Eq "^[^#].*$PY_CRON" <<<"$current" || return 0
    old_cron=$DIR/backup/crontab-prima-$stamp
    printf '%s\n' "$current" > "$old_cron"
    sed -E "s@^([^#].*$PY_CRON.*)\$@$CRON_MARK\\1@" <<<"$current" | $CRONTAB -
    log "  crontab: commentate le righe di update.py e telegram_bot.py (copia in backup/)"
}
restore_python_cron() {
    [[ -n $old_cron ]] || return 0
    $CRONTAB "$old_cron" && log "  crontab: rimesse le righe di update.py e telegram_bot.py"
}

cp "$new/presenza" "$DIR/presenza.tmp" && chmod 755 "$DIR/presenza.tmp" && mv "$DIR/presenza.tmp" "$DIR/presenza"
sync
disable_python_cron
install_unit "$new/presenza.service"
restart

# --- verifica -------------------------------------------------------------------
verify() { # $1 versione attesa (vuota: il vecchio servizio Python, senza /version)
    local ok=1 code html
    [[ $(systemctl is-active "$SERVICE" || true) == active ]] || { log "  servizio $SERVICE non attivo"; ok=0; }
    code=$(curl -s -m 30 -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT/presenza")
    [[ $code == 200 ]] || { log "  /presenza risponde $code"; ok=0; }
    if [[ -n $1 ]]; then
        [[ $(curl -s -m 10 "http://127.0.0.1:$PORT/version") == "$1" ]] || { log "  /version non è $1"; ok=0; }
        html=$(curl -s -m 30 "http://127.0.0.1:$PORT/presenza")
        grep -qF "PresenzaApp - v $1<" <<<"$html" || { log "  la barra non mostra la versione $1"; ok=0; }
        curl -s -m 30 "http://127.0.0.1:$PORT/aggiorna" | grep -q '"presenze":\[{' \
            || { log "  /aggiorna non restituisce le persone"; ok=0; }
    fi
    [[ $ok == 1 ]]
}

if ! verify "$VERSION"; then
    log "v$VERSION non funziona: torno alla versione precedente (${running:-servizio precedente})"
    [[ -n $old_bin ]] && cp -p "$old_bin" "$DIR/presenza.tmp" && mv "$DIR/presenza.tmp" "$DIR/presenza"
    if [[ -n $old_unit ]]; then
        install_unit "$old_unit"
    else
        # prima non c'era un'unit qui: si toglie la nuova e torna quella di app.py in
        # /lib/systemd/system, con le sue righe nel crontab
        $SUDO rm -f "$UNIT" && $SUDO systemctl daemon-reload
    fi
    restore_python_cron
    restart
    echo "$VERSION" > "$FAILED_FILE"
    if verify "$running"; then
        telegram "⚠️ PresenzaApp: la versione $VERSION non funzionava sul Raspberry Pi, è tornata la ${running:-precedente}"
        log "tornato a ${running:-servizio precedente}"
    else
        telegram "🚨 PresenzaApp: la versione $VERSION non funziona e il ritorno alla ${running:-precedente} non è riuscito: serve un intervento"
        log "ATTENZIONE: anche il ritorno alla versione precedente non funziona"
    fi
    exit 1
fi

# --- tutto bene: pulizia dei backup, script nuovo ----------------------------------
rm -f "$FAILED_FILE"
for kind in presenza-prima unit-prima crontab-prima; do
    # i nomi finiscono con la data (AAAAMMGG-HHMMSS): ordine per nome = ordine nel tempo
    { ls -1d "$DIR/backup/$kind"-[0-9]* 2>/dev/null || true; } | sort | head -n "-$KEEP_BACKUPS" | xargs -r rm -f
done
# script del backup (li usa cron)
for f in backup-db.sh restore-db.sh; do
    if [[ -f $new/$f ]]; then
        cp "$new/$f" "$DIR/$f.new" && chmod 755 "$DIR/$f.new" && mv "$DIR/$f.new" "$DIR/$f"
    fi
done
log "v$VERSION installata e verificata"
[[ $NOTIFY_SUCCESS == 1 ]] && telegram "✅ PresenzaApp aggiornata alla versione $VERSION"
# questo script per ultimo: bash lo legge mentre gira, quindi va sostituito con un rename
if [[ -f $new/install-release.sh ]]; then
    cp "$new/install-release.sh" "$DIR/install-release.sh.new" && chmod 755 "$DIR/install-release.sh.new" \
        && mv "$DIR/install-release.sh.new" "$DIR/install-release.sh"
fi
exit 0

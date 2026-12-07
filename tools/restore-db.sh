#!/usr/bin/env bash
# Ripristino del database di PresenzaApp dai backup di backup-db.sh, sul Raspberry Pi.
#
# Uso: ~/presenza-rs/restore-db.sh --list
#      ~/presenza-rs/restore-db.sh --test
#      ~/presenza-rs/restore-db.sh [AAAAMMGG-HHMM] [--yes]
#
#   --list   elenca i backup disponibili (in locale e su Google Drive)
#   --test   prova di ripristino, senza toccare niente (da cron ogni settimana): scarica
#            da Google Drive l'ultimo backup, lo scompatta, lo controlla e lo confronta
#            con il database in uso; un backup più vecchio di $MAX_AGE_HOURS ore è un
#            errore. Se la prova fallisce avvisa su Telegram
#   (nessuna) ripristina il database dal backup indicato (default: il più recente),
#            preso dalla copia locale se c'è, altrimenti da Google Drive. Chiede
#            conferma (salvo --yes); poi: ferma il servizio, salva il database attuale
#            in ~/presenza-rs/backup/db-Presenza-prima-<ora>.db, mette il backup al
#            suo posto, riavvia il servizio e controlla che risponda. Se qualcosa va
#            storto rimette il database di prima. Al riavvio il programma fa scorrere
#            i giorni passati dal backup (tabella daily_update).
#
# Variabili (tutte facoltative):
#   DB            database in uso            (default: /home/pi/Presenza/database.db)
#   BACKUP_DIR    copie locali               (default: ~/presenza-rs/db-backup)
#   REMOTE        remote rclone dei backup   (default: gdrive:PresenzaApp-backup)
#   RCLONE        programma rclone           (default: ~/spesa-rs/bin/rclone)
#   SERVICE, PORT servizio systemd e porta   (default: presenza, 9096)
#   SAFETY_DIR    dove salvare il db attuale (default: ~/presenza-rs/backup)
#   MAX_AGE_HOURS età massima dell'ultimo backup su Drive per --test (default: 48)
#   TELEGRAM_CONFIG  config.ini per gli avvisi di --test (default: accanto al database)

set -euo pipefail

DIR=$HOME/presenza-rs
DB=${DB:-/home/pi/Presenza/database.db}
BACKUP_DIR=${BACKUP_DIR:-$DIR/db-backup}
REMOTE=${REMOTE:-gdrive:PresenzaApp-backup}
RCLONE=${RCLONE:-$HOME/spesa-rs/bin/rclone}
SERVICE=${SERVICE:-presenza}
PORT=${PORT:-9096}
SAFETY_DIR=${SAFETY_DIR:-$DIR/backup}
MAX_AGE_HOURS=${MAX_AGE_HOURS:-48}
TELEGRAM_CONFIG=${TELEGRAM_CONFIG:-$(dirname "$DB")/config.ini}
NAME=Presenza

usage() { sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'; exit 1; }
die() { echo "ERRORE: $*" >&2; exit 1; }

work=$(mktemp -d)
cleanup() { rm -rf "$work"; }
trap cleanup EXIT

telegram() {
    [[ -n $TELEGRAM_CONFIG && -f $TELEGRAM_CONFIG ]] || return 0
    local token chat
    token=$(sed -n 's/^ *TELEGRAM_TOKEN *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    chat=$(sed -n 's/^ *TELEGRAM_CHAT_ID *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    [[ -n $token && -n $chat ]] || return 0
    curl -s -m 20 -o /dev/null "https://api.telegram.org/bot$token/sendMessage" \
        --data-urlencode "chat_id=$chat" --data-urlencode "text=$1" || true
}

# I backup (nomi dei file, dal più vecchio): in locale o su Drive.
local_backups() { find "$BACKUP_DIR" -maxdepth 1 -name "$NAME-*.db.gz" -printf '%f\n' 2>/dev/null | sort; }
remote_backups() { "$RCLONE" lsf "$REMOTE" --include "$NAME-*.db.gz" 2>/dev/null | sort; }

# Cosa contiene un database, in una riga (per confrontare un backup con quello in uso).
describe() {
    sqlite3 "file:$1?mode=ro" "SELECT
        (SELECT COUNT(*) FROM presenza) || ' persone (' ||
        (SELECT group_concat(name, ', ') FROM presenza) || '); quel giorno a pranzo ' ||
        (SELECT COUNT(*) FROM presenza WHERE COALESCE(pranzo, 0) & 1) || ', a cena ' ||
        (SELECT COUNT(*) FROM presenza WHERE COALESCE(cena, 0) & 1) || ', a dormire ' ||
        (SELECT COUNT(*) FROM presenza WHERE COALESCE(dormire, 0) & 1)"
}

# Scompatta $1 (.db.gz) in $2 e lo controlla: integrità e tabella presenza.
unpack_and_check() {
    gzip -dc "$1" > "$2" || die "$(basename "$1"): non si scompatta"
    local check
    check=$(sqlite3 "$2" "PRAGMA integrity_check;" 2>&1 || true)
    [[ $check == ok ]] || die "$(basename "$1"): database non integro: $check"
    sqlite3 "$2" "SELECT 1 FROM presenza LIMIT 1;" >/dev/null 2>&1 \
        || die "$(basename "$1"): manca la tabella presenza"
}

answers() { # il servizio risponde
    local i
    for i in $(seq 1 30); do
        curl -fs -o /dev/null "http://127.0.0.1:$PORT/presenza" && return 0
        sleep 1
    done
    return 1
}

# --- --list --------------------------------------------------------------------
if [[ ${1:-} == --list ]]; then
    echo "In locale ($BACKUP_DIR):"
    local_backups | sed 's/^/  /'
    echo "Su $REMOTE:"
    remote_backups | sed 's/^/  /' || echo "  (remote non raggiungibile)"
    exit 0
fi

# --- --test --------------------------------------------------------------------
if [[ ${1:-} == --test ]]; then
    error() {
        echo "  ERRORE: $*"
        telegram "⚠️ PresenzaApp: prova di ripristino del backup non riuscita: $*"
        echo "Prova NON riuscita."
        exit 1
    }
    echo "$(date '+%Y-%m-%d %H:%M:%S') prova di ripristino"
    list=$(remote_backups) || error "elenco dei backup su $REMOTE non riuscito (Drive non raggiungibile o accesso scaduto?)"
    latest=$(tail -1 <<<"$list")
    [[ -n $latest ]] || error "nessun backup su $REMOTE"
    "$RCLONE" copyto "$REMOTE/$latest" "$work/$latest" || error "download di $latest fallito"
    out=$( (unpack_and_check "$work/$latest" "$work/restored.db") 2>&1 ) || error "${out#ERRORE: }"
    echo "  ultimo backup su Google Drive: $latest ($(du -h "$work/$latest" | cut -f1 | tr -d ' ')), integro"
    # Presenza-AAAAMMGG-HHMM.db.gz: quanto è vecchio
    stamp=${latest#"$NAME"-}; stamp=${stamp%.db.gz}
    if taken=$(date -d "${stamp:0:8} ${stamp:9:2}:${stamp:11:2}" +%s 2>/dev/null); then
        age=$(( ($(date +%s) - taken) / 3600 ))
        (( age <= MAX_AGE_HOURS )) || error "l'ultimo backup su Drive ha $age ore (è $latest): i nuovi non arrivano?"
    fi
    echo "  nel backup: $(describe "$work/restored.db")"
    [[ -f $DB ]] && echo "  in uso:     $(describe "$DB")"
    echo "Prova riuscita: il backup si può ripristinare."
    exit 0
fi

# --- ripristino ----------------------------------------------------------------
stamp="" yes=0
for arg in "$@"; do
    case $arg in
        --yes) yes=1 ;;
        [0-9]*) stamp=$arg ;;
        *) usage ;;
    esac
done
[[ -f $DB ]] || die "$DB non esiste"

if [[ -n $stamp ]]; then
    file=$NAME-$stamp.db.gz
    { local_backups; remote_backups; } | grep -qxF "$file" || die "nessun backup $file (vedi --list)"
else
    file=$({ local_backups; remote_backups; } | sort -u | tail -1)
    [[ -n $file ]] || die "nessun backup"
fi

echo "Ripristino di $DB dal backup $file"
if [[ -f $BACKUP_DIR/$file ]]; then
    echo "  backup preso dalla copia locale ($BACKUP_DIR)"
    cp "$BACKUP_DIR/$file" "$work/$file"
else
    echo "  backup scaricato da $REMOTE"
    "$RCLONE" copyto "$REMOTE/$file" "$work/$file" || die "download di $file da $REMOTE fallito"
fi
unpack_and_check "$work/$file" "$work/restored.db"
echo "  nel backup: $(describe "$work/restored.db")"
echo "  in uso:     $(describe "$DB")"
echo "Il database in uso viene salvato prima di essere sostituito."
if [[ $yes == 0 ]]; then
    read -r -p "Ripristino dal backup $file? [s/N] " ok || ok=""
    [[ $ok == [sS] ]] || { echo "Annullato."; exit 1; }
fi

# l'aggiornamento automatico (install-release.sh) non deve riavviare il servizio intanto
exec 9>"$DIR/.install-release.lock"
flock -w 120 9 || die "un aggiornamento è in corso: riprova fra qualche minuto"

sudo -n systemctl stop "$SERVICE"
mkdir -p "$SAFETY_DIR"
safety=$SAFETY_DIR/db-$NAME-prima-$(date +%Y%m%d-%H%M%S).db
if ! sqlite3 "$DB" ".backup '$safety'" || [[ ! -s $safety ]]; then
    sudo -n systemctl start "$SERVICE" 9>&-
    die "non riesco a salvare il database attuale: non ripristino niente"
fi
echo "  database attuale salvato in $safety"

put() { # mette il database $1 al posto di $DB
    cp "$1" "$DB.part" && mv "$DB.part" "$DB" && rm -f "$DB-wal" "$DB-shm" "$DB-journal" && sync
}
put "$work/restored.db"
sudo -n systemctl start "$SERVICE" 9>&- # il server avviato non deve tenere il lock
if systemctl is-active -q "$SERVICE" && answers; then
    echo "Fatto: ripristinato dal backup $file, il servizio $SERVICE risponde."
    echo "Per tornare indietro: sostituisci $DB con $safety (servizio fermo)."
else
    echo "Il servizio $SERVICE non risponde dopo il ripristino: rimetto il database di prima." >&2
    sudo -n systemctl stop "$SERVICE"
    put "$safety"
    sudo -n systemctl start "$SERVICE" 9>&-
    answers && die "ripristino annullato, il database è tornato com'era" \
        || die "ripristino annullato, ma $SERVICE non risponde nemmeno così: controlla journalctl -u $SERVICE"
fi

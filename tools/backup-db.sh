#!/usr/bin/env bash
# Backup del database di PresenzaApp, da cron sul Raspberry Pi (una volta per notte).
#
# Uso: ~/presenza-rs/backup-db.sh
#
#   1. copia coerente con `sqlite3 .backup` (sicura anche mentre il server scrive)
#   2. controllo: `PRAGMA integrity_check` e tabella presenza
#   3. compressione: $BACKUP_DIR/Presenza-AAAAMMGG-HHMM.db.gz
# Poi cancella le copie locali più vecchie di $KEEP_DAYS giorni e, se $REMOTE è
# impostato, copia la cartella su quel remote di rclone (Google Drive) e lì cancella
# le copie più vecchie di $REMOTE_KEEP_DAYS giorni. Se qualcosa va storto avvisa su
# Telegram ed esce con errore (cron lo scrive nel log).
#
# Variabili (tutte facoltative):
#   DB                database                      (default: /home/pi/Presenza/database.db)
#   BACKUP_DIR        cartella locale delle copie   (default: ~/presenza-rs/db-backup)
#   KEEP_DAYS         giorni da tenere in locale    (default: 14)
#   REMOTE            remote rclone, es. gdrive:PresenzaApp-backup (default: nessuno)
#   REMOTE_KEEP_DAYS  giorni da tenere sul remote   (default: 90)
#   RCLONE            programma rclone              (default: rclone)
#   TELEGRAM_CONFIG   config.ini con TELEGRAM_TOKEN e TELEGRAM_CHAT_ID, per gli avvisi
#                     (default: la cartella del database/config.ini)
#   STATUS_FILE       esito dell'ultima esecuzione  (default: $BACKUP_DIR.status)

set -euo pipefail

DB=${DB:-/home/pi/Presenza/database.db}
BACKUP_DIR=${BACKUP_DIR:-$HOME/presenza-rs/db-backup}
KEEP_DAYS=${KEEP_DAYS:-14}
REMOTE=${REMOTE:-}
REMOTE_KEEP_DAYS=${REMOTE_KEEP_DAYS:-90}
RCLONE=${RCLONE:-rclone}
TELEGRAM_CONFIG=${TELEGRAM_CONFIG:-$(dirname "$DB")/config.ini}
STATUS_FILE=${STATUS_FILE:-$BACKUP_DIR.status}
NAME=Presenza

errors=()
status=0
log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*"; }
fail() { log "ERRORE: $*"; errors+=("$*"); status=1; }

telegram() {
    [[ -n $TELEGRAM_CONFIG && -f $TELEGRAM_CONFIG ]] || return 0
    local token chat
    token=$(sed -n 's/^ *TELEGRAM_TOKEN *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    chat=$(sed -n 's/^ *TELEGRAM_CHAT_ID *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    [[ -n $token && -n $chat ]] || return 0
    curl -s -m 20 -o /dev/null "https://api.telegram.org/bot$token/sendMessage" \
        --data-urlencode "chat_id=$chat" --data-urlencode "text=$1" || true
}

# esito (time, ok 1/0, errori) e, se è andata male, avviso su Telegram.
# $1 è il codice di uscita: anche un errore inatteso (set -e) è un fallimento.
finish() {
    local ok=1 message=""
    if [[ $status != 0 || $1 != 0 ]]; then
        ok=0
        message=$(IFS=';'; printf '%s' "${errors[*]:-errore sconosciuto}" | tr '\n' ' ')
        telegram "⚠️ PresenzaApp: backup del database non riuscito: $message"
    fi
    printf 'time=%s\nok=%s\nmessage=%s\n' "$(date +%s)" "$ok" "$message" > "$STATUS_FILE.part" \
        && mv "$STATUS_FILE.part" "$STATUS_FILE"
}
trap 'finish $?' EXIT

mkdir -p "$BACKUP_DIR"
stamp=$(date +%Y%m%d-%H%M)
tmp="$BACKUP_DIR/.$NAME-$stamp.db"
out="$BACKUP_DIR/$NAME-$stamp.db.gz"

if [[ ! -f $DB ]]; then
    fail "$DB non esiste"
elif ! sqlite3 "$DB" ".backup '$tmp'"; then
    fail "copia di $DB fallita"
else
    check=$(sqlite3 "$tmp" "PRAGMA integrity_check;" 2>&1 || true)
    if [[ $check != ok ]]; then
        fail "la copia di $DB non è integra: $check"
    elif ! sqlite3 "$tmp" "SELECT 1 FROM presenza LIMIT 1;" >/dev/null 2>&1; then
        fail "nella copia di $DB manca la tabella presenza"
    else
        gzip -c "$tmp" > "$out.part" && mv "$out.part" "$out"
        log "ok: $out ($(du -h "$out" | cut -f1 | tr -d ' '))"
    fi
fi
rm -f "$tmp"

old=$(find "$BACKUP_DIR" -maxdepth 1 -name "$NAME-*.db.gz" -mtime +"$KEEP_DAYS" -print -delete | wc -l | tr -d ' ')
[[ $old -eq 0 ]] || log "cancellate $old copie locali più vecchie di $KEEP_DAYS giorni"

if [[ -n $REMOTE ]]; then
    if "$RCLONE" copy "$BACKUP_DIR" "$REMOTE" --include "$NAME-*.db.gz"; then
        log "copiato su $REMOTE"
        "$RCLONE" delete "$REMOTE" --include "$NAME-*.db.gz" --min-age "${REMOTE_KEEP_DAYS}d" \
            || fail "pulizia di $REMOTE fallita"
    else
        fail "copia su $REMOTE fallita (le copie locali ci sono)"
    fi
fi

exit $status

# PresenzaApp

Riscrittura in Rust di [presenza](https://github.com/specialk74/presenza) (branch `master`),
che gira sul Raspberry Pi: chi c'è a pranzo, a cena, a dormire e chi usa la macchina, per
oggi e i sei giorni successivi. Un solo programma sostituisce i tre script Python:

| Prima (Python) | Adesso |
|---|---|
| `app.py` (Flask), servizio `presenza` | `presenza`, stesso servizio, stessa porta (9096), stesso database |
| `update.py`, da cron `@daily` | `--daily-update`: alle 10 del mattino fa scorrere i giorni |
| `telegram_bot.py --message=1/2/3`, da cron alle 11:00, 17:30, 20:30 | `--telegram`: stessi orari (si cambiano dalla pagina ⚙ Fissi), stessi messaggi, più i pulsanti per rispondere (vedi sotto) |

| Endpoint | |
|---|---|
| `GET /presenza` | la pagina: un bottone per persona, giorno e cosa (P pranzo, C cena, D dormire, M macchina, solo per chi ha `patente = 1`); verde sì, rosso no. Oggi il pranzo si chiude alle 12:00 e la cena alle 18:30; il dormire si cambia sempre, anche di notte. Sopra, il riepilogo (pranzo dalle 10 alle 15, cena fino alle 21, poi dormire fino alle 10 del mattino dopo; la macchina sempre). Si aggiorna da sola ogni minuto |
| `GET /aggiorna` | `{"giorno": "AAAA-MM-GG", "presenze": [...]}`: il giorno in corso (comincia alle 10) e lo stato di tutti |
| `POST /toggle` | `{"value": "pranzo-3-2", "giorno": "AAAA-MM-GG"}` → inverte il pranzo fra 3 giorni della persona con id 2; risponde come `/aggiorna`. `giorno` (facoltativo) è il giorno in corso per la pagina: se intanto è cambiato risponde 409 e non cambia niente |
| `POST /update` | `{"data": {"value": "pranzo-3-2"}}`, la richiesta della pagina di `app.py`: stessa cosa, risponde con un redirect a `/presenza` |
| `GET /configurazione` | i **valori fissi** (link "⚙ Fissi" nella pagina): per ogni persona e giorno della settimana, se pranzo, cena, dormire e macchina sono sì da soli; e la patente |
| `POST /default` | `{"id": 1, "kind": "dormire", "weekday": 0}` → inverte il dormire fisso del lunedì (0 = lunedì ... 6 = domenica) della persona 1, solo per i giorni nuovi |
| `POST /patente` | `{"id": 1}` → inverte la patente della persona 1 |
| `POST /persona` | `{"name": "Nonna"}` → aggiunge una persona in fondo (con la patente, senza valori fissi) |
| `POST /persona/nome` | `{"id": 1, "name": "Marco"}` → cambia il nome |
| `POST /persona/sposta` | `{"id": 1, "su": true}` → la sposta di un posto, su o giù, nell'ordine della pagina |
| `POST /persona/elimina` | `{"id": 1}` → la toglie, con i suoi collegamenti a Telegram |
| `POST /promemoria` | `{"kind": "cena", "ora": "17:45"}` → l'orario del promemoria su Telegram: dalle 10 a prima della chiusura (pranzo 12:00, cena 18:30; dormire fino a mezzanotte) |
| `POST /telegram/scollega` | `{"utente": 123}` → scollega un account Telegram dalla sua persona |
| `GET /version` | versione del programma |
| `GET /` | → `/presenza`; manifest e icone per installarla come app sul telefono |

## Opzioni

```
presenza [--port 9096] [--path CARTELLA] [--daily-update] [--telegram]
presenza --path CARTELLA --remind pranzo|cena|dormire   # manda subito il promemoria (se serve) ed esce
presenza --path CARTELLA --init-db                      # crea database.db da CreateTables.sql (solo se non c'è)
presenza --version
```

`--path` è la cartella di `database.db` e, per Telegram, di `config.ini` e `last_message.txt`
(gli stessi file del Python: sul Pi `/home/pi/Presenza`). `config.ini`:

```ini
[DEFAULT]
TELEGRAM_TOKEN = 123456:ABC...
TELEGRAM_CHAT_ID = -100123456
HTTP = <link alla pagina, in fondo al promemoria>
```

Log: `RUST_LOG=presenza=debug`; sul Pi `journalctl -u presenza`.

## Orari dei promemoria

Di base pranzo alle 11:00, cena alle 17:30, dormire alle 20:30 (quelli di `telegram_bot.py`);
si cambiano dalla pagina ⚙ Fissi e restano nella tabella `promemoria`. Il testo dice quanto
manca alla chiusura ("Mancano 30 minuti alla chiusura per prenotarsi il pranzo..."); alle ore
di sempre è quello di prima. Un promemoria parte una volta al giorno, nei 10 minuti dopo il
suo orario: se quello di oggi è già partito, il nuovo orario vale da domani.

## Rispondere da Telegram


Sotto ogni promemoria ci sono due pulsanti, **✅ Ci sono** e **❌ Non ci sono**, e il messaggio
dice chi c'è e chi no. Chi preme cambia la sua riga di oggi (come il bottone nella pagina) e
il messaggio si aggiorna; la conferma ("Marco: cena sì ✓") la vede solo lui.

- Telegram dice al bot quale account ha premuto. La prima volta il bot chiede nel gruppo
  "chi sei?" con i nomi di chi non è ancora collegato; solo quell'account può rispondere, e
  la sua scelta vale anche per il pulsante premuto. Il collegamento resta nella tabella
  `telegram`: dalla pagina ⚙ Fissi si vede e si scollega.
- Valgono le stesse chiusure della pagina: pranzo fino alle 12, cena fino alle 18:30, il
  dormire sempre (fino alle 10 del mattino dopo, quando comincia il giorno nuovo); un
  promemoria di un giorno passato risponde "scaduto".
- Ognuno risponde solo per sé: per gli altri c'è la pagina.
- Il server legge i tocchi con `getUpdates` (una richiesta in uscita, nessuna porta da
  aprire). Con lo stesso token non deve leggerli nessun altro programma, né un webhook:
  Telegram ne serve uno solo.

## Il database

Lo stesso di `app.py`. `pranzo`, `cena`, `dormire`, `macchina` hanno un bit per giorno (bit 0 =
oggi, bit 6 = fra sei giorni); `pranzoDefault`, `cenaDefault`, `dormireDefault` un bit per
giorno della settimana (bit 0 = lunedì). Ogni giorno alle 10 del mattino i bit scorrono di uno e il giorno nuovo
prende il default del suo giorno della settimana, come in `update.py`.

All'avvio il server aggiunge quello che manca, senza toccare i dati: le colonne `patente`,
`macchinaDefault` (se non c'erano, 0 per tutti) e `ordine` (l'ordine nella pagina, all'inizio
quello degli id), la tabella `daily_update`, con il giorno dell'ultimo scorrimento, e la
tabella `telegram` (account Telegram → persona).

Se nella tabella `presenza` qualche colonna accetta ancora NULL o non ha un valore predefinito
(il database di `app.py`: un `INSERT` a mano con solo il nome fallisce), il server la
ricostruisce con lo schema di `CreateTables.sql`, con gli stessi dati (i NULL diventano 0).
Prima fa una copia: `database.db.prima-schema-AAAAMMGG-HHMMSS`, accanto al database.

Le persone si aggiungono, si rinominano, si spostano e si tolgono dalla pagina ⚙ Fissi.

La macchina è una: un giorno la può prenotare una persona sola. Se è già di un altro, il suo
bottone M quel giorno è spento ("Macchina di Lucia") e il server rifiuta la prenotazione
(409): prima chi l'ha prenotata deve toglierla. Lo stesso per la macchina fissa di un giorno
della settimana. Se due l'avessero fissa lo stesso giorno (un database di prima), il giorno
nuovo va al primo nell'ordine. Chi perde la patente perde anche le sue prenotazioni della
macchina, che altrimenti terrebbero la macchina occupata senza vedersi.

I valori fissi (`pranzoDefault`, `cenaDefault`, `dormireDefault`, `macchinaDefault`) e la
patente si cambiano dalla pagina `/configurazione`. Un cambio vale solo per i giorni nuovi,
quelli che entrano in tabella ogni mattina alle 10: i sette giorni già in tabella restano come
sono (si cambiano dalla pagina delle presenze), quindi si vede del tutto dopo una settimana.

Il giorno dell'app comincia alle 10 del mattino, non a mezzanotte: fino alle 10 la prima
colonna ("oggi") è ancora il giorno prima, bloccata tranne il dormire, e sopra c'è il
riepilogo di chi è rimasto a dormire. Il giorno in corso lo decide il server (`giorno` in `/aggiorna`), così
pagina e scorrimento non vanno mai fuori passo. Per cambiare l'ora: `DAY_STARTS_AT` in
`src/db.rs`.

Differenze rispetto al Python:

- i giorni scorrono alle 10 del mattino, non a mezzanotte (vedi sopra);
- se il Pi resta spento all'ora dello scorrimento, alla riaccensione i giorni scorrono per tutti i giorni
  persi (prima si perdevano);
- anche `macchina` scorre ogni giorno, con il suo valore fisso (`macchinaDefault`): `update.py` la lasciava ferma, così una
  prenotazione della macchina restava sul giorno sbagliato;
- un id con più di una cifra funziona (`app.py` leggeva solo la prima);
- il bottone viene controllato dal server (cosa, giorno 0–6, persona esistente);
- il servizio gira come utente `pi` (prima root) e si riavvia da solo se si ferma;
- la pagina non scarica jQuery e Bootstrap da internet, ed entra in uno schermo da 360 px.

## Backup del database

Indipendente da quello di SpesaApp: script propri, cartella propria su Google Drive. Usa
solo lo stesso rclone (`~/spesa-rs/bin/rclone`, con la sua configurazione).

- `backup-db.sh`, da cron ogni notte: copia coerente del database (`sqlite3 .backup`),
  controllo, compressione in `~/presenza-rs/db-backup/Presenza-AAAAMMGG-HHMM.db.gz` (14 giorni)
  e copia su `gdrive:PresenzaApp-backup` (90 giorni).
- `restore-db.sh --test`, da cron ogni domenica: scarica l'ultimo backup da Drive, lo
  controlla e lo confronta con il database in uso; un backup più vecchio di 48 ore è un
  errore (i nuovi non arrivano).
- `restore-db.sh --list` elenca i backup; `restore-db.sh [AAAAMMGG-HHMM]` ripristina (chiede
  conferma, salva prima il database attuale in `backup/`, torna indietro se il servizio non
  risponde). Al riavvio il programma fa scorrere i giorni passati dal backup.

Se qualcosa va storto avvisano su Telegram (`config.ini` accanto al database). Arrivano con
la release, come `install-release.sh`. Nel crontab:

```sh
40 3 * * * REMOTE=gdrive:PresenzaApp-backup RCLONE=$HOME/spesa-rs/bin/rclone $HOME/presenza-rs/backup-db.sh >> $HOME/presenza-rs/db-backup.log 2>&1
25 4 * * 0 $HOME/presenza-rs/restore-db.sh --test >> $HOME/presenza-rs/db-restore-test.log 2>&1
```

## Accesso da fuori casa (Tailscale) e app sul telefono

Sul Pi `tailscale serve` pubblica il servizio in HTTPS, solo dentro la rete Tailscale
(la 443 è dell'app della spesa, la 8443 di cronotermo):

```sh
sudo tailscale serve --bg --https=10000 http://127.0.0.1:9096   # una volta, resta attivo
tailscale serve status                                          # per vederlo
sudo tailscale serve --https=10000 off                          # per toglierlo
```

Indirizzo: `https://<nome-del-pi>.<tua-rete>.ts.net:10000/presenza` (quello completo lo
mostra `tailscale serve status` sul Pi), con il certificato di Tailscale. È anche il link
`HTTP` di `config.ini`, in fondo ai promemoria. Dal telefono, con Tailscale acceso, aprilo
nel browser e usa "Aggiungi a schermata Home" (Android: menu ⋮ → "Installa app"; iPhone:
Condividi → "Aggiungi alla schermata Home"): si apre a tutto schermo con la sua icona.

## Sviluppo

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo run -- --path /tmp/presenza --init-db
cargo run -- --path /tmp/presenza --port 19096      # http://127.0.0.1:19096/presenza
```

Per provare i promemoria senza mandare messaggi veri: `PRESENZA_TELEGRAM_API=http://127.0.0.1:<porta>`
(un server finto al posto di `https://api.telegram.org`).

## Pipeline e release

`.github/workflows/ci.yml`, a ogni push: formattazione, clippy, test, build per il Pi
(`armv7-unknown-linux-musleabihf`, binario statico, con `cargo zigbuild`).
Ogni push su `main` è una versione (`tools/version.sh`: MAJOR.MINOR da Cargo.toml, PATCH +
numero di commit) pubblicata come GitHub Release `vX.Y.Z` con
`presenza-X.Y.Z-armv7-unknown-linux-musleabihf.tar.gz` (binario, unit systemd,
`install-release.sh`, `backup-db.sh`, `restore-db.sh`) e il suo `.sha256`. Si tengono le ultime 5 release.

Dependabot apre ogni lunedì le pull request di aggiornamento; minori e patch vengono unite
da sole se la CI passa, e diventano una release.

## Aggiornamento automatico sul Pi

In `~/presenza-rs` sul Pi:

- `install-release.sh --auto`, da cron ogni 5 minuti, chiede a GitHub l'ultima release. Se è
  più nuova di quella in funzione (`/version`), la scarica e controlla checksum e versione
  del binario. Poi salva in `backup/` il binario e l'unit attuali, installa quelli nuovi
  (`/etc/systemd/system/presenza.service`) e riavvia il servizio. Infine verifica servizio
  attivo, `/presenza` (con la versione nella barra), `/version` e `/aggiorna`.
- La prima volta commenta nel crontab le righe di `update.py` e `telegram_bot.py` (con
  `#presenza-rs# ` davanti; copia del crontab in `backup/`): adesso le fa il programma, e
  insieme farebbero scorrere i giorni due volte.
- Se la verifica fallisce rimette il binario e l'unit di prima. Al primo passaggio toglie
  l'unit nuova, così torna quella di `app.py` in `/lib/systemd/system`, e rimette le righe del
  crontab. Poi si segna la versione in `.release-fallita` per non ritentarla ogni 5 minuti e
  avvisa su Telegram.
- `install-release.sh --release 0.1.3` installa quella versione, anche più vecchia, per tornare
  indietro a mano.
- Log: `~/presenza-rs/auto-update.log`.

Installazione (una volta):

```sh
mkdir -p ~/presenza-rs && cd ~/presenza-rs
curl -fsSLO https://raw.githubusercontent.com/specialk74/presenze-rs/main/tools/install-release.sh
chmod +x install-release.sh
curl -fsSL -o update.env https://raw.githubusercontent.com/specialk74/presenze-rs/main/tools/update.env.example
./install-release.sh   # la prima a mano, per vedere com'è andata
( crontab -l; echo '*/5 * * * * $HOME/presenza-rs/install-release.sh --auto >> $HOME/presenza-rs/auto-update.log 2>&1' ) | crontab -
```

Quando la versione Rust va bene da qualche giorno, la vecchia unit si può togliere, come per
cronotermo (copia in `backup/`):

```sh
cp /lib/systemd/system/presenza.service ~/presenza-rs/backup/presenza.service-lib-python-prima-$(date +%Y%m%d-%H%M%S)
sudo rm /lib/systemd/system/presenza.service && sudo systemctl daemon-reload
```

Da quel momento un'installazione fallita al primo passaggio non ha più un Python a cui tornare:
toglierla solo dopo che almeno una release Rust è stata installata e verificata.

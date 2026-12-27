//! Promemoria su Telegram (prima era `telegram_bot.py` da cron alle 11:00, 17:30 e
//! 20:30): un'ora prima della chiusura di pranzo, cena e dormire, se qualcuno non
//! risulta a casa, cancella il promemoria precedente e ne manda uno nuovo con il link
//! alla pagina. L'id dell'ultimo messaggio è in `<path>/last_message.txt`, come prima.
//!
//! Sotto il promemoria ci sono due pulsanti, "Ci sono" e "Non ci sono": chi li preme
//! cambia la sua riga di oggi, senza aprire la pagina, e il messaggio si aggiorna con chi
//! c'è. Telegram dice al bot quale account ha premuto ([`Telegram::run_bot`], che legge i
//! tocchi con `getUpdates`): la prima volta il bot chiede "chi sei?" con i nomi, e il
//! collegamento account → persona resta nella tabella `telegram` (si toglie dalla pagina
//! dei valori fissi).
//!
//! Configurazione in `<path>/config.ini`, la stessa del Python:
//!
//! ```ini
//! [DEFAULT]
//! TELEGRAM_TOKEN = 123456:ABC...
//! TELEGRAM_CHAT_ID = -100123456
//! HTTP = https://indirizzo-della-pagina/presenza
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::{Local, NaiveDate, NaiveDateTime, NaiveTime};
use serde_json::{Value, json};

use crate::db::{self, Kind, Person, day_of};

/// Un promemoria: per cosa, a che ora.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reminder {
    pub kind: Kind,
    pub at: NaiveTime,
}

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("orario valido")
}

/// Gli orari di sempre, quelli di `telegram_bot.py --message=1|2|3` nel crontab del Pi
/// (un'ora prima della chiusura): valgono finché non si cambiano dalla pagina.
pub fn default_reminders() -> [Reminder; 3] {
    [
        Reminder {
            kind: Kind::Pranzo,
            at: hm(11, 0),
        },
        Reminder {
            kind: Kind::Cena,
            at: hm(17, 30),
        },
        Reminder {
            kind: Kind::Dormire,
            at: hm(20, 30),
        },
    ]
}

/// Gli orari in uso: quelli di sempre, con i cambi fatti dalla pagina (tabella `promemoria`).
pub fn reminders(conn: &rusqlite::Connection) -> rusqlite::Result<[Reminder; 3]> {
    let mut all = default_reminders();
    for (kind, at) in db::reminder_times(conn)? {
        if let Some(r) = all.iter_mut().find(|r| r.kind == kind) {
            r.at = at;
        }
    }
    Ok(all)
}

/// Fino a che ora si prenota oggi `kind` nella pagina (il dormire sempre: `None`).
pub fn closing(kind: Kind) -> Option<NaiveTime> {
    match kind {
        Kind::Pranzo => Some(hm(12, 0)),
        Kind::Cena => Some(hm(18, 30)),
        Kind::Dormire | Kind::Macchina => None,
    }
}

/// Gli orari possibili per il promemoria di `kind`: dalle 10 (prima il giorno dell'app è
/// ancora ieri) a prima della chiusura; il dormire fino a mezzanotte.
pub fn time_range(kind: Kind) -> (NaiveTime, NaiveTime) {
    let last = closing(kind).map_or(hm(23, 59), |c| c - chrono::Duration::minutes(1));
    (hm(db::DAY_STARTS_AT, 0), last)
}

/// "Manca un'ora", "Mancano 30 minuti", "Mancano 2 ore e 15 minuti"...
fn time_left(minutes: i64) -> String {
    let (h, m) = (minutes / 60, minutes % 60);
    let hours = match h {
        0 => String::new(),
        1 => "un'ora".into(),
        h => format!("{h} ore"),
    };
    let mins = match m {
        0 => String::new(),
        1 => "un minuto".into(),
        m => format!("{m} minuti"),
    };
    let what = match (hours.is_empty(), mins.is_empty()) {
        (false, false) => format!("{hours} e {mins}"),
        (false, true) => hours,
        _ => mins,
    };
    let verb = if minutes == 1 || h == 1 {
        "Manca"
    } else {
        "Mancano"
    };
    format!("{verb} {what}")
}

impl Reminder {
    /// Il testo di `telegram_bot.py` (all'orario di sempre, uguale): quanto manca alla
    /// chiusura, e il link alla pagina.
    pub fn text(self, link: &str) -> String {
        let left = |close: NaiveTime| time_left((close - self.at).num_minutes().max(1));
        let what = match closing(self.kind) {
            Some(close) if self.kind == Kind::Pranzo => {
                format!("{} alla chiusura per prenotarsi il pranzo...", left(close))
            }
            Some(close) => format!("{} alla chiusura per prenotarsi la cena...", left(close)),
            None => "Manca un'ora alla prenotazione prima di rimanere chiusi fuori...".into(),
        };
        if link.is_empty() {
            what
        } else {
            format!("{what} -> {link}")
        }
    }

    /// Serve? No se oggi ci sono tutti (come `telegram_bot.py`: "Sono tutti a casa").
    pub fn needed(self, people: &[Person]) -> bool {
        people.iter().any(|p| !p.today(self.kind))
    }
}

/// `pranzo`, `cena`, `dormire` (anche 1, 2, 3 come `--message` del Python).
pub fn parse_reminder(s: &str) -> Option<Kind> {
    let kind = match s {
        "1" => Kind::Pranzo,
        "2" => Kind::Cena,
        "3" => Kind::Dormire,
        s => Kind::parse(s)?,
    };
    default_reminders()
        .iter()
        .any(|r| r.kind == kind)
        .then_some(kind)
}

/// Il testo del messaggio: `head` (il promemoria) e, sotto, chi c'è e chi no oggi.
pub fn message(head: &str, kind: Kind, people: &[Person]) -> String {
    let names = |here: bool| {
        let names: Vec<&str> = people
            .iter()
            .filter(|p| p.today(kind) == here)
            .map(|p| p.name.as_str())
            .collect();
        let list = if names.is_empty() {
            "nessuno".to_string()
        } else {
            names.join(", ")
        };
        format!("({}): {list}", names.len())
    };
    format!(
        "{head}\n\nCi sono {}\nNon ci sono {}",
        names(true),
        names(false)
    )
}

/// La risposta di un pulsante: `kind` del giorno `date`, sì o no.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub kind: Kind,
    pub date: NaiveDate,
    pub on: bool,
}

/// I dati di un pulsante (`callback_data`, al massimo 64 byte).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callback {
    /// "Ci sono" / "Non ci sono" sotto un promemoria: `a:cena:20261207:1`.
    Answer(Answer),
    /// Un nome sotto "chi sei?", per l'account `utente`: lo collega alla persona e poi
    /// applica la risposta data al promemoria `message`:
    /// `c:<utente>:<persona>:<message>:cena:20261207:1`.
    Choose {
        utente: i64,
        persona: i64,
        message: i64,
        answer: Answer,
    },
}

impl Answer {
    fn encode(self) -> String {
        format!(
            "{}:{}:{}",
            self.kind.column(),
            self.date.format("%Y%m%d"),
            u8::from(self.on)
        )
    }

    fn decode(kind: &str, date: &str, on: &str) -> Option<Answer> {
        Some(Answer {
            kind: Kind::parse(kind)?,
            date: NaiveDate::parse_from_str(date, "%Y%m%d").ok()?,
            on: match on {
                "1" => true,
                "0" => false,
                _ => return None,
            },
        })
    }
}

impl Callback {
    pub fn encode(self) -> String {
        match self {
            Callback::Answer(a) => format!("a:{}", a.encode()),
            Callback::Choose {
                utente,
                persona,
                message,
                answer,
            } => format!("c:{utente}:{persona}:{message}:{}", answer.encode()),
        }
    }

    pub fn parse(s: &str) -> Option<Callback> {
        let parts: Vec<&str> = s.split(':').collect();
        match parts.as_slice() {
            ["a", kind, date, on] => Some(Callback::Answer(Answer::decode(kind, date, on)?)),
            ["c", utente, persona, message, kind, date, on] => Some(Callback::Choose {
                utente: utente.parse().ok()?,
                persona: persona.parse().ok()?,
                message: message.parse().ok()?,
                answer: Answer::decode(kind, date, on)?,
            }),
            _ => None,
        }
    }
}

/// I pulsanti sotto il promemoria di `kind` del giorno `date`.
pub fn keyboard(kind: Kind, date: NaiveDate) -> Value {
    let button = |text: &str, on: bool| {
        json!({
            "text": text,
            "callback_data": Callback::Answer(Answer { kind, date, on }).encode(),
        })
    };
    json!({ "inline_keyboard": [[button("✅ Ci sono", true), button("❌ Non ci sono", false)]] })
}

/// Perché a `now` la risposta per `kind` del giorno `date` non vale più, come nella pagina:
/// il giorno è passato, il pranzo chiude alle 12, la cena alle 18:30; il dormire mai.
pub fn closed(kind: Kind, date: NaiveDate, now: NaiveDateTime) -> Option<&'static str> {
    if day_of(now) != date {
        return Some("Promemoria scaduto: usa la pagina");
    }
    let t = |h, m| NaiveTime::from_hms_opt(h, m, 0).expect("orario valido");
    // dopo mezzanotte (fino alle 10) è ancora `date`, ma pranzo e cena sono passati
    let late = now.date() != date;
    match kind {
        Kind::Pranzo if late || now.time() >= t(12, 0) => {
            Some("Il pranzo di oggi è chiuso (alle 12)")
        }
        Kind::Cena if late || now.time() >= t(18, 30) => {
            Some("La cena di oggi è chiusa (alle 18:30)")
        }
        _ => None,
    }
}

/// Il testo con cui è partito un promemoria (`message` di un tocco), senza la lista di chi
/// c'è, che si rifà.
fn head(message: &Value) -> Option<String> {
    let text = message["text"].as_str()?;
    let head = text.split("\n\nCi sono ").next()?.trim();
    (!head.is_empty()).then(|| head.to_string())
}

/// Il nome di un account Telegram (`from` di un aggiornamento), per riconoscerlo.
fn account_name(from: &Value) -> String {
    let first = from["first_name"].as_str().unwrap_or("");
    let last = from["last_name"].as_str().unwrap_or("");
    let name = format!("{first} {last}").trim().to_string();
    if !name.is_empty() {
        return name;
    }
    match from["username"].as_str() {
        Some(u) => format!("@{u}"),
        None => "Qualcuno".into(),
    }
}

/// Esegue `f` sul database, fuori dal runtime async.
async fn with_db<T: Send + 'static>(
    path: &Path,
    f: impl FnOnce(&mut rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let path = path.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || f(&mut db::open(&path)?)).await??)
}

#[derive(Clone, Debug)]
pub struct Telegram {
    token: String,
    chat_id: String,
    /// Link alla pagina, in fondo al messaggio (`HTTP` in config.ini).
    pub link: String,
    last_message: PathBuf,
    http: reqwest::Client,
    api: String,
}

impl Telegram {
    /// Legge `<dir>/config.ini`; l'ultimo messaggio mandato è in `<dir>/last_message.txt`.
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        // PRESENZA_TELEGRAM_API: un altro indirizzo, per provare senza mandare messaggi veri
        let api = std::env::var("PRESENZA_TELEGRAM_API")
            .unwrap_or_else(|_| "https://api.telegram.org".into());
        let path = dir.join("config.ini");
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("leggo {}", path.display()))?;
        let mut config = read_default_section(&text);
        let mut take = |key: &str| config.remove(key).filter(|v| !v.is_empty());
        let token = take("TELEGRAM_TOKEN")
            .with_context(|| format!("manca TELEGRAM_TOKEN in {}", path.display()))?;
        let chat_id = take("TELEGRAM_CHAT_ID")
            .with_context(|| format!("manca TELEGRAM_CHAT_ID in {}", path.display()))?;
        let link = take("HTTP").unwrap_or_default();
        Self::new(token, chat_id, link, dir, api)
    }

    fn new(
        token: String,
        chat_id: String,
        link: String,
        dir: &Path,
        api: String,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            token,
            chat_id,
            link,
            last_message: dir.join("last_message.txt"),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()?,
            api,
        })
    }

    async fn call(&self, method: &str, query: &[(&str, &str)]) -> anyhow::Result<Value> {
        self.call_with_timeout(method, query, Duration::from_secs(30))
            .await
    }

    async fn call_with_timeout(
        &self,
        method: &str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> anyhow::Result<Value> {
        let url = format!("{}/bot{}/{method}", self.api, self.token);
        let reply: Value = self
            .http
            .get(url)
            .query(query)
            .timeout(timeout)
            .send()
            .await?
            .json()
            .await?;
        if reply["ok"] != true {
            bail!(
                "Telegram {method}: {}",
                reply["description"].as_str().unwrap_or("errore")
            );
        }
        Ok(reply)
    }

    /// Cancella il promemoria precedente (se c'è) e manda `text`, con i pulsanti `keyboard`;
    /// si segna il suo id.
    pub async fn replace_last(&self, text: &str, keyboard: &Value) -> anyhow::Result<()> {
        if let Ok(id) = std::fs::read_to_string(&self.last_message) {
            let id = id.trim();
            if !id.is_empty() {
                // un messaggio vecchio più di 48 ore non si può più cancellare: pazienza
                if let Err(e) = self
                    .call(
                        "deleteMessage",
                        &[("chat_id", &self.chat_id), ("message_id", id)],
                    )
                    .await
                {
                    tracing::info!("promemoria {id} non cancellato: {e}");
                }
            }
        }
        let keyboard = keyboard.to_string();
        let reply = self
            .call(
                "sendMessage",
                &[
                    ("chat_id", &self.chat_id),
                    ("text", text),
                    ("reply_markup", &keyboard),
                ],
            )
            .await?;
        let id = reply["result"]["message_id"]
            .as_i64()
            .context("Telegram: risposta senza message_id")?;
        std::fs::write(&self.last_message, id.to_string())
            .with_context(|| format!("scrivo {}", self.last_message.display()))?;
        Ok(())
    }

    /// Legge i tocchi sui pulsanti, per sempre (`getUpdates`, in attesa fino a 50 secondi).
    pub async fn run_bot(self, db_path: PathBuf, daily_update: bool) {
        let mut offset = 0i64;
        let mut failing = false;
        loop {
            let off = offset.to_string();
            let query = [
                ("offset", off.as_str()),
                ("timeout", "50"),
                ("allowed_updates", r#"["callback_query"]"#),
            ];
            match self
                .call_with_timeout("getUpdates", &query, Duration::from_secs(70))
                .await
            {
                Ok(reply) => {
                    if failing {
                        tracing::info!("Telegram: di nuovo raggiungibile");
                        failing = false;
                    }
                    for update in reply["result"].as_array().into_iter().flatten() {
                        if let Some(id) = update["update_id"].as_i64() {
                            offset = offset.max(id + 1);
                        }
                        let now = Local::now().naive_local();
                        if daily_update && !self.roll_days(&db_path, update, now).await {
                            continue;
                        }
                        if let Err(e) = self.handle(&db_path, update, now).await {
                            tracing::warn!("Telegram, pulsante: {e:#}");
                        }
                    }
                }
                Err(e) => {
                    // senza rete: un avviso solo, non uno ogni 30 secondi
                    if !failing {
                        tracing::warn!("Telegram, lettura dei pulsanti: {e:#}");
                        failing = true;
                    }
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
        }
    }

    /// Fa scorrere i giorni, se serve, prima di gestire `update`. Se non riesce, `false`: il
    /// tocco va saltato (finirebbe sul giorno sbagliato) e chi ha premuto è avvisato.
    async fn roll_days(&self, db_path: &Path, update: &Value, now: NaiveDateTime) -> bool {
        let Err(e) = with_db(db_path, move |c| db::daily_update(c, day_of(now))).await else {
            return true;
        };
        tracing::error!("aggiornamento giornaliero: {e:#}");
        if let Some(cb_id) = update["callback_query"]["id"].as_str() {
            self.answer(cb_id, "Non salvato: riprova fra poco").await;
        }
        false
    }

    /// Un aggiornamento di `getUpdates`, arrivato all'ora `now`.
    pub async fn handle(
        &self,
        db_path: &Path,
        update: &Value,
        now: NaiveDateTime,
    ) -> anyhow::Result<()> {
        let cb = &update["callback_query"];
        let Some(cb_id) = cb["id"].as_str() else {
            return Ok(());
        };
        let user = cb["from"]["id"].as_i64().context("pulsante senza utente")?;
        let chat = cb["message"]["chat"]["id"].as_i64();
        let message = cb["message"]["message_id"].as_i64();
        let Some(data) = cb["data"].as_str().and_then(Callback::parse) else {
            self.answer(cb_id, "Pulsante sconosciuto").await;
            return Ok(());
        };
        match data {
            Callback::Answer(answer) => {
                match with_db(db_path, move |c| db::telegram_person(c, user)).await? {
                    Some(persona) => {
                        let reminder = chat.zip(message);
                        let head = head(&cb["message"]);
                        self.apply(db_path, cb_id, persona, answer, reminder, head, now)
                            .await
                    }
                    None => {
                        let name = account_name(&cb["from"]);
                        self.ask_who(db_path, cb_id, user, &name, chat, message, answer)
                            .await
                    }
                }
            }
            Callback::Choose {
                utente,
                persona,
                message: reminder,
                answer,
            } => {
                if utente != user {
                    self.answer(cb_id, "Questa domanda è per un'altra persona")
                        .await;
                    return Ok(());
                }
                let name = account_name(&cb["from"]);
                let linked = {
                    let name = name.clone();
                    with_db(db_path, move |c| db::link_telegram(c, user, persona, &name)).await?
                };
                if !linked {
                    self.answer(cb_id, "Questa persona non c'è più").await;
                    return Ok(());
                }
                tracing::info!("Telegram: {name} ({user}) collegato alla persona {persona}");
                // la domanda "chi sei?" non serve più
                if let (Some(chat), Some(message)) = (chat, message) {
                    let (chat, message) = (chat.to_string(), message.to_string());
                    let query = [("chat_id", chat.as_str()), ("message_id", message.as_str())];
                    if let Err(e) = self.call("deleteMessage", &query).await {
                        tracing::info!("domanda {message} non cancellata: {e}");
                    }
                }
                let reminder = chat.map(|c| (c, reminder));
                // il testo del promemoria non c'è: quello di adesso
                self.apply(db_path, cb_id, persona, answer, reminder, None, now)
                    .await
            }
        }
    }

    /// Mette la risposta di `persona` e aggiorna il promemoria `reminder` (chat, messaggio),
    /// con il suo testo `head` (se si sa).
    #[allow(clippy::too_many_arguments)]
    async fn apply(
        &self,
        db_path: &Path,
        cb_id: &str,
        persona: i64,
        a: Answer,
        reminder: Option<(i64, i64)>,
        head: Option<String>,
        now: NaiveDateTime,
    ) -> anyhow::Result<()> {
        if let Some(why) = closed(a.kind, a.date, now) {
            self.answer(cb_id, why).await;
            return Ok(());
        }
        let (people, times) = with_db(db_path, move |c| {
            db::set(c, a.kind, 0, persona, a.on)?;
            Ok((db::load(c)?, reminders(c)?))
        })
        .await?;
        let Some(p) = people.iter().find(|p| p.id == persona) else {
            self.answer(cb_id, "Questa persona non c'è più").await;
            return Ok(());
        };
        let yes_no = if a.on { "sì" } else { "no" };
        tracing::info!("{} (Telegram): {} oggi → {yes_no}", p.name, a.kind.column());
        self.answer(
            cb_id,
            &format!("{}: {} {yes_no} ✓", p.name, a.kind.column()),
        )
        .await;
        if let Some((chat, message)) = reminder {
            let (chat, message) = (chat.to_string(), message.to_string());
            let head = head.unwrap_or_else(|| {
                let r = times.iter().find(|r| r.kind == a.kind);
                r.map(|r| r.text(&self.link)).unwrap_or_default()
            });
            let text = self::message(&head, a.kind, &people);
            let keyboard = keyboard(a.kind, a.date).to_string();
            let query = [
                ("chat_id", chat.as_str()),
                ("message_id", message.as_str()),
                ("text", text.as_str()),
                ("reply_markup", keyboard.as_str()),
            ];
            // "message is not modified" se non cambia niente: va bene così
            if let Err(e) = self.call("editMessageText", &query).await {
                tracing::debug!("promemoria {message} non aggiornato: {e}");
            }
        }
        Ok(())
    }

    /// Un account sconosciuto ha premuto un pulsante: gli chiede chi è, con i nomi delle
    /// persone non ancora collegate a Telegram.
    #[allow(clippy::too_many_arguments)]
    async fn ask_who(
        &self,
        db_path: &Path,
        cb_id: &str,
        user: i64,
        name: &str,
        chat: Option<i64>,
        message: Option<i64>,
        answer: Answer,
    ) -> anyhow::Result<()> {
        let Some(chat) = chat else {
            self.answer(cb_id, "Non trovo la chat").await;
            return Ok(());
        };
        let (people, links) =
            with_db(db_path, |c| Ok((db::load(c)?, db::telegram_links(c)?))).await?;
        let free: Vec<&Person> = people
            .iter()
            .filter(|p| !links.iter().any(|l| l.persona == p.id))
            .collect();
        if free.is_empty() {
            self.answer(
                cb_id,
                "Sono già tutti collegati: chiedi di scollegare qualcuno dalla pagina ⚙ Fissi",
            )
            .await;
            return Ok(());
        }
        let rows: Vec<Value> = free
            .chunks(2)
            .map(|row| {
                row.iter()
                    .map(|p| {
                        let data = Callback::Choose {
                            utente: user,
                            persona: p.id,
                            message: message.unwrap_or(0),
                            answer,
                        };
                        json!({ "text": p.name, "callback_data": data.encode() })
                    })
                    .collect()
            })
            .collect();
        let keyboard = json!({ "inline_keyboard": rows }).to_string();
        let text = format!("{name}, chi sei? Te lo chiedo solo la prima volta.");
        let chat = chat.to_string();
        self.call(
            "sendMessage",
            &[
                ("chat_id", chat.as_str()),
                ("text", text.as_str()),
                ("reply_markup", keyboard.as_str()),
            ],
        )
        .await?;
        self.answer(cb_id, "Scegli il tuo nome nel messaggio qui sotto")
            .await;
        Ok(())
    }

    /// La risposta a un tocco (l'avviso che vede solo chi ha premuto).
    async fn answer(&self, cb_id: &str, text: &str) {
        let query = [("callback_query_id", cb_id), ("text", text)];
        if let Err(e) = self.call("answerCallbackQuery", &query).await {
            tracing::info!("risposta al pulsante non mandata: {e}");
        }
    }
}

/// Le chiavi (in maiuscolo) della sezione `[DEFAULT]` di un file INI, come configparser.
fn read_default_section(text: &str) -> HashMap<String, String> {
    let mut in_default = false;
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.starts_with('[') {
            in_default = line.eq_ignore_ascii_case("[default]");
            continue;
        }
        if !in_default {
            continue;
        }
        if let Some((k, v)) = line.split_once(['=', ':']) {
            out.insert(k.trim().to_ascii_uppercase(), v.trim().to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(pranzo: i64) -> Person {
        Person {
            id: 1,
            name: "X".into(),
            pranzo,
            cena: 1,
            dormire: 1,
            macchina: 0,
            patente: false,
            pranzo_default: 0,
            cena_default: 0,
            dormire_default: 0,
            macchina_default: 0,
        }
    }

    #[test]
    fn ini() {
        let c = read_default_section(
            "# commento\n[DEFAULT]\nTELEGRAM_TOKEN = 1:abc\ntelegram_chat_id: -100\nHTTP = http://x:9096/presenza\n[altro]\nTELEGRAM_TOKEN = no\n",
        );
        assert_eq!(c["TELEGRAM_TOKEN"], "1:abc");
        assert_eq!(c["TELEGRAM_CHAT_ID"], "-100");
        assert_eq!(c["HTTP"], "http://x:9096/presenza");
    }

    #[test]
    fn texts_and_times_like_the_python() {
        let [p, c, d] = default_reminders();
        assert_eq!(p.at.to_string(), "11:00:00");
        assert_eq!(c.at.to_string(), "17:30:00");
        assert_eq!(d.at.to_string(), "20:30:00");
        assert_eq!(
            c.text("L"),
            "Manca un'ora alla chiusura per prenotarsi la cena... -> L"
        );
        assert_eq!(
            d.text(""),
            "Manca un'ora alla prenotazione prima di rimanere chiusi fuori..."
        );
        assert_eq!(
            p.text(""),
            "Manca un'ora alla chiusura per prenotarsi il pranzo..."
        );
        assert_eq!(parse_reminder("1"), Some(Kind::Pranzo));
        assert_eq!(parse_reminder("cena"), Some(Kind::Cena));
        assert_eq!(parse_reminder("macchina"), None);
    }

    #[test]
    fn text_follows_the_time() {
        let at = |kind, h, m| Reminder { kind, at: hm(h, m) };
        let starts = |r: Reminder| r.text("").split(" alla").next().unwrap().to_string();
        assert_eq!(starts(at(Kind::Pranzo, 11, 30)), "Mancano 30 minuti");
        assert_eq!(starts(at(Kind::Pranzo, 11, 59)), "Manca un minuto");
        assert_eq!(starts(at(Kind::Pranzo, 10, 0)), "Mancano 2 ore");
        assert_eq!(starts(at(Kind::Cena, 17, 15)), "Manca un'ora e 15 minuti");
        assert_eq!(starts(at(Kind::Cena, 15, 29)), "Mancano 3 ore e un minuto");
        // il dormire non chiude: il testo di sempre
        assert_eq!(
            at(Kind::Dormire, 22, 0).text(""),
            "Manca un'ora alla prenotazione prima di rimanere chiusi fuori..."
        );
        assert_eq!(time_range(Kind::Pranzo), (hm(10, 0), hm(11, 59)));
        assert_eq!(time_range(Kind::Cena), (hm(10, 0), hm(18, 29)));
        assert_eq!(time_range(Kind::Dormire), (hm(10, 0), hm(23, 59)));
    }

    #[test]
    fn times_from_the_database() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(db::CREATE_TABLES).unwrap();
        assert_eq!(reminders(&conn).unwrap(), default_reminders());
        db::set_reminder_time(&conn, Kind::Dormire, hm(21, 45)).unwrap();
        let [p, _, d] = reminders(&conn).unwrap();
        assert_eq!((p.at, d.at), (hm(11, 0), hm(21, 45)));
    }

    #[test]
    fn not_needed_when_everybody_is_home() {
        let [p, c, _] = default_reminders();
        let people = [person(1), person(0b10)];
        assert!(p.needed(&people));
        assert!(!c.needed(&people));
    }

    #[test]
    fn callback_data() {
        let answer = Answer {
            kind: Kind::Dormire,
            date: NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(),
            on: false,
        };
        let a = Callback::Answer(answer);
        assert_eq!(a.encode(), "a:dormire:20261207:0");
        assert_eq!(Callback::parse(&a.encode()), Some(a));
        let c = Callback::Choose {
            utente: 1_234_567_890_123,
            persona: 12,
            message: 987_654,
            answer,
        };
        assert!(c.encode().len() <= 64);
        assert_eq!(Callback::parse(&c.encode()), Some(c));
        for bad in [
            "",
            "a:colazione:20261207:1",
            "a:cena:2026-12-07:1",
            "a:cena:20261207:2",
            "c:1:2",
        ] {
            assert_eq!(Callback::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn head_of_a_sent_message() {
        let head = default_reminders()[0].text("L");
        let text = message(&head, Kind::Pranzo, &[]);
        assert_eq!(super::head(&json!({ "text": text })), Some(head));
        assert_eq!(super::head(&json!({})), None);
    }

    #[test]
    fn closing_times_like_the_page() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        assert_eq!(closed(Kind::Pranzo, d, at("2026-12-07 11:59")), None);
        assert!(closed(Kind::Pranzo, d, at("2026-12-07 12:00")).is_some());
        assert_eq!(closed(Kind::Cena, d, at("2026-12-07 18:29")), None);
        assert!(closed(Kind::Cena, d, at("2026-12-07 18:30")).is_some());
        // di notte (prima delle 10) il dormire si cambia ancora, pranzo e cena no
        assert_eq!(closed(Kind::Dormire, d, at("2026-12-08 09:59")), None);
        assert!(closed(Kind::Cena, d, at("2026-12-08 01:00")).is_some());
        // dalle 10 il giorno è passato
        assert!(closed(Kind::Dormire, d, at("2026-12-08 10:00")).is_some());
    }

    #[test]
    fn message_lists_who_is_there() {
        let mut a = person(1);
        a.name = "Marco".into();
        let mut b = person(0);
        b.name = "Lucia".into();
        let head = default_reminders()[0].text("L");
        let text = message(&head, Kind::Pranzo, &[a, b]);
        assert_eq!(
            text,
            "Manca un'ora alla chiusura per prenotarsi il pranzo... -> L\n\nCi sono (1): Marco\nNon ci sono (1): Lucia"
        );
        assert!(
            message("", Kind::Cena, &[])
                .ends_with("Ci sono (0): nessuno\nNon ci sono (0): nessuno")
        );
    }

    /// Un finto server di Telegram: si segna le chiamate (metodo e parametri).
    type Calls = std::sync::Arc<std::sync::Mutex<Vec<(String, HashMap<String, String>)>>>;

    async fn fake_telegram() -> (String, Calls) {
        use axum::extract::{Query, State};
        let calls = Calls::default();
        let app = axum::Router::new()
            .fallback(
                |State(calls): State<Calls>,
                 uri: axum::http::Uri,
                 Query(q): Query<HashMap<String, String>>| async move {
                    let method = uri.path().rsplit('/').next().unwrap().to_string();
                    calls.lock().unwrap().push((method, q));
                    axum::Json(json!({ "ok": true, "result": { "message_id": 99 } }))
                },
            )
            .with_state(calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), calls)
    }

    fn press(user: i64, first_name: &str, message: i64, data: &str) -> Value {
        json!({
            "update_id": 1,
            "callback_query": {
                "id": "cb",
                "from": { "id": user, "first_name": first_name },
                "message": { "message_id": message, "chat": { "id": -100 } },
                "data": data,
            }
        })
    }

    #[tokio::test]
    async fn a_failed_roll_asks_to_retry() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("database.db");
        let conn = db::open(&db_path).unwrap();
        conn.execute_batch(db::CREATE_TABLES).unwrap();
        let (api, calls) = fake_telegram().await;
        let tg = Telegram::new("T".into(), "-100".into(), "L".into(), dir.path(), api).unwrap();
        let now = NaiveDateTime::parse_from_str("2026-12-07 20:45", "%Y-%m-%d %H:%M").unwrap();
        let update = press(7, "Marco", 50, "a:dormire:20261207:1");

        assert!(tg.roll_days(&db_path, &update, now).await);
        assert!(calls.lock().unwrap().is_empty());

        conn.execute_batch("DROP TABLE daily_update").unwrap();
        assert!(!tg.roll_days(&db_path, &update, now).await);
        let c = calls.lock().unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, "answerCallbackQuery");
        assert_eq!(c[0].1["text"], "Non salvato: riprova fra poco");
    }

    #[tokio::test]
    async fn buttons_ask_who_then_answer() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("database.db");
        db::open(&db_path)
            .unwrap()
            .execute_batch(db::CREATE_TABLES)
            .unwrap();
        let (api, calls) = fake_telegram().await;
        let tg = Telegram::new("T".into(), "-100".into(), "L".into(), dir.path(), api).unwrap();
        let take = || std::mem::take(&mut *calls.lock().unwrap());
        let marco = |path: &Path| {
            db::load(&db::open(path).unwrap())
                .unwrap()
                .into_iter()
                .find(|p| p.name == "Marco")
                .unwrap()
        };
        let now = NaiveDateTime::parse_from_str("2026-12-07 20:45", "%Y-%m-%d %H:%M").unwrap();
        assert_eq!(marco(&db_path).dormire & 1, 0);

        // promemoria 50: un account sconosciuto preme "Ci sono"
        tg.handle(
            &db_path,
            &press(7, "Marco", 50, "a:dormire:20261207:1"),
            now,
        )
        .await
        .unwrap();
        let c = take();
        assert_eq!(c[0].0, "sendMessage");
        assert_eq!(
            c[0].1["text"],
            "Marco, chi sei? Te lo chiedo solo la prima volta."
        );
        let marco_id = marco(&db_path).id;
        let choice = format!("c:7:{marco_id}:50:dormire:20261207:1");
        assert!(c[0].1["reply_markup"].contains(&choice));
        assert_eq!(c[1].0, "answerCallbackQuery");
        assert_eq!(marco(&db_path).dormire & 1, 0, "niente, finché non sceglie");

        // un altro preme il nome al posto suo
        tg.handle(&db_path, &press(8, "Lucia", 51, &choice), now)
            .await
            .unwrap();
        assert_eq!(take()[0].1["text"], "Questa domanda è per un'altra persona");

        // sceglie Marco: collegato, domanda cancellata, risposta data, promemoria aggiornato
        tg.handle(&db_path, &press(7, "Marco", 51, &choice), now)
            .await
            .unwrap();
        let c = take();
        let methods: Vec<&str> = c.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            methods,
            ["deleteMessage", "answerCallbackQuery", "editMessageText"]
        );
        assert_eq!(c[0].1["message_id"], "51");
        assert_eq!(c[1].1["text"], "Marco: dormire sì ✓");
        assert_eq!(c[2].1["message_id"], "50");
        assert!(
            c[2].1["text"].contains("Ci sono (1): Marco\nNon ci sono (7): Simona"),
            "{}",
            c[2].1["text"]
        );
        assert_eq!(marco(&db_path).dormire & 1, 1);

        // la volta dopo non chiede più
        tg.handle(
            &db_path,
            &press(7, "Marco", 50, "a:dormire:20261207:0"),
            now,
        )
        .await
        .unwrap();
        assert_eq!(take()[0].1["text"], "Marco: dormire no ✓");
        assert_eq!(marco(&db_path).dormire & 1, 0);

        // la cena alle 20:45 è chiusa; un promemoria di ieri è scaduto
        tg.handle(&db_path, &press(7, "Marco", 50, "a:cena:20261207:0"), now)
            .await
            .unwrap();
        assert_eq!(take()[0].1["text"], "La cena di oggi è chiusa (alle 18:30)");
        tg.handle(
            &db_path,
            &press(7, "Marco", 50, "a:dormire:20261206:1"),
            now,
        )
        .await
        .unwrap();
        assert_eq!(take()[0].1["text"], "Promemoria scaduto: usa la pagina");
        assert_eq!(marco(&db_path).dormire & 1, 0);
    }
}

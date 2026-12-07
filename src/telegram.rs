//! Promemoria su Telegram (prima era `telegram_bot.py` da cron alle 11:00, 17:30 e
//! 20:30): un'ora prima della chiusura di pranzo, cena e dormire, se qualcuno non
//! risulta a casa, cancella il promemoria precedente e ne manda uno nuovo con il link
//! alla pagina. L'id dell'ultimo messaggio è in `<path>/last_message.txt`, come prima.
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

use anyhow::{Context, bail};
use chrono::NaiveTime;

use crate::db::{Kind, Person};

/// Un promemoria: per cosa, a che ora (un'ora prima della chiusura nella pagina).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reminder {
    pub kind: Kind,
    pub at: NaiveTime,
}

/// Gli orari di `telegram_bot.py --message=1|2|3` nel crontab del Pi.
pub fn reminders() -> [Reminder; 3] {
    let t = |h, m| NaiveTime::from_hms_opt(h, m, 0).expect("orario valido");
    [
        Reminder {
            kind: Kind::Pranzo,
            at: t(11, 0),
        },
        Reminder {
            kind: Kind::Cena,
            at: t(17, 30),
        },
        Reminder {
            kind: Kind::Dormire,
            at: t(20, 30),
        },
    ]
}

impl Reminder {
    pub fn text(self, link: &str) -> String {
        let what = match self.kind {
            Kind::Pranzo => "Manca un'ora alla chiusura per prenotarsi il pranzo...",
            Kind::Cena => "Manca un'ora alla chiusura per prenotarsi la cena...",
            Kind::Dormire | Kind::Macchina => {
                "Manca un'ora alla prenotazione prima di rimanere chiusi fuori..."
            }
        };
        if link.is_empty() {
            what.to_string()
        } else {
            format!("{what} -> {link}")
        }
    }

    /// Serve? No se oggi ci sono tutti (come `telegram_bot.py`: "Sono tutti a casa").
    pub fn needed(self, people: &[Person]) -> bool {
        people.iter().any(|p| !p.today(self.kind))
    }

    /// `pranzo`, `cena`, `dormire` (anche 1, 2, 3 come `--message` del Python).
    pub fn parse(s: &str) -> Option<Reminder> {
        let kind = match s {
            "1" => Kind::Pranzo,
            "2" => Kind::Cena,
            "3" => Kind::Dormire,
            s => Kind::parse(s)?,
        };
        reminders().into_iter().find(|r| r.kind == kind)
    }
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
        Ok(Self {
            token,
            chat_id,
            link,
            last_message: dir.join("last_message.txt"),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()?,
            // PRESENZA_TELEGRAM_API: un altro indirizzo, per provare senza mandare messaggi veri
            api: std::env::var("PRESENZA_TELEGRAM_API")
                .unwrap_or_else(|_| "https://api.telegram.org".into()),
        })
    }

    async fn call(
        &self,
        method: &str,
        query: &[(&str, &str)],
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!("{}/bot{}/{method}", self.api, self.token);
        let reply: serde_json::Value = self.http.get(url).query(query).send().await?.json().await?;
        if reply["ok"] != true {
            bail!(
                "Telegram {method}: {}",
                reply["description"].as_str().unwrap_or("errore")
            );
        }
        Ok(reply)
    }

    /// Cancella il promemoria precedente (se c'è) e manda `text`; si segna il suo id.
    pub async fn replace_last(&self, text: &str) -> anyhow::Result<()> {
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
        let reply = self
            .call("sendMessage", &[("chat_id", &self.chat_id), ("text", text)])
            .await?;
        let id = reply["result"]["message_id"]
            .as_i64()
            .context("Telegram: risposta senza message_id")?;
        std::fs::write(&self.last_message, id.to_string())
            .with_context(|| format!("scrivo {}", self.last_message.display()))?;
        Ok(())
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
        let [p, c, d] = reminders();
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
        assert_eq!(Reminder::parse("1"), Some(p));
        assert_eq!(Reminder::parse("cena"), Some(c));
        assert_eq!(Reminder::parse("macchina"), None);
    }

    #[test]
    fn not_needed_when_everybody_is_home() {
        let [p, c, _] = reminders();
        let people = [person(1), person(0b10)];
        assert!(p.needed(&people));
        assert!(!c.needed(&people));
    }
}

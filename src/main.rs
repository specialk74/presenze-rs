//! PresenzaApp: riscrittura in Rust di `app.py` (Flask), `update.py` e `telegram_bot.py`.
//!
//! Endpoint:
//! - `GET  /presenza` → la pagina (tabella dei prossimi sette giorni)
//! - `GET  /aggiorna` → `{"giorno": "AAAA-MM-GG", "presenze": [...]}`: il giorno in corso
//!   (vedi [`day_of`]) e lo stato di tutti (la pagina lo richiede ogni minuto)
//! - `POST /toggle` `{"value": "pranzo-3-2", "giorno": "AAAA-MM-GG"}` → inverte pranzo, fra 3
//!   giorni, della persona con id 2; risponde come `/aggiorna`. `giorno` (facoltativo) è il
//!   giorno in corso per la pagina: se intanto è cambiato, 409 e non cambia niente
//! - `POST /update` `{"data": {"value": "pranzo-3-2"}}` → come `/toggle`, ma risponde
//!   con un redirect a `/presenza`, come `app.py` (per le pagine vecchie ancora aperte)
//! - `GET  /configurazione` → la pagina dei valori fissi: per ogni persona i giorni della
//!   settimana in cui pranzo, cena, dormire e macchina sono sì da soli, e la patente
//! - `POST /default` `{"id": 1, "kind": "dormire", "weekday": 0}` → inverte il dormire fisso
//!   del lunedì (0) della persona 1, solo per i giorni nuovi; risponde come `/aggiorna`
//! - `POST /patente` `{"id": 1}` → inverte la patente della persona 1; risponde come `/aggiorna`
//! - `POST /persona` `{"name": "Nonna"}` → aggiunge una persona in fondo
//! - `POST /persona/nome` `{"id": 1, "name": "Marco"}` → cambia il nome
//! - `POST /persona/sposta` `{"id": 1, "su": true}` → la sposta di un posto, su o giù
//! - `POST /persona/elimina` `{"id": 1}` → la toglie (con i suoi collegamenti a Telegram)
//! - `POST /promemoria` `{"kind": "cena", "ora": "17:45"}` → l'orario del promemoria su
//!   Telegram (dalle 10 a prima della chiusura: pranzo 12:00, cena 18:30, dormire mezzanotte)
//! - `POST /telegram/scollega` `{"utente": 123}` → scollega un account Telegram: alla
//!   prossima risposta da un promemoria il bot gli richiede chi è
//!
//!   Questi ultimi rispondono come `/aggiorna`, più `"telegram"` (gli account collegati) e
//!   `"promemoria"` (gli orari).
//! - `GET  /version` → versione del programma (usata da `tools/install-release.sh`)
//! - `GET  /` → `/presenza`; `/manifest.webmanifest` e le icone per installarla come app
//!   sul telefono (Aggiungi a schermata Home)
//!
//! In background, ogni [`TICK`]: con `--daily-update` fa scorrere i giorni alle
//! [`db::DAY_STARTS_AT`] (prima `update.py` da cron, a mezzanotte), con `--telegram` manda
//! i promemoria (prima `telegram_bot.py` da cron) e legge i tocchi sui loro pulsanti.

mod db;
mod telegram;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Json, Redirect, Response};
use axum::routing::{get, post};
use chrono::{Local, NaiveDate};
use clap::Parser;
use rusqlite::Connection;
use serde_json::{Value, json};

use db::{Change, DAYS, Kind, Person, day_of};
use telegram::Telegram;

/// Versione del build: `PRESENZA_VERSION` (messa dalla pipeline con `tools/version.sh`),
/// altrimenti quella di Cargo.toml.
pub const VERSION: &str = match option_env!("PRESENZA_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Ogni quanto si controllano l'inizio del giorno e gli orari dei promemoria.
const TICK: Duration = Duration::from_secs(20);
/// Un promemoria parte nei primi minuti dopo il suo orario (non se il server parte dopo).
const REMINDER_WINDOW: chrono::Duration = chrono::Duration::minutes(10);

#[derive(Parser, Debug)]
#[command(name = "presenza", version = VERSION, about = "PresenzaApp: chi c'è a pranzo, a cena, a dormire")]
struct Args {
    /// Porta TCP, su tutte le interfacce
    #[arg(long, default_value_t = 9096)]
    port: u16,
    /// Cartella con database.db (e config.ini, last_message.txt per Telegram)
    #[arg(long, default_value = ".")]
    path: PathBuf,
    /// Alle 10 del mattino fa scorrere i giorni e riempie quello nuovo con i default (prima era
    /// update.py da cron: non usarli insieme, i giorni scorrerebbero due volte)
    #[arg(long)]
    daily_update: bool,
    /// Promemoria su Telegram alle 11:00, 17:30 e 20:30 se qualcuno non c'è (prima era
    /// telegram_bot.py da cron). Legge TELEGRAM_TOKEN, TELEGRAM_CHAT_ID e HTTP da
    /// <path>/config.ini
    #[arg(long)]
    telegram: bool,
    /// Manda subito il promemoria (pranzo, cena, dormire o 1, 2, 3), se serve, ed esce
    #[arg(long, value_name = "QUALE")]
    remind: Option<String>,
    /// Crea <path>/database.db con CreateTables.sql (solo se non esiste) ed esce
    #[arg(long)]
    init_db: bool,
}

struct AppState {
    db_path: PathBuf,
    daily_update: bool,
}

impl AppState {
    /// Esegue `f` sul database, fuori dal runtime async (SQLite blocca). Se il server fa
    /// scorrere i giorni, lo fa prima di ogni operazione: alle 10 la pagina non deve mai
    /// dichiarare il giorno nuovo mentre i bit sono ancora quelli di ieri.
    async fn with_db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, AppError> {
        let path = self.db_path.clone();
        let daily_update = self.daily_update;
        tokio::task::spawn_blocking(move || {
            let mut conn = db::open(&path)?;
            if daily_update {
                db::daily_update(&mut conn, day_of(Local::now().naive_local()))?;
            }
            f(&mut conn)
        })
        .await
        .map_err(|e| AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| AppError(StatusCode::INTERNAL_SERVER_ERROR, format!("database: {e}")))
    }
}

struct AppError(StatusCode, String);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::warn!("{}: {}", self.0, self.1);
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn bad(msg: impl Into<String>) -> AppError {
    AppError(StatusCode::BAD_REQUEST, msg.into())
}

/// `pranzo-3-2` → (pranzo, fra 3 giorni, id 2). Nel Python l'id doveva avere una cifra sola.
fn parse_button(value: &str) -> Option<(Kind, u32, i64)> {
    let mut parts = value.splitn(3, '-');
    let kind = Kind::parse(parts.next()?)?;
    let day: u32 = parts.next()?.parse().ok().filter(|d| *d < DAYS)?;
    let id: i64 = parts.next()?.parse().ok()?;
    Some((kind, day, id))
}

/// Inverte il bottone `value` e restituisce lo stato aggiornato. `giorno` è il giorno in corso
/// per chi ha premuto, se lo dice: il bottone conta i giorni da lì, quindi se non è più quello
/// (pagina aperta da prima delle 10) non cambia niente.
async fn toggle_button(
    st: &AppState,
    value: Option<&str>,
    giorno: Option<&str>,
) -> Result<Vec<Person>, AppError> {
    let value = value.ok_or_else(|| bad("manca 'value'"))?;
    let (kind, day, id) =
        parse_button(value).ok_or_else(|| bad(format!("bottone '{value}' non valido")))?;
    let giorno = giorno.map(str::to_string);
    let (toggled, people) = st
        .with_db(move |c| {
            if giorno.is_some_and(|g| g != today_iso()) {
                return Ok(None);
            }
            let toggled = db::toggle(c, kind, day, id)?;
            Ok(Some((toggled, db::load(c)?)))
        })
        .await?
        .ok_or_else(|| {
            AppError(
                StatusCode::CONFLICT,
                "è cominciato un giorno nuovo: controlla e riprova".into(),
            )
        })?;
    toggled_ok(toggled, id)?;
    if let Some(p) = people.iter().find(|p| p.id == id) {
        let now = if p.bits(kind) & (1 << day) != 0 {
            "sì"
        } else {
            "no"
        };
        tracing::info!("{}: {} fra {day} giorni → {now}", p.name, kind.column());
    }
    Ok(people)
}

fn no_cache(body: impl IntoResponse) -> Response {
    ([(header::CACHE_CONTROL, "no-cache")], body).into_response()
}

/// Il giorno in corso, come lo vede la pagina (`giorno`).
fn today_iso() -> String {
    day_of(Local::now().naive_local())
        .format("%Y-%m-%d")
        .to_string()
}

fn state_json(people: &[Person]) -> Value {
    json!({ "giorno": today_iso(), "presenze": people })
}

async fn page(State(st): State<Arc<AppState>>) -> Result<Response, AppError> {
    let people = st.with_db(|c| db::load(c)).await?;
    // dentro <script>: niente "</" che chiuda il tag
    let data = state_json(&people).to_string().replace('<', "\\u003c");
    let html = include_str!("../assets/presenza.html")
        .replace("{{VERSION}}", VERSION)
        .replace("{{DATA}}", &data);
    Ok(no_cache(Html(html)))
}

async fn aggiorna(State(st): State<Arc<AppState>>) -> Result<Response, AppError> {
    let people = st.with_db(|c| db::load(c)).await?;
    Ok(no_cache(Json(state_json(&people))))
}

fn parse_json(body: &Bytes) -> Result<Value, AppError> {
    serde_json::from_slice(body).map_err(|e| bad(format!("JSON non valido: {e}")))
}

async fn toggle(State(st): State<Arc<AppState>>, body: Bytes) -> Result<Response, AppError> {
    let req = parse_json(&body)?;
    let people = toggle_button(&st, req["value"].as_str(), req["giorno"].as_str()).await?;
    Ok(no_cache(Json(state_json(&people))))
}

/// Lo stato per la pagina dei valori fissi: come `/aggiorna`, più gli account Telegram.
fn config_json(c: &Connection) -> rusqlite::Result<Value> {
    let mut v = state_json(&db::load(c)?);
    v["telegram"] = json!(db::telegram_links(c)?);
    let hm = |t: chrono::NaiveTime| t.format("%H:%M").to_string();
    v["promemoria"] = telegram::reminders(c)?
        .iter()
        .map(|r| {
            let (min, max) = telegram::time_range(r.kind);
            json!({ "kind": r.kind.column(), "ora": hm(r.at), "min": hm(min), "max": hm(max) })
        })
        .collect();
    Ok(v)
}

async fn configurazione(State(st): State<Arc<AppState>>) -> Result<Response, AppError> {
    let data = st.with_db(|c| config_json(c)).await?;
    let data = data.to_string().replace('<', "\\u003c");
    let html = include_str!("../assets/configurazione.html")
        .replace("{{VERSION}}", VERSION)
        .replace("{{DATA}}", &data);
    Ok(no_cache(Html(html)))
}

fn person_id(req: &Value) -> Result<i64, AppError> {
    req["id"].as_i64().ok_or_else(|| bad("manca 'id'"))
}

/// Il valore nuovo di un'inversione, o l'errore: 404 se la persona non c'è, 409 se la
/// macchina è già di un altro.
fn toggled_ok(t: db::Toggled<bool>, id: i64) -> Result<bool, AppError> {
    match t {
        db::Toggled::Done(on) => Ok(on),
        db::Toggled::NotFound => Err(not_found(id)),
        db::Toggled::CarTaken(other) => Err(AppError(
            StatusCode::CONFLICT,
            format!("la macchina è già prenotata da {other}: prima deve toglierla"),
        )),
    }
}

fn not_found(id: i64) -> AppError {
    AppError(
        StatusCode::NOT_FOUND,
        format!("nessuna persona con id {id}"),
    )
}

/// Inverte un valore fisso: `{"id", "kind", "weekday"}` (0 = lunedì).
async fn toggle_default(
    State(st): State<Arc<AppState>>,
    body: Bytes,
) -> Result<Response, AppError> {
    let req = parse_json(&body)?;
    let id = person_id(&req)?;
    let kind = req["kind"]
        .as_str()
        .and_then(Kind::parse)
        .ok_or_else(|| bad("'kind' non valido"))?;
    let weekday = req["weekday"]
        .as_u64()
        .filter(|w| *w < u64::from(DAYS))
        .ok_or_else(|| bad("'weekday' non valido (0 = lunedì ... 6 = domenica)"))?
        as u32;
    let (on, people) = st
        .with_db(move |c| {
            let on = db::toggle_default(c, kind, weekday, id)?;
            Ok((on, db::load(c)?))
        })
        .await?;
    let on = toggled_ok(on, id)?;
    if let Some(p) = people.iter().find(|p| p.id == id) {
        const NAMES: [&str; 7] = [
            "lunedì",
            "martedì",
            "mercoledì",
            "giovedì",
            "venerdì",
            "sabato",
            "domenica",
        ];
        let now = if on { "sì" } else { "no" };
        tracing::info!(
            "{}: {} fisso il {} → {now}",
            p.name,
            kind.column(),
            NAMES[weekday as usize]
        );
    }
    Ok(no_cache(Json(state_json(&people))))
}

/// Inverte la patente: `{"id"}`.
async fn toggle_patente(
    State(st): State<Arc<AppState>>,
    body: Bytes,
) -> Result<Response, AppError> {
    let req = parse_json(&body)?;
    let id = person_id(&req)?;
    let (on, people) = st
        .with_db(move |c| {
            let on = db::toggle_patente(c, id)?;
            Ok((on, db::load(c)?))
        })
        .await?;
    let on = on.ok_or_else(|| not_found(id))?;
    if let Some(p) = people.iter().find(|p| p.id == id) {
        tracing::info!("{}: patente → {}", p.name, if on { "sì" } else { "no" });
    }
    Ok(no_cache(Json(state_json(&people))))
}

/// Un nome valido: senza spazi ai lati, da 1 a 30 caratteri, senza caratteri di controllo.
fn person_name(req: &Value) -> Result<String, AppError> {
    let name = req["name"].as_str().unwrap_or("").trim();
    if name.is_empty() || name.chars().count() > 30 || name.chars().any(char::is_control) {
        return Err(bad("il nome deve avere da 1 a 30 caratteri"));
    }
    Ok(name.to_string())
}

/// Esito di un cambio alle persone: lo stato per la pagina, o l'errore.
fn changed(change: Change, id: i64, name: &str) -> Result<(), AppError> {
    match change {
        Change::Done => Ok(()),
        Change::NotFound => Err(not_found(id)),
        Change::NameTaken => Err(AppError(
            StatusCode::CONFLICT,
            format!("c'è già una persona di nome {name}"),
        )),
    }
}

async fn add_person(State(st): State<Arc<AppState>>, body: Bytes) -> Result<Response, AppError> {
    let name = person_name(&parse_json(&body)?)?;
    let n = name.clone();
    let (change, data) = st
        .with_db(move |c| Ok((db::add_person(c, &n)?, config_json(c)?)))
        .await?;
    changed(change, 0, &name)?;
    tracing::info!("persona aggiunta: {name}");
    Ok(no_cache(Json(data)))
}

async fn rename_person(State(st): State<Arc<AppState>>, body: Bytes) -> Result<Response, AppError> {
    let req = parse_json(&body)?;
    let (id, name) = (person_id(&req)?, person_name(&req)?);
    let n = name.clone();
    let (change, data) = st
        .with_db(move |c| Ok((db::rename_person(c, id, &n)?, config_json(c)?)))
        .await?;
    changed(change, id, &name)?;
    tracing::info!("persona {id} ora si chiama {name}");
    Ok(no_cache(Json(data)))
}

async fn move_person(State(st): State<Arc<AppState>>, body: Bytes) -> Result<Response, AppError> {
    let req = parse_json(&body)?;
    let id = person_id(&req)?;
    let up = req["su"]
        .as_bool()
        .ok_or_else(|| bad("manca 'su' (true o false)"))?;
    let (found, data) = st
        .with_db(move |c| Ok((db::move_person(c, id, up)?, config_json(c)?)))
        .await?;
    if !found {
        return Err(not_found(id));
    }
    Ok(no_cache(Json(data)))
}

async fn delete_person(State(st): State<Arc<AppState>>, body: Bytes) -> Result<Response, AppError> {
    let id = person_id(&parse_json(&body)?)?;
    let (found, data) = st
        .with_db(move |c| Ok((db::delete_person(c, id)?, config_json(c)?)))
        .await?;
    if !found {
        return Err(not_found(id));
    }
    tracing::info!("persona {id} tolta");
    Ok(no_cache(Json(data)))
}

/// Cambia l'orario di un promemoria: `{"kind": "cena", "ora": "17:45"}`.
async fn set_reminder_time(
    State(st): State<Arc<AppState>>,
    body: Bytes,
) -> Result<Response, AppError> {
    let req = parse_json(&body)?;
    let kind = req["kind"]
        .as_str()
        .and_then(telegram::parse_reminder)
        .ok_or_else(|| bad("'kind' non valido (pranzo, cena o dormire)"))?;
    let at = req["ora"]
        .as_str()
        .and_then(|s| chrono::NaiveTime::parse_from_str(s, "%H:%M").ok())
        .ok_or_else(|| bad("'ora' non valida (HH:MM)"))?;
    let (min, max) = telegram::time_range(kind);
    if at < min || at > max {
        return Err(bad(format!(
            "il promemoria di {} va dalle {} alle {}",
            kind.column(),
            min.format("%H:%M"),
            max.format("%H:%M")
        )));
    }
    let data = st
        .with_db(move |c| {
            db::set_reminder_time(c, kind, at)?;
            config_json(c)
        })
        .await?;
    tracing::info!("promemoria {} alle {}", kind.column(), at.format("%H:%M"));
    Ok(no_cache(Json(data)))
}

async fn unlink_telegram(
    State(st): State<Arc<AppState>>,
    body: Bytes,
) -> Result<Response, AppError> {
    let utente = parse_json(&body)?["utente"]
        .as_i64()
        .ok_or_else(|| bad("manca 'utente'"))?;
    let (found, data) = st
        .with_db(move |c| Ok((db::unlink_telegram(c, utente)?, config_json(c)?)))
        .await?;
    if !found {
        return Err(AppError(
            StatusCode::NOT_FOUND,
            format!("nessun account Telegram {utente}"),
        ));
    }
    tracing::info!("account Telegram {utente} scollegato");
    Ok(no_cache(Json(data)))
}

/// L'endpoint di `app.py`: stesso corpo e stesso redirect.
async fn update(State(st): State<Arc<AppState>>, body: Bytes) -> Result<Response, AppError> {
    let req = parse_json(&body)?;
    toggle_button(&st, req["data"]["value"].as_str(), None).await?;
    Ok(Redirect::to("/presenza").into_response())
}

/// Manifest per installare la pagina come app sul telefono.
const MANIFEST: &str = r##"{
  "name": "PresenzaApp",
  "short_name": "Presenza",
  "description": "Chi c'è a pranzo, a cena, a dormire e chi usa la macchina",
  "lang": "it",
  "start_url": "/presenza",
  "scope": "/",
  "display": "standalone",
  "background_color": "#ffffff",
  "theme_color": "#212529",
  "icons": [
    {"src": "/icon-192.png", "sizes": "192x192", "type": "image/png"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"},
    {"src": "/icon.svg", "sizes": "any", "type": "image/svg+xml"}
  ]
}
"##;

/// File statici dentro il binario: (tipo, contenuto).
fn asset(kind: &'static str, body: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
        .into_response()
}

fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/presenza") }))
        .route("/presenza", get(page))
        .route("/aggiorna", get(aggiorna))
        .route("/toggle", post(toggle))
        .route("/update", post(update))
        .route("/configurazione", get(configurazione))
        .route("/default", post(toggle_default))
        .route("/patente", post(toggle_patente))
        .route("/persona", post(add_person))
        .route("/persona/nome", post(rename_person))
        .route("/persona/sposta", post(move_person))
        .route("/persona/elimina", post(delete_person))
        .route("/telegram/scollega", post(unlink_telegram))
        .route("/promemoria", post(set_reminder_time))
        .route("/version", get(|| async { VERSION }))
        .route(
            "/manifest.webmanifest",
            get(|| async { asset("application/manifest+json", MANIFEST.as_bytes()) }),
        )
        .route(
            "/icon.svg",
            get(|| async { asset("image/svg+xml", include_bytes!("../assets/icon.svg")) }),
        )
        .route(
            "/icon-192.png",
            get(|| async { asset("image/png", include_bytes!("../assets/icon-192.png")) }),
        )
        .route(
            "/icon-512.png",
            get(|| async { asset("image/png", include_bytes!("../assets/icon-512.png")) }),
        )
        .route(
            "/apple-touch-icon.png",
            get(|| async {
                asset(
                    "image/png",
                    include_bytes!("../assets/apple-touch-icon.png"),
                )
            }),
        )
        .with_state(state)
}

// ---------------------------------------------------------------------------
// In background: inizio del giorno e promemoria

struct Background {
    db_path: PathBuf,
    daily_update: bool,
    telegram: Option<Telegram>,
    /// Il giorno in cui ogni promemoria è già partito.
    sent: [Option<NaiveDate>; 3],
}

impl Background {
    async fn run(mut self) {
        loop {
            self.tick().await;
            tokio::time::sleep(TICK).await;
        }
    }

    async fn tick(&mut self) {
        let now = Local::now().naive_local();
        if self.daily_update {
            let path = self.db_path.clone();
            let today = day_of(now);
            match tokio::task::spawn_blocking(move || {
                db::daily_update(&mut db::open(&path)?, today)
            })
            .await
            {
                Ok(Ok(0)) => {}
                Ok(Ok(n)) => tracing::info!("giorni fatti scorrere: {n} (oggi è {today})"),
                Ok(Err(e)) => tracing::error!("aggiornamento giornaliero: {e}"),
                Err(e) => tracing::error!("aggiornamento giornaliero: {e}"),
            }
        }
        let Some(tg) = &self.telegram else { return };
        // gli orari si cambiano dalla pagina: si rileggono ogni volta
        let path = self.db_path.clone();
        let times =
            match tokio::task::spawn_blocking(move || telegram::reminders(&db::open(&path)?)).await
            {
                Ok(Ok(times)) => times,
                Ok(Err(e)) => {
                    tracing::error!("orari dei promemoria: {e}");
                    return;
                }
                Err(e) => {
                    tracing::error!("orari dei promemoria: {e}");
                    return;
                }
            };
        for (i, r) in times.into_iter().enumerate() {
            let at = now.date().and_time(r.at);
            if now < at || now >= at + REMINDER_WINDOW || self.sent[i] == Some(now.date()) {
                continue;
            }
            self.sent[i] = Some(now.date());
            if let Err(e) = remind(&self.db_path, tg, r.kind).await {
                tracing::error!("promemoria {}: {e:#}", r.kind.column());
            }
        }
    }
}

/// Manda il promemoria di `kind`, se oggi manca qualcuno.
async fn remind(db_path: &Path, tg: &Telegram, kind: Kind) -> anyhow::Result<()> {
    let path = db_path.to_path_buf();
    let (people, times) = tokio::task::spawn_blocking(move || {
        let c = db::open(&path)?;
        Ok::<_, rusqlite::Error>((db::load(&c)?, telegram::reminders(&c)?))
    })
    .await??;
    let r = times
        .into_iter()
        .find(|r| r.kind == kind)
        .context("promemoria sconosciuto")?;
    if !r.needed(&people) {
        tracing::info!("promemoria {}: ci sono tutti, non serve", r.kind.column());
        return Ok(());
    }
    let today = day_of(Local::now().naive_local());
    let text = telegram::message(&r.text(&tg.link), r.kind, &people);
    tg.replace_last(&text, &telegram::keyboard(r.kind, today))
        .await?;
    tracing::info!("promemoria {} mandato", r.kind.column());
    Ok(())
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "presenza=info".into()),
        )
        .init();

    let db_path = args.path.join("database.db");
    if args.init_db {
        anyhow::ensure!(
            !db_path.exists(),
            "{} esiste già: non lo cancello",
            db_path.display()
        );
        db::open(&db_path)?.execute_batch(db::CREATE_TABLES)?;
        println!("creato {}", db_path.display());
        return Ok(());
    }
    anyhow::ensure!(
        db_path.is_file(),
        "manca {} (per crearne uno nuovo: --init-db)",
        db_path.display()
    );
    // se lo schema va ricostruito, prima una copia accanto al database
    let backup = args.path.join(format!(
        "database.db.prima-schema-{}",
        Local::now().format("%Y%m%d-%H%M%S")
    ));
    db::ensure_schema(&db::open(&db_path)?, Some(&backup))
        .with_context(|| format!("database {}", db_path.display()))?;

    let telegram = if args.telegram || args.remind.is_some() {
        Some(Telegram::load(&args.path)?)
    } else {
        None
    };

    if let Some(which) = &args.remind {
        let kind = telegram::parse_reminder(which)
            .with_context(|| format!("promemoria '{which}' sconosciuto"))?;
        return remind(&db_path, telegram.as_ref().expect("caricato sopra"), kind).await;
    }

    tracing::info!(
        "PresenzaApp {VERSION}: database {}, aggiornamento giornaliero {}, Telegram {}",
        db_path.display(),
        if args.daily_update { "sì" } else { "no" },
        if telegram.is_some() { "sì" } else { "no" }
    );
    if let Some(tg) = &telegram {
        tokio::spawn(tg.clone().run_bot(db_path.clone(), args.daily_update));
    }
    if args.daily_update || telegram.is_some() {
        let bg = Background {
            db_path: db_path.clone(),
            daily_update: args.daily_update,
            telegram,
            sent: [None; 3],
        };
        tokio::spawn(bg.run());
    }

    let addr = SocketAddr::from(([0, 0, 0, 0], args.port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("porta {}", args.port))?;
    tracing::info!("in ascolto su http://{addr}/presenza");
    axum::serve(
        listener,
        app(Arc::new(AppState {
            db_path,
            daily_update: args.daily_update,
        })),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn setup_with_daily_update(daily_update: bool) -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("database.db");
        db::open(&path)
            .unwrap()
            .execute_batch(db::CREATE_TABLES)
            .unwrap();
        (
            dir,
            app(Arc::new(AppState {
                db_path: path,
                daily_update,
            })),
        )
    }

    fn setup() -> (tempfile::TempDir, Router) {
        setup_with_daily_update(false)
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        body: &str,
    ) -> (StatusCode, Option<String>, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let location = res
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string());
        let body = String::from_utf8_lossy(&res.into_body().collect().await.unwrap().to_bytes())
            .into_owned();
        (status, location, body)
    }

    #[test]
    fn day_starts_at_ten() {
        let at = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert_eq!(day_of(at("2026-12-08 00:05")), d("2026-12-07"));
        assert_eq!(day_of(at("2026-12-08 09:59")), d("2026-12-07"));
        assert_eq!(day_of(at("2026-12-08 10:00")), d("2026-12-08"));
        assert_eq!(day_of(at("2026-12-08 23:59")), d("2026-12-08"));
        assert_eq!(day_of(at("2027-01-01 03:00")), d("2026-12-31"));
    }

    #[test]
    fn buttons() {
        assert_eq!(parse_button("pranzo-0-1"), Some((Kind::Pranzo, 0, 1)));
        assert_eq!(parse_button("macchina-6-12"), Some((Kind::Macchina, 6, 12)));
        assert_eq!(parse_button("cena-7-1"), None);
        assert_eq!(parse_button("colazione-1-1"), None);
        assert_eq!(parse_button("dormire-1"), None);
        assert_eq!(parse_button("dormire-1-x"), None);
    }

    #[tokio::test]
    async fn page_has_version_and_data() {
        let (_dir, app) = setup();
        let (status, _, html) = call(&app, "GET", "/presenza", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&format!("PresenzaApp - v {VERSION}")));
        assert!(html.contains(r#""name":"Gabriele""#));
        assert!(!html.contains("{{"));
        let (_, location, _) = call(&app, "GET", "/", "").await;
        assert_eq!(location.as_deref(), Some("/presenza"));
        assert_eq!(call(&app, "GET", "/version", "").await.2, VERSION);
        assert_eq!(
            call(&app, "GET", "/manifest.webmanifest", "").await.0,
            StatusCode::OK
        );
        assert_eq!(
            call(&app, "GET", "/icon-192.png", "").await.0,
            StatusCode::OK
        );
    }

    /// Alle 10 il giorno nuovo non deve comparire prima che i bit siano stati fatti scorrere,
    /// anche se il background non ha ancora fatto il suo giro.
    #[tokio::test]
    async fn days_roll_before_a_request() {
        let (dir, app) = setup_with_daily_update(true);
        let conn = db::open(&dir.path().join("database.db")).unwrap();
        let today = day_of(Local::now().naive_local());
        let yesterday = today - chrono::Duration::days(1);
        conn.execute(
            "INSERT INTO daily_update (id, day) VALUES (1, ?1)",
            [yesterday.format("%Y-%m-%d").to_string()],
        )
        .unwrap();
        conn.execute(
            "UPDATE presenza SET pranzo = 2, pranzoDefault = 0 WHERE name = 'Marco'",
            [],
        )
        .unwrap();
        drop(conn);

        let v: Value = serde_json::from_str(&call(&app, "GET", "/aggiorna", "").await.2).unwrap();
        assert_eq!(v["giorno"], today.format("%Y-%m-%d").to_string());
        assert_eq!(v["presenze"][0]["pranzo"], 1);
        // la richiesta dopo non fa scorrere di nuovo
        let v: Value = serde_json::from_str(&call(&app, "GET", "/aggiorna", "").await.2).unwrap();
        assert_eq!(v["presenze"][0]["pranzo"], 1);
    }

    /// Un tocco da una pagina rimasta al giorno prima non cambia niente.
    #[tokio::test]
    async fn toggle_from_a_stale_page() {
        let (_dir, app) = setup();
        let today = day_of(Local::now().naive_local());
        let yesterday = (today - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let stale = json!({ "value": "cena-2-3", "giorno": yesterday }).to_string();
        let (status, _, reply) = call(&app, "POST", "/toggle", &stale).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(reply.contains("giorno nuovo"));
        let v: Value = serde_json::from_str(&call(&app, "GET", "/aggiorna", "").await.2).unwrap();
        assert_eq!(v["presenze"][2]["cena"], 0);

        let today = json!({ "value": "cena-2-3", "giorno": v["giorno"] }).to_string();
        let (status, _, reply) = call(&app, "POST", "/toggle", &today).await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(v["presenze"][2]["cena"], 4);
    }

    #[tokio::test]
    async fn toggle_and_python_update() {
        let (_dir, app) = setup();
        let (status, _, body) = call(&app, "POST", "/toggle", r#"{"value":"cena-2-3"}"#).await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["presenze"][2]["name"], "Lucia");
        assert_eq!(v["presenze"][2]["cena"], 4);

        // la richiesta della pagina di app.py
        let (status, location, _) =
            call(&app, "POST", "/update", r#"{"data":{"value":"cena-2-3"}}"#).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some("/presenza"));
        let v: Value = serde_json::from_str(&call(&app, "GET", "/aggiorna", "").await.2).unwrap();
        assert_eq!(v["presenze"][2]["cena"], 0);
        assert_eq!(v["presenze"][0]["pranzoDefault"], 96);
        assert_eq!(v["presenze"][0]["patente"], true);
        assert_eq!(
            v["giorno"],
            day_of(Local::now().naive_local())
                .format("%Y-%m-%d")
                .to_string()
        );
    }

    #[tokio::test]
    async fn configuration() {
        let (_dir, app) = setup();
        let (status, _, html) = call(&app, "GET", "/configurazione", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(r#""dormireDefault":127"#));
        assert!(!html.contains("{{"));

        let (status, _, body) = call(
            &app,
            "POST",
            "/default",
            r#"{"id":1,"kind":"dormire","weekday":6}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["presenze"][0]["dormireDefault"], 63);

        let (_, _, body) = call(&app, "POST", "/patente", r#"{"id":5}"#).await;
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["presenze"][4]["patente"], false);

        for bad in [
            r#"{"id":1,"kind":"dormire","weekday":7}"#,
            r#"{"id":1,"kind":"colazione","weekday":1}"#,
            r#"{"kind":"dormire","weekday":1}"#,
        ] {
            assert_eq!(
                call(&app, "POST", "/default", bad).await.0,
                StatusCode::BAD_REQUEST
            );
        }
        let missing = r#"{"id":99,"kind":"dormire","weekday":1}"#;
        assert_eq!(
            call(&app, "POST", "/default", missing).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "POST", "/patente", r#"{"id":99}"#).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn people_and_telegram() {
        let (dir, app) = setup();
        let names = |v: &Value| -> Vec<String> {
            v["presenze"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["name"].as_str().unwrap().to_string())
                .collect()
        };
        let (status, _, body) = call(&app, "POST", "/persona", r#"{"name":"  Nonna  "}"#).await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(names(&v).last().unwrap(), "Nonna");
        assert_eq!(v["telegram"], json!([]));
        let nonna = v["presenze"][8]["id"].as_i64().unwrap();

        assert_eq!(
            call(&app, "POST", "/persona", r#"{"name":"Nonna"}"#)
                .await
                .0,
            StatusCode::CONFLICT
        );
        for bad in [
            r#"{"name":" "}"#,
            r#"{}"#,
            r#"{"name":"1234567890123456789012345678901"}"#,
        ] {
            assert_eq!(
                call(&app, "POST", "/persona", bad).await.0,
                StatusCode::BAD_REQUEST
            );
        }

        let (_, _, body) = call(
            &app,
            "POST",
            "/persona/sposta",
            &format!(r#"{{"id":{nonna},"su":true}}"#),
        )
        .await;
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(names(&v)[7], "Nonna");

        let (_, _, body) = call(
            &app,
            "POST",
            "/persona/nome",
            &format!(r#"{{"id":{nonna},"name":"Lina"}}"#),
        )
        .await;
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(names(&v)[7], "Lina");

        // un account Telegram collegato a Lina
        let conn = db::open(&dir.path().join("database.db")).unwrap();
        assert!(db::link_telegram(&conn, 77, nonna, "Lina T").unwrap());
        let (_, _, html) = call(&app, "GET", "/configurazione", "").await;
        assert!(html.contains(r#""nome":"Lina T""#));
        let (status, _, body) = call(&app, "POST", "/telegram/scollega", r#"{"utente":77}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["telegram"],
            json!([])
        );
        assert_eq!(
            call(&app, "POST", "/telegram/scollega", r#"{"utente":77}"#)
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        let (_, _, body) = call(
            &app,
            "POST",
            "/persona/elimina",
            &format!(r#"{{"id":{nonna}}}"#),
        )
        .await;
        let v: Value = serde_json::from_str(&body).unwrap();
        assert!(!names(&v).contains(&"Lina".to_string()));
        assert_eq!(
            call(
                &app,
                "POST",
                "/persona/elimina",
                &format!(r#"{{"id":{nonna}}}"#)
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn reminder_times() {
        let (_dir, app) = setup();
        let (_, _, html) = call(&app, "GET", "/configurazione", "").await;
        assert!(html.contains(r#"{"kind":"cena","max":"18:29","min":"10:00","ora":"17:30"}"#));
        let (status, _, body) = call(
            &app,
            "POST",
            "/promemoria",
            r#"{"kind":"cena","ora":"17:45"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["promemoria"][1]["ora"], "17:45");
        for bad in [
            r#"{"kind":"cena","ora":"18:30"}"#,
            r#"{"kind":"pranzo","ora":"09:59"}"#,
            r#"{"kind":"macchina","ora":"11:00"}"#,
            r#"{"kind":"cena","ora":"7"}"#,
        ] {
            assert_eq!(
                call(&app, "POST", "/promemoria", bad).await.0,
                StatusCode::BAD_REQUEST,
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn one_car() {
        let (_dir, app) = setup();
        let (status, _, _) = call(&app, "POST", "/toggle", r#"{"value":"macchina-1-3"}"#).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, body) = call(&app, "POST", "/toggle", r#"{"value":"macchina-1-5"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.contains("già prenotata da Lucia"), "{body}");
        let fixed = r#"{"id":3,"kind":"macchina","weekday":4}"#;
        assert_eq!(
            call(&app, "POST", "/default", fixed).await.0,
            StatusCode::OK
        );
        let other = r#"{"id":5,"kind":"macchina","weekday":4}"#;
        assert_eq!(
            call(&app, "POST", "/default", other).await.0,
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn bad_requests() {
        let (_dir, app) = setup();
        assert_eq!(
            call(&app, "POST", "/toggle", "non json").await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "POST", "/toggle", r#"{"value":"cena-9-1"}"#)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "POST", "/toggle", r#"{}"#).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "POST", "/toggle", r#"{"value":"cena-1-99"}"#)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
}

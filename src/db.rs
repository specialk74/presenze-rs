//! Il database SQLite di PresenzaApp (`<path>/database.db`, lo stesso di `app.py`).
//!
//! Tabella `presenza`, una riga per persona. `pranzo`, `cena`, `dormire` e `macchina`
//! hanno un bit per giorno: bit 0 = oggi, bit 6 = fra sei giorni. `pranzoDefault`,
//! `cenaDefault` e `dormireDefault` hanno un bit per giorno della settimana (bit 0 =
//! lunedì): ogni giorno, alle 10 del mattino, i bit scorrono di un giorno e quello nuovo (fra sei giorni)
//! prende il valore di default ([`daily_update`], prima era `update.py` da cron).

use std::path::Path;
use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime};
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::Serialize;

/// Schema completo (cancella e ricrea le tabelle): solo per `--init-db`.
pub const CREATE_TABLES: &str = include_str!("../CreateTables.sql");

/// Le colonne di `presenza`, come in CreateTables.sql.
const PRESENZA_COLUMNS: &str = "
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT UNIQUE NOT NULL,
	pranzo INTEGER NOT NULL DEFAULT 0,
	cena INTEGER NOT NULL DEFAULT 0,
	dormire INTEGER NOT NULL DEFAULT 0,
	macchina INTEGER NOT NULL DEFAULT 0,
	patente INTEGER NOT NULL DEFAULT 0,
	pranzoDefault INTEGER NOT NULL DEFAULT 0,
	cenaDefault INTEGER NOT NULL DEFAULT 0,
	dormireDefault INTEGER NOT NULL DEFAULT 0,
	macchinaDefault INTEGER NOT NULL DEFAULT 0,
	ordine INTEGER NOT NULL DEFAULT 0,
	lastupdate DATE NOT NULL DEFAULT (datetime())
";

/// Le colonne numeriche di `presenza` (tutte `INTEGER NOT NULL DEFAULT 0`).
const INT_COLUMNS: [&str; 10] = [
    "pranzo",
    "cena",
    "dormire",
    "macchina",
    "patente",
    "pranzoDefault",
    "cenaDefault",
    "dormireDefault",
    "macchinaDefault",
    "ordine",
];

/// Le altre tabelle: quelle che mancano vengono create all'avvio del server.
const OTHER_TABLES: &str = "
CREATE TABLE IF NOT EXISTS daily_update (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	day TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS telegram (
	utente INTEGER PRIMARY KEY,
	persona INTEGER NOT NULL,
	nome TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS promemoria (
	tipo TEXT PRIMARY KEY,
	ora TEXT NOT NULL
);
";

/// Colonne aggiunte dopo la prima versione di `app.py`: se il database non le ha,
/// vengono aggiunte (con il loro default) all'avvio.
const ADDED_COLUMNS: &[&str] = &["macchina", "patente", "macchinaDefault", "ordine"];

/// Ora in cui comincia il giorno nuovo: fino alle 10 del mattino "oggi" è ancora il giorno
/// prima, così si vede chi è rimasto a dormire (prima i giorni scorrevano a mezzanotte).
pub const DAY_STARTS_AT: u32 = 10;

/// Il giorno in corso per PresenzaApp all'ora `now`: quello del calendario dalle
/// [`DAY_STARTS_AT`] in poi, prima quello precedente.
pub fn day_of(now: NaiveDateTime) -> NaiveDate {
    (now - chrono::Duration::hours(DAY_STARTS_AT.into())).date()
}

/// I giorni visibili nella pagina: oggi e i sei successivi.
pub const DAYS: u32 = 7;
const ALL_DAYS: i64 = (1 << DAYS) - 1;

/// Cosa si prenota.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pranzo,
    Cena,
    Dormire,
    Macchina,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Pranzo, Kind::Cena, Kind::Dormire, Kind::Macchina];

    /// Nome della colonna (e del bottone nella pagina: `pranzo-<giorno>-<id>`).
    pub fn column(self) -> &'static str {
        match self {
            Kind::Pranzo => "pranzo",
            Kind::Cena => "cena",
            Kind::Dormire => "dormire",
            Kind::Macchina => "macchina",
        }
    }

    /// Colonna dei giorni della settimana in cui è sì da solo (bit 0 = lunedì).
    pub fn default_column(self) -> &'static str {
        match self {
            Kind::Pranzo => "pranzoDefault",
            Kind::Cena => "cenaDefault",
            Kind::Dormire => "dormireDefault",
            Kind::Macchina => "macchinaDefault",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.column() == s)
    }
}

/// Una persona, come la vede la pagina (nomi dei campi come in `app.py`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Person {
    pub id: i64,
    pub name: String,
    pub pranzo: i64,
    pub cena: i64,
    pub dormire: i64,
    pub macchina: i64,
    pub patente: bool,
    #[serde(rename = "pranzoDefault")]
    pub pranzo_default: i64,
    #[serde(rename = "cenaDefault")]
    pub cena_default: i64,
    #[serde(rename = "dormireDefault")]
    pub dormire_default: i64,
    #[serde(rename = "macchinaDefault")]
    pub macchina_default: i64,
}

impl Person {
    pub fn bits(&self, kind: Kind) -> i64 {
        match kind {
            Kind::Pranzo => self.pranzo,
            Kind::Cena => self.cena,
            Kind::Dormire => self.dormire,
            Kind::Macchina => self.macchina,
        }
    }

    /// C'è oggi per `kind`?
    pub fn today(&self, kind: Kind) -> bool {
        self.bits(kind) & 1 != 0
    }
}

/// Apre il database. Un'attesa lunga sui lock: sulla scheda SD del Pi una scrittura
/// può durare qualche secondo (lo stesso problema visto con SpesaApp).
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(30))?;
    Ok(conn)
}

/// Crea tabelle e colonne che mancano, senza toccare i dati. Se `presenza` ha ancora
/// colonne che accettano NULL o senza un default (il database di `app.py`: un INSERT a mano
/// fallisce), la ricostruisce con lo schema giusto, dopo una copia in `backup` (se c'è).
pub fn ensure_schema(conn: &Connection, backup: Option<&Path>) -> rusqlite::Result<()> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS presenza ({PRESENZA_COLUMNS}); {OTHER_TABLES}"
    ))?;
    let columns = || -> rusqlite::Result<Vec<(String, bool, bool)>> {
        conn.prepare(
            "SELECT name, \"notnull\", dflt_value IS NOT NULL FROM pragma_table_info('presenza')",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
    };
    let has = |cols: &[(String, bool, bool)], name: &str| {
        cols.iter().any(|(c, ..)| c.eq_ignore_ascii_case(name))
    };
    let cols = columns()?;
    for name in ADDED_COLUMNS {
        if !has(&cols, name) {
            tracing::info!("database: aggiungo la colonna {name}");
            conn.execute_batch(&format!(
                "ALTER TABLE presenza ADD COLUMN {name} INTEGER NOT NULL DEFAULT 0"
            ))?;
            if *name == "ordine" {
                // l'ordine di prima: per id
                conn.execute_batch("UPDATE presenza SET ordine = id")?;
            }
        }
    }
    let cols = columns()?;
    let loose = cols.iter().any(|(name, not_null, default)| {
        let int = INT_COLUMNS.iter().any(|c| c.eq_ignore_ascii_case(name));
        (int || name.eq_ignore_ascii_case("lastupdate")) && !(*not_null && *default)
            || name.eq_ignore_ascii_case("name") && !*not_null
    });
    if !loose {
        return Ok(());
    }
    if let Some(backup) = backup {
        tracing::info!("database: copia di sicurezza in {}", backup.display());
        conn.execute("VACUUM INTO ?1", [backup.to_string_lossy().into_owned()])?;
    }
    tracing::info!("database: ricostruisco la tabella presenza (NOT NULL e default)");
    let ints = INT_COLUMNS.join(", ");
    let values = INT_COLUMNS
        .iter()
        .map(|c| format!("COALESCE({c}, 0)"))
        .collect::<Vec<_>>()
        .join(", ");
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(&format!(
        "CREATE TABLE presenza_nuova ({PRESENZA_COLUMNS});
         INSERT INTO presenza_nuova (id, name, {ints}, lastupdate)
           SELECT id, COALESCE(name, 'Persona ' || id), {values}, COALESCE(lastupdate, datetime())
           FROM presenza;
         DROP TABLE presenza;
         ALTER TABLE presenza_nuova RENAME TO presenza;"
    ))?;
    tx.commit()
}

/// Tutte le persone, nell'ordine scelto nella pagina dei valori fissi. I NULL (possibili
/// nelle righe di `app.py`) valgono 0.
pub fn load(conn: &Connection) -> rusqlite::Result<Vec<Person>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, COALESCE(pranzo, 0), COALESCE(cena, 0), COALESCE(dormire, 0),
                COALESCE(macchina, 0), COALESCE(patente, 0), COALESCE(pranzoDefault, 0),
                COALESCE(cenaDefault, 0), COALESCE(dormireDefault, 0), COALESCE(macchinaDefault, 0)
         FROM presenza ORDER BY ordine, id",
    )?;
    stmt.query_map([], |r| {
        Ok(Person {
            id: r.get(0)?,
            name: r.get(1)?,
            pranzo: r.get(2)?,
            cena: r.get(3)?,
            dormire: r.get(4)?,
            macchina: r.get(5)?,
            patente: r.get::<_, i64>(6)? == 1,
            pranzo_default: r.get(7)?,
            cena_default: r.get(8)?,
            dormire_default: r.get(9)?,
            macchina_default: r.get(10)?,
        })
    })?
    .collect()
}

/// Esito di un'inversione.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Toggled<T> {
    Done(T),
    NotFound,
    /// La macchina, quel giorno, è già di quest'altra persona: prima deve toglierla lei.
    CarTaken(String),
}

/// Chi, tranne la persona `id`, ha il bit `bit` nella colonna `col` (la macchina è una).
fn car_holder(conn: &Connection, col: &str, bit: i64, id: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        &format!(
            "SELECT name FROM presenza WHERE id != ?2 AND COALESCE({col}, 0) & ?1 != 0
             ORDER BY ordine, id LIMIT 1"
        ),
        params![bit, id],
        |r| r.get(0),
    )
    .optional()
}

/// Transazione che prende subito il lock di scrittura (`BEGIN IMMEDIATE`): chi legge e poi
/// scrive non resta in attesa tra le due operazioni e non va in `database is locked` contro
/// un altro scrittore (il `busy_timeout` aspetta che l'altra transazione finisca).
fn immediate(conn: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
}

/// Inverte `bit` nella colonna `col` della persona `id`, in un solo UPDATE (SQLite non ha
/// lo XOR: `(x | b) - (x & b)`), e restituisce il nuovo valore. Per la macchina non mette il
/// bit se un altro ce l'ha già.
fn flip(
    conn: &Connection,
    col: &str,
    car: bool,
    bit: i64,
    id: i64,
) -> rusqlite::Result<Toggled<bool>> {
    let tx = immediate(conn)?;
    let now: Option<i64> = tx
        .query_row(
            &format!("SELECT COALESCE({col}, 0) FROM presenza WHERE id = ?"),
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(now) = now else {
        return Ok(Toggled::NotFound);
    };
    if car
        && now & bit == 0
        && let Some(other) = car_holder(&tx, col, bit, id)?
    {
        return Ok(Toggled::CarTaken(other));
    }
    tx.execute(
        &format!("UPDATE presenza SET {col} = (COALESCE({col}, 0) | ?1) - (COALESCE({col}, 0) & ?1) WHERE id = ?2"),
        params![bit, id],
    )?;
    tx.commit()?;
    Ok(Toggled::Done(now & bit == 0))
}

/// Inverte il bit `day` (0 = oggi) di `kind` per la persona `id`; restituisce il nuovo valore.
/// La macchina è una: se quel giorno è già di un altro, niente ([`Toggled::CarTaken`]).
pub fn toggle(conn: &Connection, kind: Kind, day: u32, id: i64) -> rusqlite::Result<Toggled<bool>> {
    debug_assert!(day < DAYS);
    flip(conn, kind.column(), kind == Kind::Macchina, 1 << day, id)
}

/// Inverte il default di `kind` per il giorno della settimana `weekday` (0 = lunedì) della
/// persona `id`; restituisce il nuovo valore. Vale solo per i giorni nuovi, quelli che
/// entrano in tabella ogni mattina ([`daily_update`]): i giorni già in tabella restano come
/// sono. Anche la macchina fissa di un giorno della settimana è di uno solo.
pub fn toggle_default(
    conn: &Connection,
    kind: Kind,
    weekday: u32,
    id: i64,
) -> rusqlite::Result<Toggled<bool>> {
    debug_assert!(weekday < DAYS);
    flip(
        conn,
        kind.default_column(),
        kind == Kind::Macchina,
        1 << weekday,
        id,
    )
}

/// Inverte la patente (righe della macchina) della persona `id`. `None` se non esiste.
/// Senza patente perde anche le prenotazioni della macchina (non le vedrebbe più, e
/// terrebbero la macchina occupata per gli altri).
pub fn toggle_patente(conn: &Connection, id: i64) -> rusqlite::Result<Option<bool>> {
    conn.query_row(
        "UPDATE presenza SET patente = CASE WHEN COALESCE(patente, 0) = 1 THEN 0 ELSE 1 END,
                macchina = CASE WHEN COALESCE(patente, 0) = 1 THEN 0 ELSE macchina END,
                macchinaDefault = CASE WHEN COALESCE(patente, 0) = 1 THEN 0 ELSE macchinaDefault END
         WHERE id = ? RETURNING patente",
        [id],
        |r| Ok(r.get::<_, i64>(0)? == 1),
    )
    .optional()
}

/// Mette il bit `day` (0 = oggi) di `kind` della persona `id` a `on`. `false` se la persona
/// non esiste.
pub fn set(conn: &Connection, kind: Kind, day: u32, id: i64, on: bool) -> rusqlite::Result<bool> {
    debug_assert!(day < DAYS);
    let col = kind.column();
    let bit = 1i64 << day;
    let n = conn.execute(
        &format!(
            "UPDATE presenza SET {col} = CASE WHEN ?3 THEN COALESCE({col}, 0) | ?1
                                              ELSE COALESCE({col}, 0) & ~?1 END
             WHERE id = ?2"
        ),
        params![bit, id, on],
    )?;
    Ok(n == 1)
}

/// Esito di un cambio a una persona.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Done,
    NotFound,
    /// C'è già una persona con quel nome.
    NameTaken,
}

fn name_taken(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::ConstraintViolation)
}

/// Aggiunge una persona in fondo, con la patente e senza valori fissi.
pub fn add_person(conn: &Connection, name: &str) -> rusqlite::Result<Change> {
    match conn.execute(
        "INSERT INTO presenza (name, patente, ordine)
         VALUES (?1, 1, (SELECT COALESCE(MAX(ordine), 0) + 1 FROM presenza))",
        [name],
    ) {
        Ok(_) => Ok(Change::Done),
        Err(e) if name_taken(&e) => Ok(Change::NameTaken),
        Err(e) => Err(e),
    }
}

pub fn rename_person(conn: &Connection, id: i64, name: &str) -> rusqlite::Result<Change> {
    match conn.execute(
        "UPDATE presenza SET name = ?1 WHERE id = ?2",
        params![name, id],
    ) {
        Ok(0) => Ok(Change::NotFound),
        Ok(_) => Ok(Change::Done),
        Err(e) if name_taken(&e) => Ok(Change::NameTaken),
        Err(e) => Err(e),
    }
}

/// Toglie una persona (e i suoi collegamenti a Telegram). `false` se non esiste.
pub fn delete_person(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    let tx = immediate(conn)?;
    tx.execute("DELETE FROM telegram WHERE persona = ?", [id])?;
    let n = tx.execute("DELETE FROM presenza WHERE id = ?", [id])?;
    tx.commit()?;
    Ok(n == 1)
}

/// Sposta una persona di un posto, su (`up`) o giù. `false` se non esiste.
pub fn move_person(conn: &Connection, id: i64, up: bool) -> rusqlite::Result<bool> {
    let tx = immediate(conn)?;
    let mut ids: Vec<i64> = tx
        .prepare("SELECT id FROM presenza ORDER BY ordine, id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let Some(i) = ids.iter().position(|x| *x == id) else {
        return Ok(false);
    };
    let j = if up { i.checked_sub(1) } else { Some(i + 1) };
    if let Some(j) = j.filter(|j| *j < ids.len()) {
        ids.swap(i, j);
    }
    for (pos, id) in ids.iter().enumerate() {
        tx.execute(
            "UPDATE presenza SET ordine = ?1 WHERE id = ?2",
            params![pos as i64 + 1, id],
        )?;
    }
    tx.commit()?;
    Ok(true)
}

/// Un account Telegram collegato a una persona.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TelegramLink {
    /// L'id dell'account Telegram.
    pub utente: i64,
    /// L'id della persona.
    pub persona: i64,
    /// Il nome dell'account su Telegram, per riconoscerlo.
    pub nome: String,
}

pub fn telegram_links(conn: &Connection) -> rusqlite::Result<Vec<TelegramLink>> {
    conn.prepare(
        "SELECT t.utente, t.persona, t.nome FROM telegram t JOIN presenza p ON p.id = t.persona
         ORDER BY p.ordine, p.id, t.nome",
    )?
    .query_map([], |r| {
        Ok(TelegramLink {
            utente: r.get(0)?,
            persona: r.get(1)?,
            nome: r.get(2)?,
        })
    })?
    .collect()
}

/// La persona collegata all'account Telegram `utente`, se c'è.
pub fn telegram_person(conn: &Connection, utente: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT p.id FROM telegram t JOIN presenza p ON p.id = t.persona WHERE t.utente = ?",
        [utente],
        |r| r.get(0),
    )
    .optional()
}

/// Collega l'account Telegram `utente` (di nome `nome`) alla persona `persona`, al posto di
/// un collegamento precedente. `false` se la persona non esiste.
pub fn link_telegram(
    conn: &Connection,
    utente: i64,
    persona: i64,
    nome: &str,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "INSERT INTO telegram (utente, persona, nome) SELECT ?1, id, ?3 FROM presenza WHERE id = ?2
         ON CONFLICT (utente) DO UPDATE SET persona = excluded.persona, nome = excluded.nome",
        params![utente, persona, nome],
    )?;
    Ok(n == 1)
}

pub fn unlink_telegram(conn: &Connection, utente: i64) -> rusqlite::Result<bool> {
    Ok(conn.execute("DELETE FROM telegram WHERE utente = ?", [utente])? == 1)
}

/// Gli orari dei promemoria cambiati dalla pagina (tabella `promemoria`, `HH:MM`): per
/// quelli che mancano vale l'orario di sempre.
pub fn reminder_times(conn: &Connection) -> rusqlite::Result<Vec<(Kind, NaiveTime)>> {
    let rows: Vec<(String, String)> = conn
        .prepare("SELECT tipo, ora FROM promemoria")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(kind, at)| {
            Some((
                Kind::parse(&kind)?,
                NaiveTime::parse_from_str(&at, "%H:%M").ok()?,
            ))
        })
        .collect())
}

pub fn set_reminder_time(conn: &Connection, kind: Kind, at: NaiveTime) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO promemoria (tipo, ora) VALUES (?1, ?2)
         ON CONFLICT (tipo) DO UPDATE SET ora = excluded.ora",
        [kind.column(), &at.format("%H:%M").to_string()],
    )?;
    Ok(())
}

/// L'ultimo giorno per cui i bit sono già stati fatti scorrere, se c'è.
fn last_update(conn: &Connection) -> rusqlite::Result<Option<NaiveDate>> {
    let day: Option<String> = conn
        .query_row("SELECT day FROM daily_update WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(day.and_then(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok()))
}

/// Fa scorrere i bit fino a `today`, una volta per ogni giorno passato dall'ultima
/// volta (anche se il Pi è rimasto spento), come faceva `update.py` (a mezzanotte):
/// il giorno nuovo (bit 6) prende il default del suo giorno della settimana. Anche
/// `macchina` scorre, con `macchinaDefault` (`update.py` la lasciava ferma, così le
/// prenotazioni della macchina restavano sul giorno sbagliato).
///
/// La prima volta (tabella `daily_update` vuota) segna solo `today`: lo scorrimento
/// di oggi l'ha già fatto `update.py`. Restituisce i giorni fatti scorrere.
pub fn daily_update(conn: &mut Connection, today: NaiveDate) -> rusqlite::Result<u32> {
    // quasi sempre è già fatto: basta una lettura, senza aspettare chi sta scrivendo
    if last_update(conn)?.is_some_and(|last| last >= today) {
        return Ok(0);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // si rilegge con il lock: intanto un'altra richiesta può averlo già fatto
    let days = match last_update(&tx)? {
        None => 0,
        Some(last) if last >= today => return Ok(0),
        Some(last) => (today - last).num_days(),
    };
    // dopo sette giorni tutti i bit sono nuovi: bastano gli ultimi sette
    let shifts = days.min(DAYS as i64) as u32;
    if shifts > 0 {
        let people = load(&tx)?;
        // la macchina del giorno nuovo (uno per scorrimento) è già di qualcuno? Se due la
        // avessero fissa lo stesso giorno, la prende il primo nell'ordine
        let mut car_given = [false; DAYS as usize];
        for p in &people {
            let (mut pranzo, mut cena, mut dormire, mut macchina) =
                (p.pranzo, p.cena, p.dormire, p.macchina);
            for k in (0..shifts).rev() {
                // giorno che diventa oggi: today - k; quello nuovo, fra sei giorni, ha il
                // giorno della settimana di ieri (come `shiftter` in update.py)
                let new_day = today - chrono::Duration::days(k as i64)
                    + chrono::Duration::days(DAYS as i64 - 1);
                let weekday = new_day.weekday().num_days_from_monday();
                let shift = |bits: i64, default: i64| {
                    let new = (bits & ALL_DAYS) >> 1;
                    if default & (1 << weekday) != 0 {
                        new | 1 << (DAYS - 1)
                    } else {
                        new
                    }
                };
                pranzo = shift(pranzo, p.pranzo_default);
                cena = shift(cena, p.cena_default);
                dormire = shift(dormire, p.dormire_default);
                let car = shift(macchina, p.macchina_default);
                macchina = if car & (1 << (DAYS - 1)) != 0 && car_given[k as usize] {
                    car & !(1 << (DAYS - 1))
                } else {
                    car_given[k as usize] |= car & (1 << (DAYS - 1)) != 0;
                    car
                };
            }
            tx.execute(
                "UPDATE presenza SET pranzo = ?, cena = ?, dormire = ?, macchina = ? WHERE id = ?",
                params![pranzo, cena, dormire, macchina, p.id],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO daily_update (id, day) VALUES (1, ?1) ON CONFLICT (id) DO UPDATE SET day = ?1",
        [today.format("%Y-%m-%d").to_string()],
    )?;
    tx.commit()?;
    Ok(days.max(0) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn fresh() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(CREATE_TABLES).unwrap();
        conn
    }

    fn person(conn: &Connection, name: &str) -> Person {
        load(conn)
            .unwrap()
            .into_iter()
            .find(|p| p.name == name)
            .unwrap()
    }

    #[test]
    fn create_tables_has_the_family() {
        let conn = fresh();
        let people = load(&conn).unwrap();
        let names: Vec<_> = people.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Marco", "Simona", "Lucia", "Gabriele", "Paolo", "Michele", "Maria", "Sofia"
            ]
        );
        assert!(people.iter().all(|p| p.patente));
        assert_eq!(people[0].pranzo_default, 96);
    }

    /// Il database di app.py: senza `patente` né `daily_update`, con dei NULL.
    #[test]
    fn ensure_schema_upgrades_the_python_database() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE presenza (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE NOT NULL,
               pranzo INTEGER, cena INTEGER, dormire INTEGER, macchina INTEGER,
               pranzoDefault INTEGER NOT NULL, cenaDefault INTEGER NOT NULL, dormireDefault INTEGER NOT NULL,
               lastupdate DATE NOT NULL);
             INSERT INTO presenza (name, pranzo, pranzoDefault, cenaDefault, dormireDefault, lastupdate)
               VALUES ('Marco', 5, 96, 127, 127, datetime());",
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join("copia.db");
        ensure_schema(&conn, Some(&backup)).unwrap();
        // la copia è il database di prima
        let old = Connection::open(&backup).unwrap();
        let ordine: i64 = old
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('presenza') WHERE name = 'ordine'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ordine, 1); // le colonne mancanti sono aggiunte prima della copia
        std::fs::remove_file(&backup).unwrap();
        ensure_schema(&conn, Some(&backup)).unwrap(); // una seconda volta non fa niente
        assert!(!backup.exists());
        let p = person(&conn, "Marco");
        assert_eq!((p.pranzo, p.cena, p.macchina, p.patente), (5, 0, 0, false));
        assert_eq!(
            toggle(&conn, Kind::Cena, 2, p.id).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(person(&conn, "Marco").cena, 4);
        // un INSERT a mano, solo con il nome, ora funziona
        conn.execute("INSERT INTO presenza (name) VALUES ('Maria')", [])
            .unwrap();
        assert_eq!(person(&conn, "Maria").pranzo, 0);
        assert_eq!(person(&conn, "Marco").id, p.id);
    }

    #[test]
    fn reminder_times_are_saved() {
        let conn = fresh();
        assert_eq!(reminder_times(&conn).unwrap(), []);
        let t = |s| NaiveTime::parse_from_str(s, "%H:%M").unwrap();
        set_reminder_time(&conn, Kind::Cena, t("17:00")).unwrap();
        set_reminder_time(&conn, Kind::Cena, t("17:45")).unwrap();
        conn.execute("INSERT INTO promemoria VALUES ('pranzo', 'boh')", [])
            .unwrap();
        assert_eq!(reminder_times(&conn).unwrap(), [(Kind::Cena, t("17:45"))]);
    }

    /// Il database di CreateTables.sql è già giusto: niente copia.
    #[test]
    fn ensure_schema_leaves_a_good_database_alone() {
        let conn = fresh();
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join("copia.db");
        ensure_schema(&conn, Some(&backup)).unwrap();
        assert!(!backup.exists());
    }

    #[test]
    fn set_one_bit() {
        let conn = fresh();
        let id = person(&conn, "Lucia").id;
        assert!(set(&conn, Kind::Cena, 0, id, true).unwrap());
        assert!(set(&conn, Kind::Cena, 0, id, true).unwrap());
        assert!(set(&conn, Kind::Cena, 3, id, true).unwrap());
        assert_eq!(person(&conn, "Lucia").cena, 0b1001);
        assert!(set(&conn, Kind::Cena, 0, id, false).unwrap());
        assert_eq!(person(&conn, "Lucia").cena, 0b1000);
        assert!(!set(&conn, Kind::Cena, 0, 999, true).unwrap());
    }

    fn names(conn: &Connection) -> Vec<String> {
        load(conn).unwrap().into_iter().map(|p| p.name).collect()
    }

    #[test]
    fn people() {
        let conn = fresh();
        assert_eq!(add_person(&conn, "Nonna").unwrap(), Change::Done);
        assert_eq!(add_person(&conn, "Nonna").unwrap(), Change::NameTaken);
        let nonna = person(&conn, "Nonna");
        assert!(nonna.patente);
        assert_eq!(names(&conn).last().unwrap(), "Nonna");

        assert!(move_person(&conn, nonna.id, true).unwrap());
        assert_eq!(names(&conn)[7..], ["Nonna", "Sofia"]);
        let marco = person(&conn, "Marco").id;
        assert!(move_person(&conn, marco, true).unwrap()); // già primo
        assert!(move_person(&conn, marco, false).unwrap());
        assert_eq!(names(&conn)[..2], ["Simona", "Marco"]);
        assert!(!move_person(&conn, 999, true).unwrap());

        assert_eq!(
            rename_person(&conn, nonna.id, "Nonna Lina").unwrap(),
            Change::Done
        );
        assert_eq!(
            rename_person(&conn, nonna.id, "Marco").unwrap(),
            Change::NameTaken
        );
        assert_eq!(rename_person(&conn, 999, "X").unwrap(), Change::NotFound);

        assert!(link_telegram(&conn, 42, nonna.id, "Lina").unwrap());
        assert!(delete_person(&conn, nonna.id).unwrap());
        assert!(!delete_person(&conn, nonna.id).unwrap());
        assert!(!names(&conn).contains(&"Nonna Lina".to_string()));
        assert_eq!(telegram_person(&conn, 42).unwrap(), None);
    }

    #[test]
    fn telegram() {
        let conn = fresh();
        let marco = person(&conn, "Marco").id;
        let lucia = person(&conn, "Lucia").id;
        assert_eq!(telegram_person(&conn, 7).unwrap(), None);
        assert!(link_telegram(&conn, 7, lucia, "Marco F").unwrap());
        assert!(link_telegram(&conn, 7, marco, "Marco F").unwrap()); // si era sbagliato
        assert!(link_telegram(&conn, 8, lucia, "Lu").unwrap());
        assert!(!link_telegram(&conn, 9, 999, "X").unwrap());
        assert_eq!(telegram_person(&conn, 7).unwrap(), Some(marco));
        let links = telegram_links(&conn).unwrap();
        assert_eq!(
            links
                .iter()
                .map(|l| (l.utente, l.persona))
                .collect::<Vec<_>>(),
            [(7, marco), (8, lucia)]
        );
        assert!(unlink_telegram(&conn, 7).unwrap());
        assert!(!unlink_telegram(&conn, 7).unwrap());
        assert_eq!(telegram_person(&conn, 7).unwrap(), None);
    }

    #[test]
    fn toggle_flips_one_bit() {
        let conn = fresh();
        let id = person(&conn, "Lucia").id;
        assert_eq!(
            toggle(&conn, Kind::Pranzo, 0, id).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(
            toggle(&conn, Kind::Pranzo, 6, id).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(person(&conn, "Lucia").pranzo, 0b100_0001);
        assert_eq!(
            toggle(&conn, Kind::Pranzo, 0, id).unwrap(),
            Toggled::Done(false)
        );
        assert_eq!(person(&conn, "Lucia").pranzo, 0b100_0000);
        assert_eq!(
            toggle(&conn, Kind::Macchina, 3, id).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(person(&conn, "Lucia").macchina, 0b000_1000);
        assert_eq!(
            toggle(&conn, Kind::Pranzo, 0, 999).unwrap(),
            Toggled::NotFound
        );
    }

    /// La macchina è una: chi la vuole aspetta che l'altro la tolga.
    #[test]
    fn one_car() {
        let mut conn = fresh();
        let (lucia, paolo) = (person(&conn, "Lucia").id, person(&conn, "Paolo").id);
        assert_eq!(
            toggle(&conn, Kind::Macchina, 2, lucia).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(
            toggle(&conn, Kind::Macchina, 2, paolo).unwrap(),
            Toggled::CarTaken("Lucia".into())
        );
        assert_eq!(person(&conn, "Paolo").macchina, 0);
        // un altro giorno sì; e Lucia può sempre toglierla
        assert_eq!(
            toggle(&conn, Kind::Macchina, 3, paolo).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(
            toggle(&conn, Kind::Macchina, 2, lucia).unwrap(),
            Toggled::Done(false)
        );
        assert_eq!(
            toggle(&conn, Kind::Macchina, 2, paolo).unwrap(),
            Toggled::Done(true)
        );
        // pranzo, cena e dormire non c'entrano
        assert_eq!(
            toggle(&conn, Kind::Cena, 2, lucia).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(
            toggle(&conn, Kind::Cena, 2, paolo).unwrap(),
            Toggled::Done(true)
        );

        // macchina fissa: il sabato (5) di Lucia
        assert_eq!(
            toggle_default(&conn, Kind::Macchina, 5, lucia).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(
            toggle_default(&conn, Kind::Macchina, 5, paolo).unwrap(),
            Toggled::CarTaken("Lucia".into())
        );
        // se due l'avessero fissa (un database vecchio), il giorno nuovo va al primo
        conn.execute(
            "UPDATE presenza SET macchina = 0, macchinaDefault = 127",
            [],
        )
        .unwrap();
        daily_update(&mut conn, date("2026-12-01")).unwrap();
        daily_update(&mut conn, date("2026-12-04")).unwrap();
        let cars: Vec<i64> = load(&conn).unwrap().iter().map(|p| p.macchina).collect();
        assert_eq!(cars[0], 0b111_0000);
        assert!(cars[1..].iter().all(|c| *c == 0));

        // senza patente si perdono le prenotazioni della macchina
        let marco = person(&conn, "Marco").id;
        assert_eq!(toggle_patente(&conn, marco).unwrap(), Some(false));
        let m = person(&conn, "Marco");
        assert_eq!((m.macchina, m.macchina_default), (0, 0));
    }

    /// Due prenotazioni della macchina quasi insieme: la seconda aspetta la prima e
    /// risponde che è già presa, invece di fallire con "database is locked".
    #[test]
    fn concurrent_car_booking_waits_for_the_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("database.db");
        let conn = open(&path).unwrap();
        conn.execute_batch(CREATE_TABLES).unwrap();
        let (lucia, paolo) = (person(&conn, "Lucia").id, person(&conn, "Paolo").id);
        drop(conn);

        let first = open(&path).unwrap();
        first.execute_batch("BEGIN IMMEDIATE").unwrap();
        first
            .execute(
                "UPDATE presenza SET macchina = macchina | 4 WHERE id = ?",
                [lucia],
            )
            .unwrap();
        let path2 = path.clone();
        let handle = std::thread::spawn(move || {
            let conn = open(&path2).unwrap();
            toggle(&conn, Kind::Macchina, 2, paolo)
        });
        // lascia che la seconda connessione inizi la transazione e aspetti il lock
        std::thread::sleep(Duration::from_millis(200));
        first.execute_batch("COMMIT").unwrap();

        assert_eq!(
            handle.join().unwrap().unwrap(),
            Toggled::CarTaken("Lucia".into())
        );
    }

    /// Con il giorno già a posto non serve il lock di scrittura: chi legge non aspetta.
    #[test]
    fn daily_update_already_done_does_not_wait_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("database.db");
        let mut conn = open(&path).unwrap();
        conn.execute_batch(CREATE_TABLES).unwrap();
        daily_update(&mut conn, date("2026-12-07")).unwrap();
        conn.busy_timeout(Duration::ZERO).unwrap();

        let writer = open(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(daily_update(&mut conn, date("2026-12-07")).unwrap(), 0);
        // il giorno dopo invece deve scrivere
        assert!(daily_update(&mut conn, date("2026-12-08")).is_err());
        writer.execute_batch("ROLLBACK").unwrap();
        assert_eq!(daily_update(&mut conn, date("2026-12-08")).unwrap(), 1);
    }

    #[test]
    fn first_daily_update_only_marks_the_day() {
        let mut conn = fresh();
        conn.execute("UPDATE presenza SET pranzo = 3", []).unwrap();
        assert_eq!(daily_update(&mut conn, date("2026-12-07")).unwrap(), 0);
        assert_eq!(person(&conn, "Marco").pranzo, 3);
        // stesso giorno: niente
        assert_eq!(daily_update(&mut conn, date("2026-12-07")).unwrap(), 0);
        assert_eq!(person(&conn, "Marco").pranzo, 3);
    }

    /// Come update.py: lunedì 7/12 il giorno nuovo è domenica 13/12 (bit 6 del default).
    #[test]
    fn daily_update_shifts_like_update_py() {
        let mut conn = fresh();
        conn.execute(
            "UPDATE presenza SET pranzo = ?, cena = 0, macchina = ? WHERE name = 'Marco'",
            [0b0000110, 0b11],
        )
        .unwrap();
        daily_update(&mut conn, date("2026-12-06")).unwrap();
        assert_eq!(daily_update(&mut conn, date("2026-12-07")).unwrap(), 1);
        let m = person(&conn, "Marco");
        // pranzoDefault 96 = sabato e domenica: domenica sì
        assert_eq!(m.pranzo, 0b1000011);
        assert_eq!(m.cena, 0b1000000);
        assert_eq!(m.macchina, 0b1);
        // martedì 8/12: il giorno nuovo è lunedì 14/12, pranzo no
        daily_update(&mut conn, date("2026-12-08")).unwrap();
        assert_eq!(person(&conn, "Marco").pranzo, 0b0100001);
        // Lucia non ha default: tutto a zero
        assert_eq!(person(&conn, "Lucia").cena, 0);
    }

    /// Cambiare un default non tocca i giorni già in tabella, solo quelli nuovi.
    #[test]
    fn toggle_default_only_changes_new_days() {
        let mut conn = fresh();
        let id = person(&conn, "Marco").id;
        conn.execute("UPDATE presenza SET dormire = 127 WHERE id = ?", [id])
            .unwrap();
        daily_update(&mut conn, date("2026-12-07")).unwrap();
        // via il dormire della domenica (6): i giorni in tabella restano tutti sì
        assert_eq!(
            toggle_default(&conn, Kind::Dormire, 6, id).unwrap(),
            Toggled::Done(false)
        );
        let m = person(&conn, "Marco");
        assert_eq!((m.dormire_default, m.dormire), (63, 127));
        // lunedì 7/12 → martedì 8/12: il giorno nuovo è lunedì 14/12, dormire sì
        daily_update(&mut conn, date("2026-12-08")).unwrap();
        assert_eq!(person(&conn, "Marco").dormire, 127);
        // ... → lunedì 14/12: il giorno nuovo è domenica 20/12, dormire no
        daily_update(&mut conn, date("2026-12-14")).unwrap();
        assert_eq!(person(&conn, "Marco").dormire, 0b011_1111);
        // macchina fissa il sabato: arriva con il primo sabato nuovo
        assert_eq!(
            toggle_default(&conn, Kind::Macchina, 5, id).unwrap(),
            Toggled::Done(true)
        );
        assert_eq!(person(&conn, "Marco").macchina, 0);
        // lunedì 14/12 → domenica 20/12: il giorno nuovo è sabato 26/12
        daily_update(&mut conn, date("2026-12-20")).unwrap();
        assert_eq!(person(&conn, "Marco").macchina, 1 << 6);
        assert_eq!(
            toggle_default(&conn, Kind::Pranzo, 0, 999).unwrap(),
            Toggled::NotFound
        );
    }

    #[test]
    fn patente() {
        let conn = fresh();
        let id = person(&conn, "Paolo").id;
        assert_eq!(toggle_patente(&conn, id).unwrap(), Some(false));
        assert!(!person(&conn, "Paolo").patente);
        assert_eq!(toggle_patente(&conn, id).unwrap(), Some(true));
        assert_eq!(toggle_patente(&conn, 999).unwrap(), None);
    }

    /// Pi spento per tre giorni: tre scorrimenti, ognuno con il suo giorno della settimana.
    #[test]
    fn daily_update_catches_up_missed_days() {
        let mut one = fresh();
        let mut three = fresh();
        for c in [&one, &three] {
            c.execute("UPDATE presenza SET pranzo = ?", [0b1010101])
                .unwrap();
        }
        for c in [&mut one, &mut three] {
            daily_update(c, date("2026-12-03")).unwrap();
        }
        for d in ["2026-12-04", "2026-12-05", "2026-12-06"] {
            daily_update(&mut one, date(d)).unwrap();
        }
        assert_eq!(daily_update(&mut three, date("2026-12-06")).unwrap(), 3);
        assert_eq!(load(&one).unwrap(), load(&three).unwrap());
        // dopo un mese: solo i default
        assert_eq!(daily_update(&mut three, date("2027-01-06")).unwrap(), 31);
        let m = person(&three, "Marco");
        assert_eq!(m.cena, 0b1111111);
        assert_eq!(m.pranzo.count_ones(), 2);
    }
}

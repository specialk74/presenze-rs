//! Il database SQLite di PresenzaApp (`<path>/database.db`, lo stesso di `app.py`).
//!
//! Tabella `presenza`, una riga per persona. `pranzo`, `cena`, `dormire` e `macchina`
//! hanno un bit per giorno: bit 0 = oggi, bit 6 = fra sei giorni. `pranzoDefault`,
//! `cenaDefault` e `dormireDefault` hanno un bit per giorno della settimana (bit 0 =
//! lunedì): ogni giorno, alle 10 del mattino, i bit scorrono di un giorno e quello nuovo (fra sei giorni)
//! prende il valore di default ([`daily_update`], prima era `update.py` da cron).

use std::path::Path;
use std::time::Duration;

use chrono::{Datelike, NaiveDate};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

/// Schema completo (cancella e ricrea le tabelle): solo per `--init-db`.
pub const CREATE_TABLES: &str = include_str!("../CreateTables.sql");

/// Quello che manca viene creato all'avvio del server, senza toccare i dati.
const ENSURE_TABLES: &str = "
CREATE TABLE IF NOT EXISTS presenza (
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
	lastupdate DATE NOT NULL DEFAULT (datetime())
);
CREATE TABLE IF NOT EXISTS daily_update (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	day TEXT NOT NULL
);
";

/// Colonne aggiunte dopo la prima versione di `app.py`: se il database non le ha,
/// vengono aggiunte (con il loro default) all'avvio.
const ADDED_COLUMNS: &[(&str, &str)] = &[
    ("macchina", "INTEGER NOT NULL DEFAULT 0"),
    ("patente", "INTEGER NOT NULL DEFAULT 0"),
    ("macchinaDefault", "INTEGER NOT NULL DEFAULT 0"),
];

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

/// Crea tabelle e colonne che mancano, senza toccare i dati.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(ENSURE_TABLES)?;
    let columns: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('presenza')")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for (name, decl) in ADDED_COLUMNS {
        if !columns.iter().any(|c| c.eq_ignore_ascii_case(name)) {
            tracing::info!("database: aggiungo la colonna {name}");
            conn.execute_batch(&format!("ALTER TABLE presenza ADD COLUMN {name} {decl}"))?;
        }
    }
    Ok(())
}

/// Tutte le persone, in ordine di id. I NULL (possibili nelle righe di `app.py`) valgono 0.
pub fn load(conn: &Connection) -> rusqlite::Result<Vec<Person>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, COALESCE(pranzo, 0), COALESCE(cena, 0), COALESCE(dormire, 0),
                COALESCE(macchina, 0), COALESCE(patente, 0), COALESCE(pranzoDefault, 0),
                COALESCE(cenaDefault, 0), COALESCE(dormireDefault, 0), COALESCE(macchinaDefault, 0)
         FROM presenza ORDER BY id",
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

/// Inverte il bit `day` (0 = oggi) di `kind` per la persona `id`, in un solo UPDATE
/// (SQLite non ha lo XOR: `(x | b) - (x & b)`). `false` se la persona non esiste.
pub fn toggle(conn: &Connection, kind: Kind, day: u32, id: i64) -> rusqlite::Result<bool> {
    debug_assert!(day < DAYS);
    let col = kind.column();
    let n = conn.execute(
        &format!("UPDATE presenza SET {col} = (COALESCE({col}, 0) | ?1) - (COALESCE({col}, 0) & ?1) WHERE id = ?2"),
        params![1i64 << day, id],
    )?;
    Ok(n == 1)
}

/// Inverte il default di `kind` per il giorno della settimana `weekday` (0 = lunedì) della
/// persona `id`. Vale solo per i giorni nuovi, quelli che entrano in tabella ogni mattina
/// ([`daily_update`]): i giorni già in tabella restano come sono. `None` se la persona non
/// esiste, altrimenti il nuovo valore.
pub fn toggle_default(
    conn: &Connection,
    kind: Kind,
    weekday: u32,
    id: i64,
) -> rusqlite::Result<Option<bool>> {
    debug_assert!(weekday < DAYS);
    let col = kind.default_column();
    let bit = 1i64 << weekday;
    conn.query_row(
        &format!(
            "UPDATE presenza SET {col} = (COALESCE({col}, 0) | ?1) - (COALESCE({col}, 0) & ?1)
             WHERE id = ?2 RETURNING {col}"
        ),
        params![bit, id],
        |r| Ok(r.get::<_, i64>(0)? & bit != 0),
    )
    .optional()
}

/// Inverte la patente (righe della macchina) della persona `id`. `None` se non esiste.
pub fn toggle_patente(conn: &Connection, id: i64) -> rusqlite::Result<Option<bool>> {
    conn.query_row(
        "UPDATE presenza SET patente = CASE WHEN COALESCE(patente, 0) = 1 THEN 0 ELSE 1 END
         WHERE id = ? RETURNING patente",
        [id],
        |r| Ok(r.get::<_, i64>(0)? == 1),
    )
    .optional()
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
    let tx = conn.transaction()?;
    let last: Option<String> = tx
        .query_row("SELECT day FROM daily_update WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()?;
    let last = last
        .as_deref()
        .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
    let days = match last {
        None => 0,
        Some(last) if last >= today => return Ok(0),
        Some(last) => (today - last).num_days(),
    };
    // dopo sette giorni tutti i bit sono nuovi: bastano gli ultimi sette
    let shifts = days.min(DAYS as i64) as u32;
    if shifts > 0 {
        let people = load(&tx)?;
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
                macchina = shift(macchina, p.macchina_default);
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
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap(); // una seconda volta non fa niente
        let p = person(&conn, "Marco");
        assert_eq!((p.pranzo, p.cena, p.macchina, p.patente), (5, 0, 0, false));
        assert!(toggle(&conn, Kind::Cena, 2, p.id).unwrap());
        assert_eq!(person(&conn, "Marco").cena, 4);
    }

    #[test]
    fn toggle_flips_one_bit() {
        let conn = fresh();
        let id = person(&conn, "Lucia").id;
        assert!(toggle(&conn, Kind::Pranzo, 0, id).unwrap());
        assert!(toggle(&conn, Kind::Pranzo, 6, id).unwrap());
        assert_eq!(person(&conn, "Lucia").pranzo, 0b100_0001);
        assert!(toggle(&conn, Kind::Pranzo, 0, id).unwrap());
        assert_eq!(person(&conn, "Lucia").pranzo, 0b100_0000);
        assert!(toggle(&conn, Kind::Macchina, 3, id).unwrap());
        assert_eq!(person(&conn, "Lucia").macchina, 0b000_1000);
        assert!(!toggle(&conn, Kind::Pranzo, 0, 999).unwrap());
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
            Some(false)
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
            Some(true)
        );
        assert_eq!(person(&conn, "Marco").macchina, 0);
        // lunedì 14/12 → domenica 20/12: il giorno nuovo è sabato 26/12
        daily_update(&mut conn, date("2026-12-20")).unwrap();
        assert_eq!(person(&conn, "Marco").macchina, 1 << 6);
        assert_eq!(toggle_default(&conn, Kind::Pranzo, 0, 999).unwrap(), None);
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

-- Schema completo del database di PresenzaApp (CANCELLA e ricrea le tabelle):
-- solo per un database nuovo, con `presenza --init-db`. Il server, all'avvio, crea
-- solo quello che manca (src/db.rs, ENSURE_TABLES) e non tocca i dati.
--
-- pranzo, cena, dormire, macchina: un bit per giorno, bit 0 = oggi ... bit 6 = fra sei
-- giorni. Ogni giorno alle 10 del mattino i bit scorrono di uno (src/db.rs, daily_update).
-- pranzoDefault, cenaDefault, dormireDefault, macchinaDefault: un bit per giorno della
-- settimana, bit 0 = lunedì ... bit 6 = domenica; dicono come si riempie il giorno nuovo
-- (si cambiano dalla pagina /configurazione).
-- patente: 1 = può usare la macchina (righe "M" nella pagina).
-- ordine: posizione nella pagina (si cambia dalla pagina /configurazione).

DROP TABLE IF EXISTS presenza;
DROP TABLE IF EXISTS daily_update;
DROP TABLE IF EXISTS telegram;
DROP TABLE IF EXISTS promemoria;

CREATE TABLE presenza (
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
);

-- l'ultimo giorno per cui i bit sono già stati fatti scorrere
CREATE TABLE daily_update (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	day TEXT NOT NULL
);

-- gli account Telegram collegati alle persone (per i pulsanti dei promemoria)
CREATE TABLE telegram (
	utente INTEGER PRIMARY KEY,
	persona INTEGER NOT NULL,
	nome TEXT NOT NULL DEFAULT ''
);

-- gli orari dei promemoria su Telegram cambiati dalla pagina /configurazione (HH:MM);
-- senza riga, l'orario di sempre (pranzo 11:00, cena 17:30, dormire 20:30)
CREATE TABLE promemoria (
	tipo TEXT PRIMARY KEY,
	ora TEXT NOT NULL
);

INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Marco',    1, 96, 127, 127);
INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Simona',   1, 96, 127, 127);
INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Lucia',    1, 0, 0, 0);
INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Gabriele', 1, 0, 0, 0);
INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Paolo',    1, 0, 0, 0);
INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Michele',  1, 96, 127, 127);
INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Maria',    1, 0, 0, 0);
INSERT INTO presenza (name, patente, pranzoDefault, cenaDefault, dormireDefault) VALUES ('Sofia',    1, 0, 0, 0);
UPDATE presenza SET ordine = id;

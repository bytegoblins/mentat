-- Mentat address book. Restore into a new SQLite database from the repository root.
-- sqlite3 -bail contact_book.sqlite < crates/datalog/examples/contact_book.sql
-- cargo run --locked -q -p mentat_datalog --example dl -- contact_book.sqlite
--
-- The Datalog engine enforces the five denials at commit. Raw SQL bypasses them.
-- The _dl_source rows below define the program. Run address_book_demo.dl on the restored database.

BEGIN TRANSACTION;
CREATE TABLE _dl_source (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, name TEXT NOT NULL, source TEXT NOT NULL);
INSERT INTO _dl_source VALUES(1,'rel','target','.rel target(id: text, kind: text) key id frozen');
INSERT INTO _dl_source VALUES(2,'rel','link','.rel link(src: target, dst: target)');
INSERT INTO _dl_source VALUES(3,'rule','label','label(N) :- target(N, "alias").');
INSERT INTO _dl_source VALUES(4,'rule','label','label(N) :- target(N, "group").');
INSERT INTO _dl_source VALUES(5,'rule','listed','listed(N) :- link(N, _).');
INSERT INTO _dl_source VALUES(6,'rule','reach','reach(N, T) :- link(N, T).');
INSERT INTO _dl_source VALUES(7,'rule','reach','reach(N, T) :- reach(N, M), link(M, T).');
INSERT INTO _dl_source VALUES(8,'rule','lookup','lookup(N, A) :- reach(N, A), target(A, "address").');
INSERT INTO _dl_source VALUES(9,'rule','cycle','cycle(N) :- reach(N, N).');
INSERT INTO _dl_source VALUES(10,'rule','split_alias','split_alias(N) :- target(N, "alias"), link(N, A), link(N, B), A != B.');
INSERT INTO _dl_source VALUES(11,'rule','unresolved','unresolved(N) :- listed(N), not lookup(N, _).');
INSERT INTO _dl_source VALUES(12,'rule','invalid_source','invalid_source(N) :- listed(N), not label(N).');
INSERT INTO _dl_source VALUES(13,'rule','usable','usable(T) :- target(T, "address").');
INSERT INTO _dl_source VALUES(14,'rule','usable','usable(T) :- label(T), lookup(T, _).');
INSERT INTO _dl_source VALUES(15,'rule','conflict','conflict(N, T) :- target(N, "alias"), link(N, U), usable(T), T != U.');
INSERT INTO _dl_source VALUES(16,'rule','can_add','can_add(N, T) :- label(N), usable(T), N != T, not reach(T, N), not conflict(N, T).');
INSERT INTO _dl_source VALUES(17,'rule','can_delete','can_delete(N, T) :- link(N, T), not link(_, N).');
INSERT INTO _dl_source VALUES(18,'rule','can_delete','can_delete(N, T) :- link(N, T), link(N, U), U != T.');
INSERT INTO _dl_source VALUES(19,'deny','',':- reach(N, N).');
INSERT INTO _dl_source VALUES(20,'deny','',':- split_alias(N).');
INSERT INTO _dl_source VALUES(21,'deny','',':- unresolved(N).');
INSERT INTO _dl_source VALUES(22,'deny','',':- invalid_source(N).');
INSERT INTO _dl_source VALUES(23,'deny','',':- link(_, T), not usable(T).');

-- Transaction history and Datalog bookkeeping
CREATE TABLE _dl_tx (id INTEGER PRIMARY KEY, at TEXT NOT NULL);
INSERT INTO _dl_tx VALUES(1,'2026-12-24 11:24:03.110');
INSERT INTO _dl_tx VALUES(2,'2026-12-24 11:24:03.208');
INSERT INTO _dl_tx VALUES(3,'2026-12-24 11:24:03.363');
INSERT INTO _dl_tx VALUES(4,'2026-12-24 11:24:03.490');
CREATE TABLE _dl_start (rel TEXT PRIMARY KEY, tx INTEGER NOT NULL);
INSERT INTO _dl_start VALUES('target',1);
INSERT INTO _dl_start VALUES('link',2);
CREATE TABLE _dl_last (rel TEXT PRIMARY KEY, tx INTEGER NOT NULL);
INSERT INTO _dl_last VALUES('target',1);
INSERT INTO _dl_last VALUES('link',4);
CREATE TABLE _dl_version (id INTEGER PRIMARY KEY, n INTEGER NOT NULL);
INSERT INTO _dl_version VALUES(1,5);
CREATE TABLE _dl_stored (rel TEXT PRIMARY KEY, rules INTEGER NOT NULL, data INTEGER NOT NULL);
CREATE TABLE _dl_rows (rel TEXT PRIMARY KEY, source INTEGER NOT NULL, hash INTEGER NOT NULL, n INTEGER NOT NULL);
CREATE TABLE _dl_search (name TEXT PRIMARY KEY, version INTEGER NOT NULL, data INTEGER);
CREATE TABLE _dl_index (name TEXT PRIMARY KEY, rel TEXT NOT NULL, tbl TEXT NOT NULL, "first" INTEGER NOT NULL, idle INTEGER NOT NULL);
CREATE TABLE _dl_seal (rel TEXT PRIMARY KEY, changed INTEGER NOT NULL, triggers INTEGER NOT NULL);

-- Targets and direct links from the four-state example
CREATE TABLE IF NOT EXISTS "target" ("id" TEXT NOT NULL, "kind" TEXT NOT NULL, _dl_tx INTEGER, UNIQUE ("id"));
INSERT INTO target VALUES('team','group',NULL);
INSERT INTO target VALUES('desk','alias',NULL);
INSERT INTO target VALUES('spare','alias',NULL);
INSERT INTO target VALUES('ada@example.org','address',NULL);
INSERT INTO target VALUES('jo@example.org','address',NULL);
CREATE TABLE IF NOT EXISTS "_dl_history_target" ("id" TEXT, "kind" TEXT, _dl_since INTEGER, _dl_until INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS "link" ("src" TEXT NOT NULL, "dst" TEXT NOT NULL, _dl_tx INTEGER, UNIQUE ("src", "dst"));
INSERT INTO link VALUES('team','ada@example.org',NULL);
INSERT INTO link VALUES('desk','team',3);
INSERT INTO link VALUES('team','jo@example.org',4);
CREATE TABLE IF NOT EXISTS "_dl_history_link" ("src" TEXT, "dst" TEXT, _dl_since INTEGER, _dl_until INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS "_dl_link.dst" ON "link" ("dst");
COMMIT;

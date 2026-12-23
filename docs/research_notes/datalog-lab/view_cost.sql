--@ exec base
CREATE TABLE l(pokemon INTEGER, move INTEGER);
INSERT INTO l SELECT pokemon_id, move_id FROM pokemon_moves LIMIT 20000;
CREATE TABLE small(id INTEGER PRIMARY KEY, identifier TEXT);
INSERT INTO small SELECT id, identifier FROM pokemon WHERE id <= 100;
CREATE TABLE big(id INTEGER PRIMARY KEY, identifier TEXT);
INSERT INTO big SELECT rowid, 'x' FROM pokemon_moves LIMIT 5400;
--@ exec view: join 100-row table
CREATE MATERIALIZED VIEW v1 AS SELECT l.pokemon, l.move FROM l JOIN small p ON p.id = l.pokemon;
--@ exec view: join 1351-row table
CREATE MATERIALIZED VIEW v2 AS SELECT l.pokemon, l.move FROM l JOIN pokemon p ON p.id = l.pokemon;
--@ exec view: join 5400-row table
CREATE MATERIALIZED VIEW v3 AS SELECT l.pokemon, l.move FROM l JOIN big p ON p.id = l.pokemon;
--@ exec view: no join
CREATE MATERIALIZED VIEW v4 AS SELECT DISTINCT pokemon, move FROM l;
--@ exec base, indexed
CREATE TABLE ll(pokemon INTEGER, move INTEGER);
INSERT INTO ll SELECT pokemon_id, move_id FROM pokemon_moves LIMIT 20000;
CREATE TABLE u(id INTEGER, identifier TEXT, UNIQUE(id));
INSERT INTO u SELECT id, identifier FROM pokemon;
CREATE TABLE k(id INTEGER PRIMARY KEY, identifier TEXT);
INSERT INTO k SELECT id, identifier FROM pokemon;
CREATE INDEX k_id ON k(id, identifier);
CREATE TABLE l2(pokemon INTEGER, move INTEGER);
CREATE INDEX l2_p ON l2(pokemon, move);
INSERT INTO l2 SELECT pokemon, move FROM ll;
--@ exec view: other side UNIQUE(id)
CREATE MATERIALIZED VIEW w1 AS SELECT l.pokemon, l.move FROM ll l JOIN u p ON p.id = l.pokemon;
--@ exec view: PRIMARY KEY plus covering index
CREATE MATERIALIZED VIEW w2 AS SELECT l.pokemon, l.move FROM ll l JOIN k p ON p.id = l.pokemon;
--@ exec view: both sides indexed
CREATE MATERIALIZED VIEW w3 AS SELECT l.pokemon, l.move FROM l2 l JOIN u p ON p.id = l.pokemon;

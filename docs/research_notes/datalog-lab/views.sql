--@ exec copy learnset into a fresh relation (665,810 rows, 2 indexes)
CREATE TABLE learns(pokemon INTEGER, vg INTEGER, move INTEGER, method INTEGER, level INTEGER, UNIQUE(pokemon, move, vg, method, level));
CREATE INDEX learns_move ON learns(move, vg, method, pokemon);
INSERT INTO learns SELECT pokemon_id, version_group_id, move_id, pokemon_move_method_id, level FROM pokemon_moves;
--@ exec insert 4000 rows, no view
INSERT INTO learns SELECT id, 1, 53, 1, id FROM (SELECT p.id + 100000 * m.id AS id FROM pokemon p, moves m WHERE m.id <= 4 AND p.id <= 1000);
--@ exec create view over a 3-way join
CREATE MATERIALIZED VIEW can_learn AS SELECT DISTINCT p.identifier AS pokemon, m.identifier AS move FROM learns l JOIN pokemon p ON p.id = l.pokemon JOIN moves m ON m.id = l.move;
--@ query read view
SELECT count(*) FROM can_learn;
--@ exec insert 1000 rows, with view
INSERT INTO learns SELECT id, 2, 53, 1, 77 FROM pokemon LIMIT 1000;
--@ exec insert 1 row, with view
INSERT INTO learns VALUES (25, 3, 1, 1, 99);
--@ query view agrees with its definition
SELECT count(*) FROM (SELECT DISTINCT p.identifier, m.identifier FROM learns l JOIN pokemon p ON p.id = l.pokemon JOIN moves m ON m.id = l.move);
--@ query read view again
SELECT count(*) FROM can_learn;
--@ exec view over a recursive CTE (expected to fail)
CREATE MATERIALIZED VIEW anc AS WITH RECURSIVE a(x, y) AS (SELECT id, evolves_from_species_id FROM pokemon_species UNION SELECT a.x, s.evolves_from_species_id FROM a JOIN pokemon_species s ON s.id = a.y) SELECT * FROM a;

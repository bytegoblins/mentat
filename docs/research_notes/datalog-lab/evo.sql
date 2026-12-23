--@ query descendants of a bound species: mentat-style full closure, then filter
WITH RECURSIVE a(x, y) AS (SELECT id, evolves_from_species_id FROM pokemon_species WHERE evolves_from_species_id IS NOT NULL UNION SELECT a.x, s.evolves_from_species_id FROM a JOIN pokemon_species s ON s.id = a.y WHERE s.evolves_from_species_id IS NOT NULL) SELECT x FROM a WHERE y = 172;
--@ query descendants of a bound species: seeded
WITH RECURSIVE a(x) AS (SELECT id FROM pokemon_species WHERE evolves_from_species_id = 172 UNION SELECT s.id FROM a CROSS JOIN pokemon_species s WHERE s.evolves_from_species_id = a.x) SELECT x FROM a;
--@ query path expression evolves_from+/^learns as linear rules
WITH RECURSIVE a(x) AS (SELECT 26 UNION SELECT s.evolves_from_species_id FROM a CROSS JOIN pokemon_species s WHERE s.id = a.x AND s.evolves_from_species_id IS NOT NULL) SELECT DISTINCT m.identifier FROM a CROSS JOIN pokemon p CROSS JOIN pokemon_moves l CROSS JOIN moves m WHERE p.species_id = a.x AND l.pokemon_id = p.id AND m.id = l.move_id;

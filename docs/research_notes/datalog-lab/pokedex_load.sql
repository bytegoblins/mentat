-- sqlite3 p.db < pokedex_load.sql, with the source attached as `s`.
begin;
insert into species(id, name, evolves_from) select id, identifier, evolves_from_species_id from s.pokemon_species;
insert into pokemon(id, name, species) select id, identifier, species_id from s.pokemon;
insert into move(id, name) select id, identifier from s.moves;
insert into type(id, name) select id, identifier from s.types;
insert into egg_group(id, name) select id, identifier from s.egg_groups;
insert into version(id, name) select id, identifier from s.version_groups;
insert into method(id, name) select id, identifier from s.pokemon_move_methods;
insert or ignore into learns(pokemon, move, version, method, level) select pokemon_id, move_id, version_group_id, pokemon_move_method_id, level from s.pokemon_moves;
insert or ignore into in_egg_group(species, egg_group) select species_id, egg_group_id from s.pokemon_egg_groups;
insert or ignore into has_type(pokemon, type) select pokemon_id, type_id from s.pokemon_types;
insert or ignore into efficacy(attack, target, factor) select damage_type_id, target_type_id, damage_factor from s.type_efficacy;
commit;

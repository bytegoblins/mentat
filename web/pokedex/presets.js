// { title, about, program, values }: `values` for `$name`. One with `change` is only put in the
// editor, and runs when you say so.
export const PRESETS = [
  { title: "Pikachu", about: "one row by its key, and the row it points to",
    program: `?- P = pikachu, Name = pokemon[P].name, From = pokemon[P].evolves_from.name,
   Height = pokemon[P].height, Weight = pokemon[P].weight, Speed = pokemon[P].speed,
   Generation = pokemon[P].generation.name.` },
  { title: "Charizard's types", about: "a relation between two others",
    program: `?- has_type(pokemon: charizard, slot: Slot, type: Type) order by Slot.` },
  { title: "Speed demons", about: "all rows of a relation, with a condition",
    program: `?- P: pokemon, P.speed >= 150, Name = P.name, Speed = P.speed
   order by Speed desc, Name.` },
  { title: "The most dominating Pokémon", about: "better in every stat than how many others?",
    program: `dominates(P, Q) :- P: pokemon, Q: pokemon,
    P.hp > Q.hp, P.attack > Q.attack, P.defense > Q.defense,
    P.sp_attack > Q.sp_attack, P.sp_defense > Q.sp_defense, P.speed > Q.speed.

% If two are equally good, \`top\` shows both.
?- P: pokemon, N = count(Q | dominates(P, Q)) top 5 by N.` },
  { title: "Everything Eevee becomes", about: "who points to Eevee?",
    program: `?- pokemon(evolves_from: eevee, name: Name) order by Name.` },
  { title: "Poliwag's whole family tree", about: "a path of any length",
    program: `?- pokemon+(id: P, evolves_from: poliwag),
   From = P.evolves_from.name, To = P.name order by From, To.` },
  { title: "How far a family goes", about: "a rule that uses itself, keeping the most steps",
    program: `.rel stage(pokemon: pokemon, steps: int) key pokemon merge max(steps)
stage(P, 0) :- P: pokemon, P.evolves_from is null.
stage(P, N) :- pokemon(id: P, evolves_from: Q), stage(Q, M), N = M + 1.

?- N = count(P) per Steps, stage(P, Steps) order by Steps.` },
  { title: "The ten heaviest", about: "order and limit",
    program: `?- pokemon(name: Name, weight: Kg) order by Kg desc, Name limit 10.` },
  { title: "Legendaries per generation", about: "counting, one row for each generation",
    program: `?- N = count(P) per G, pokemon(id: P, generation: G, legendary: true)
   order by G.` },
  { title: "What beats Dragon?", about: "the type chart: attacks with double effect",
    program: `?- effect(Attack, dragon, 2.0) order by Attack.` },
  { title: "Charizard's 4× weakness", about: "super effective against both of its types",
    program: `?- has_type(charizard, 1, T), has_type(charizard, 2, U),
   effect(Attack, T, 2.0), effect(Attack, U, 2.0).` },
  { title: "All that hits Charizard", about: "two rules with one head: one type, or two",
    program: `% The factor of an attack: that of the one type, or of both multiplied.
hits(A, P, F) :- has_type(P, 1, T), not has_type(P, 2, _), effect(A, T, F).
hits(A, P, F) :- has_type(P, 1, T), has_type(P, 2, U),
    effect(A, T, X), effect(A, U, Y), F = X * Y.

?- hits(Attack, charizard, F), not (F = 1.0) order by F desc, Attack.` },
  { title: "Pure Dragon types", about: "not: no second type",
    program: `?- has_type(P, _, dragon), not has_type(P, 2, _), Name = P.name order by Name.` },
  { title: "Hidden-ability shape-shifters", about: "or in brackets",
    program: `?- (A = protean or A = libero or A = "wonder-guard"),
   has_ability(pokemon: P, ability: A, hidden: true),
   Ability = ability[A].name, Name = P.name order by Ability, Name.` },
  { title: "Strongest move of each type", about: "max, and the moves that have it",
    program: `strongest(T, max(P)) :- move(type: T, power: P).

?- strongest(Type, Power), move(name: Move, type: Type, power: Power) order by Type, Move.` },
  { title: "Super Fang and Brine", about: "who can learn both moves",
    program: `?- learns(P, "super-fang"), learns(P, brine), Name = P.name order by Name.` },
  { title: "Big Electric moves", about: "a default for a missing value",
    program: `% A move without an accuracy never misses. A variable stands for a value, so ask for null.
big(M, P, A) :- move(id: M, type: electric, power: P, accuracy: A), P >= 100.
big(M, P, 0) :- move(id: M, type: electric, power: P, accuracy: null), P >= 100.

?- big(M, Power, Accuracy), Move = move[M].name order by Power desc, Move.` },
  { title: "Babies and what they grow into", about: "a relation joined with itself",
    program: `?- B: pokemon, B.baby = true, G: pokemon, G.evolves_from = B,
   Baby = B.name, Grown = G.name order by Baby, Grown.` },
  { title: "Gen I Pokémon of a type", about: "a value from outside: change it under Values",
    program: `?- has_type(P, _, $type), P.generation = 1, Name = P.name order by Name.`,
    values: `{"type": "ghost"}` },
  { title: "Names ending in -chu", about: "a condition on texts",
    program: `?- pokemon(name: Name), ends_with(Name, "chu") order by Name.` },
  { title: "Find a move by a misspelt name", about: "text search that forgives typos",
    program: `% \`~2\` allows two typos.
?- move(name: Move), match(Move, "thunderbold~2", Score) order by Score desc, Move.` },
  { title: "Add a Pokémon of your own", about: "facts: then ask the next two again", change: true,
    program: `pokemon(id: datalogon, name: "Datalogon", number: 10001, generation: 9, evolves_from: dragonair,
        height: 2.4, weight: 42.0, capture_rate: 45, happiness: null, experience: null,
        baby: false, legendary: false, mythical: false,
        hp: 91, attack: 100, defense: 95, sp_attack: 134, sp_defense: 100, speed: 128).
has_type(datalogon, 1, dragon).
has_type(datalogon, 2, psychic).` },
  { title: "What Dragonair evolves into", about: "before and after you add Datalogon",
    program: `?- pokemon(name: Name, evolves_from: dragonair) order by Name.` },
  { title: "…in the original Pokédex", about: "the same, as of the first transaction",
    program: `?- pokemon(name: Name, evolves_from: dragonair) order by Name as of 1.` },
  { title: "A rule for the data", about: "a constraint, and a change that it refuses", change: true,
    program: `% Never: a Pokémon that is slower than what it evolves from, by more than 60.
:- P: pokemon, P.speed < P.evolves_from.speed - 60.

pokemon[raichu].speed := 10.` },
];

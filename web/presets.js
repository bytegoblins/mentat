// Sample data, invented for the demo.
export const DATA = `.rel person(id: text, name: text, born: int, mentor: person?) key id
  { 1900 < born < 2020 }
.rel film(title: text, year: int, rating: real, director: person) key title
  { 0 <= rating <= 10 }
.rel genre(film: film, name: text)
.rel plays(person: person, film: film)

person(ada, "Ada Okafor", 1961, null).
person(ben, "Ben Lindqvist", 1975, ada).
person(cy, "Cy Moreau", 1988, ben).
person(dee, "Dee Park", 1992, cy).
person(eli, "Eli Novak", 1975, null).

film("Salt Road", 1994, 7.5, ada).
film("Glass Harbour", 2003, 8.1, ada).
film("Night Ferry", 2011, 7.5, ben).
film("Low Tide", 2019, 6.9, cy).

genre("Salt Road", drama). genre("Salt Road", road).
genre("Glass Harbour", drama).
genre("Night Ferry", thriller). genre("Night Ferry", drama).
genre("Low Tide", thriller).

plays(ben, "Salt Road"). plays(eli, "Salt Road").
plays(cy, "Glass Harbour").
plays(cy, "Night Ferry"). plays(dee, "Night Ferry").
plays(dee, "Low Tide"). plays(eli, "Low Tide").
`;

// See pokedex/presets.js for what these are.
export const PRESETS = [
  { title: "Films by year", about: "columns by name, in order",
    program: `?- film(title: Title, year: Year) order by Year.` },
  { title: "Directors and their films", about: "from a film to its director's name",
    program: `?- film(title: Title, director: D), Name = D.name order by Name, Title.` },
  { title: "Films per genre", about: "count and avg, one row for each genre",
    program: `?- N = count(F) per G, Average = avg(F.rating, F) per G, genre(F, G) order by G.` },
  { title: "Who never directed?", about: "not",
    program: `?- P: person, not film(director: P), Name = P.name order by Name.` },
  { title: "Who learned from whom", about: "a path of any length",
    program: `?- person+(id: S, mentor: M), Student = S.name, Mentor = M.name
   order by Student, Mentor.` },
  { title: "The same as rules", about: "a rule that uses itself",
    program: `learned(S, M) :- person(id: S, mentor: M).
learned(S, M) :- learned(S, X), person(id: X, mentor: M).

?- learned(dee, M).` },
  { title: "Born in a given year", about: "a value from outside: change it under Values",
    program: `?- person(name: Name, born: $year) order by Name.`, values: `{"year": 1975}` },
  { title: "Everyone who played with Cy", about: "a relation joined with itself",
    program: `?- plays(cy, F), plays(P, F), P != cy, Name = P.name.` },
  { title: "One film", about: "all of a row, by its key",
    program: `?- film["Night Ferry"].
?- plays(P, "Night Ferry"), Name = P.name, Born = P.born order by Name.` },
  { title: "A new film, and a correction", about: "facts, and := for one column", change: true,
    program: `film("Paper Moons", 2024, 8.4, dee).
genre("Paper Moons", drama).
plays(ada, "Paper Moons").

person[dee].born := 1993.` },
  { title: "Dee's year of birth", about: "now, and in the first transaction",
    program: `?- Born = person[dee].born.
?- Born = person[dee].born as of 1.` },
  { title: "All ratings, a bit higher", about: "a change of many rows", change: true,
    program: `F.rating := F.rating + 0.5 :- F: film, F.year < 2010.

?- film(title: Title, rating: Rating) order by Title.` },
  { title: "Nobody learns from the younger", about: "a constraint, kept from then on", change: true,
    program: `:- P: person, P.born < P.mentor.born.

?- P: person, M = P.mentor.` },
  { title: "Break it", about: "what a refused program says", change: true,
    program: `person(finn, "Finn Abara", 1950, dee).` },
  { title: "Remove a film", about: "- for rows, first those that refer to it", change: true,
    program: `-genre("Low Tide", _).
-plays(_, "Low Tide").
-film["Low Tide"].` },
  { title: "The shortest way", about: "keep only the smallest", change: true,
    program: `.rel road(a: text, b: text, km: int)
.rel way(a: text, b: text, km: int) key a, b merge min(km)
road(york, leeds, 40). road(leeds, bath, 350). road(york, bath, 400).

way(A, B, K) :- road(A, B, K).
way(A, C, K) :- way(A, B, D), road(B, C, E), K = D + E.

?- way(york, To, Km) order by Km.` },
];

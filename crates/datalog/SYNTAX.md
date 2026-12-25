# The language on one page

The statements run one by one, from top to bottom, and `%` starts a comment. After `→` is the answer, with `|`
between columns. After `✗` is the error. A test runs them all (`tests/it/page.rs`).

**Reading it:** `head :- conditions.` means "head, if all conditions hold". A comma is "and".
Capitals are variables, lower-case words are texts, and `_` is anything.

## Relations and facts

```prolog
.rel emp(id: int, name: text, pay: int?, boss: emp?) key id
  unique name
  { pay is null or 10 <= pay <= 100 }
.rel friend(a: emp, b: emp)

emp(1, ann, 90, null).
emp(2, bob, 60, 1).
emp(3, cat, 60, 1).
emp(4, dan, null, 2).
friend(1, 2). friend(1, 3). friend(2, 3).
```

`int?` may be null. `boss: emp?` holds the key of another `emp`, which has to exist.

## Questions

```prolog
?- emp(id: E, name: N), E < 3.                       % → 1|ann, 2|bob
?- N = emp[4].name.                                  % → dan
?- B = emp[4].boss.name.                             % → bob
?- E: emp, E.pay > 60.                               % → 1
?- E: emp, E.pay is null.                            % → 4
?- E: emp, not friend(E, _).                         % → 3, 4
?- E: emp, (E.pay > 80 or E.boss = 2).               % → 1, 4
?- E: emp, not (friend(E, F), F.pay = 60).           % → 3, 4
?- E: emp, P = E.pay order by P desc, E limit 2.     % → 1|90, 2|60
```

`emp[4]` is the row with that key, `E: emp` goes through all of them, and `E.pay` is a column.

## Counting

```prolog
?- E: emp, N = count(F | friend(E, F)).              % → 1|2, 2|1, 3|0, 4|0
?- S = sum(E.pay, E | E: emp).                       % → 210
?- B = E.boss, N = count(E) per B, E: emp.           % → 1|2, 2|1
?- E: emp, P = E.pay top 2 by P.                     % → 1|90, 2|60, 3|60
```

`|` reads "such that". `per B` gives one row for each B. `top` shows ties, and `limit` cuts them off. A row whose
value isn't shown counts once, with its largest.

## Rules

```prolog
paid(E, P) :- E: emp, P = E.pay, P > 50.
E.friends = count(F | friend(E, F)) :- E: emp.
near(A, B) :- friend(A, B).
near(A, B) :- friend(B, A).

?- paid(E, 60).                                      % → 2, 3
?- E: emp, E.friends > 1.                            % → 1
?- near(3, X).                                       % → 1, 2
```

Two rules with the same head mean "or".

## Any number of steps

```prolog
?- emp+(id: 4, boss: X).                             % → 1, 2
?- emp*(id: 4, boss: X).                             % → 1, 2, 4

.rel road(a: text, b: text, km: int)
.rel dist(a: text, b: text, km: int) key a, b merge min(km)
road(york, leeds, 40). road(leeds, bath, 350). road(york, bath, 400).
dist(A, B, K) :- road(A, B, K).
dist(A, C, K) :- dist(A, B, D), road(B, C, E), K = D + E.
?- dist(york, bath, K).                              % → 390
```

`+` is one step or more, and `*` also none.

## Changes

```prolog
emp[2].pay := 70.
emp[99].pay := 70.                                   % ✗ has no row with this key
E.pay := E.pay + 5 :- E: emp, E.boss = 1.
emp[5] := (name: eve, pay: 40, boss: 2).
-emp[5].
-friend(1, _).
?- emp(id: E, pay: P).                               % → 1|90, 2|75, 3|65
?- emp(id: E, pay: P) as of 3.                       % → 1|90, 2|60, 3|60
?- friend(A, B).                                     % → 2|3
```

`emp[5] := (…)` adds the row, or replaces all of it. `as of` asks for an earlier transaction.

## Constraints

```prolog
:- emp+(id: E, boss: E).
:- E: emp, E.pay > E.boss.pay.
:- E: emp, count(F | friend(E, F)) > 3.

emp[1].boss := 4.                                    % ✗ constraint violated
emp[2].pay := 95.                                    % ✗ constraint violated
emp[3].pay := 500.                                   % ✗ constraint violated
-emp[2].                                             % ✗ constraint violated
- :- E: emp, E.pay > E.boss.pay.
emp[2].pay := 95.
```

`:- …` means "this is never the case". Constraints are checked at the end of a program, and if one is
broken, nothing in that program happens. `- :- …` removes one.

**More:** `src/lib.rs` has all of it: dates, text search, other columns for a relation, and existing
SQLite tables.

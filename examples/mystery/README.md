# The Port Wren Astrolabe: a Datalog mystery

On the night of the Harbour Lantern Festival, 15 August 2026, someone walked
into the Port Wren Maritime Museum and walked out with the Wren Astrolabe, a
brass instrument made in 1771. The harbour police have given you their
records database. Find the thief with Datalog queries.

You need nothing but the queries. Each step below teaches one part of mentat's
Datalog, and has hints you can open one at a time. The full walkthrough is in
[SOLUTION.md](SOLUTION.md) (spoilers).

The town, its people and the case are invented. Any resemblance to real
people is chance.

## Setup

From this directory, load the case into a new store file, then open it:

```sh
cargo run --release -p mentat_cli -- -d wren.db -f load.script
cargo run --release -p mentat_cli -- -d wren.db
```

`load.script` runs five transactions: the schema, the town (people,
employers, vehicles), the museum's records (badges, door log, badge loans),
an overnight change, and the police reports. Load it into a fresh file only
once. To start over, delete `wren.db`.

At the `mentat=>` prompt, `.q QUERY` runs a query. A query can span lines;
the prompt waits until the brackets close.

## What's in the database

| attributes | what they hold |
|---|---|
| `:person/id name born hair street house employer role` | residents; `:person/hair` is a keyword like `:hair/red`, `:person/employer` a ref to an `:org` |
| `:org/name` | employers |
| `:vehicle/plate owner colour body make` | registered vehicles; `:vehicle/owner` is a ref to a person, colour and body are keywords (`:colour/teal`, `:body/estate`) |
| `:badge/code holder` | museum staff badges and who each is registered to |
| `:access/badge door date time` | the museum's door log: a badge swiped at a door (`:door/main`, …); date as `20260815`, time as `2214` |
| `:loan/badge from to date` | the museum's badge loan book (staff lend badges more than they should) |
| `:report/id date kind place summary` | harbour police reports; kind is a keyword like `:kind/theft` |
| `:statement/report witness text` | witness statements; each points at its report |
| `:audit/operator note` | notes some transactions carry about themselves |

Dates are numbers (`20260816`), so you compare them with `<`, `>=` and so on.

## The case

### 0. Look around

Every attribute carries a description. The schema is data like everything
else, so a query lists it:

```
.q [:find ?attribute ?doc :where [?e :db/ident ?attribute] [?e :db/doc ?doc]]
```

### 1. Find the report

The theft was reported on the morning of 16 August. Find the report and read
its summary.

<details><summary>Hint 1</summary>

A pattern `[?r :report/date 20260816]` matches every report filed that day.
Add more patterns on the same `?r` to narrow it down.
</details>

<details><summary>Hint 2</summary>

Keyword values are written as they are: `[?r :report/kind :kind/theft]`.
`:find ?id ?place` with `[?r :report/id ?id] [?r :report/place ?place]` shows
you which report is the museum's.
</details>

<details><summary>Hint 3</summary>

```
.q [:find ?s . :where [?r :report/place "Port Wren Maritime Museum"] [?r :report/summary ?s]]
```
The `.` after `?s` asks for a single value instead of a set.
</details>

### 2. Read the witness statements

The report says statements were filed with it. The report doesn't point at
the statements; each statement points at its report.

<details><summary>Hint 1</summary>

A ref works in both directions in a query: `[?s :statement/report ?r]` finds
every statement `?s` whose report is `?r`.
</details>

<details><summary>Hint 2</summary>

Join three things: the report (by place), the statements pointing at it, and
each statement's witness (`:statement/witness`, then `:person/name`).
</details>

### 3. Check the door log

One witness tells you which door, and a window of time.

<details><summary>Hint 1</summary>

Predicates filter numbers: `[(>= ?time 2200)]`.
</details>

<details><summary>Hint 2</summary>

Match log entries on `:access/door :door/east-service` and `:access/date
20260815`, bind `?time`, keep 22:00 to 22:30, and show each entry's badge
code through `:access/badge`.
</details>

### 4. Whose badge was it?

Look up who the badge is registered to. Then reread the report summary. Does
the answer fit?

<details><summary>Hint 1</summary>

Mentat keeps every change. A pattern with five places,
`[?e ?attribute ?value ?tx ?added]`, matches the history: every assertion
(`?added` true) and retraction (false), with the transaction `?tx` that made
it.
</details>

<details><summary>Hint 2</summary>

Run the history of `:badge/holder` for this badge and note the transaction
ids. `{"asOf": TX}` after a query runs it against the database as it was
after transaction `TX`:
```
.q [:find ?name . :where [?b :badge/code "B-..."] [?b :badge/holder ?p] [?p :person/name ?name]] {"asOf": 268435459}
```
</details>

<details><summary>Hint 3</summary>

A transaction is an entity too: `[?tx :db/txInstant ?when]` says when it
happened. Was the change made before or after the theft?
</details>

Check: the name B-117 was registered to on the night of the theft, in lower case, has the
SHA-256 `75ba099f5cfe6683d4f9cf299d6b0ece1980e2c96ee382c47079ce741796d2f2`
(`printf '%s' "first last" | sha256sum`).

### 5. Follow the badge

That person didn't have their badge that night: it had been lent, and lent
again. Find everyone who could have been holding it on the 15th.

<details><summary>Hint 1</summary>

Start with the loan book entries for this badge: `:loan/badge`, `:loan/from`,
`:loan/to`, `:loan/date`. Loans made after the theft don't count.
</details>

<details><summary>Hint 2</summary>

Following loans one hop at a time works, but a recursive rule does it in one
query. Rules go in `:rules`; a rule with two definitions means "either":
```
:rules [[(lent ?from ?to) ...patterns for one loan of the badge, on or before the 15th...]
        [(had ?a ?c) (lent ?a ?c)]
        [(had ?a ?c) (lent ?a ?x) (had ?x ?c)]]
```
Then `(had ?first ?p)` in `:where` binds `?p` to everyone the badge reached.
</details>

### 6. Name the thief

Combine the trail with what the witnesses saw.

<details><summary>Hint 1</summary>

`[(starts-with? ?plate "PW-7")]` tests the start of a string. A vehicle's
owner is a ref: `[?v :vehicle/owner ?p]`.
</details>

<details><summary>Hint 2</summary>

Try it without the rule first: how many red-haired people in town drive a
teal hatchback on a PW-7 plate? Then add `(had ...)`.
</details>

Check: the thief's name, in lower case, has the SHA-256
`7504604ff51014a56e320ee754c6d5e1ebb50a3dd4a7ac3066c88cac2d02dbbc`.

### Bonus: who covered for them?

Someone changed the badge register overnight. Find out who, and what links
them to the thief.

<details><summary>Hint 1</summary>

The transaction that made the change carries notes about itself.
`(pull ?tx [*])` shows every attribute of the transaction entity.
</details>

<details><summary>Hint 2</summary>

Compare where the two of them live.
</details>

Check: their name, in lower case, has the SHA-256
`6ee78c143e6677f977f113b37be3bf86c5d3f1aad599ec8ac2d04c5908be31ab`.

## Rebuilding the data

The EDN files are generated by `gen.py` (Python 3, standard library only),
with a fixed seed, so `python3 gen.py` rewrites them unchanged.
`python3 test_mystery.py` checks that, then loads the case into a temporary
store with the CLI and runs the walkthrough's queries.

# The Port Wren Astrolabe: walkthrough

Spoilers. Every query below is run by `test_mystery.py` against a freshly
loaded store, so the results shown are the real ones (table borders left
out).

## 0. The schema

```
.q [:find ?attribute ?doc :where [?e :db/ident ?attribute] [?e :db/doc ?doc]]
```
Lists the case's attributes with their descriptions (and mentat's own `:db/…`
ones).

## 1. The report

```
.q [:find ?id ?place :where [?r :report/date 20260816] [?r :report/kind :kind/theft] [?r :report/id ?id] [?r :report/place ?place]]
```
```
"R-0816-90"  "Ferry Terminal"
"R-0816-91"  "Port Wren Maritime Museum"
```
```
.q [:find ?s . :where [?r :report/place "Port Wren Maritime Museum"] [?r :report/summary ?s]]
```
The curator, Edda Moraes, found the case open at 07:10, and says she has been
away since the 12th and hasn't used her badge since.

## 2. The statements

```
.q [:find ?who ?text :where [?r :report/place "Port Wren Maritime Museum"] [?s :statement/report ?r] [?s :statement/witness ?w] [?w :person/name ?who] [?s :statement/text ?text]]
```
- Ines Varga, the night guard: between her 22:00 and 22:30 rounds, someone
  let themselves in at the east service door with a staff badge.
- Oskar Fenn, from the 22:40 ferry: someone with red hair loaded a long case
  into a teal hatchback; the plate started PW-7.

## 3. The door log

```
.q [:find ?code ?time :where [?a :access/door :door/east-service] [?a :access/date 20260815] [?a :access/time ?time] [(>= ?time 2200)] [(<= ?time 2230)] [?a :access/badge ?b] [?b :badge/code ?code]]
```
```
"B-201"  2200
"B-117"  2214
"B-201"  2230
```
B-201 is the guard's rounds. B-117 came in at 22:14.

## 4. The badge, now and then

```
.q [:find ?name ?role :where [?b :badge/code "B-117"] [?b :badge/holder ?p] [?p :person/name ?name] [?p :person/role ?role]]
```
`"Edda Moraes" "curator"`, who says she hasn't used her badge since the 12th.
The history of the register:
```
.q [:find ?name ?tx ?added :where [?b :badge/code "B-117"] [?b :badge/holder ?p ?tx ?added] [?p :person/name ?name]]
```
```
"Jory Pell"    268435459  true
"Edda Moraes"  268435460  true
"Jory Pell"    268435460  false
```
Transaction 268435460 moved the badge from Jory Pell to the curator. When?
```
.q [:find ?when . :where [268435460 :db/txInstant ?when]]
```
`2026-08-16T03:12:00Z`: five hours after the theft. As of the transaction
before it, the badge was Jory's:
```
.q [:find ?name . :where [?b :badge/code "B-117"] [?b :badge/holder ?p] [?p :person/name ?name]] {"asOf": 268435459}
```
`"Jory Pell"`, an archive assistant with black hair and no car.

## 5. The trail

```
.q [:find ?from ?to ?date :where [?b :badge/code "B-117"] [?l :loan/badge ?b] [?l :loan/from ?f] [?l :loan/to ?t] [?l :loan/date ?date] [?f :person/name ?from] [?t :person/name ?to]]
```
```
"Jory Pell"      "Wim Hollander"  20260811
"Wim Hollander"  "Sacha Brennan"  20260812
"Sacha Brennan"  "Thea Okonjo"    20260813
"Thea Okonjo"    "Rosalind Keel"  20260814
"Rosalind Keel"  "Pim Sorensen"   20260816
"Pim Sorensen"   "Lotte Varn"     20260817
```
The last two loans came after the theft. A recursive rule follows the trail
from Jory up to the 15th:
```
.q [:find [?name ...]
    :rules [[(lent ?from ?to) [?b :badge/code "B-117"] [?l :loan/badge ?b] [?l :loan/from ?from] [?l :loan/to ?to] [?l :loan/date ?d] [(<= ?d 20260815)]]
            [(had ?a ?c) (lent ?a ?c)]
            [(had ?a ?c) (lent ?a ?x) (had ?x ?c)]]
    :where [?j :person/name "Jory Pell"] (had ?j ?p) [?p :person/name ?name]]
```
```
"Wim Hollander"  "Sacha Brennan"  "Thea Okonjo"  "Rosalind Keel"
```

## 6. The thief

Six people in town have red hair and a teal hatchback on a PW-7 plate:
```
.q [:find ?name ?plate :where [?p :person/hair :hair/red] [?v :vehicle/owner ?p] [?v :vehicle/colour :colour/teal] [?v :vehicle/body :body/hatchback] [?v :vehicle/plate ?plate] [(starts-with? ?plate "PW-7")] [?p :person/name ?name]]
```
Only one of them could have had the badge:
```
.q [:find ?name ?plate
    :rules [[(lent ?from ?to) [?b :badge/code "B-117"] [?l :loan/badge ?b] [?l :loan/from ?from] [?l :loan/to ?to] [?l :loan/date ?d] [(<= ?d 20260815)]]
            [(had ?a ?c) (lent ?a ?c)]
            [(had ?a ?c) (lent ?a ?x) (had ?x ?c)]]
    :where [?j :person/name "Jory Pell"] (had ?j ?p)
           [?p :person/hair :hair/red]
           [?v :vehicle/owner ?p] [?v :vehicle/colour :colour/teal] [?v :vehicle/body :body/hatchback]
           [?v :vehicle/plate ?plate] [(starts-with? ?plate "PW-7")]
           [?p :person/name ?name]]
```
**Rosalind Keel**, a rigger at the boatyard, plate PW-714. Sacha Brennan has
red hair but drives a grey estate; Thea Okonjo drives a teal hatchback, but on
PW-322 and with black hair; Lotte Varn fits the witness's description, but
only got the badge two days later.

## Bonus: the cover-up

```
.q [:find (pull ?tx [*]) . :where [?b :badge/code "B-117"] [?b :badge/holder _ ?tx]]
```
The transaction that reassigned the badge carries `:audit/operator` and
`:audit/note "register correction: B-117 reissued to curator"`.
```
.q [:find ?op ?when :where [?b :badge/code "B-117"] [?b :badge/holder _ ?tx] [?tx :audit/operator ?o] [?o :person/name ?op] [?tx :db/txInstant ?when]]
```
**Henrik Dahl**, the museum's records clerk, at 03:12. And:
```
.q [:find ?other ?role :where [?r :person/name "Rosalind Keel"] [?r :person/street ?s] [?r :person/house ?h] [?o :person/street ?s] [?o :person/house ?h] [?o :person/name ?other] [?o :person/role ?role] (not [?o :person/name "Rosalind Keel"])]
```
He lives with her, at 12 Ropewalk.

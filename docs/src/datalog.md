# Datalog Query Language

mentat implements the Datomic dialect of Datalog. Queries are written in EDN (Extensible Data Notation).

The examples below are typed at the CLI (`cargo run -p mentat_cli -- -d my.db`): `.q QUERY [OPTIONS]` runs a query. The same query text works with `Store::q_once` in Rust, `edn_q` in the SQLite extension, and `query` in the browser build.

## Query Structure

A query has the general form:

```clojure
[:find <find-spec>
 :in <input-bindings>       ;; optional
 :with <with-vars>          ;; optional
 :where <clauses>]
```

## Find Specifications

The `:find` clause determines the shape of the result.

### Relation (default)

Returns a collection of tuples (array of arrays):

```
.q [:find ?name ?age
    :where [?e :person/name ?name]
           [?e :person/age ?age]]
```

```
| ?name    | ?age  |
| "Alice"  | 30    |
| "Bob"    | 25    |
| "Carol"  | 17    |
```

### Collection

Returns a flat array of values (single variable, all matches):

```
.q [:find [?name ...] :where [?e :person/name ?name]]
```

The SQLite extension returns it as `{"result":["Alice","Bob","Carol"]}`.

### Tuple

Returns a single tuple (first match only):

```
.q [:find [?name ?age] :where [?e :person/name ?name] [?e :person/age ?age]]
```

The SQLite extension returns it as `{"result":["Alice",30]}`.

### Scalar

Returns a single value (first match, first variable):

```
.q [:find ?name . :where [?e :person/name ?name]]
```

The SQLite extension returns it as `{"result":"Alice"}`.

## Where Clauses

### Basic Pattern

A pattern matches datoms against the EAV model:

```clojure
[?entity :attribute ?value]
[?entity :attribute "literal"]
[?entity :attribute]          ;; value ignored (existence check)
```

Each position can be a variable (`?x`), a literal, or blank (`_`).

```
.q [:find ?e :where [?e :person/name "Alice"]]
```

### Multiple Patterns (Implicit AND)

Multiple patterns in `:where` are joined -- a variable must unify across all patterns:

```
.q [:find ?name ?email
    :where [?e :person/name ?name]
           [?e :person/email ?email]]
```

### NOT Clauses

Exclude results matching a pattern:

```clojure
[:find ?name
 :where
 [?e :person/name ?name]
 (not [?e :person/age 25])]
```

Compiles to `NOT EXISTS (subquery)`.

### NOT-JOIN

Explicit variable binding for NOT:

```clojure
[:find ?name
 :where
 [?e :person/name ?name]
 (not-join [?e]
   [?e :person/retired true])]
```

### OR Clauses

Match any of several alternatives:

```clojure
[:find ?name
 :where
 [?e :person/name ?name]
 (or [?e :person/role "admin"]
     [?e :person/role "superuser"])]
```

Compiles to `UNION`.

### OR-JOIN

Explicit variable binding for OR:

```clojure
[:find ?name
 :where
 [?e :person/name ?name]
 (or-join [?e]
   [?e :person/active true]
   [?e :person/admin true])]
```

## Predicates

Predicates filter results using comparison operators. They appear in the `:where` clause with function-call syntax:

```clojure
[(> ?age 21)]
[(< ?price 100.0)]
[(<= ?start ?end)]
[(>= ?score 90)]
[(= ?status "active")]
[(!= ?role "banned")]
```

### Arithmetic

Arithmetic expressions bind their result to a variable:

```clojure
[:find ?name ?total
 :where
 [?e :person/name ?name]
 [?e :order/price ?price]
 [?e :order/quantity ?qty]
 [(* ?price ?qty) ?total]
 [(> ?total 1000)]]
```

Supported operators: `+`, `-`, `*`, `/`.

### String Predicates (Extension)

mentat extends Datomic's predicate set with pattern matching and Clojure's string tests:

```clojure
[(like ?name "Ali%")]               ; case-sensitive; % any run, _ one character
[(ilike ?email "%@EXAMPLE.COM")]    ; case-insensitive
[(like ?code "50\\%")]             ; \ escapes % and _
[(starts-with? ?name "Al")]
[(ends-with? ?file ".edn")]
[(includes? ?title ?word)]
```

The first argument is a string value (a keyword value matches on its text
without the leading `:`, e.g. `"k/alpha"`). The second is a string: a
constant or a bound variable, except that a `like` / `ilike` pattern must be
a constant or an `:in` value. `ilike` folds ASCII letters only (`"É"` does not
match `"é"`).

### Type Safety

Predicates that compare incompatible types (e.g., comparing a string variable against an integer) produce an empty result set rather than an error. This matches Datomic's behavior.

## Query Functions

### ground

Bind a constant value to a variable:

```clojure
[:find ?name
 :where
 [(ground 42) ?answer]
 [?e :person/age ?answer]
 [?e :person/name ?name]]
```

### get-else

Return a default value when an attribute is missing:

```clojure
[:find ?name ?age
 :where
 [?e :person/name ?name]
 [(get-else $ ?e :person/age 0) ?age]]
```

Compiles to a correlated `COALESCE((SELECT v ... WHERE e = ?e AND a = :attr), default)`,
so it works with any number of patterns. As in Datomic, it is an error on a
cardinality-many attribute. As-of and since queries read the value at that
basis. The result can be projected, aggregated, and used in predicates and
arithmetic (`[(get-else $ ?e :a 0) ?x] [(> ?x 1)]`).

### missing?

Test that an entity lacks an attribute:

```clojure
[:find ?name
 :where
 [?e :person/name ?name]
 [(missing? $ ?e :person/email)]]
```

Compiles to `NOT EXISTS` subquery.

## Aggregates

Aggregate functions wrap find variables:

```clojure
[:find (count ?e)
 :where [?e :person/name]]

[:find ?dept (avg ?salary) (max ?salary)
 :where
 [?e :person/department ?dept]
 [?e :person/salary ?salary]]
```

### Supported Aggregates

| Aggregate | Description |
|-----------|-------------|
| `(count ?x)` | Count of values |
| `(count-distinct ?x)` | Count of distinct values |
| `(sum ?x)` | Sum of numeric values |
| `(avg ?x)` | Average of numeric values |
| `(min ?x)` | Minimum value |
| `(max ?x)` | Maximum value |

Non-aggregated variables in the find spec become the `GROUP BY` columns automatically.

Over no rows, `count` and `count-distinct` return 0 and the other aggregates return nothing: a scalar or tuple find gives nil, a collection or relation find gives no values.

## Rules

Rules are named, reusable query fragments. Define them in the query's
`:rules` clause. (Datomic's other way, rules passed as a `%` input, is not
supported.)

### Basic Rules

```
.q [:find ?name
    :rules [[(adult ?p) [?p :person/age ?a] [(>= ?a 18)]]]
    :where (adult ?e)
           [?e :person/name ?name]]
```

### Recursive Rules

Rules can reference themselves for graph traversal:

```
.q [:find ?ancestor
    :in ?name
    :rules [[(ancestor ?p ?a) [?p :person/parent ?a]]
            [(ancestor ?p ?a) [?p :person/parent ?mid] (ancestor ?mid ?a)]]
    :where [?p :person/name ?name]
           (ancestor ?p ?x)
           [?x :person/name ?ancestor]] {"inputs": ["Alice"]}
```

A recursive rule compiles to a SQL `WITH RECURSIVE` common table expression,
with `UNION` rather than `UNION ALL`, so a cycle stops adding rows. The
limits, each reported as an error: no mutual recursion between rules, at most
one self call per clause and only at its top level (linear recursion), and
variable arguments only in the recursive rule.

### Multi-head Rules

Multiple rule definitions with the same name act as alternatives (logical OR):

```clojure
[[(related ?a ?b) [?a :person/friends ?b]]
 [(related ?a ?b) [?a :person/colleagues ?b]]]
```

### Rule heads take variables only

As in Datomic, every argument of a rule head is a variable. A constant in the
head, such as `[(isa ?e :role/dev) [?e :person/role :role/dev]]`, is rejected
with `:db.error/invalid-rule`. To match a constant, bind a variable in the head
and pass the constant where the rule is invoked:

```clojure
[:find ?e
 :rules [[(isa ?e ?r) [?e :person/role ?r]]]
 :where (isa ?e :role/dev)]
```

A rule invocation takes variables and constants (numbers, strings, keywords,
booleans, instants, uuids).

## Input Bindings

The `:in` clause declares external parameters. `$` (the database) may be
written first or left out; it is not a binding form, so `"inputs"` has no
entry for it.

### Scalar Binding

```clojure
[:find ?name
 :in $ ?min-age
 :where
 [?e :person/name ?name]
 [?e :person/age ?age]
 [(>= ?age ?min-age)]]
```

```
.q [:find ?name :in $ ?min-age :where [?e :person/name ?name] [?e :person/age ?age] [(>= ?age ?min-age)]] {"inputs": [21]}
```

### Collection Binding

Match against a set of values:

```clojure
[:find ?name
 :in $ [?city ...]
 :where
 [?e :person/name ?name]
 [?e :person/city ?city]]
```

```
.q [:find ?name :in $ [?city ...] :where [?e :person/name ?name] [?e :person/city ?city]] {"inputs": [["NYC", "SF", "LA"]]}
```

Compiles to `IN (...)` or a values join.

### Tuple Binding

Bind multiple variables at once:

```clojure
[:find ?name
 :in $ [?first ?last]
 :where
 [?e :person/first-name ?first]
 [?e :person/last-name ?last]
 [?e :person/name ?name]]
```

### Relation Binding

Pass a table of values:

```clojure
[:find ?name ?score
 :in $ [[?name ?score]]
 :where
 [?e :person/name ?name]
 [(> ?score 80)]]
```

```
.q [:find ?name ?score :in $ [[?name ?score]] :where [?e :person/name ?name] [(> ?score 80)]] {"inputs": [[["Alice", 95], ["Bob", 72], ["Carol", 88]]]}
```

Compiles to a `VALUES` join.

## With Clause

The `:with` clause includes variables in grouping without including them in results. This prevents unwanted deduplication:

```clojure
[:find (count ?name)
 :with ?e
 :where [?e :person/name ?name]]
```

Without `:with ?e`, duplicate names would be counted once. With it, each entity contributes separately.

## Limit and offset

`:limit` and `:offset` go in the query:

```clojure
[:find ?name :where [?e :person/name ?name] :limit 10 :offset 20]
```

Either may be a variable bound through `:in`.

## Query Options

Options are a JSON object, passed after the query (`.q`), as `edn_q`'s third
argument, or as `query`'s second argument in the browser:

| Key | Type | Description |
|-----|------|-------------|
| `"inputs"` | array | Values for the `:in` binding forms, in order (`$` takes none) |
| `"asOf"` | integer | The database as of this transaction: values retracted at or before it are hidden |
| `"since"` | integer | The current datoms transacted after this transaction (Datomic's `since`); a history pattern `[?e ?a ?v ?tx ?added]` sees every datom after it, retractions too |

`asOf` and `since` may be combined. Any other key is an error.

```
.q [:find ?name :where [?e :person/name ?name]] {"asOf": 268435458}
```

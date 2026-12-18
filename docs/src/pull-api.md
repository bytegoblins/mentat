# Pull API

The Pull API retrieves structured data about entities. Instead of writing
Datalog, you give a pattern that names the attributes to retrieve and the
references to follow.

A pattern is used two ways:

- inside a query's find spec, `(pull ?e PATTERN)`, once per result row;
- for one entity: `.pull PATTERN ENTID` in the CLI, or `edn_pull(db_path,
  pattern, entity)` in the SQLite extension. (From Rust, put
  `(pull ...)` in a query; `Pullable` pulls attribute entids, not patterns.)

## Basic usage

The examples use three people: Alice (65543) and Bob (65544) are friends, and
both have Carol (65545) as their manager.

```
.pull [:person/name :person/age] 65543
```

```clojure
{:person/name "Alice" :person/age 30}
```

```
.q [:find (pull ?e [:person/name :person/age]) . :where [?e :person/name "Alice"]]
```

gives the same map.

## Pattern syntax

A pull pattern is an EDN vector of attribute specs:

| Form | Description |
|------|-------------|
| `:ns/attr` | One attribute |
| `*` | Every attribute of the entity |
| `{:ns/ref [...]}` | Follow a ref attribute and pull the sub-pattern on each entity it reaches |
| `:ns/_ref` | Reverse reference: the entities whose `:ns/ref` points here |
| `:ns/attr :as :alias` | Name the attribute `:alias` in the result |

Attributes the entity lacks are left out of the result.

### Wildcard

```
.pull [*] 65543
```

```clojure
{:person/name "Alice" :person/age 30
 :person/email ["a@example.com" "alice@example.com"]
 :person/friends [65544] :person/manager 65545}
```

Cardinality-many attributes are vectors. References are entids, not
expanded, unless a map spec follows them. A wildcard can be combined with
map specs:

```
.pull [* {:person/friends [:person/name]}] 65543
```

```clojure
{:person/name "Alice" ... :person/friends [{:db/id 65544 :person/name "Bob"}] ...}
```

### Following references

A map spec pulls its sub-pattern on each referenced entity, and adds that
entity's `:db/id`. Map specs nest:

```
.pull [{:person/friends [:person/name {:person/friends [:person/name]}]}] 65543
```

```clojure
{:person/friends [{:db/id 65544 :person/name "Bob"
                   :person/friends [{:db/id 65543 :person/name "Alice"}]}]}
```

### Reverse references

Prefix the attribute's name with `_` to find the entities that point at this
one:

```
.pull [:person/name {:person/_manager [:person/name]}] 65545
```

```clojure
{:person/name "Carol"
 :person/_manager [{:db/id 65543 :person/name "Alice"}
                   {:db/id 65544 :person/name "Bob"}]}
```

Without a map spec, a reverse reference gives entids:
`[:person/name :person/_friends]` on Alice is
`{:person/name "Alice" :person/_friends [65544]}`.

### Renaming

```
.q [:find (pull ?e [:person/name :as :name]) . :where [?e :person/name "Alice"]]
```

```clojure
{:name "Alice"}
```

## Time travel

Pull reads the same basis as the query it is in: inside an as-of or since
query, `(pull ?e ...)` sees the database as of, or since, that transaction.
See [Time Travel](time-travel.md).

## Not supported

These parts of Datomic's pull syntax are not implemented, and are rejected as
parse errors:

- recursion: `{:person/manager ...}` and `{:person/friends 2}`;
- `(default :attr value)` and `(limit :attr n)`;
- the list form of renaming, `(:attr :as :alias)`;
- automatic expansion of `:db/isComponent` attributes (a component ref is
  an entid unless a map spec follows it).

## Performance

- A wildcard reads every datom of the entity; name the attributes you need
  when you know them.
- A reverse lookup (`:ns/_ref`) on the current basis, or under `since`,
  uses the value index on `datoms`. As of a past transaction it reads the
  transaction log, whose index is ordered by attribute then entity, so each
  pulled entity's lookup searches every log row of that ref attribute: about
  10 ms per entity for a 200,000-row attribute. A covering
  `(a, v, e, tx, added)` index on the log would make it 0.1 ms, but would add
  about 26 bytes per ref log row (12% on a measured store), so mentat does
  not create one.

# Datomic Compatibility

mentat implements Datomic's data model, transaction language, Datalog and
pull. This page lists what matches Datomic, what differs, and what is
missing, for the `mentat` library (and so the CLI, the C ABI and the SQLite
extension). The Turso store and the browser build share the same front end,
minus fulltext, single-entity pull and scripting (see
[Architecture](architecture.md#what-each-build-supports)).

## Transaction Operations

| Feature | Status |
|---------|--------|
| `:db/add`, `:db/retract` | Complete |
| `:db/retractEntity` | Complete: cascades `:db/isComponent` children and retracts inbound refs; accepts a lookup ref |
| `:db.fn/cas` | Complete: compare-and-swap; accepts a lookup ref |
| Speculative transactions (`with`) | Through mino's `mentat.store/with`, or an `InProgress` transaction rolled back in Rust |
| Map notation | Complete |
| Tempids | Complete: a tempid used only as a ref value fails with `:db.error/tempid-not-an-entity`, as in Datomic. `"datomic.tx"` names the transaction being committed; see [The transaction tempid](#the-transaction-tempid-datomictx) |
| Lookup refs | Complete: `[:unique/attr v]` (or `(lookup-ref a v)`) in entity position, `:db/id`, and as a ref value; see [Lookup refs in a list of values](#lookup-refs-in-a-list-of-values) |
| Upsert (`:db.unique/identity`) | Complete, for tempids only; see [Upsert and moving a unique value](#upsert-and-moving-a-unique-value) |
| Transaction metadata | Complete: annotate `"datomic.tx"` |
| Negative tempids | Not supported: use string tempids |
| `:db/fn` (database functions) | In mino rather than Clojure, with the `mino` feature or in the SQLite extension; see [Transaction functions](#transaction-functions) |

### Lookup refs in a list of values

A lookup ref `[:attr v]` names the entity whose `:attr` is `v`, for any
`:db/unique` attribute (`:db.unique/identity` or `:db.unique/value`), in
`:db/id`, entity position, and as the value of a cardinality-one ref, and in
reverse notation (`{:a/_ref [:attr v]}`).

In list form, `[:db/add e a v]` takes one value, as in Datomic, so on a ref
attribute (cardinality-one or -many) a vector `v` is always a lookup ref, and
an error if it doesn't resolve. To add several values, use several `:db/add`s
or map form.

The whole value of a cardinality-many ref attribute in map form is the one
ambiguous place: a two-element vector there can be one lookup ref or a list
of two values. mentat reads it the way DataScript does: when the first
element is the ident of a `:db.unique/identity` attribute, the vector is one
lookup ref. Otherwise it is a list of values, and each vector in that list is
a lookup ref (any `:db/unique` attribute; one that doesn't resolve is an
error).

```clojure
;; :user/id is :db.unique/identity, :user/email is :db.unique/value
{:form/owners [:user/id "u1"]}                   ; one ref: the entity with :user/id "u1"
{:form/owners [[:user/id "u1"] [:user/id "u2"]]} ; two refs, one per lookup ref
{:form/owners [[:user/email "a@x"]]}             ; one ref, by :user/email
{:db/id [:user/email "a@x"] :user/name "A"}      ; :db/id may use either kind
;; :user/name is not unique
{:form/fields [:user/email :user/name]}          ; two refs, to the two attribute entities
;; list form: one value
[:db/add "f" :form/owners [:user/email "a@x"]]   ; one ref, by :user/email
[:db/add "f" :form/fields [:user/email :user/name]] ; error: a lookup ref that does not resolve
```

A plain string in that list is a tempid, so `{:form/owners [:user/email "a@x"]}`
is a ref to the `:user/email` attribute plus the tempid `"a@x"`, which is used
only as a value and fails with `:db.error/tempid-not-an-entity`.
Write `[[:user/email "a@x"]]` for the lookup ref.

`:db/ident` is itself `:db.unique/identity`, so `[:db/ident :user/name]` is a
lookup ref to the entity named `:user/name`, not refs to `:db/ident` and
`:user/name`. The same goes for a list whose first element names any identity
attribute. To write two refs in that case, make the first one a lookup ref
(or use entids):

```clojure
{:form/fields [[:db/ident :user/id] :user/name]} ; two refs: :user/id and :user/name
```

### Upsert and moving a unique value

Only an entity the transaction creates (a tempid, or a map without `:db/id`)
upserts: when it asserts a `:db.unique/identity` value another entity holds,
it becomes that entity, as Datomic documents. An explicit entid never
upserts. Asserting a `:db.unique/identity` or `:db.unique/value` value that
another entity holds on an explicit entid is `:db.error/unique-conflict`,
naming the attribute, the value and both entities.

Uniqueness is checked on the database the transaction leaves behind, as in
Datomic: a value the transaction retracts from its holder is free for
another entity in the same transaction. So one transaction can move a
unique value, in either order, or by retracting the old holder:

```clojure
[[:db/retract S :person/handle "jdoe"] [:db/add C :person/handle "jdoe"]]
[[:db/retractEntity S] {:db/id C :person/handle "jdoe"}]
```

Two explicit entities asserting one new unique value in one transaction is
a conflict too; two tempids asserting one `:db.unique/identity` value are
one entity.

### Re-asserting and renaming an ident

`:db/ident` is `:db.unique/identity`, so a map or list entity that names an
existing ident upserts into that ident's entity. Re-running
a schema install or `[{:db/ident :color/red :db/doc "red"}]` changes
nothing but the asserted values.

Rename an ident by asserting a new one on the same entity, by entid or by the
old ident, as Datomic documents:

```clojure
[{:db/id :color/blue :db/ident :color/azure}]
[[:db/add :color/red :db/ident :color/scarlet]]
```

An attribute's schema is renamed with it. Unlike Datomic, the old ident is
not kept: in Datomic "both the new ident and the old ident will refer to the
entity" until the old one is given to another entity. In mentat the old
ident is gone once the renaming transaction commits:
a write that uses it fails with `ident-not-found`, and a query that uses it
as a constant matches nothing. Move readers and writers to the new ident
when you rename.

An ident another entity holds can't be asserted on a second entity in the
same transaction that retracts it; retract it in one transaction, then
assert it on the other.

### The transaction tempid "datomic.tx"

The reserved tempid `"datomic.tx"` names the transaction being committed, as
in Datomic. Use it to put metadata on the transaction, in map or
list form, or as a ref value:

```clojure
[{:db/id "datomic.tx" :audit/user "bob"}
 [:db/add "datomic.tx" :audit/source "import"]
 {:person/name "Alice" :person/import "datomic.tx"}]

;; read it back with the data it wrote
[:find ?user :where [?e :person/name "Alice" ?tx] [?tx :audit/user ?user]]
```

The tempids map has `"datomic.tx"` (the tx id) only when the transaction used
it. `(transaction-tx)` names the same entity. A tx-function may return `{:db/id "datomic.tx" ...}`.

Code written for 1.18 or earlier may rely on the old meaning. There,
`tempids` mapped `"datomic.tx"` to a new entity of its own, separate from
the transaction; since 1.19.0 it maps it to the transaction id, the 4th
element of each `tx-data` row. Code that takes it for a separate annotation
entity must change. For example, code that counts a transaction's own rows
(its `:db/txInstant` and its annotations) as "the rows whose entity is the
transaction, plus the rows whose entity is `tempids->>'datomic.tx'`" now
counts the `:db/txInstant` row twice.

The transaction is a new entity and never upserts: asserting a
`:db.unique/identity` or `:db.unique/value` value another entity holds is
`:db.error/unique-conflict`, naming the attribute and value. An explicit
`:db/txInstant` on it replaces the transaction's time; mentat does not check
it against earlier transactions or the clock, which Datomic does.

### Transaction functions

Where the scripting interpreter is (the `mentat` library built with `mino`,
and the SQLite extension; not the CLI, which runs on the Turso store), an ident
carrying `:db/fn` is a transaction function. Its value is mino (a Clojure
dialect) source for `(fn [db & args] ...)` returning tx-data, which is
spliced into the calling transaction, and may itself invoke tx-functions,
built-ins or lookup refs:

```
.t [{:db/ident :acct/deposit
     :db/fn "(fn [db id amt]
               (let [bal (ffirst (mentat.store/q db
                           '[:find ?b :in $ ?id :where [?e :acct/id ?id] [?e :acct/balance ?b]]
                           id))]
                 [[:db/cas [:acct/id id] :acct/balance bal (+ bal amt)]]))"}]
.t [[:acct/deposit "A-1" 50]]
```

The function sees the database as of the start of the transaction, as in
Datomic, and runs in the same sandbox as `edn_eval`: no filesystem or
network, and bounded steps, heap and depth. `MENTAT_TXFN_MAX_DEPTH`
(default 16) bounds tx-functions calling tx-functions. The store defines the
`:db/fn` attribute the first time a transaction installs a function. Use
`:db.fn/cas` in the returned tx-data for an atomic read-modify-write, as
above. A tx-function can't transact on its own.

---

## Query Operations

| Feature | Status |
|---------|--------|
| Find specs: relation, collection `[?x ...]`, tuple `[?x ?y]`, scalar `?x .` | Complete |
| Patterns, `not`, `not-join`, `or`, `or-join` | Complete |
| `:in` scalar, collection, tuple, relation | Complete |
| `get-else`, `missing?`, `ground` | Complete; `get-else` rejects cardinality-many, as Datomic does |
| `get-some`, `tuple`, `untuple` | Not implemented |
| `=`, `!=`, `<`, `>`, `<=`, `>=`, `+`, `-`, `*`, `/` | Complete |
| `like`, `ilike`, `starts-with?`, `ends-with?`, `includes?` | Extension (`ilike` folds ASCII only) |
| Type-mismatched comparisons | An empty result, as in Datomic |
| `count`, `count-distinct`, `sum`, `min`, `max`, `avg` | Complete |
| `sample`, `median`, `variance`, `stddev` | Not implemented |
| Rules in `:rules`, recursive rules, several heads | Complete; linear recursion only, no mutual recursion |
| Rules passed as a `%` input | Not supported: use `:rules` |
| `:limit`, `:offset` | Extension: in the query |
| Fulltext (`fulltext` where function) | SQLite FTS4 syntax; scores are always 0 |

---

## Pull API

| Feature | Status |
|---------|--------|
| Attributes, wildcard `*`, map specs | Complete |
| Reverse lookup `:ns/_attr` | Complete |
| Rename (`:attr :as :alias`) | Complete; the list form `(:attr :as :alias)` is not |
| Recursion `{:attr ...}`, `{:attr N}` | Not implemented |
| `(default ...)`, `(limit ...)` | Not implemented |
| Component auto-expansion | Not implemented: follow components with a map spec |
| Namespace wildcard | Not implemented |

---

## Schema

| Feature | Status |
|---------|--------|
| `:db/ident`, `:db/valueType`, `:db/cardinality`, `:db/doc` | Complete |
| `:db/unique` (value, identity) | Complete; needs `:db/index true` |
| `:db/index` | Complete |
| `:db/fulltext` | SQLite FTS4, no ranking; not on the Turso store |
| `:db/isComponent` | Cascade retraction only |
| `:db/noHistory` | Accepted, not acted on: history is kept |
| Schema alteration | Complete |
| Value types: boolean, long, double, string, keyword, ref, instant, uuid, bytes | Complete (see [Schema](schema.md#value-types)) |
| `:db.type/bigint`, `bigdec`, `uri`, `tuple` | Not implemented |

---

## Time travel

| Feature | Status |
|---------|--------|
| `as-of`, `since` | Complete: the `asOf` and `since` query options, or `Store::q_once_as_of` / `q_once_since` |
| History | Complete: five-place patterns `[?e ?a ?v ?tx ?added]` |
| Log | `tx-ids` and `tx-data` in queries |
| Excision | Not implemented |

---

## Not supported

| Feature | Notes |
|---------|-------|
| `:db/fn` body language | Datomic's are JVM Clojure; mentat runs sandboxed mino. Port the body (same contract: `db` + args → tx-data) |
| Peer, client and HTTP protocols | mentat is embedded; there is no server |
| tx-report-queue | Not implemented; the Rust and C APIs have transaction observers instead (`Store::register_observer`), called with the ids of committed transactions that touched the attributes they watch |
| Negative tempids | Use string tempids |

---

## Migration from Datomic

Schema definitions transfer directly. Remove `#db/id` partition references,
and add `:db/index true` to unique attributes:

```clojure
;; Datomic
[{:db/id #db/id[:db.part/db]
  :db/ident :person/name
  :db/valueType :db.type/string
  :db/cardinality :db.cardinality/one
  :db.install/_attribute :db.part/db}]

;; mentat
[{:db/ident :person/name
  :db/valueType :db.type/string
  :db/cardinality :db.cardinality/one}]
```

Queries, transactions and pull patterns carry over, within the limits above.

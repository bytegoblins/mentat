# Schema Reference

In mentat, schema is data. Attributes are defined by transacting schema entities with special built-in attributes. There is no DDL: all schema changes are regular transactions.

The examples are CLI commands (`.t` transacts).

## Defining Attributes

An attribute is defined by transacting a map with `:db/ident` and at minimum `:db/valueType` and `:db/cardinality`:

```
.t [
  {:db/ident       :person/name
   :db/valueType   :db.type/string
   :db/cardinality :db.cardinality/one}
]
```

Multiple attributes can be defined in a single transaction:

```
.t [
  {:db/ident       :person/name
   :db/valueType   :db.type/string
   :db/cardinality :db.cardinality/one
   :db/unique      :db.unique/identity
   :db/index       true
   :db/doc         "A persons full name"}

  {:db/ident       :person/age
   :db/valueType   :db.type/long
   :db/cardinality :db.cardinality/one
   :db/index       true}

  {:db/ident       :person/email
   :db/valueType   :db.type/string
   :db/cardinality :db.cardinality/many
   :db/unique      :db.unique/value
   :db/index       true}

  {:db/ident       :person/friends
   :db/valueType   :db.type/ref
   :db/cardinality :db.cardinality/many}

  {:db/ident       :order/line-items
   :db/valueType   :db.type/ref
   :db/cardinality :db.cardinality/many
   :db/isComponent true}
]
```

## Schema Attributes

### Required

| Attribute | Type | Description |
|-----------|------|-------------|
| `:db/ident` | keyword | Namespaced keyword identifying the attribute (e.g., `:person/name`) |
| `:db/valueType` | ref | The type of values this attribute holds |
| `:db/cardinality` | ref | Whether the attribute holds one or many values |

### Optional

| Attribute | Type | Default | Description |
|-----------|------|---------|-------------|
| `:db/unique` | ref | none | Uniqueness constraint; requires `:db/index true` |
| `:db/index` | boolean | false | Whether to maintain an AVET index for this attribute |
| `:db/fulltext` | boolean | false | Index string values for `(fulltext ...)` search (SQLite FTS4; not on the Turso store yet) |
| `:db/isComponent` | boolean | false | Component semantics: `:db/retractEntity` also retracts the components |
| `:db/noHistory` | boolean | false | Recorded in the schema, but not acted on: history is kept |
| `:db/doc` | string | none | Documentation string |

## Value Types

mentat supports nine value types. All are stored in the one `datoms` table;
`value_type_tag` records the type of each value, and `v` holds it in the
SQLite storage class below:

| Value Type | Stored as | Description |
|------------|-----------|-------------|
| `:db.type/boolean` | integer 0/1 | true/false |
| `:db.type/long` | integer | 64-bit integer |
| `:db.type/double` | real | IEEE 754 double |
| `:db.type/string` | text | UTF-8 text |
| `:db.type/keyword` | text | Namespaced keyword |
| `:db.type/ref` | integer | Reference to another entity (its entid) |
| `:db.type/instant` | integer | Microseconds since the Unix epoch, UTC |
| `:db.type/uuid` | blob | 128-bit UUID |
| `:db.type/bytes` | blob | Binary data |

### Type Examples

```
.t [
  ;; Boolean
  {:db/ident :user/active :db/valueType :db.type/boolean :db/cardinality :db.cardinality/one}

  ;; Long (integer)
  {:db/ident :user/login-count :db/valueType :db.type/long :db/cardinality :db.cardinality/one}

  ;; Double (floating point)
  {:db/ident :sensor/reading :db/valueType :db.type/double :db/cardinality :db.cardinality/one}

  ;; String
  {:db/ident :article/body :db/valueType :db.type/string :db/cardinality :db.cardinality/one}

  ;; Keyword
  {:db/ident :item/status :db/valueType :db.type/keyword :db/cardinality :db.cardinality/one}

  ;; Ref (entity reference)
  {:db/ident :item/category :db/valueType :db.type/ref :db/cardinality :db.cardinality/one}

  ;; Instant (timestamp)
  {:db/ident :event/timestamp :db/valueType :db.type/instant :db/cardinality :db.cardinality/one}

  ;; UUID
  {:db/ident :session/id :db/valueType :db.type/uuid :db/cardinality :db.cardinality/one}

  ;; Bytes
  {:db/ident :file/content :db/valueType :db.type/bytes :db/cardinality :db.cardinality/one}
]
```

## Cardinality

### `:db.cardinality/one`

The attribute holds at most one value per entity. Asserting a new value for an entity implicitly retracts the old value.

```
;; Sets name to "Alice"
.t [[:db/add 65539 :person/name "Alice"]]
;; Implicitly retracts "Alice", asserts "Alicia"
.t [[:db/add 65539 :person/name "Alicia"]]
```

### `:db.cardinality/many`

The attribute holds a set of values per entity. Asserting a value adds to the set; explicit retraction is required to remove values.

```
.t [
  [:db/add 65539 :person/email "alice@work.com"]
  [:db/add 65539 :person/email "alice@home.com"]
]
;; Entity 65539 now has both emails
```

## Uniqueness

### `:db.unique/value`

No two entities can have the same value for this attribute. Attempting to assert a duplicate value raises an error.

```clojure
{:db/ident :person/ssn
 :db/valueType :db.type/string
 :db/cardinality :db.cardinality/one
 :db/unique :db.unique/value
 :db/index true}
```

### `:db.unique/identity`

Same uniqueness guarantee as `:db.unique/value`, but additionally enables **upsert** semantics: if a transaction asserts a value that already exists, the existing entity is reused instead of creating a new one.

```clojure
{:db/ident :person/email
 :db/valueType :db.type/string
 :db/cardinality :db.cardinality/one
 :db/unique :db.unique/identity
 :db/index true}
```

```
;; Creates entity if email is new; updates existing entity if email exists
.t [
  {:person/email "alice@example.com"
   :person/name "Alice Updated"}
]
```

## Component Attributes

When `:db/isComponent` is true on a ref attribute:

1. **Cascade retraction**: `:db/retractEntity` on the parent also retracts its components, recursively.
2. **Ownership**: the referenced entity is logically owned by the referencing entity.

Pull does not expand components on its own: follow them with a map spec.

```clojure
{:db/ident :order/line-items
 :db/valueType :db.type/ref
 :db/cardinality :db.cardinality/many
 :db/isComponent true}
```

## Fulltext Attributes

Attributes with `:db/fulltext true` are indexed for the `fulltext` where
function. They need `:db/index true` too. The index is a SQLite FTS4 table, so
the query syntax is FTS4's; scores are always 0 (no ranking). The Turso store,
and so the CLI, refuses fulltext attributes until its own index is wired in.

```clojure
{:db/ident :article/body
 :db/valueType :db.type/string
 :db/cardinality :db.cardinality/one
 :db/fulltext true
 :db/index true}
```

```
.q [:find ?e ?text :where [(fulltext $ :article/body "fox") [[?e ?text _ _]]]]
```

## No-History Attributes

`:db/noHistory true` is accepted and recorded in the schema, but the
transactor does not act on it yet: history is kept for these attributes like
any other.

```clojure
{:db/ident :user/last-seen
 :db/valueType :db.type/instant
 :db/cardinality :db.cardinality/one
 :db/noHistory true}
```

## Schema Alteration

Existing attribute properties can be modified by transacting against the attribute's entity ID:

```
;; Add an index to an existing attribute
.t [
  {:db/id :person/age
   :db/index true}
]
```

**Restrictions:**
- `:db/valueType` cannot be changed after data exists (would require data migration)
- `:db/cardinality` change from many-to-one requires that no entity has multiple values

## Inspecting Schema

`.schema` in the CLI prints every attribute. Schema is also data you can
query:

```
.q [:find ?ident ?type
    :where [?a :db/ident ?ident]
           [?a :db/valueType ?t]
           [?t :db/ident ?type]]
```

## Namespacing Conventions

Attribute idents use namespaced keywords by convention:

- `:person/name` -- the `name` attribute in the `person` namespace
- `:order/total` -- the `total` attribute in the `order` namespace
- `:db/ident` -- built-in attributes use the `db` namespace

Namespaces are purely organizational -- they have no runtime semantics. Use them to group related attributes and avoid naming collisions.

## Built-in Attributes

mentat bootstraps these system attributes (in the `:db.part/db` partition):

| Ident | Entid | Purpose |
|-------|-------|---------|
| `:db/ident` | 1 | Naming |
| `:db/txInstant` | 3 | Transaction timestamp |
| `:db/valueType` | 7 | Type declaration |
| `:db/cardinality` | 8 | One/many declaration |
| `:db/unique` | 9 | Uniqueness constraint |
| `:db/isComponent` | 10 | Component flag |
| `:db/index` | 11 | Index flag |
| `:db/fulltext` | 12 | Fulltext flag |
| `:db/noHistory` | 13 | No-history flag |
| `:db/doc` | 37 | Documentation |

User entities start at 65536 (`:db.part/user`) and transactions at
268435456 (`:db.part/tx`).

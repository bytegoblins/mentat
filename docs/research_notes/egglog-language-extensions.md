# What egglog could add to our Datalog language

Research proposal · 2026-12-25 · Applies to `crates/datalog`

**Start with a merge that can produce a value neither input contained.** Use permission bits to test the semantics against ordinary Datalog. Separately, build a small equality engine over expressions provided by a caller. Keep equality local to one computation until we can explain what retracting an equality would do to a committed database.

These experiments answer different questions. Either can succeed independently. Neither requires a storage change or a new dependency in the engine. The existing language work in `docs/plans/datalog-language-overhaul.md` takes priority. The experiments below are proposed work. Only the first Datalog example uses existing syntax throughout.

For the paper sequence see `docs/research_notes/references/READING_LIST.md`. For using e-graphs **inside the query optimizer**, see `docs/reviews/datalog-optimizer-phases-1-2.md`. Here the user supplies the terms, facts and equations, and can ask what follows from them.

## 1. What counts as new knowledge?

| Operation | Before | Incoming information | Result |
| --- | --- | --- | --- |
| Insert a set member | `road(1,2)` | Same tuple again | No change |
| Enforce a strict key | Employee 7 has salary 50 | Salary 60 for the same key | Conflict unless explicitly updated |
| Improve a distance | Best known length 9 | Path of length 5 | Keep 5 |
| Accumulate capabilities | Read bit 1 | Write bit 2 | Keep 3, both bits |
| Assert equality | Two distinct symbolic nodes | Evidence they denote the same thing | Both names refer to one class |
| Apply congruence | `f(a)` and `f(b)` exist | Learn `a ≡ b` | Learn `f(a) ≡ f(b)` |

[Better Together, §§3–4](https://arxiv.org/pdf/2304.04332) presents relations as partial functions to a single unit value. A tuple exists when that function has an entry. A keyed relation generalizes this to a useful result type. The declaration decides what happens when the same input gets two outputs. The engine must preserve this distinction even when previously different keys become equal.

Keep the current meaning of `=` in rule bodies. It binds or compares a value. Reserve a separate head form for asserting symbolic equivalence. A failed comparison must never merge two objects.

## 2. Generalize the existing merge

### Baseline to preserve

```datalog
.rel road(a: int, b: int, km: int)
.rel dist(a: int, b: int, km: int) key a, b merge min(km)
road(1, 3, 9). road(1, 2, 2). road(2, 3, 3).
dist(A, B, D) :- road(A, B, D).
dist(A, C, D) :- dist(A, B, E), road(B, C, F), D = E + F.
?- dist(1, 3, D).
```

The local CLI returned `D = 5`. The direct edge gives 9, and the route through 2 improves it to 5. Running `delete road(2,3,3). ?- dist(1,3,D).` in a second file on the same connection returned `D = 9`. That second step illustrates why the winning value alone cannot support deletion.

| Code today | Consequence for an extension |
| --- | --- |
| `crates/datalog/src/ast.rs`, `Merge` | Min and max are explicit choices. Keep additional operations enumerable at first. |
| `crates/datalog/src/check.rs`, `check_merge` and `rises` | The checker knows numeric improvement directions. They do not describe the order on sets or bit masks. |
| `crates/datalog/src/compile.rs`, `insert` | Candidates are grouped, then a better candidate replaces the winner. Union can need a value computed from both old and incoming states. |
| `crates/datalog/src/compile.rs`, `window` | A changed key must reach the next round. Rediscovery of the same state must produce no delta. |

### First experiment · permission propagation

Keep a normalized reference with one fact per user and right. Test the following two encodings over the same input graph. The second is proposed syntax.

```datalog
right(U, R) :- grant(U, R).
right(U, R) :- inherits(U, V), right(V, R).
```

```text
.rel rights(user: int, bits: int) key user merge bit_or(bits)
rights(U, B) :- grant_bits(U, B).
rights(U, B) :- inherits(U, V), rights(V, B).
```

Use read = 1, write = 2 and execute = 4. Let user 1 inherit from 2 and 3, both of whom inherit from 4. Add `inherits(4,1)` to create a cycle. Grant read to 1, write to 2 and execute to 4. Every user eventually gets 7. Multiple paths to execute must not change the result. Remove the grant to 4 and recompute. All four users should get 3, even though the cycle still exists.

The critical local test is `old = 1, incoming = 2`. Replacing the old state with 2 loses read. Keeping the larger value also loses read. The correct update is `next = old | incoming`. The test for improvement is `next != old`. An incoming 1 against old 3 changes nothing.

**Suggested semantics for the first prototype**

- Allow only nonempty masks over a fixed finite set of rights. A missing key means no rights. Reject zero, negative values, out-of-domain bits and null at the input boundary. A future design allowing explicit empty masks must decide whether an empty entry is observable.
- Order masks by inclusion. Define `a ≤ b` when `a | b = b`. Masks 1 and 2 are incomparable. Each strict improvement adds at least one bit, giving at most three improvements per key in this experiment, counting initial insertion.
- In a recursive component allow copying and union. A positive test for a particular bit remains true as bits accumulate. Exact equality to 1 and absence of the write bit can become false. Defer such tests to a completed stratum.
- Restrict the first implementation to derived values on a fixed input snapshot. Recompute after deletion. No revocation policy, precedence or deny rules are implied by this example.

### Action items and exit criteria

1. [ ] Add a small independent evaluator in the research lab. Represent each value with a set of permission names. Compare decoded masks against it after every fixed point. Keep full recomputation as the deletion oracle.
2. [ ] Enumerate the eight mathematical masks including the internal empty state. Check associativity on all 512 triples, commutativity and idempotence. Feed duplicate candidates and reverse rule order. Require the same final map.
3. [ ] Record changes by key and round. Test an empty graph, diamond, cycle, disconnected user, a duplicate grant through two paths and deletion of the last external support. Plant two faults, replacing union by max and re-enqueueing unchanged keys. Both must be caught.
4. [ ] Prototype the physical merge outside the compiler. Fold all incoming values per key and combine them with the old value. Verify the available SQL operations separately on Turso and SQLite before choosing SQL aggregation or a small Rust fold. Exercise two updates to the same key in one round.
5. [ ] Compare the normalized and packed forms on shallow groups and deep cyclic graphs. Record facts read, keys updated, rederived unchanged values, rounds, memory and total time including conversion. Retain the normalized version if packing has no clear benefit.

**Decision** Promote one built-in merge only after these tests pass, and only if it simplifies a real workload or saves measurable work. Do not offer arbitrary Rust callbacks yet. Commutativity, associativity and idempotence make repeated derivations tolerable. Recursive consumers must also be monotone, and the sequence of improvements must terminate. A finite number of keys alone cannot bound a decreasing integer in a negative cycle.

### Second experiment · ranges

Intersect evidence about a variable. `[0,100]` combined with `[20,90]` and `[30,200]` gives `[30,90]`. Narrower intervals carry more information. Use an explicit empty interval for contradictory evidence, and keep it separate from unknown bounds, a missing key and SQL null.

- [ ] Start with one independently supplied finite variable domain and integer endpoints. Compare every intersection with enumeration on a small domain. Removing one premise can widen the result, so recompute on deletion.
- [ ] Prove nonzero only for a nonempty interval entirely above or below zero. Test `[1,10]`, `[-3,-1]`, `[0,4]`, `[-1,1]`, empty and unknown. A contradiction must produce a diagnostic before any rewrite.
- [ ] Distinguish bounds true of every possible value from the min and max observed so far. A later observation of zero can invalidate a sample-based conclusion. Never persist a rewrite justified only by that sample.

This is useful for reasoning about the Phase 4 warnings. It is an incomplete analysis. For instance, one interval spanning −1 to 1 cannot express that only its two endpoints are possible.

## 3. Give symbolic identities a scope

Suppose contact 101 has an email and contact 205 has a phone. A user wants to explore the consequences of linking the records. The following notation sketches how a Horn-clause interface could look.

```text
.sort Person
Person(A) ≡ Person(B) :- verified_link(A, B).
phone_of(Person(A), P) :- phone(A, P).
?- phone_of(Person(101), P).
```

With `verified_link(101,205)` and `phone(205,"123456")` the symbolic query returns the number. A raw lookup on `phone(101,P)` still returns no row. The link supplies a hypothesis inside this computation. The integer 101 retains its normal value everywhere. Do not infer identity from a shared phone number or email.

Use an opaque sort for identifiers imported from the database. Treat `Person(101)` as a symbolic handle for a source key. Keep the original identifiers and their mapping outside the equivalence classes. A representative selected internally by union-find can change with insertion order. Never return it as a durable contact ID.

### Why union-find alone is insufficient

Suppose the scope also contains `manager(a) = m` and `manager(b) = n`. Once `a ≡ b`, a lookup by canonical key finds two outputs. The declaration determines what to do.

| Interpretation of manager | Required action |
| --- | --- |
| A relation of observations | Preserve both managers and their sources |
| A strict single-valued lookup | Report a conflict with both supporting rows |
| A symbolic function with equality-generating outputs | Merge m and n, then revisit their parents |

For most contact data the first two policies are safer. A manager can change over time. Add a time key when that is the intended dependency. Equality of two function results does not in general imply equality of the inputs. Never apply congruence backwards without an explicit injectivity law.

**Rebuild trace** Import `a, b, f(a), f(b), g(f(a)), g(f(b))`. Union a with b. Canonicalizing the two f keys creates a collision, so union their symbolic results. This invalidates the two g keys. Continue until a second rebuild changes nothing. The final partition has three classes. Merely normalizing a and b leaves stale parent lookups.

### Action items and exit criteria

1. [ ] Implement a tiny specification using explicit pairs, reflexivity, symmetry, transitivity and repeated application of congruence over the supplied ground terms. Compare partitions, independent of representative choice.
2. [ ] Build the faster version with sort-checked union-find, a constructor index keyed by canonical children and a reverse index from child classes to parents. Start by rebuilding every key. Compare a dirty-parent queue against that baseline.
3. [ ] Record the reason for a union separately from union-find parent pointers. Explain `g(f(a)) ≡ g(f(b))` using the input link and two congruence steps. Path compression must not erase the explanation.
4. [ ] Test insertion order, multiple independent proofs, a real conflict, a relation retaining two outputs and an attempted merge across sorts. Plant a missing parent revisit. The nested g case must fail under that mutation.
5. [ ] Remove the link and create a fresh scope. With no other support the contacts separate. With another link path they remain equivalent. Verify raw rows, keys, constraints and history are unchanged.

**Decision** If the use case only needs connected components of contacts, compare the result with the existing `merge min` component example in `crates/datalog/src/lib.rs`. Congruence pays for itself only when equivalence of inputs must propagate through symbolic functions.

## 4. Terms, equations and extraction

A term is structured data. In the expression `(x + 2) * (x + 2)`, both factors have identical structure. Interning one node per distinct constructor and child tuple gives four nodes. This sharing is called hash-consing.

```text
1  Var("x")
2  Num(2)
3  Add(1,2)
4  Mul(3,3)
```

An e-graph goes further. Each child reference points to a class of equivalent expressions. Several nodes with different operators can belong to one class. When two classes merge, rebuilding restores congruence. See [egg, §§2–4](https://arxiv.org/pdf/2004.03082) for the algorithms.

### A complete small example

Use a separate, exact integer expression language first. The proposed constructor patterns below match existing nodes. `≡` unites the matched output with the right-hand result. Apply the written direction for matching. Symmetry of the resulting equality never authorizes generating every possible left-hand term.

```text
.type Expr = Num(int) | Var(text) | Add(Expr, Expr)
           | Mul(Expr, Expr) | Div(Expr, Expr)

Add(X, Num(0)) ≡ X.
Mul(X, Num(1)) ≡ X.
Div(X, X) ≡ Num(1) :- nonzero(X), defined(X).
```

Seed the scope with `Add(Div(Var("x"),Var("x")),Num(0))`, the constant 1, and a trusted domain for x. Define `defined` to mean a value exists for every permitted assignment. Assume x itself is bound. Let `nonzero` come from the interval analysis above.

| Step | With x in [1,10] | With x in [0,10] |
| --- | --- | --- |
| Match additive identity | Root equals `x/x` | Root equals `x/x` |
| Establish nonzero | Proven | Unknown |
| Match guarded division | Merge `x/x` with 1 | Skip the rule |
| Cheapest expression | `1` | `x/x` |

For the second case, x = 0 is the counterexample to the unconditional rewrite. Both the original expression and `x/x` lack a value there. Returning 1 would change the answer. For the same reason, multiplying a potentially undefined expression by zero cannot automatically collapse it to zero.

Use a positive cost of one per leaf and one per operator. The original tree costs 5, the division 3 and the constant 1. Count repeated children twice for **tree** cost. A DAG evaluator that caches results may need a different model. Extraction returns the cheapest expression discovered under the selected cost model. Global optimality over all equivalent programs is a stronger claim.

### Execution contract for a first lab

```text
Read one snapshot and explicit assumptions
    ↓
Intern a finite set of typed input terms
    ↓
Match rules against the last consistent state
    ↓
Apply facts, merges and unions
    ↓
Rebuild canonical keys until no collision remains
    ↓
New information?  yes → repeat matching
    ↓ no
Answer equivalence queries or extract a finite expression
    ↓
Discard the scope
```

The rebuild loop repairs the current finite graph. The outer loop may add terms. Even with perfect duplicate elimination, `Succ(X)` applied repeatedly can generate infinitely many terms. [Finite Functional Programming](https://arxiv.org/abs/2604.26161) explains finite support for individual computations. That property alone cannot bound the union of outputs across rounds.

For the first experiment permit only input terms, declared constants and unions of existing nodes. This handles the example above. Later add a separate opt-in for constructing new terms under explicit node, round, memory and elapsed-time limits. Bound matching work too, since a large join can exhaust the budget before creating a node.

- [ ] Check that every variable is grounded by an input pattern or a finite positive relation. Reject cross-sort unions and arbitrary reverse construction. Test repeated pattern variables against canonical classes.
- [ ] Use one consistent input snapshot. Keep arithmetic assumptions local to that scope. Run the same expression first with x positive, then including zero, in both orders. No information may leak between runs.
- [ ] Implement a deliberately simple full scan of the rules, followed by full rebuild. Compare every round with the explicit reference before attempting semi-naïve scheduling. A new equality alone can enable a match even with no new user tuple.
- [ ] Extract by propagating finite costs from leaves until no cheaper witness exists. Test a class containing both `x` and `Add(x,0)` with a self-reference. Select the finite x witness. Bound reconstruction and use deterministic structural tie-breaking.
- [ ] Enumerate small assignments including zero. Compare value, absence and error separately for original and extracted expressions. Plant an unguarded division rewrite. Require the test to return the offending assignment.
- [ ] Distinguish saturation from budget exhaustion and cancellation. On a budget stop, an established equality may be reported with its proof from a consistent checkpoint. An unresolved equality is unknown. Even full saturation establishes only what the chosen rules derive. Never infer semantic inequality merely from separate classes.
- [ ] Report input nodes, total nodes, classes, attempted matches, successful unions, rebuild passes, peak memory, elapsed time, stop reason and extracted cost. Retain the input term as a fallback for optional optimization. A failed user query must surface its error.

### Connecting the experiment to our constraints

For a bound, non-null integer P, the two violations `P < 50` and `P > 1000` can be combined with `or`. A denial over the combined condition rejects the same rows. Two separately named denials can give different explanations. Preserve those identities when comparing plans.

A more revealing test uses our actual arithmetic. At A = 0, `not (1 / A > 0)` succeeds and `1 / A <= 0` fails. Negating a comparison by changing its operator needs proof that both operands are defined, comparable and safe to evaluate. For a nullable pay column, preserve the binding site that determines whether a row participates at all. Keep literal-zero diagnostics separate from zero introduced by substitution. See `docs/reviews/datalog-optimizer-phases-1-2.md` for the implementation discrepancy.

[The Herbie case study](https://effect.systems/doc/egraphs-2023-egglog/paper.pdf) derives preconditions for rewrites. Apply the same discipline here. Each equation should have a statement of its domain, a witness that breaks it outside that domain, and a test showing the guard prevents that match. A successful union asserts the equation. The data structure does not establish its soundness.

## 5. Database boundaries

| Event | What could go wrong | First experiment |
| --- | --- | --- |
| `friend(a,b)` followed by `a ≡ b` | A self-loop appears without a new friendship row | Check the scoped relation after rebuild. Leave persisted constraints on raw identities. |
| `eligible(a)` depends on absence of `banned(a)` | A later union with banned b invalidates eligibility | Keep negation outside the positive equality loop. Evaluate only after completion. |
| Two contact records become one class | A count of records differs from a count of people | Expose separate explicit queries. Test two source rows and one class. |
| An input SQL column is null | Missing evidence could become a shared identity | Never intern null as a common person. Test absent row, null field and a real handle independently. |
| A link is deleted or a transaction rolls back | Union-find cannot split a class on its own | Discard the scope and recompute from the requested snapshot. |
| An interrupted computation feeds a denial | Partial results may turn missing evidence into permission | Exclude scoped operations from stored rules, constraints, changes and `.store` in the first version. |

Persistent equality would require an explicit design for retractions, stable identities, dependency tracking in `crates/datalog/src/guard.rs`, maintenance in `crates/datalog/src/follow.rs`, time travel, reopen and undo. Treat that as a separate decision. An identity merge can affect every relation indexed by the merged keys.

## 6. Proposed work order

| Order | Deliverable | Evidence needed to continue |
| --- | --- | --- |
| 1. Merge semantics | Permission model, normalized rules, input fixtures and a mutation test | Every fixed point matches the set reference. No unchanged update produces another round. |
| 2. Symbolic core | Finite term importer, explicit pair reference and canonicalizer | Same partition and conflict decisions across input permutations and after a second rebuild. |
| 3. Conditional reasoning | Small interval analysis, guarded rules and counterexamples | Unknown or inconsistent evidence cannot justify a rewrite. |
| 4. Extraction | Scoped runner, cost trace and budget tests | Finite witnesses, deterministic ties, isolated runs and explicit incomplete outcomes. |
| 5. Evaluation | Compare normalized rules, the prototype and a direct implementation on identical fixtures | Document the simplest design that satisfies each use case, with measured resource costs. |

Run these as independent lab programs under `docs/research_notes/datalog-lab/` before proposing parser changes. Keep the reference simpler than the optimized implementation. For small finite cases, Alloy can check the partition and merge laws. Ephyra can generate input permutations, nested terms and histories. Neither replaces executing the actual engine against the same fixtures.

**Decision after the lab** A useful merge can ship independently. If applications only require inspecting structured values, stop at finite term matching. Add scoped saturation only if users need to discover and query equivalent representations. Keep an optimizer experiment separate so the choice of an internal plan representation never commits the public language to symbolic equality.

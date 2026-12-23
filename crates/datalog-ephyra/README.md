# Property tests of `mentat_datalog`

```
make test-ephyra                                             # about a minute
make ephyra-campaign EPHYRA_SEED=7 EPHYRA_BUDGET_MS=3600000  # an hour
```

[Ephyra](https://github.com/datadog-labs/ephyra) draws random cases, and makes a
failing one as small as it can. The cases run on a real Turso database and on a
plain evaluator in memory (`reference.rs`), which must agree on every answer.

| Property | What it checks |
|---|---|
| `programs_match_the_reference` | rules and queries over fixed facts: recursion, `merge`, sums, paths, `not`, arithmetic, functions of texts, nulls and all types, with and without starting from the caller's values |
| `histories_match_the_reference` | a series of steps on one database: changes, `frozen`, `.store`, new and dropped rules, failing programs, reopening the file, and transactions of several steps. After each step all relations are compared, and at the end every earlier state with `as of` |
| `results_follow_the_reference` | the same, but with several results stored at the start and mostly new facts after that |
| `searches_match_the_reference` | `match` with prefixes, phrases, typing mistakes and scores, after changes, undone ones, reopening, and with `as of` |
| `programs_parse_as_written` | any statement, however spaced, parses as what was written, and so does the text kept for the catalog |
| `no_text_breaks_the_engine` | pieces of programs in any order never cause a panic or a raw database error, and an error leaves nothing behind |

The evaluator also says when a program must be refused, and why. Another reason
is a failure too.

## When one fails

The report ends with the smallest case, as a program to paste, and a line such as
`EPHYRA_REPLAY=5713:12`. Put that before the `make` command to run the same case
again. Failing cases are remembered in `.ephyra/` and tried first next time.

Turn the case into a plain test in `crates/datalog/tests/it/language.rs` before
fixing the bug. `cargo test -p mentat_datalog` then keeps checking it: a plain
`cargo test` at the root doesn't include that crate, nor this one. After changing `gen.rs` or
`Case::valid`, run `cases_and_smaller_ones_make_sense`.

## What the cases contain

Besides rules, changes, `frozen`, `.store` and `as of`:

- **Transactions of several steps**, in a quarter of the steps: committed, rolled
  back, dropped, or a `what_if`, also one inside another. Everything is compared
  inside them too.
- **A watcher** on every relation, in 60% of the cases. After each step it must
  have been told exactly how the rows differ, once.
- **Prepared programs**, in half: each is prepared the first time and kept,
  whatever happens to the rules after that.
- **Existing tables**, in 30% of the cases (`OLD` in `model.rs`): other names and
  types for the columns, `NUMERIC`, `COLLATE NOCASE`, no key, and rows that are there
  twice. What `Db::propose` says about them must be accepted.
- **Times in `as of`**: that of each transaction, without milliseconds, with a `T`,
  long ago, in the future, and a text that isn't one.
- **`merge` on real and text columns**, also in recursion.
- **Ints near the largest and smallest**, in 15%. Where a calculation goes too far,
  the engine may refuse, even if no answer needs that row. An answer it does give
  must be right.

## Not covered

Large ints together with reals, reals that need rounding (all are halves), adding
or changing columns of an existing table while it is open, rules that never end,
and data large enough for speed to matter.

## Why it is a workspace of its own

The main workspace then never builds, locks or fetches Ephyra. `[profile.ephyra]`
here is a release build with debug assertions and overflow checks. The lockfile
started as a copy of the main one, and a test here fails if the two name different
versions of Turso. To bring it up to date, in this folder:

```
cp ../../Cargo.lock . && cargo metadata --format-version 1 > /dev/null
```

The second command adds Ephyra back to it.

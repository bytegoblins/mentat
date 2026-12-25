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
| `programs_match_the_reference` | rules and queries over fixed facts: recursion, `merge`, sums, paths, `not`, arithmetic, functions of texts, nulls and all types, `order by` and `limit`, with and without starting from the caller's values |
| `histories_match_the_reference` | a series of steps on one database: changes, `frozen`, `.store`, new and dropped rules, failing programs, reopening the file, and transactions of several steps, in a third of them through two connections that take turns. After each step all relations are compared, and at the end every earlier state with `as of` |
| `results_follow_the_reference` | the same, but with several results stored at the start, and after that mostly facts that come, go and change |
| `searches_match_the_reference` | `match` with prefixes, phrases, typing mistakes, scores, the best few, equal texts, and where `find_words` finds them, after changes, undone ones, reopening, and with `as of` |
| `shapes_match_the_reference` | `.change` with columns that come, go, and get other names, places, types and keys: today's rows, every earlier state, a stored result and a relation that refers to it, also undone or refused, and after reopening |
| `facts_and_rules_are_two_relations` | a relation with facts and rules gives the same as one with only rules that reads another with the facts: answers, stored results, changes and earlier states, half of the time through two connections |
| `numbers_match_the_reference` | ints and reals that need rounding or are very large: comparing, calculating, sums and `order by` |
| `endless_rules_are_stopped` | rules that calculate either end with the right rows, or are refused after the most rounds |
| `others_may_alter_a_table` | an existing table that is written to, altered, indexed or made anew through the same connection, between queries |
| `rows_may_change_on_the_side` | triggers of others, `ON DELETE CASCADE`, `ON CONFLICT REPLACE` and a second name for a table: stored results are the same as if they weren't stored, in the same call and in the next one |
| `many_rows_match_the_reference` | 12,000 rows and more, so that counts, automatic indexes and following a stored sum matter |
| `spreading_matches_the_loop` | a `min` or `max` that rules only pass on is the same when it is settled in memory (`spread.rs`) and by the loop |
| `two_connections_agree` | two connections that take turns with changes, rules and `.change`, and somebody else who writes with SQL, while both are closed, between their turns or in the middle of a transaction, and may take a trigger away: each answers as a newly opened one |
| `repeated_references_match_the_reference` | `pull` with `boss+` and `person.boss+`, also round in circles, now and in every earlier state |
| `stored_totals_match` | sums, counts, `min` and `max` without groups, stored against not stored, with undone transactions and ints that get too large |
| `constraints_match_the_reference` | constraints that come and go between transactions, with recursion, `not`, sums and given values: a commit succeeds if it breaks none, and changes nothing otherwise. Transactions also have undone and failing parts, questions, SQL and triggers. The reference is written in Rust, and each short check is compared with a full one. `violations` is asked in the middle of transactions too, and every row it shows has to be real. In some cases neither that nor a question happens before the end, since both make indexes that a check needs |
| `constraints_hold_through_many_writes` | the same for one constraint and 20 to 60 small writes, almost all with short checks |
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
- **Dates, times, UUIDs and bytes**, with calculations. Existing tables have them as
  text, as Unix times and as blobs.
- **Times in `as of`**: that of each transaction, without milliseconds, with a `T`,
  long ago, in the future, and a text that isn't one.
- **`merge` on real and text columns**, also in recursion.
- **Ints near the largest and smallest**, in 15%. Where a calculation goes too far,
  the engine may refuse, even if no answer needs that row. An answer it does give
  must be right.

## Not covered

The first three properties leave out what the narrow ones above check on their own:
numbers that need rounding, endless rules, altered tables and many rows. So these are
not mixed with everything else. Another process can't open the file while we have it
open, since Turso locks it.

## Why it is a workspace of its own

The main workspace then never builds, locks or fetches Ephyra. `[profile.ephyra]`
here is a release build with debug assertions and overflow checks. The lockfile
started as a copy of the main one, and a test here fails if the two name different
versions of Turso. To bring it up to date, in this folder:

```
cp ../../Cargo.lock . && cargo metadata --format-version 1 > /dev/null
```

The second command adds Ephyra back to it.

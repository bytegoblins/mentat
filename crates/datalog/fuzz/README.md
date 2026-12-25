# Fuzz targets for `mentat_datalog`

`make fuzz` runs them for a minute each, at the same time and within the limits of
`tools/limit.sh`. For longer: `make fuzz FUZZ_SECONDS=3600`.

| Target | Input | What it checks |
|---|---|---|
| `parse` | Programs and patterns | No panic; a statement that is accepted can be read by itself |
| `values` | Dates, times and UUIDs | No panic; what is accepted can be written and read again |
| `blocks` | Blocks of the index for `match`, valid and broken, and its list of rows | No panic; what goes in comes out |
| `find` | A query on the first line, then a text on each | Each word of a text is found in it; an index finds the same phrases, with the same scores, as looking through the texts |

Each has one kind of input, since what one learns doesn't help with another
([more advice](https://appsec.guide/docs/fuzzing/rust/techniques/writing-harnesses/)).

Whether *answers* are right is for the property tests (`make test-ephyra`).

It needs `cargo-fuzz` and a C++ compiler, but not nightly Rust. A plain `cargo fuzz run` does,
since it asks for the address sanitizer. So give it `--sanitizer none`. The engine has no
`unsafe` code, where that sanitizer would help most.

`make fuzz-coverage` shows which lines the inputs so far have reached, with pages to look at in
`target/fuzz-cov/html`. It needs `rustup component add llvm-tools`. Much of `search.rs` needs a
database, so there it can't be near 100%.

## In CI

Only when somebody starts it: *Actions*, *fuzz*, *Run workflow*, for 1, 5 or 10 minutes. Each run
goes on from the inputs of the last one, unless that is more than a week ago. A failure becomes an
issue, with the input made small and what to type to repeat it. If there is an open issue for it,
nothing happens. Its target stops there, though, and finds nothing else until it is fixed.

## When something fails

An input that fails is kept in `artifacts/`. To run it again, from `crates/datalog`:

    cargo fuzz run --sanitizer none --target-dir ../../target/fuzz parse fuzz/artifacts/parse-…

Then copy it to `regressions/parse/`, fix the mistake, and commit both. From then on `cargo test`
tries it each time, and so does CI on each push, without a fuzzer. Inputs of `blocks` need a test
of their own in `src/search/fuzz.rs`.

## Folders

- `corpus/`: inputs that reached something new, for the next run.
- `known/`: those worth keeping for longer. `make fuzz-keep` adds them.
- `artifacts/`: inputs that failed. Git ignores these three.
- `regressions/`: inputs that failed once, to be tried for ever.
- `seeds/` and the `.dict` files: ours, to start from. `seeds/parse.txt` has a statement or a
  pattern on each line, which become inputs of their own: the parser stops at the first mistake,
  so in a longer one the rest would never be tried. If the language gets something new, add a
  line there.

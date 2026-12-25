#!/bin/sh
# Run from the repository root. Build the isolated test executable once.
mkdir -p target/symbolic-rs
set -eu
base=tools/datalog-alloy/symbolic-rs/Cargo.toml
cargo test --manifest-path "$base" --locked --offline --release --target-dir target/symbolic-rs -j2 --no-run --message-format=json > target/symbolic-rs/artifacts.jsonl
test_bin=$(python3 -c 'import json; print(next(x["executable"] for x in map(json.loads,open("target/symbolic-rs/artifacts.jsonl")) if x.get("executable")))')
for shape in star cycle sparse spread; do
 for form in normalized packed; do
   SHAPE=$shape FORM=$form /usr/bin/time -f '%M KiB' "$test_bin" --ignored --exact lattice::bench::measure --nocapture
 done
done

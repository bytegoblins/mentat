#!/usr/bin/env bash
# Build the browser playground: crates/wasm -> web/pkg (served with web/).
#
#   rustup target add wasm32-unknown-unknown
#   cargo install wasm-bindgen-cli --version 0.2.130   # must match crates/wasm
#   scripts/build-wasm.sh && python3 -m http.server -d web 8000
#
# Function names are stripped (1.8 MB); panic stack traces then show
# function numbers. KEEP_NAMES=1 keeps them, for debugging.
# Optional: binaryen's wasm-opt on PATH shrinks the module further.
set -euo pipefail
cd "$(dirname "$0")/.."

strip=(--remove-name-section)
[[ "${KEEP_NAMES:-}" == 1 ]] && strip=()
cargo build -p mentat_wasm --profile wasm-release --target wasm32-unknown-unknown --target-dir target/wasm
wasm-bindgen --target web --no-typescript "${strip[@]}" --out-dir web/pkg \
  target/wasm/wasm32-unknown-unknown/wasm-release/mentat_wasm.wasm
if command -v wasm-opt >/dev/null; then
  wasm-opt -Os --enable-bulk-memory --enable-nontrapping-float-to-int \
    web/pkg/mentat_wasm_bg.wasm -o web/pkg/mentat_wasm_bg.wasm
fi
ls -l web/pkg/mentat_wasm_bg.wasm

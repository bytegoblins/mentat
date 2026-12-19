#!/usr/bin/env bash
# Build the Pokédex page's data from a Pokédex SQLite database (default:
# examples/sqlite_examples/pokemon.db, which is not in the repository):
#
#   web/pokedex/build-data.sh [path/to/pokemon.db]
#
# Writes web/pokedex/data/{schema,data}.edn (git-ignored): the importer's
# --one-tx output, one transaction, which the page loads in a few seconds.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
db="${1:-$root/examples/sqlite_examples/pokemon.db}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
python3 "$root/scripts/sqlite2mentat.py" "$db" "$tmp" --one-tx
mkdir -p "$here/data"
cp "$tmp/schema.edn" "$here/data/schema.edn"
cp "$tmp"/data/*.edn "$here/data/data.edn"
ls -l "$here/data"

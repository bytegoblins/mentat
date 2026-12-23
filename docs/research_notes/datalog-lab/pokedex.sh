#!/bin/sh
# Load the Pokédex into a new crates/datalog store, then time the lab's queries.
# Usage: pokedex.sh DL SRC_SQLITE OUT_DB   (DL is the built `dl` example)
set -eu
dl=$1 src=$2 db=$3
here=$(dirname "$0")
[ ! -e "$db" ] || { echo "$db exists" >&2; exit 1; }
"$dl" "$db" "$here/pokedex.dl"
# Turso's log must be folded in before another program opens the file.
sqlite3 "$db" "pragma wal_checkpoint(truncate)" "attach 'file:$src?mode=ro' as s" ".read $here/pokedex_load.sql"
printf ':analyze\n' | "$dl" "$db"
for q in q1a:G,P q1b:A,B q1b_plain:A,B q1c:P q2:P q3:N,L; do
    name=${q%%:*} vars=${q#*:}
    # Three runs in one session; the smallest is the one to quote.
    printf ':time\n%s\n%s\n%s\n' "?- $name($vars)." "?- $name($vars)." "?- $name($vars)." |
        "$dl" "$db" > "$db.$name.txt"
    printf '%-10s %6s rows  %s ms\n' "$name" "$(grep -m1 -oE '^\([0-9]+' "$db.$name.txt" | tr -d '(')" \
        "$(grep -oE '^[0-9.]+ ms' "$db.$name.txt" | sort -n | head -1 | cut -d' ' -f1)"
done

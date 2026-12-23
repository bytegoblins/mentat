#!/bin/sh
# Time recursion in crates/datalog on the lab's graphs.
# Usage: graph.sh DL OUT_DB   (DL is the built `dl` example)
set -eu
dl=$1 db=$2
here=$(dirname "$0")
[ ! -e "$db" ] || { echo "$db exists" >&2; exit 1; }
python3 "$here/gen_graph.py" "$db.src"
"$dl" "$db" "$here/graph.dl"
sqlite3 "$db" "pragma wal_checkpoint(truncate)" "attach '$db.src' as s" \
    "insert into chain(x, y) select x, y from s.chain; insert into edge(x, y, w) select x, y, w from s.edge"
printf ':analyze\n' | "$dl" "$db"
run() {
    printf ':time\n%s\n' "$2" | timeout 60 "$dl" "$db" > "$db.out" 2>&1 || echo "stopped"
    printf '%-34s %8s rows  %10s\n' "$1" \
        "$(grep -oE '^\([0-9]+' "$db.out" | tr -d '(')" "$(grep -oE '^[0-9.]+ ms' "$db.out")"
    grep '^error' "$db.out" || true
}
run "closure, left to right" "?- left(X, Y)."
run "closure, right to left" "?- right(X, Y)."
run "closure of 120, both halves" "?- both(X, Y)."
run "one start, left to right" "?- left(1, Y)."
run "one start, right to left" "?- right(1, Y)."
run "one end, left to right" "?- left(X, 1000)."
run "one end, right to left" "?- right(X, 1000)."
run "one start, both halves" "?- both(1, Y)."
run "reached from node 1, right to left" "?- reach_r(1, X)."
run "distances, right to left" "?- dist_r(1, X, D)."
run "label of one node" "?- comp(5, L)."
run "reached from node 1" "?- reach(1, X)."
run "distances from node 1" "?- dist(1, X, D)."
cp "$db.out" "$db.dist"
run "components" "?- comp(X, L)."
cp "$db.out" "$db.comp"
awk '/^X = /{gsub(/[XDL=, ]+/," "); n++; s+=$2} END{print "dist:", n, "nodes, sum", s}' "$db.dist"
awk '/^X = /{gsub(/[XDL=, ]+/," "); s+=$2; l[$2]=1} END{print "components:", length(l), "sum", s}' "$db.comp"

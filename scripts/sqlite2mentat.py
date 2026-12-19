#!/usr/bin/env python3
# Copyright 2026 the Mentat authors
#
# Licensed under the Apache License, Version 2.0 (the "License"); you may not use
# this file except in compliance with the License. You may obtain a copy of the
# License at http://www.apache.org/licenses/LICENSE-2.0
# Unless required by applicable law or agreed to in writing, software distributed
# under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
# CONDITIONS OF ANY KIND, either express or implied. See the License for the
# specific language governing permissions and limitations under the License.

"""Convert a SQLite database into a mentat schema and EDN transactions.

Usage: sqlite2mentat.py DB OUT_DIR [--chunk N] [--one-tx] [--keep-join-tables]
                                   [--no-instants] [--tables T1,T2,...]

Writes OUT_DIR/schema.edn, OUT_DIR/data/*.edn (one transaction per file) and
OUT_DIR/load.script, which the CLI runs from OUT_DIR:

    cd OUT_DIR && mentat_cli -d my.db -f load.script

The database is opened read-only. The mapping:

- Each table is an attribute namespace (`InvoiceLine` -> `:invoice-line/…`),
  each column an attribute (`BillingCity` -> `:invoice/billing-city`). Every
  attribute's `:db/doc` names its source column.
- Value types come from the stored values (SQLite is dynamically typed), with
  the declared type as a hint: integers -> long (boolean if all 0/1 and
  declared BOOL…, constrained by CHECK (x IN (0, 1)), or named is_/has_), any real -> double, text -> string (instant if declared DATE/TIME
  and every value parses), blob -> bytes. A column mixing text and numbers
  becomes a string. NULLs are left out: an entity just lacks the attribute.
- A single-column primary key becomes `:db.unique/identity` (named `…/id`
  when the column is `Id` or `<Table>Id`). Tables without one get a synthetic
  `:<table>/row-id` from the rowid. Single-column UNIQUE columns, and columns
  a foreign key points at, become `:db.unique/value`.
- A single-column foreign key becomes a ref, named without its `Id` suffix
  (`Track.AlbumId` -> `:track/album`). Refs are asserted after all entities
  exist, with lookup refs, so cycles and self-references work. A key that
  points at a missing row is skipped and counted. With --one-tx, everything
  is one transaction and rows are named by tempids instead (`"track:5"`),
  which loads several times faster.
- A pure join table (a two-column composite primary key, both columns foreign
  keys) becomes a cardinality-many ref on the first key's table
  (`PlaylistTrack` -> `:playlist/track`) unless --keep-join-tables.
- Composite foreign keys stay plain columns (with a warning).
"""

import argparse
import datetime as dt
import os
import re
import sqlite3
import sys
from collections import Counter, defaultdict

# ---------------------------------------------------------------- names


def kebab(name):
    """`InvoiceLine` -> `invoice-line`, `billing_city` -> `billing-city`."""
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1-\2", name)
    s = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1-\2", s)
    s = re.sub(r"[^A-Za-z0-9]+", "-", s).strip("-").lower()
    if not s:
        s = "x"
    if not s[0].isalpha():
        s = "x-" + s
    return s


def qident(name):
    return '"' + name.replace('"', '""') + '"'


# ---------------------------------------------------------------- EDN values


def edn_str(s):
    return '"' + (
        s.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    ) + '"'


def edn_double(x):
    r = repr(float(x))
    if r in ("inf", "-inf", "nan"):
        return None
    return r


def parse_instant(v):
    """A SQLite date/time text value -> aware UTC datetime, or None."""
    if not isinstance(v, str):
        return None
    s = v.strip()
    if not re.match(r"^\d{4}-\d{2}-\d{2}", s):
        return None
    try:
        t = dt.datetime.fromisoformat(s.replace("Z", "+00:00"))
    except ValueError:
        return None
    if t.tzinfo is None:
        t = t.replace(tzinfo=dt.timezone.utc)  # SQLite's own convention: UTC
    t = t.astimezone(dt.timezone.utc)
    if not (1 <= t.year <= 9999):
        return None
    return t


def edn_instant(t):
    return '#inst "' + t.strftime("%Y-%m-%dT%H:%M:%S.%fZ") + '"'


# ---------------------------------------------------------------- schema reading


class Column:
    def __init__(self, table, name, decl, pk):
        self.table, self.name, self.decl, self.pk = table, name, (decl or "").upper(), pk
        self.attr = None  # keyword name, without the namespace
        self.vtype = None  # mentat value type
        self.unique = None  # None | "identity" | "value"
        self.ref = None  # (target Table, target Column) for a foreign key
        self.convert = None  # stored value -> EDN text (None to omit)


class Table:
    def __init__(self, name, without_rowid):
        self.name, self.without_rowid = name, without_rowid
        self.ns = kebab(name)
        if self.ns == "db" or self.ns.startswith("db-"):
            self.ns = "t-" + self.ns  # :db/… is mentat's own namespace
        self.columns = []
        self.fks = []  # (from columns, target table name, target columns)
        self.unique_cols = set()
        self.key = None  # the identity Column, or "row-id"
        self.join = None  # (left Column, right Column) for a join table

    def col(self, name):
        for c in self.columns:
            if c.name == name:
                return c
        return None


def read_tables(conn, only):
    tables = {}
    try:  # SQLite 3.37+: the internal tables of FTS, R*Tree and other virtual tables
        shadow = {r[1] for r in conn.execute("PRAGMA table_list") if r[2] == "shadow"}
    except sqlite3.Error:
        shadow = set()
    rows = conn.execute(
        "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
    ).fetchall()
    for name, sql in rows:
        if only and name not in only:
            continue
        if name in shadow:
            continue
        if sql and re.match(r"(?is)\s*CREATE\s+VIRTUAL\s+TABLE", sql):
            warn(f"{name}: virtual table, skipped")
            continue
        t = Table(name, bool(sql and re.search(r"(?i)WITHOUT\s+ROWID\s*;?\s*$", sql)))
        t.sql = sql or ""
        for _cid, cname, decl, _nn, _dflt, pk in conn.execute(f"PRAGMA table_info({qident(name)})"):
            t.columns.append(Column(t, cname, decl, pk))
        fk_groups = defaultdict(list)
        for fid, seq, target, frm, to, *_ in conn.execute(f"PRAGMA foreign_key_list({qident(name)})"):
            fk_groups[fid].append((seq, target, frm, to))
        for parts in fk_groups.values():
            parts.sort()
            t.fks.append(([p[2] for p in parts], parts[0][1], [p[3] for p in parts]))
        for _seq, iname, unique, *_ in conn.execute(f"PRAGMA index_list({qident(name)})"):
            if unique:
                cols = [r[2] for r in conn.execute(f"PRAGMA index_info({qident(iname)})")]
                if len(cols) == 1:
                    t.unique_cols.add(cols[0])
        tables[name] = t
    return tables


# ---------------------------------------------------------------- type inference

DATEISH = re.compile(r"DATE|TIME")


def looks_boolean(col):
    """An integer column meant as a flag: declared BOOL…, constrained to
    CHECK (col IN (0, 1)), or named is_… / has_…. (STRICT tables can't
    declare BOOLEAN.) The caller still checks that every value is 0 or 1."""
    if "BOOL" in col.decl:
        return True
    if re.match(r"(?i)(is|has)_", col.name):
        return True
    name = re.escape(col.name)
    check = rf'(?i)CHECK\s*\(\s*["`\[]?{name}["`\]]?\s+IN\s*\(\s*0\s*,\s*1\s*\)\s*\)'
    return bool(re.search(check, col.table.sql))


def infer(conn, col):
    """Pick the value type and converter from the stored values."""
    t = qident(col.table.name)
    c = qident(col.name)
    kinds = dict(conn.execute(f"SELECT typeof({c}), count(*) FROM {t} WHERE {c} IS NOT NULL GROUP BY 1"))
    decl = col.decl
    if not kinds:
        # No values: use the declared affinity.
        if "INT" in decl:
            kinds = {"integer": 0}
        elif any(k in decl for k in ("REAL", "FLOA", "DOUB")):
            kinds = {"real": 0}
        elif "BLOB" in decl:
            kinds = {"blob": 0}
        else:
            kinds = {"text": 0}
    ks = set(kinds)
    if ks == {"integer"}:
        if looks_boolean(col):
            vals = {r[0] for r in conn.execute(f"SELECT DISTINCT {c} FROM {t} WHERE {c} IS NOT NULL")}
            if vals <= {0, 1}:
                return "boolean", lambda v: "true" if v else "false"
        return "long", lambda v: str(int(v))
    if ks <= {"integer", "real"}:
        return "double", edn_double
    if ks == {"blob"}:
        return "bytes", lambda v: ("#bytes " + bytes(v).hex()) if len(v) else None
    if ks == {"text"} and DATEISH.search(decl) and not ARGS.no_instants:
        bad = 0
        for (v,) in conn.execute(f"SELECT {c} FROM {t} WHERE {c} IS NOT NULL"):
            if parse_instant(v) is None:
                bad += 1
                break
        if not bad:
            return "instant", lambda v: edn_instant(parse_instant(v))
    if ks != {"text"}:
        warn(f"{col.table.name}.{col.name}: mixed {sorted(ks)} values, stored as strings")

    def as_text(v):
        if isinstance(v, bytes):
            v = v.decode("utf-8", "replace")
        return edn_str(str(v))

    return "string", as_text


# ---------------------------------------------------------------- the plan


def plan(conn, tables):
    # Foreign keys: single-column ones become refs.
    for t in tables.values():
        for frm, target, to in t.fks:
            if target not in tables:
                warn(f"{t.name}: foreign key to {target}, which isn't imported; kept as a plain column")
                continue
            tt = tables[target]
            to_cols = to if to and to[0] is not None else [c.name for c in tt.columns if c.pk]
            if len(frm) != 1 or len(to_cols) != 1:
                warn(f"{t.name}: composite foreign key {frm} -> {target}{to_cols}; kept as plain columns")
                continue
            src, dst = t.col(frm[0]), tt.col(to_cols[0])
            if src is None or dst is None:
                continue
            target_pk = [c for c in tt.columns if c.pk]
            if not (target_pk == [dst] or dst.name in tt.unique_cols):
                # SQLite doesn't check this unless foreign_keys is on.
                n, d = conn.execute(
                    f"SELECT count({qident(dst.name)}), count(DISTINCT {qident(dst.name)}) FROM {qident(tt.name)}"
                ).fetchone()
                if n != d:
                    warn(f"{t.name}.{frm[0]}: foreign key to {target}.{dst.name}, which has duplicate values; "
                         "kept as a plain column")
                    continue
            src.ref = (tt, dst)

    # Join tables: they don't get a namespace of their own.
    for t in tables.values():
        pk = [c for c in t.columns if c.pk]
        if (
            not ARGS.keep_join_tables
            and len(t.columns) == 2
            and len(pk) == 2
            and all(c.ref for c in t.columns)
        ):
            ordered = sorted(pk, key=lambda c: c.pk)
            t.join = tuple(ordered)

    # Keys: a single-column primary key is the identity; else a row-id.
    for t in tables.values():
        if t.join:
            continue
        pk = [c for c in t.columns if c.pk]
        if len(pk) == 1:
            t.key = pk[0]
            pk[0].unique = "identity"
        elif t.without_rowid:
            warn(f"{t.name}: WITHOUT ROWID with a composite key; its rows get no identity attribute "
                 "and can't be referenced")
            t.key = None
        else:
            t.key = "row-id"
            if pk:
                warn(f"{t.name}: composite primary key {[c.name for c in pk]}; identified by :{t.ns}/row-id")
        for c in t.columns:
            if c.unique is None and c.name in t.unique_cols:
                c.unique = "value"

    # A ref's target column must be unique, for lookup refs.
    for t in tables.values():
        for c in t.columns:
            if c.ref and c.ref[1].unique is None:
                c.ref[1].unique = "value"

    # Names and types.
    for t in tables.values():
        if t.join:
            continue
        used = {"row-id"} if t.key == "row-id" else set()
        for c in t.columns:
            base = kebab(c.name)
            if c is t.key and base in ("id", t.ns + "-id"):
                base = "id"
            if c.ref:
                stripped = re.sub(r"-?id$", "", base) or base
                if stripped and stripped not in (kebab(x.name) for x in t.columns):
                    base = stripped
            name, n = base, 2
            while name in used:
                name, n = f"{base}-{n}", n + 1
            used.add(name)
            c.attr = name
        for c in t.columns:
            if c.ref:
                c.vtype = "ref"
            else:
                c.vtype, c.convert = infer(conn, c)
        # Refs convert through their target column's converter.
    for t in tables.values():
        for c in t.columns:
            if c.ref:
                c.convert = c.ref[1].convert

    # Join tables: a many ref on the left table, named after the right one.
    for t in tables.values():
        if not t.join:
            continue
        left, right = t.join
        lt, rt = left.ref[0], right.ref[0]
        if lt.key is None or rt.key is None:
            warn(f"{t.name}: join table between tables without identities; skipped")
            t.join = "skip"
            continue
        taken = {c.attr for c in lt.columns} | {"row-id"}
        name, n = rt.ns, 2
        while name in taken:
            name, n = f"{rt.ns}-{n}", n + 1
        t.join_attr = (lt, name)
        lt.columns_extra = getattr(lt, "columns_extra", []) + [(name, t)]


def kw(ns, name):
    return f":{ns}/{name}"


def key_attr(t):
    return kw(t.ns, "row-id") if t.key == "row-id" else kw(t.ns, t.key.attr)


def schema_edn(tables):
    out = ["["]
    for t in tables.values():
        if t.join:
            continue
        if t.key == "row-id":
            out.append(attr_edn(kw(t.ns, "row-id"), "long", "one", "identity", f"rowid of {t.name}"))
        for c in t.columns:
            out.append(attr_edn(kw(t.ns, c.attr), c.vtype, "one", c.unique, f"{t.name}.{c.name}"))
        for name, jt in getattr(t, "columns_extra", []):
            out.append(attr_edn(kw(t.ns, name), "ref", "many", None, f"join table {jt.name}"))
    out.append("]")
    return "\n".join(out) + "\n"


def attr_edn(ident, vtype, card, unique, doc):
    parts = [f"{{:db/ident {ident}", f":db/valueType :db.type/{vtype}", f":db/cardinality :db.cardinality/{card}"]
    if unique:
        parts.append(f":db/unique :db.unique/{unique} :db/index true")
    parts.append(f":db/doc {edn_str(doc)}")
    return " " + "\n  ".join(parts) + "}"


# ---------------------------------------------------------------- data


def key_select(t):
    return "rowid" if t.key == "row-id" else qident(t.key.name)


def key_edn(t, v):
    if t.key == "row-id":
        return str(int(v))
    return t.key.convert(v)


def tempid(t, key):
    """--one-tx: the tempid of the row whose key (as EDN text) is `key`."""
    return edn_str(f"{t.ns}:{key}")


def entity_txs(conn, t):
    if t.join or t.key is None and not t.columns:
        return
    cols = [c for c in t.columns if not c.ref]
    sel = ", ".join([key_select(t) if t.key is not None else "NULL"] + [qident(c.name) for c in cols])
    for row in conn.execute(f"SELECT {sel} FROM {qident(t.name)}"):
        parts = []
        if ARGS.one_tx and t.key is not None and row[0] is not None:
            parts.append(f":db/id {tempid(t, key_edn(t, row[0]))}")
        if t.key == "row-id":
            parts.append(f"{key_attr(t)} {int(row[0])}")
        for c, v in zip(cols, row[1:]):
            if v is None:
                continue
            e = c.convert(v)
            if e is None:
                STATS["unrepresentable values"] += 1
                continue
            parts.append(f"{kw(t.ns, c.attr)} {e}")
        if not parts:
            continue
        yield "{" + " ".join(parts) + "}"


def lookup(t, edn_value):
    if ARGS.one_tx:
        return tempid(t, edn_value)
    return f"(lookup-ref {key_attr(t)} {edn_value})"


def target_keys(conn, tables):
    """For each referenced (table, column): its values (as EDN text), each
    mapped to how a ref names that row: a lookup ref, or with --one-tx the
    row's tempid."""
    keys = {}
    for t in tables.values():
        for c in t.columns:
            if c.ref:
                tt, dst = c.ref
                k = (tt.name, dst.name)
                if k in keys:
                    continue
                if not ARGS.one_tx:
                    keys[k] = {
                        dst.convert(v): f"(lookup-ref {kw(tt.ns, dst.attr)} {dst.convert(v)})"
                        for (v,) in conn.execute(
                            f"SELECT {qident(dst.name)} FROM {qident(tt.name)} WHERE {qident(dst.name)} IS NOT NULL"
                        )
                    }
                elif tt.key is not None:
                    keys[k] = {
                        dst.convert(v): tempid(tt, key_edn(tt, key))
                        for key, v in conn.execute(
                            f"SELECT {key_select(tt)}, {qident(dst.name)} FROM {qident(tt.name)} "
                            f"WHERE {qident(dst.name)} IS NOT NULL AND {key_select(tt)} IS NOT NULL"
                        )
                    }
                else:
                    keys[k] = {}
    return keys


def ref_txs(conn, t, present):
    if t.join == "skip":
        return
    if t.join:
        left, right = t.join
        lt, name = t.join_attr
        rt = right.ref[0]
        lk, rk = present[(lt.name, left.ref[1].name)], present[(rt.name, right.ref[1].name)]
        for a, b in conn.execute(f"SELECT {qident(left.name)}, {qident(right.name)} FROM {qident(t.name)}"):
            if a is None or b is None:
                continue
            ea, eb = left.convert(a), right.convert(b)
            if ea not in lk or eb not in rk:
                STATS["dangling foreign keys"] += 1
                continue
            yield f"[:db/add {lk[ea]} {kw(lt.ns, name)} {rk[eb]}]"
        return
    refs = [c for c in t.columns if c.ref]
    if not refs or t.key is None:
        if refs:
            warn(f"{t.name}: refs on a table without identity; skipped")
        return
    sel = ", ".join([key_select(t)] + [qident(c.name) for c in refs])
    for row in conn.execute(f"SELECT {sel} FROM {qident(t.name)}"):
        if row[0] is None:  # a NULL primary key (SQLite allows it): no identity to look up
            STATS["refs from rows with a NULL key"] += sum(v is not None for v in row[1:])
            continue
        me = lookup(t, key_edn(t, row[0]))
        for c, v in zip(refs, row[1:]):
            if v is None:
                continue
            tt, dst = c.ref
            ev = c.convert(v)
            if ev not in present[(tt.name, dst.name)]:
                STATS["dangling foreign keys"] += 1
                continue
            yield f"[:db/add {me} {kw(t.ns, c.attr)} {present[(tt.name, dst.name)][ev]}]"


# ---------------------------------------------------------------- main

STATS = Counter()
ARGS = None


def warn(msg):
    print(f"warning: {msg}", file=sys.stderr)


def write_chunks(out_dir, prefix, items, chunk, files):
    buf, n = [], 0

    def flush():
        nonlocal buf, n
        if buf:
            n += 1
            name = f"data/{len(files) + 1:04d}-{prefix}-{n}.edn"
            with open(os.path.join(out_dir, name), "w", encoding="utf-8") as f:
                f.write("[\n" + "\n".join(buf) + "\n]\n")
            files.append(name)
            buf = []

    count = 0
    for item in items:
        buf.append(item)
        count += 1
        if len(buf) >= chunk:
            flush()
    flush()
    return count


def main(argv=None):
    global ARGS
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("db")
    p.add_argument("out_dir")
    p.add_argument("--chunk", type=int, default=2000, help="entities or ref assertions per transaction")
    p.add_argument("--keep-join-tables", action="store_true", help="import join tables as entities")
    p.add_argument("--no-instants", action="store_true", help="keep DATE/TIME columns as strings")
    p.add_argument("--tables", help="comma-separated tables to import (default: all)")
    p.add_argument("--one-tx", action="store_true",
                   help="all data in one transaction, rows named by tempids (much faster to load; "
                        "needs the memory for it)")
    ARGS = p.parse_args(argv)
    STATS.clear()

    conn = sqlite3.connect(f"file:{ARGS.db}?mode=ro", uri=True)
    conn.text_factory = lambda b: b.decode("utf-8", "replace")  # bad UTF-8 shouldn't stop an import
    only = set(ARGS.tables.split(",")) if ARGS.tables else None
    tables = read_tables(conn, only)
    if not tables:
        print("no tables to import", file=sys.stderr)
        return 1
    plan(conn, tables)

    os.makedirs(os.path.join(ARGS.out_dir, "data"), exist_ok=True)
    with open(os.path.join(ARGS.out_dir, "schema.edn"), "w", encoding="utf-8") as f:
        f.write(schema_edn(tables))
    files = []
    counts = {}
    present = target_keys(conn, tables)
    if ARGS.one_tx:
        # Tempids only resolve within a transaction, so everything goes in one.
        ents = []
        for t in tables.values():
            rows = list(entity_txs(conn, t))
            counts[t.name] = len(rows)
            ents += rows
        ref_items = [r for t in tables.values() for r in ref_txs(conn, t, present)]
        refs = len(ref_items)
        write_chunks(ARGS.out_dir, "all", ents + ref_items, len(ents) + refs + 1, files)
    else:
        for t in tables.values():
            counts[t.name] = write_chunks(ARGS.out_dir, t.ns, entity_txs(conn, t), ARGS.chunk, files)
        refs = 0
        for t in tables.values():
            refs += write_chunks(ARGS.out_dir, t.ns + "-refs", ref_txs(conn, t, present), ARGS.chunk, files)
    with open(os.path.join(ARGS.out_dir, "load.script"), "w", encoding="utf-8") as f:
        f.write(".i schema.edn\n")
        for name in files:
            f.write(f".i {name}\n")

    for t in tables.values():
        if t.join == "skip":
            continue
        if t.join:
            print(f"{t.name}: join table -> {kw(t.join_attr[0].ns, t.join_attr[1])} (many)", file=sys.stderr)
        else:
            print(f"{t.name} -> :{t.ns}/*: {counts[t.name]} entities", file=sys.stderr)
    print(f"{refs} ref assertions, {len(files)} data transactions", file=sys.stderr)
    for k, v in STATS.items():
        print(f"skipped {v} {k}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())

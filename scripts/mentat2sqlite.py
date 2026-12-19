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

"""Export a mentat store as an ordinary relational SQLite database.

Usage: mentat2sqlite.py STORE OUT.sqlite

STORE is a mentat store file (Turso or the SQLite backend), opened read-only.
OUT.sqlite is created (it must not exist). The reverse of sqlite2mentat.py:

- Each attribute namespace is a table (`:person/name` -> `person.name`,
  `:invoice-line/…` -> `invoice_line`), keyed by `id`, the entity id. An
  entity has a row in every table it has an attribute in.
- Cardinality-one attributes are columns; cardinality-many ones are side
  tables `<table>_<attribute>(<table>_id, value)`.
- A ref whose targets all live in one table is a foreign key to it. A ref to
  enum entities (ones with only a `:db/ident`) and keyword values are stored
  as the keyword's text without the colon (`colour/teal`).
- Instants are ISO 8601 text in UTC (`2026-08-16T03:12:00Z`), which SQLite's
  date functions read; uuids are text; booleans 0/1.
- `transactions(id, instant)` lists the transactions, and `history(tx, e,
  attribute, value, added)` every assertion and retraction of the user's
  attributes, so the past survives. `_attributes` documents the mapping.
- Only current values go into the namespace tables. Attributes on
  transactions (such as an audit note) land in their namespace's table under
  the transaction's id.
"""

import datetime as dt
import os
import re
import sqlite3
import sys
import uuid as uuidlib
from collections import defaultdict

TAG_REF, TAG_BOOL, TAG_INSTANT, TAG_NUM, TAG_STRING, TAG_UUID, TAG_KEYWORD, TAG_BYTES = 0, 1, 4, 5, 10, 11, 13, 15


def sql_name(s):
    s = re.sub(r"[^A-Za-z0-9_]+", "_", s).strip("_").lower() or "x"
    return s if not s[0].isdigit() else "x_" + s


def q(name):
    return '"' + name.replace('"', '""') + '"'


def instant_text(micros):
    t = dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc) + dt.timedelta(microseconds=micros)
    if t.microsecond:
        return t.strftime("%Y-%m-%dT%H:%M:%S.%fZ")
    return t.strftime("%Y-%m-%dT%H:%M:%SZ")


def main(argv):
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    store, out = argv
    if os.path.exists(out):
        print(f"{out} exists; not overwriting", file=sys.stderr)
        return 1
    src = sqlite3.connect(f"file:{store}?mode=ro", uri=True)
    src.text_factory = lambda b: b.decode("utf-8", "replace")

    idents = {e: v for e, v in src.execute("SELECT e, v FROM idents WHERE a = (SELECT e FROM idents WHERE v = ':db/ident')")}
    by_ident = {v: e for e, v in idents.items()}
    fulltext = dict(src.execute("SELECT rowid, text FROM fulltext_values"))

    def decode(v, tag, ft):
        if ft:
            return fulltext.get(v)
        if tag == TAG_BOOL:
            return 1 if v else 0
        if tag == TAG_INSTANT:
            return instant_text(v)
        if tag == TAG_UUID:
            return str(uuidlib.UUID(bytes=bytes(v)))
        if tag == TAG_KEYWORD:
            return v[1:] if isinstance(v, str) and v.startswith(":") else v
        return v

    # The user's attributes: everything outside mentat's own :db… namespaces.
    def attr_prop(a, prop):
        r = src.execute("SELECT v FROM datoms WHERE e = ? AND a = ?", (a, by_ident[prop])).fetchone()
        return r[0] if r else None

    attrs = {}
    for e, kw in idents.items():
        if "/" not in kw:
            continue
        ns, name = kw[1:].split("/", 1)
        if ns == "db" or ns.startswith("db."):
            continue
        vt = attr_prop(e, ":db/valueType")
        if vt is None:
            continue  # an enum value, not an attribute
        attrs[e] = dict(kw=kw, ns=ns, name=name, vtype=idents[vt].split("/")[1],
                        many=idents.get(attr_prop(e, ":db/cardinality")) == ":db.cardinality/many",
                        unique=attr_prop(e, ":db/unique") is not None,
                        doc=attr_prop(e, ":db/doc"))

    datoms = defaultdict(list)  # a -> [(e, value)]
    members = defaultdict(set)  # ns -> entities
    for e, a, v, tag, ft in src.execute("SELECT e, a, v, value_type_tag, index_fulltext FROM datoms"):
        if a in attrs:
            datoms[a].append((e, v, tag, ft))
            members[attrs[a]["ns"]].add(e)
    user_entities = set().union(*members.values()) if members else set()

    # Where each ref points: a table, or enum idents.
    for a, info in attrs.items():
        if info["vtype"] != "ref":
            continue
        targets = {v for _e, v, _t, _f in datoms[a]}
        if targets and all(t in idents and t not in user_entities for t in targets):
            info["enum"] = True
            continue
        homes = None
        for t in targets:
            h = {ns for ns, es in members.items() if t in es}
            homes = h if homes is None else homes & h
        info["target"] = sorted(homes)[0] if homes else None

    dst = sqlite3.connect(out)
    tables = {ns: sql_name(ns) for ns in members}
    col_names = {}
    ddl = []
    for ns in sorted(members):
        cols = ['"id" INTEGER PRIMARY KEY']
        used = {"id"}
        for a, info in sorted(attrs.items(), key=lambda x: x[1]["name"]):
            if info["ns"] != ns or info["many"]:
                continue
            c = sql_name(info["name"])
            while c in used:
                c += "_"
            used.add(c)
            col_names[a] = c
            cols.append(f"{q(c)} {column_type(info, tables)}")
        ddl.append(f"CREATE TABLE {q(tables[ns])} (\n  " + ",\n  ".join(cols) + "\n)")
    for a, info in sorted(attrs.items(), key=lambda x: x[1]["kw"]):
        if info["many"] and info["ns"] in tables:
            t = tables[info["ns"]]
            name = f"{t}_{sql_name(info['name'])}"
            col_names[a] = name
            ddl.append(f"CREATE TABLE {q(name)} (\n  {q(t + '_id')} INTEGER NOT NULL REFERENCES {q(t)}(id),\n"
                       f"  \"value\" {column_type(info, tables, unique=False)},\n"
                       f"  PRIMARY KEY ({q(t + '_id')}, \"value\")\n)")
    ddl.append('CREATE TABLE "transactions" ("id" INTEGER PRIMARY KEY, "instant" TEXT)')
    ddl.append('CREATE TABLE "history" ("tx" INTEGER NOT NULL, "e" INTEGER NOT NULL, "attribute" TEXT NOT NULL, '
               '"value", "added" INTEGER NOT NULL)')
    ddl.append('CREATE TABLE "_attributes" ("attribute" TEXT PRIMARY KEY, "table_name" TEXT, "column_name" TEXT, '
               '"value_type" TEXT, "cardinality" TEXT, "is_unique" INTEGER, "doc" TEXT)')
    for s in ddl:
        dst.execute(s)

    def value_of(info, v, tag, ft):
        if info["vtype"] == "ref" and info.get("enum"):
            kw = idents.get(v)
            return kw[1:] if kw else v
        return decode(v, tag, ft)

    for ns in sorted(members):
        rows = {e: {} for e in members[ns]}
        for a, info in attrs.items():
            if info["ns"] != ns or info["many"]:
                continue
            for e, v, tag, ft in datoms[a]:
                rows[e][col_names[a]] = value_of(info, v, tag, ft)
        for e in sorted(rows):
            cols = ["id"] + list(rows[e])
            dst.execute(f"INSERT INTO {q(tables[ns])} ({', '.join(q(c) for c in cols)}) "
                        f"VALUES ({', '.join('?' * len(cols))})", [e] + list(rows[e].values()))
    for a, info in attrs.items():
        if info["many"] and info["ns"] in tables:
            dst.executemany(f"INSERT INTO {q(col_names[a])} VALUES (?, ?)",
                            [(e, value_of(info, v, tag, ft)) for e, v, tag, ft in datoms[a]])

    tx_instant = by_ident[":db/txInstant"]
    dst.executemany('INSERT INTO "transactions" VALUES (?, ?)',
                    [(e, instant_text(v)) for e, v in src.execute("SELECT e, v FROM datoms WHERE a = ?", (tx_instant,))])
    hist = []
    for e, a, v, tag, tx, added in src.execute("SELECT e, a, v, value_type_tag, tx, added FROM transactions ORDER BY tx, e"):
        if a in attrs:
            info = attrs[a]
            # The log keeps fulltext values by rowid, like datoms.
            ft = tag == TAG_STRING and isinstance(v, int)
            hist.append((tx, e, info["kw"][1:], value_of(info, v, tag, ft), 1 if added else 0))
    dst.executemany('INSERT INTO "history" VALUES (?, ?, ?, ?, ?)', hist)
    dst.executemany('INSERT INTO "_attributes" VALUES (?, ?, ?, ?, ?, ?, ?)', [
        (i["kw"][1:], tables.get(i["ns"]), col_names.get(a), "keyword (enum ref)" if i.get("enum") else i["vtype"],
         "many" if i["many"] else "one", int(i["unique"]), i["doc"])
        for a, i in sorted(attrs.items(), key=lambda x: x[1]["kw"])])
    dst.commit()
    dst.close()
    print(f"{out}: {len(members)} tables, {sum(len(m) for m in members.values())} rows, {len(hist)} history rows",
          file=sys.stderr)
    return 0


def column_type(info, tables, unique=True):
    vt = info["vtype"]
    if vt == "ref":
        if info.get("enum"):
            t = "TEXT"
        elif info.get("target"):
            t = f"INTEGER REFERENCES {q(tables[info['target']])}(id)"
        else:
            t = "INTEGER"
    else:
        t = {"long": "INTEGER", "double": "REAL", "boolean": "INTEGER", "instant": "TEXT", "string": "TEXT",
             "keyword": "TEXT", "uuid": "TEXT", "bytes": "BLOB"}.get(vt, "")
    if unique and info["unique"]:
        t += " UNIQUE"
    return t


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

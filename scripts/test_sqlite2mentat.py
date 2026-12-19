#!/usr/bin/env python3
"""Tests for sqlite2mentat.py: python3 scripts/test_sqlite2mentat.py

The end-to-end test loads the output with the CLI. It uses $MENTAT_CLI, else
target/{release,debug}/mentat_cli, and is skipped if neither exists.
"""

import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True  # no __pycache__ in the tree
import sqlite2mentat  # noqa: E402

ROOT = os.path.dirname(HERE)

FIXTURE = r"""
CREATE TABLE Person (
  PersonId INTEGER PRIMARY KEY, Name TEXT NOT NULL, Email TEXT UNIQUE,
  Born DATETIME, Active BOOLEAN, Score REAL, Photo BLOB, Notes TEXT,
  Mentor INTEGER REFERENCES Person(PersonId));
CREATE TABLE Team (Code TEXT PRIMARY KEY, Label TEXT);
CREATE TABLE Membership (
  PersonId INTEGER REFERENCES Person(PersonId),
  TeamCode TEXT REFERENCES Team(Code),
  PRIMARY KEY (PersonId, TeamCode));
CREATE TABLE Score (Who INTEGER REFERENCES Person(PersonId), Round INTEGER, Points,
  PRIMARY KEY (Who, Round));
CREATE TABLE Log (Line TEXT, At DATE, Ref TEXT REFERENCES Person(Email));
CREATE TABLE db (Thing TEXT);
INSERT INTO Person VALUES
  (1, 'Ada "the first"', 'ada@x', '1815-12-10', 1, 9.5, X'00ff', 'line1
line2\back	tab', NULL),
  (2, 'Grace', 'grace@x', '1906-12-09 08:30:00', 0, 7, NULL, 'naïve — ünïcode', 1),
  (3, 'Linus', NULL, NULL, NULL, NULL, X'', NULL, 2);
INSERT INTO Team VALUES ('core', 'Core'), ('docs', 'Docs');
INSERT INTO Membership VALUES (1, 'core'), (2, 'core'), (2, 'docs'), (9, 'docs');
INSERT INTO Score VALUES (1, 1, 10), (1, 2, 'n/a'), (2, 1, 3.5);
INSERT INTO Log VALUES ('hello', 'yesterday', 'ada@x'), ('bye', '2020-01-01', 'nobody@x');
INSERT INTO db VALUES ('x');
CREATE TABLE Flags (id INTEGER PRIMARY KEY, done INTEGER CHECK (done IN (0, 1)), is_new INTEGER,
  count01 INTEGER, is_weird INTEGER) STRICT;
INSERT INTO Flags VALUES (1, 1, 0, 1, 2), (2, 0, 1, 0, 0);
CREATE TABLE Tag (Label TEXT);
CREATE TABLE Note (Body TEXT, TagLabel TEXT REFERENCES Tag(Label));
INSERT INTO Tag VALUES ('a'), ('a'), ('b');
INSERT INTO Note VALUES (CAST(X'ff61' AS TEXT), 'a');
CREATE VIRTUAL TABLE Docs USING fts5(body);
INSERT INTO Docs VALUES ('searchable');
"""


def make_db(path):
    c = sqlite3.connect(path)
    c.executescript(FIXTURE)
    c.commit()
    c.close()


def cli_binary():
    if os.environ.get("MENTAT_CLI"):
        return os.environ["MENTAT_CLI"]
    for b in ("release", "debug"):
        p = os.path.join(ROOT, "target", b, "mentat_cli")
        if os.path.exists(p):
            return p
    return None


class Convert(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.db = os.path.join(cls.tmp.name, "f.sqlite")
        cls.out = os.path.join(cls.tmp.name, "out")
        make_db(cls.db)
        assert sqlite2mentat.main([cls.db, cls.out, "--chunk", "2"]) == 0
        with open(os.path.join(cls.out, "schema.edn"), encoding="utf-8") as f:
            cls.schema = f.read()
        cls.data = ""
        for name in sorted(os.listdir(os.path.join(cls.out, "data"))):
            with open(os.path.join(cls.out, "data", name), encoding="utf-8") as f:
                cls.data += f.read()

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def attr(self, ident):
        i = self.schema.index(f":db/ident {ident}\n")
        return self.schema[i : self.schema.index("}", i)]

    def test_names_and_types(self):
        self.assertIn(":db.type/long", self.attr(":person/id"))
        self.assertIn(":db.unique/identity", self.attr(":person/id"))
        self.assertIn(":db.unique/value", self.attr(":person/email"))  # UNIQUE, and an FK target
        self.assertIn(":db.type/instant", self.attr(":person/born"))
        self.assertIn(":db.type/boolean", self.attr(":person/active"))
        self.assertIn(":db.type/double", self.attr(":person/score"))  # 9.5 and 7
        self.assertIn(":db.type/bytes", self.attr(":person/photo"))
        self.assertIn(":db.type/ref", self.attr(":person/mentor"))
        self.assertIn(":db.unique/identity", self.attr(":team/code"))
        self.assertIn(":db.type/string", self.attr(":log/at"))  # 'yesterday' doesn't parse
        self.assertIn(":db.type/string", self.attr(":score/points"))  # mixed
        self.assertIn(":db.type/ref", self.attr(":log/ref"))  # FK to a non-PK column
        self.assertIn(":t-db/thing", self.schema)  # not :db/…

    def test_flags(self):
        self.assertIn(":db.type/boolean", self.attr(":flags/done"))  # CHECK (done IN (0, 1))
        self.assertIn(":db.type/boolean", self.attr(":flags/is-new"))  # is_ name
        self.assertIn(":db.type/long", self.attr(":flags/count01"))  # 0/1 values alone aren't enough
        self.assertIn(":db.type/long", self.attr(":flags/is-weird"))  # has a 2
        self.assertIn(":flags/done true :flags/is-new false", self.data)

    def test_awkward_sources(self):
        # A foreign key to a column with duplicates can't be a ref.
        self.assertIn(":db.type/string", self.attr(":note/tag-label"))
        self.assertNotIn(":db/unique", self.attr(":tag/label"))
        # FTS5: neither the virtual table nor its shadow tables are imported.
        self.assertNotIn(":docs", self.schema)
        # Invalid UTF-8 is replaced, not fatal.
        self.assertIn(':note/body "\ufffda"', self.data)

    def test_join_and_composite(self):
        self.assertIn(":db.cardinality/many", self.attr(":person/team"))
        self.assertNotIn(":membership/", self.schema)
        # Score: composite key, not a join table (a third column).
        self.assertIn(":db.unique/identity", self.attr(":score/row-id"))
        self.assertIn(":db.type/ref", self.attr(":score/who"))
        self.assertIn(":db.unique/identity", self.attr(":log/row-id"))

    def test_values(self):
        self.assertIn(r':person/name "Ada \"the first\""', self.data)
        self.assertIn(r'"line1\nline2\\back\ttab"', self.data)
        self.assertIn('"naïve — ünïcode"', self.data)
        self.assertIn(':person/born #inst "1815-12-10T00:00:00.000000Z"', self.data)
        self.assertIn('#inst "1906-12-09T08:30:00.000000Z"', self.data)
        self.assertIn(":person/photo #bytes 00ff", self.data)
        self.assertIn(":person/score 7.0", self.data)
        self.assertIn(':score/points "n/a"', self.data)
        self.assertIn(":person/active false", self.data)
        self.assertNotIn("#bytes \n", self.data)  # the empty blob is left out

    def test_refs(self):
        self.assertIn(
            "[:db/add (lookup-ref :person/id 2) :person/mentor (lookup-ref :person/id 1)]", self.data
        )
        self.assertIn(
            '[:db/add (lookup-ref :person/id 2) :person/team (lookup-ref :team/code "docs")]', self.data
        )
        self.assertNotIn("(lookup-ref :person/id 9)", self.data)  # dangling: skipped
        self.assertNotIn('"nobody@x"', self.data)

    def test_load_script(self):
        with open(os.path.join(self.out, "load.script"), encoding="utf-8") as f:
            lines = f.read().splitlines()
        self.assertEqual(lines[0], ".i schema.edn")
        self.assertTrue(all(l.startswith(".i data/") for l in lines[1:]))
        self.assertGreater(len(lines), 5)  # --chunk 2 splits tables

    def test_end_to_end(self):
        self.load_and_check(self.out, "e2e.db")

    def test_one_tx_end_to_end(self):
        out = os.path.join(self.tmp.name, "out1")
        self.assertEqual(sqlite2mentat.main([self.db, out, "--one-tx"]), 0)
        files = os.listdir(os.path.join(out, "data"))
        self.assertEqual(len(files), 1, files)
        with open(os.path.join(out, "data", files[0]), encoding="utf-8") as f:
            data = f.read()
        self.assertNotIn("lookup-ref", data)
        self.assertIn('[:db/add "person:2" :person/mentor "person:1"]', data)
        self.assertIn('"log:1" :log/ref "person:1"', data)  # FK to a non-key column -> that row's tempid
        self.load_and_check(out, "e2e1.db")

    def load_and_check(self, out, name):
        cli = cli_binary()
        if not cli:
            self.skipTest("no mentat_cli binary")
        store = os.path.join(self.tmp.name, name)
        r = subprocess.run([cli, "-d", store, "-f", "load.script"], cwd=out, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

        def q(query):
            r = subprocess.run([cli, "-d", store, "-e", ".q " + query], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            return r.stdout

        self.assertIn('"Ada \\"the first\\""', q('[:find ?n . :where [?p :person/id 2] [?p :person/mentor ?m] [?m :person/name ?n]]'))
        self.assertIn("| 2 ", q("[:find (count ?t) . :where [?p :person/id 2] [?p :person/team ?t]]"))
        self.assertIn('"line1\\nline2\\\\back\\ttab"', q("[:find ?n . :where [?p :person/id 1] [?p :person/notes ?n]]"))
        self.assertIn("1815-12-10", q("[:find ?b . :where [?p :person/id 1] [?p :person/born ?b]]"))
        self.assertIn('"ada@x"', q("[:find ?e . :where [?l :log/line \"hello\"] [?l :log/ref ?p] [?p :person/email ?e]]"))


if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
"""Checks the Port Wren mystery: python3 examples/mystery/test_mystery.py

- gen.py reproduces the committed EDN files;
- the case loads with the CLI, every query in SOLUTION.md runs, and the
  answers are what the walkthrough says (the thief is the only match);
- the README's answer hashes match.

Uses $MENTAT_CLI, else target/{release,debug}/mentat_cli; the CLI tests are
skipped if neither exists.
"""

import filecmp
import hashlib
import os
import re
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True  # no __pycache__ in the tree
import gen  # noqa: E402

FILES = ["schema.edn", "load.script", "data/1-town.edn", "data/2-museum.edn",
         "data/3-register.edn", "data/4-reports.edn"]


def cli_binary():
    if os.environ.get("MENTAT_CLI"):
        return os.environ["MENTAT_CLI"]
    for b in ("release", "debug"):
        p = os.path.join(ROOT, "target", b, "mentat_cli")
        if os.path.exists(p):
            return p
    return None


def read(name):
    with open(os.path.join(HERE, name), encoding="utf-8") as f:
        return f.read()


def solution_queries():
    """The `.q` code blocks of SOLUTION.md, each as one line."""
    blocks = re.findall(r"```\n(.*?)```", read("SOLUTION.md"), re.S)
    return [" ".join(l.strip() for l in b.splitlines()) for b in blocks if b.startswith(".q ")]


class Generated(unittest.TestCase):
    def test_deterministic(self):
        with tempfile.TemporaryDirectory() as d:
            gen.rng.seed(gen.SEED)
            gen.write(d)
            for name in FILES:
                self.assertTrue(filecmp.cmp(os.path.join(d, name), os.path.join(HERE, name), shallow=False),
                                f"{name} differs from gen.py's output; rerun gen.py")

    def test_hashes(self):
        readme = read("README.md")
        for name in ("jory pell", "rosalind keel", "henrik dahl"):
            self.assertIn(hashlib.sha256(name.encode()).hexdigest(), readme)


@unittest.skipUnless(cli_binary(), "no mentat_cli binary")
class Play(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.store = os.path.join(cls.tmp.name, "wren.db")
        r = subprocess.run([cli_binary(), "-d", cls.store, "-f", "load.script"], cwd=HERE,
                           capture_output=True, text=True)
        assert r.returncode == 0, r.stderr

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def q(self, query):
        r = subprocess.run([cli_binary(), "-d", self.store, "-e", query], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, f"{query}\n{r.stderr}")
        rows = [l for l in r.stdout.splitlines() if l.startswith("| ") and not l.startswith(("| ?", "| ("))]
        return r.stdout, rows

    def test_every_solution_query_runs(self):
        qs = solution_queries()
        self.assertGreaterEqual(len(qs), 16)
        for query in qs:
            self.q(query)

    def test_answers(self):
        qs = {i: q for i, q in enumerate(solution_queries())}
        out, rows = self.q(qs[4])  # the door log
        self.assertEqual(len(rows), 3, out)
        self.assertIn('"B-117"  | 2214', out)
        out, _ = self.q(qs[5])  # holder now
        self.assertIn("Edda Moraes", out)
        out, _ = self.q(qs[7])  # when it changed
        self.assertIn("2026-08-16T03:12:00Z", out)
        out, _ = self.q(qs[8])  # holder then
        self.assertIn("Jory Pell", out)
        out, rows = self.q(qs[10])  # the trail
        self.assertEqual(len(rows), 4, out)
        out, rows = self.q(qs[11])  # all lookalikes
        self.assertEqual(len(rows), 6, out)
        out, rows = self.q(qs[12])  # the thief
        self.assertEqual(len(rows), 1, out)
        self.assertIn('"Rosalind Keel"', out)
        out, _ = self.q(qs[14])  # the operator
        self.assertIn("Henrik Dahl", out)
        out, rows = self.q(qs[15])  # same address
        self.assertEqual(len(rows), 1, out)
        self.assertIn("Henrik Dahl", out)


if __name__ == "__main__":
    unittest.main()

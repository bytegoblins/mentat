"""Fast harness regressions. No solver or Cargo required."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from programs import Atom, Rule, definitions, fallback_cases
from transactions import batch, build, compare, minimize, request, universe, xml_rows


class Harness(unittest.TestCase):
    def test_domains(self):
        self.assertEqual(len(universe(2)), 12)
        self.assertEqual(len(universe(3)), 225)

    def test_corrupted_output(self):
        expected = {"visible": [[[0, 1]]]}
        for bad in ([], [[0, 1], [0, 1]], [[0, 2]]):
            self.assertEqual(compare(expected, "fresh", {"visible": [bad]}), "visible")

    @patch("transactions.subprocess.run")
    def test_missing_or_misordered_reply(self, run):
        run.return_value.returncode = 0
        lines = ["transaction\t0", "transaction\t1"]
        for output in ("", '{"id":0}\n{"id":0}\n', '{"id":1}\n{"id":0}\n'):
            run.return_value.stdout = output
            with self.assertRaises((RuntimeError, ValueError)):
                list(batch("replay", lines))

    def test_missing_xml_field(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "empty.xml"
            path.write_text("<alloy><instance/></alloy>")
            with self.assertRaisesRegex(ValueError, "missing edge"):
                xml_rows(path, 2)("edge")

    @patch("transactions.subprocess.run")
    def test_wrong_checkout(self, _run):
        with tempfile.TemporaryDirectory() as work, patch("transactions.ROOT", Path(work)):
            deps = Path(work) / "target/debug/examples/alloy_replay.d"
            deps.parent.mkdir(parents=True)
            deps.write_text("/another/crates/datalog/src/guard.rs")
            with self.assertRaisesRegex(RuntimeError, "wrong checkout"):
                build()

    def test_minimum_preserves_symptom_and_path(self):
        def failure(seed, checks, program="bad(X) :- on(X)."):
            return dict(case=dict(name="pair/base", accepted=False, program=program,
                                  seed=seed, edit="on(0)."), reason="accepted",
                        mode="normal", observed=dict(checks=checks))

        short = [0, 1, 0]
        small = failure("job(0).", short)
        self.assertEqual(minimize([failure("job(0). job(1).", short),
                                   failure("", [0, 0, 1]), small]), small)

    def test_rollback_log(self):
        expected = dict(visible=[[]], accepted=False)
        row = dict(visible=[[]], before=[1], after=[1, 2], accepted=False, prefix=True)
        self.assertEqual(compare(expected, "normal", row), "log")
        row.update(after=[1], prefix=False)
        self.assertEqual(compare(expected, "normal", row), "prefix")

    def test_threshold_changes_only_tracking_limit(self):
        case = dict(scenario="CutTwo", program="program", seed="seed", fresh="seed",
                    edit="delete edge(0,1). delete edge(2,3).", queries="?- edge(X,Y).")
        at, over = fallback_cases("lost", case)
        for mode in ("normal", "diagnostic"):
            self.assertEqual(request(0, mode, at), request(0, mode, case) + "\t2")
            self.assertEqual(request(0, mode, over), request(0, mode, case) + "\t1")
        self.assertEqual(request(0, "fresh", at), request(0, "fresh", over))

    def test_correct_answer_through_wrong_path_fails(self):
        for accepted in (True, False):
            case = dict(accepted=accepted, visible=[[]], expected_checks=[0, 0, 1])
            row = dict(accepted=accepted, visible=[[]], checks=[0, 1, 0],
                       before=[], after=[1] if accepted else [], prefix=True)
            self.assertEqual(compare(case, "normal", row), "checks")
            row["checks"] = [0, 0, 1]
            self.assertIsNone(compare(case, "normal", row))

    def test_unsafe_programs(self):
        for atom in (Atom("unknown"), Atom("edge"), Atom("job", neg=True),
                     Atom("bad"), Atom("job", ("Y",))):
            with self.assertRaises(ValueError):
                definitions((Rule("bad", (atom,)),), "test")


if __name__ == "__main__":
    unittest.main()

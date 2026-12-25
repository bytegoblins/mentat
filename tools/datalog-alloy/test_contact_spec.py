"""Regression checks for translating changes to the SQL catalog."""

from pathlib import Path
import tempfile
import unittest

from address_book import PROGRAM, TEMPLATE
from check import verify
from contact_spec import generate


class ContactSpec(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.sql = Path(work.name) / PROGRAM.name
        self.model = self.sql.with_suffix(".als")

    def test_missing_denial_has_a_counterexample(self):
        # Recreate the original bug in a disposable copy of the catalog.
        self.sql.write_text(PROGRAM.read_text() + """
            DELETE FROM _dl_source WHERE kind = 'deny'
              AND source = ':- link(_, T), not usable(T).';
        """)
        generate(self.sql, TEMPLATE, self.model)
        # Only the expected solver status changes for this mutant.
        self.model.write_text(self.model.read_text().replace(
            "check Denials for 5 expect 0", "check Denials for 5 expect 1"))
        out = self.sql.parent / "witness"
        verify(self.model, out)
        self.assertTrue((out / "Denials-solution-0.xml").is_file())

    def test_changed_recursion_cannot_silently_become_closure(self):
        self.sql.write_text(PROGRAM.read_text() + """
            DELETE FROM _dl_source WHERE name = 'reach' AND source LIKE '%link(M, T)%';
        """)
        with self.assertRaisesRegex(ValueError, "strict reachability"):
            generate(self.sql, TEMPLATE, self.model)


if __name__ == "__main__":
    unittest.main()

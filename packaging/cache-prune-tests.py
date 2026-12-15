"""Policy checks for .github/workflows/cache-prune.yml."""

from pathlib import Path
import re
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_PATH = ROOT / ".github" / "workflows" / "cache-prune.yml"
SHA_REF_RE = re.compile(r"@([0-9a-f]{40})$")


class CachePruneWorkflowPolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        raw = WORKFLOW_PATH.read_bytes()
        cls.raw = raw
        cls.doc = yaml.safe_load(raw.decode("utf-8"))

    def test_trailing_newline_and_lf(self) -> None:
        self.assertFalse(self.raw.startswith(b"\xef\xbb\xbf"))
        self.assertNotIn(b"\r\n", self.raw)
        self.assertTrue(self.raw.endswith(b"\n"))

    def test_trigger_is_completed_ci_on_main(self) -> None:
        triggers = self.doc[True] if True in self.doc else self.doc["on"]
        wr = triggers["workflow_run"]
        self.assertEqual(wr["workflows"], ["CI"])
        self.assertEqual(wr["types"], ["completed"])
        self.assertEqual(wr["branches"], ["main"])

    def test_permissions_are_least_privilege(self) -> None:
        self.assertEqual(self.doc["permissions"], {"contents": "read"})
        job = self.doc["jobs"]["cache-prune"]
        self.assertEqual(job["permissions"]["actions"], "write")

    def test_job_guard_allows_same_repo_main_only(self) -> None:
        guard = self.doc["jobs"]["cache-prune"]["if"]
        self.assertNotIn("!= 'pull_request'", guard)
        self.assertIn("github.event.workflow_run.event == 'push'", guard)
        self.assertIn("github.event.workflow_run.head_branch == 'main'", guard)
        self.assertIn("github.event.workflow_run.head_repository.full_name == github.repository", guard)

    def test_steps_are_pinned_to_full_commit_shas(self) -> None:
        steps = self.doc["jobs"]["cache-prune"]["steps"]
        uses_list = [s["uses"] for s in steps if "uses" in s]
        self.assertEqual(len(uses_list), 2)
        self.assertTrue(any(u.startswith("step-security/harden-runner@") for u in uses_list))
        self.assertTrue(any(u.startswith("storytold/craft-common-actions/actions/cache-prune@") for u in uses_list))
        for uses in uses_list:
            with self.subTest(uses=uses):
                self.assertRegex(uses, SHA_REF_RE)


if __name__ == "__main__":
    unittest.main()

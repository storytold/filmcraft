"""Policy checks for .github/workflows/cache-prune.yml."""

from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_PATH = ROOT / ".github" / "workflows" / "cache-prune.yml"
SHA_REF_RE = re.compile(r"@([0-9a-f]{40})$")
EXPECTED_GUARD = (
    "(github.event.workflow_run.event == 'push' || github.event.workflow_run.event == 'workflow_dispatch')"
    " && github.event.workflow_run.head_branch == 'main'"
    " && github.event.workflow_run.head_repository.full_name == github.repository"
)
EXPECTED_HARDEN_RUNNER = "step-security/harden-runner@1d88384fd173af6ecb012dfd0264a306b711241a"
# Org policy: craft-common-actions is used at @main and never pinned to a commit.
EXPECTED_PRUNE = "storytold/craft-common-actions/actions/cache-prune@main"


class CachePruneWorkflowPolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        # Imported here so a missing PyYAML fails only these tests (with a clear
        # message) instead of stopping nightly-tests.py before any suite is loaded.
        try:
            import yaml
        except ImportError as exc:
            raise RuntimeError("cache-prune policy tests require PyYAML (pip install pyyaml)") from exc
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
        self.assertEqual(job["permissions"], {"actions": "write", "contents": "read"})

    def test_job_guard_is_the_exact_same_repo_main_allowlist(self) -> None:
        self.assertEqual(list(self.doc["jobs"]), ["cache-prune"])
        guard = self.doc["jobs"]["cache-prune"]["if"]
        self.assertEqual(guard, EXPECTED_GUARD, "the guard that admits actions: write runs must not widen")

    def test_steps_are_the_reviewed_pins(self) -> None:
        steps = self.doc["jobs"]["cache-prune"]["steps"]
        self.assertEqual([s.get("name") for s in steps], ["Harden runner", "Prune replaced cache entries"])
        self.assertEqual(steps[0]["uses"], EXPECTED_HARDEN_RUNNER)
        self.assertEqual(steps[1]["uses"], EXPECTED_PRUNE)

    def test_steps_are_pinned_to_full_commit_shas_or_craft_common_actions_at_main(self) -> None:
        steps = self.doc["jobs"]["cache-prune"]["steps"]
        self.assertEqual(len(steps), 2)
        for step in steps:
            with self.subTest(step=step.get("name")):
                uses = step["uses"].split(" ")[0]
                if uses.startswith("storytold/craft-common-actions/"):
                    self.assertTrue(uses.endswith("@main"), uses)
                else:
                    self.assertRegex(uses, SHA_REF_RE)


if __name__ == "__main__":
    unittest.main()

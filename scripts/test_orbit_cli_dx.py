"""Hermetic doc-parity tests for Orbit CLI onboarding commands."""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class OrbitCliDxDocParityTests(unittest.TestCase):
    def test_docs_reference_onboarding_commands(self) -> None:
        agents_doc = (ROOT / "docs" / "agents.md").read_text(encoding="utf-8")
        readme = (ROOT / "README.md").read_text(encoding="utf-8")
        for cmd in ("install-cli", "setup-mcp", "install-skill", "doctor"):
            self.assertIn(cmd, agents_doc, f"docs/agents.md missing {cmd}")
            self.assertIn(cmd, readme, f"README.md missing {cmd}")


if __name__ == "__main__":
    unittest.main()

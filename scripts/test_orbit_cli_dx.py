"""Hermetic pure-Python contract tests for Phase 8A CLI DX & SKILL.md."""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class OrbitCliDxContractTests(unittest.TestCase):
    def test_embedded_skill_has_frontmatter_and_core_workflows(self) -> None:
        skill_path = ROOT / "crates" / "orbit-agent" / "assets" / "SKILL.md"
        self.assertTrue(skill_path.is_file(), f"missing {skill_path}")
        content = skill_path.read_text(encoding="utf-8")
        self.assertTrue(content.startswith("---\n"), "SKILL.md must start with YAML frontmatter")
        self.assertIn("name: orbit-browser", content)
        self.assertIn("description:", content)
        for required in (
            "orbit mcp",
            "orbit run",
            "--session",
            "take_over",
            "switch_space",
            "orbit import",
            "orbit doctor",
            "[orbit-browser:skill] end of guide",
            "ephemeral",
            "Main profile",
            "Settings › Experimental › Let agents use Orbit",
            "Domain.method",
            "window_id",
            "space_id",
            "tab_id",
            "agents_quiet",
            "amber",
        ):
            self.assertIn(required, content, f"SKILL.md missing {required!r}")
        self.assertTrue(
            content.rstrip().endswith("[orbit-browser:skill] end of guide"),
            "SKILL.md must end with the truncation sentinel",
        )

    def test_orbit_bin_exposes_phase8a_subcommands(self) -> None:
        orbit_rs = (ROOT / "crates" / "orbit-agent" / "src" / "bin" / "orbit.rs").read_text(
            encoding="utf-8"
        )
        for subcommand in (
            '"install-cli"',
            '"setup-mcp"',
            '"skill"',
            '"install-skill"',
            '"doctor"',
            '"status"',
            "gemini|antigravity",
        ):
            self.assertIn(subcommand, orbit_rs, f"orbit.rs missing {subcommand}")

    def test_docs_reference_phase8a_onboarding_commands(self) -> None:
        agents_doc = (ROOT / "docs" / "agents.md").read_text(encoding="utf-8")
        readme = (ROOT / "README.md").read_text(encoding="utf-8")
        for cmd in ("install-cli", "setup-mcp", "install-skill", "doctor"):
            self.assertIn(cmd, agents_doc, f"docs/agents.md missing {cmd}")
            self.assertIn(cmd, readme, f"README.md missing {cmd}")


if __name__ == "__main__":
    unittest.main()

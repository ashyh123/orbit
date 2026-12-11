"""Contract tests for scripts/stock-cargo.sh, with fake rustup and cargo on PATH."""

import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "stock-cargo.sh"


def write_exe(path: Path, body: str) -> None:
    path.write_text("#!/bin/sh\n" + body)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class StockCargoTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.toolchain = self.root / "toolchain"
        self.bin = self.root / "bin"
        self.toolchain.mkdir()
        self.bin.mkdir()

    def tearDown(self):
        self._tmp.cleanup()

    def run_script(self, *args):
        env = {"PATH": f"{self.bin}:/usr/bin:/bin"}
        return subprocess.run(
            ["/bin/sh", str(SCRIPT), *args], env=env, capture_output=True, text=True
        )

    def fake_cargo(self, path: Path, version: str) -> None:
        # Prints its version, or its own path, its args and which cargo PATH finds.
        write_exe(
            path,
            f'if [ "$1" = --version ]; then echo "{version}"; exit 0; fi\n'
            'echo "self=$0 args=$* path_cargo=$(command -v cargo)"\n',
        )

    def test_runs_the_toolchain_cargo_through_rustup(self):
        stock = self.toolchain / "cargo"
        self.fake_cargo(stock, "cargo 1.98.1 (797e8a9bc 2026-08-05)")
        self.fake_cargo(self.bin / "cargo", "cargo 1.102.0 (huacnlee/cargo 0.103.0-2)")
        write_exe(self.bin / "rustup", f'echo "{stock}"\n')

        result = self.run_script("run", "-p", "xtask", "--", "release", "--x")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"self={stock}", result.stdout)
        self.assertIn("args=run -p xtask -- release --x", result.stdout)
        self.assertIn(f"path_cargo={stock}", result.stdout)

    def test_refuses_the_fork_without_rustup(self):
        self.fake_cargo(self.bin / "cargo", "cargo 1.102.0 (huacnlee/cargo 0.103.0-2)")

        result = self.run_script("run", "-p", "xtask")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("huacnlee/cargo", result.stderr)
        self.assertNotIn("self=", result.stdout)

    def test_uses_path_cargo_when_rustup_is_missing(self):
        self.fake_cargo(self.bin / "cargo", "cargo 1.98.1 (797e8a9bc 2026-08-05)")

        result = self.run_script("build")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"self={self.bin / 'cargo'}", result.stdout)


if __name__ == "__main__":
    unittest.main()

"""End-to-end CLI tests for Phase 8A (`orbit install-cli`, `setup-mcp`, `skill`, `doctor`, `status`)."""

import json
import os
import socket
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def ensure_orbit_bin() -> Path:
    bin_path = ROOT / "target" / "debug" / "orbit"
    if not bin_path.exists():
        subprocess.run(
            ["cargo", "build", "-p", "orbit-agent", "--bin", "orbit"],
            cwd=ROOT,
            check=True,
        )
    return bin_path


class OrbitCliDxTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.orbit_bin = ensure_orbit_bin()

    def run_orbit(self, args: list[str], env_overrides: dict[str, str]) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env.update(env_overrides)
        return subprocess.run(
            [str(self.orbit_bin), *args],
            cwd=ROOT,
            env=env,
            text=True,
            capture_output=True,
        )

    def test_skill_and_install_skill_round_trip(self) -> None:
        with tempfile.TemporaryDirectory(prefix="orbit-dx-skill-") as tmp:
            home = Path(tmp)
            env = {"HOME": str(home)}

            res = self.run_orbit(["skill", "--json"], env)
            self.assertEqual(res.returncode, 0, res.stderr)
            payload = json.loads(res.stdout)
            self.assertEqual(payload["name"], "orbit-browser")
            self.assertIn("name: orbit-browser", payload["content"])

            dest_dir = home / "custom-skills"
            inst = self.run_orbit(["install-skill", "--dir", str(dest_dir), "--json"], env)
            self.assertEqual(inst.returncode, 0, inst.stderr)
            inst_data = json.loads(inst.stdout)
            self.assertEqual(inst_data[0]["action"], "installed")
            skill_file = dest_dir / "orbit-browser" / "SKILL.md"
            self.assertTrue(skill_file.is_file())

            uninst = self.run_orbit(["install-skill", "--dir", str(dest_dir), "--uninstall", "--json"], env)
            self.assertEqual(uninst.returncode, 0, uninst.stderr)
            self.assertEqual(json.loads(uninst.stdout)[0]["action"], "uninstalled")
            self.assertFalse(skill_file.exists())

    def test_install_cli_and_setup_mcp_isolated(self) -> None:
        with tempfile.TemporaryDirectory(prefix="orbit-dx-setup-") as tmp:
            home = Path(tmp)
            link_path = home / "bin" / "orbit"
            env = {"HOME": str(home), "PATH": f"{home / 'bin'}:{os.environ.get('PATH', '')}"}

            inst = self.run_orbit(
                ["install-cli", "--source", str(self.orbit_bin), "--path", str(link_path), "--json"],
                env,
            )
            self.assertEqual(inst.returncode, 0, inst.stderr)
            inst_json = json.loads(inst.stdout)
            self.assertEqual(inst_json["action"], "installed")
            self.assertTrue(inst_json["inPath"])
            self.assertTrue(link_path.is_symlink())

            # Dry run leaves config files absent
            dry = self.run_orbit(
                ["setup-mcp", "--client", "all", "--command", str(link_path), "--dry-run", "--json"],
                env,
            )
            self.assertEqual(dry.returncode, 0, dry.stderr)
            self.assertFalse((home / ".claude.json").exists())
            self.assertFalse((home / ".codex" / "config.toml").exists())

            # Real setup creates configs for all 6 clients
            setup = self.run_orbit(
                ["setup-mcp", "--client", "all", "--command", str(link_path), "--json"],
                env,
            )
            self.assertEqual(setup.returncode, 0, setup.stderr)
            outcomes = json.loads(setup.stdout)
            self.assertEqual(len(outcomes), 6)
            self.assertTrue((home / ".claude.json").is_file())
            self.assertIn("[mcp_servers.orbit]", (home / ".codex" / "config.toml").read_text())

            # Uninstall removes orbit from configs and removes symlink
            unsetup = self.run_orbit(["setup-mcp", "--client", "all", "--uninstall", "--json"], env)
            self.assertEqual(unsetup.returncode, 0, unsetup.stderr)
            self.assertNotIn("[mcp_servers.orbit]", (home / ".codex" / "config.toml").read_text())

            uninst = self.run_orbit(["install-cli", "--path", str(link_path), "--uninstall", "--json"], env)
            self.assertEqual(uninst.returncode, 0, uninst.stderr)
            self.assertFalse(link_path.exists())

    def test_doctor_and_status_against_mock_cli_socket(self) -> None:
        with tempfile.TemporaryDirectory(prefix="orbit-dx-doc-", dir="/tmp") as tmp:
            base = Path(tmp)
            cli_sock = base / "cli.sock"
            agent_sock = base / "agent.sock"
            agent_sock.touch()
            os.chmod(agent_sock, 0o600)

            version = json.loads(self.run_orbit(["skill", "--json"], {"HOME": str(base)}).stdout)["version"]

            server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            server.bind(str(cli_sock))
            os.chmod(cli_sock, 0o600)
            server.listen(4)

            stop = threading.Event()

            def serve() -> None:
                server.settimeout(0.1)
                while not stop.is_set():
                    try:
                        conn, _ = server.accept()
                    except TimeoutError:
                        continue
                    with conn:
                        buf = b""
                        while not stop.is_set():
                            chunk = conn.recv(4096)
                            if not chunk:
                                break
                            buf += chunk
                            while b"\n" in buf:
                                line, buf = buf.split(b"\n", 1)
                                req = json.loads(line.decode())
                                if req["method"] == "hello":
                                    res = {"protocol": 1, "orbit": version, "channel": "cli"}
                                elif req["method"] == "status":
                                    res = {
                                        "orbit": version,
                                        "protocol": 1,
                                        "agents_enabled": True,
                                        "agents_quiet": True,
                                        "agent_socket": str(agent_sock),
                                        "cli_socket": str(cli_sock),
                                        "windows": 1,
                                        "active_agents": 1,
                                        "active_tasks": 1,
                                    }
                                else:
                                    res = {}
                                reply = json.dumps({"id": req["id"], "result": res}) + "\n"
                                conn.sendall(reply.encode())

            t = threading.Thread(target=serve, daemon=True)
            t.start()
            try:
                env = {
                    "HOME": str(base),
                    "ORBIT_DEV_CLI_SOCKET": str(cli_sock),
                    "ORBIT_DEV_AGENT_SOCKET": str(agent_sock),
                }
                doc = self.run_orbit(["doctor", "--json"], env)
                self.assertEqual(doc.returncode, 0, doc.stdout + doc.stderr)
                report = json.loads(doc.stdout)
                self.assertTrue(report["ok"])
                self.assertTrue(report["orbit_running"])
                self.assertEqual(report["orbit_status"]["active_agents"], 1)

                st = self.run_orbit(["status", "--json"], env)
                self.assertEqual(st.returncode, 0, st.stderr)
                self.assertEqual(json.loads(st.stdout)["orbit_status"]["windows"], 1)
            finally:
                stop.set()
                t.join(timeout=2)
                server.close()


if __name__ == "__main__":
    unittest.main()

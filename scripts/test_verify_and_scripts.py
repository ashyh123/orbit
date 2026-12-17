"""Unit tests for BUG-018 fixes in scripts/, smoke_test.py, verify.py, and justfile.

Discoverable via:
    python3 -m unittest discover -s scripts -p 'test_*.py'
"""

from __future__ import annotations

import io
import json
import os
import pathlib
import socket
import stat
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
import urllib.request

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import agent_fixtures  # noqa: E402
import smoke_test as smoke  # noqa: E402
from agent_harness_pkg import client as harness_client  # noqa: E402
from agent_harness_pkg import verify  # noqa: E402


def _make_stub_exe(directory: pathlib.Path, name: str, body: str) -> pathlib.Path:
    path = directory / name
    path.write_text(f"#!/usr/bin/env bash\n{body}\n", encoding="utf-8")
    path.chmod(0o755)
    return path


class BackupProfileScriptTests(unittest.TestCase):
    script = SCRIPTS_DIR / "backup-profile.sh"

    @unittest.skipIf(sys.platform == "win32", "POSIX bash script")
    def test_removes_all_top_level_sockets_before_backup(self) -> None:
        # Pass dir="/tmp" so AF_UNIX socket paths stay well below 103 bytes on macOS
        # (default $TMPDIR under /var/folders/... is often ~55 bytes already).
        tmp_base = "/tmp" if pathlib.Path("/tmp").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="sb-", dir=tmp_base) as tmp:
            root = pathlib.Path(os.path.realpath(tmp))
            profile = root / "p"
            backups = root / "b"
            stubs = root / "bin"
            profile.mkdir()
            stubs.mkdir()
            (profile / "settings.json").write_text('{"ok": true}', encoding="utf-8")

            # Bind real Unix domain sockets for agent.sock, cli.sock, and a session socket.
            sock_names = ("agent.sock", "cli.sock", "orbit-js-0123456789abcdef.sock")
            for sock_name in sock_names:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                    s.bind(str(profile / sock_name))

            # Ensure refuse_while_running does not fail if Sedna is open on the host.
            _make_stub_exe(stubs, "pgrep", "exit 1")

            env = dict(os.environ)
            env["PATH"] = f"{stubs}:{env.get('PATH', '')}"
            env["ORBIT_PROFILE_DIR"] = str(profile)
            env["ORBIT_BACKUP_DIR"] = str(backups)

            proc = subprocess.run(
                ["bash", str(self.script), "unit-test"],
                env=env,
                capture_output=True,
                text=True,
                timeout=20,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, f"stdout={proc.stdout!r}\nstderr={proc.stderr!r}")

            for sock_name in sock_names:
                self.assertFalse((profile / sock_name).exists(), f"{sock_name} should be deleted")

            snaps = [p for p in backups.iterdir() if p.is_dir() and p.name.endswith("-unit-test")]
            self.assertEqual(len(snaps), 1)
            self.assertEqual((snaps[0] / "settings.json").read_text(encoding="utf-8"), '{"ok": true}')
            for sock_name in sock_names:
                self.assertFalse((snaps[0] / sock_name).exists())


class SymbolizeCrashScriptTests(unittest.TestCase):
    script = SCRIPTS_DIR / "symbolize-crash.sh"

    def _write_ips(self, path: pathlib.Path, *, image_name: str, uuid: str) -> None:
        header = json.dumps({"app_name": image_name})
        body = json.dumps(
            {
                "procName": image_name,
                "usedImages": [{"name": image_name, "uuid": uuid}],
                "threads": [{"triggered": True, "frames": [{"imageIndex": 0, "imageOffset": 4096}]}],
            }
        )
        path.write_text(f"{header}\n{body}\n", encoding="utf-8")

    @unittest.skipIf(sys.platform == "win32", "POSIX bash script")
    def test_lists_both_sedna_and_orbit_ips_reports(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sedna-sym-") as tmp:
            reports = pathlib.Path(tmp) / "DiagnosticReports"
            reports.mkdir()
            (reports / "Sedna-2026-12-10.ips").write_text("{}", encoding="utf-8")
            (reports / "orbit-browser-2026-12-09.ips").write_text("{}", encoding="utf-8")
            (reports / "OtherApp-2026-12-10.ips").write_text("{}", encoding="utf-8")

            env = dict(os.environ, ORBIT_REPORTS_DIR=str(reports))
            proc = subprocess.run(
                ["bash", str(self.script)],
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            listed = [pathlib.Path(line).name for line in proc.stdout.splitlines() if line.strip()]
            self.assertEqual(listed, ["Sedna-2026-12-10.ips", "orbit-browser-2026-12-09.ips"])

    @unittest.skipIf(sys.platform == "win32", "POSIX bash script")
    def test_prefers_sedna_releases_and_falls_back_to_legacy_orbit_releases(self) -> None:
        uuid_shared = "11111111-2222-3333-4444-555555555555"
        uuid_legacy = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        with tempfile.TemporaryDirectory(prefix="sedna-rel-") as tmp:
            home = pathlib.Path(tmp) / "home"
            support = home / "Library" / "Application Support"
            sedna_ver = support / "Sedna Releases" / "1.0.0"
            orbit_ver = support / "Orbit Browser Releases" / "0.9.0"
            sedna_ver.mkdir(parents=True)
            orbit_ver.mkdir(parents=True)

            sedna_sym = sedna_ver / "dSYMs" / "sedna.sym"
            orbit_sym_shared = orbit_ver / "dSYMs" / "orbit-shared.sym"
            orbit_sym_legacy = orbit_ver / "dSYMs" / "orbit-legacy.sym"
            sedna_sym.parent.mkdir(parents=True)
            orbit_sym_shared.parent.mkdir(parents=True)
            sedna_sym.write_bytes(b"sym")
            orbit_sym_shared.write_bytes(b"sym")
            orbit_sym_legacy.write_bytes(b"sym")

            (sedna_ver / "uuids.txt").write_text(f"{uuid_shared} arm64 dSYMs/sedna.sym\n", encoding="utf-8")
            (orbit_ver / "uuids.txt").write_text(
                f"{uuid_shared} arm64 dSYMs/orbit-shared.sym\n"
                f"{uuid_legacy} arm64 dSYMs/orbit-legacy.sym\n",
                encoding="utf-8",
            )

            report_shared = pathlib.Path(tmp) / "Sedna-shared.ips"
            report_legacy = pathlib.Path(tmp) / "orbit-browser-legacy.ips"
            self._write_ips(report_shared, image_name="Sedna", uuid=uuid_shared)
            self._write_ips(report_legacy, image_name="orbit-browser", uuid=uuid_legacy)

            stubs = pathlib.Path(tmp) / "bin"
            stubs.mkdir()
            _make_stub_exe(stubs, "lipo", "echo arm64")
            _make_stub_exe(stubs, "atos", 'echo "SYMBOLIZED $*"')

            env = dict(os.environ)
            env.pop("ORBIT_RELEASES_DIR", None)
            env["HOME"] = str(home)
            env["PATH"] = f"{stubs}:{env.get('PATH', '')}"

            # 1. Shared UUID resolves to Sedna Releases first.
            p1 = subprocess.run(
                ["bash", str(self.script), str(report_shared)],
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            self.assertEqual(p1.returncode, 0, p1.stderr)
            self.assertIn(str(sedna_sym), p1.stderr)
            self.assertIn("SYMBOLIZED", p1.stdout)

            # 2. Legacy-only UUID falls back to Orbit Browser Releases.
            p2 = subprocess.run(
                ["bash", str(self.script), str(report_legacy)],
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            self.assertEqual(p2.returncode, 0, p2.stderr)
            self.assertIn(str(orbit_sym_legacy), p2.stderr)
            self.assertIn("SYMBOLIZED", p2.stdout)


class VerifyHarnessTests(unittest.TestCase):
    def test_all_20_checks_registered_and_budget_realistic(self) -> None:
        self.assertEqual(len(verify.CHECKS), 20)
        check_names = [name for name, _ in verify.CHECKS]
        self.assertIn("tab-freeze-usability", check_names)
        self.assertIn("agent-page-structure", check_names)
        self.assertIn("pa-scaffolding", check_names)
        self.assertIn("local-recipes", check_names)
        self.assertEqual(len(verify.LEAK_CHECKS), 1)
        self.assertEqual(len(verify.SLEEP_CHECKS), 2)
        sleep_names = [name for name, _ in verify.SLEEP_CHECKS]
        self.assertEqual(sleep_names, ["tab-sleep-policy", "space-sleep-policy"])
        self.assertGreater(verify.IMMEDIATE_WAIT_BUDGET_MS, 20.0)
        self.assertLess(verify.IMMEDIATE_WAIT_BUDGET_MS, 3000.0)

    def test_sleep_interactive_fixture_route(self) -> None:
        with agent_fixtures.FixtureServer() as srv:
            with urllib.request.urlopen(srv.url("/sleep-interactive"), timeout=5.0) as resp:
                self.assertEqual(resp.status, 200)
                body = resp.read().decode("utf-8")
        for token in (
            'id="inc-btn"',
            'id="count"',
            '<textarea id="draft-box"',
            'id="ticks"',
            "setInterval(",
            "200",
            "window.__sleepEvents",
            "'freeze'",
            "'resume'",
        ):
            self.assertIn(token, body)

    def test_scoped_orphan_session_host_detection_ignores_unrelated_host_processes(self) -> None:
        ps_text = "\n".join(
            [
                "100 1 10240 /path/to/orbit-browser --no-proxy-server",
                "101 100 20480 /path/to/orbit-browser_helper --type=renderer",
                "200 1 4096 /usr/local/bin/sedna __session-host unrelated-user-session",
                "201 1 4096 /usr/local/bin/sedna __session-host verify-sess-99999",
                "202 1 4096 /usr/local/bin/sedna __session-host harness-meta-session",
                "203 1 4096 /usr/bin/vim unrelated.txt",
            ]
        )

        # Unrelated process 200 and recycled non-session-host PID 203 must NOT count.
        res = verify._analyze_ps_output(
            ps_text,
            root_pid=100,
            scoped_meta_pids={202, 203, 999},
            session_prefix="verify-sess-99999",
        )
        self.assertEqual(res["proc_count"], 2)
        self.assertEqual(res["total_rss_mb"], 30.0)
        self.assertEqual(res["orphan_session_hosts"], 2)  # 201 (prefix) + 202 (meta PID)

        # With different prefix and no matching meta PIDs, zero orphans are reported.
        clean = verify._analyze_ps_output(
            ps_text,
            root_pid=100,
            scoped_meta_pids=set(),
            session_prefix="verify-sess-11111",
        )
        self.assertEqual(clean["orphan_session_hosts"], 0)

    def test_ps_has_session_host_uses_exact_token_match(self) -> None:
        ps_text = "500 /usr/local/bin/sedna __session-host verify-sess-123\n"
        self.assertTrue(verify._ps_has_session_host(ps_text, "verify-sess-123"))
        self.assertFalse(verify._ps_has_session_host(ps_text, "verify-sess-12"))

    def test_collect_session_meta_pids(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = pathlib.Path(tmp)
            (d / "orbit-js-1111.meta").write_text(json.dumps({"id": "s1", "pid": 4321}), encoding="utf-8")
            (d / "orbit-js-2222.meta").write_text(json.dumps({"id": "s2", "pid": 8765}), encoding="utf-8")
            (d / "orbit-js-bad.meta").write_text("{not-json", encoding="utf-8")
            self.assertEqual(verify._collect_session_meta_pids([d]), {4321, 8765})
            self.assertEqual(verify._collect_session_meta_pids([d], session_id="s1"), {4321})

    def test_check_script_sessions_finally_does_not_mask_primary_failure(self) -> None:
        fake_ctx = unittest.mock.MagicMock()
        fake_ctx.srv.url.side_effect = lambda path: f"http://127.0.0.1:1234{path}"
        fake_ctx.ok.return_value = "[10, 20, 30, 40]"
        fake_ctx.cli_bin = pathlib.Path("/fake/sedna")
        fake_ctx.cli_env = {}
        fake_ctx.app = None

        r1_fail = subprocess.CompletedProcess([], 1, stdout="", stderr="primary step1 boom")
        close_fail = subprocess.CompletedProcess([], 1, stdout="", stderr="cleanup close boom")

        stderr_buf = io.StringIO()
        with (
            unittest.mock.patch.object(verify.subprocess, "run", side_effect=[r1_fail, close_fail]),
            unittest.mock.patch.object(verify, "_session_host_alive", return_value=False),
            unittest.mock.patch.object(verify.sys, "stderr", stderr_buf),
        ):
            with self.assertRaisesRegex(harness_client.CheckFailed, "primary step1 boom"):
                verify.check_script_sessions(fake_ctx)
        self.assertIn("cleanup close boom", stderr_buf.getvalue())

    def test_check_script_sessions_still_fails_if_cleanup_fails_after_success(self) -> None:
        fake_ctx = unittest.mock.MagicMock()
        fake_ctx.srv.url.side_effect = lambda path: f"http://127.0.0.1:1234{path}"
        fake_ctx.ok.return_value = "[10, 20, 30, 40]"
        fake_ctx.cli_bin = pathlib.Path("/fake/sedna")
        fake_ctx.cli_env = {}
        fake_ctx.app = None

        ok_out = json.dumps({"value": {"marker": "SESSION_PERSIST_42", "title": "Orbit Basic Fixture"}})
        r1_ok = subprocess.CompletedProcess([], 0, stdout=ok_out, stderr="")
        r2_ok = subprocess.CompletedProcess([], 0, stdout=ok_out, stderr="")
        close_fail = subprocess.CompletedProcess([], 1, stdout="", stderr="close failed")

        with (
            unittest.mock.patch.object(verify.subprocess, "run", side_effect=[r1_ok, r2_ok, close_fail]),
            unittest.mock.patch.object(verify, "_session_host_alive", return_value=False),
        ):
            with self.assertRaisesRegex(harness_client.CheckFailed, "orbit session close"):
                verify.check_script_sessions(fake_ctx)

    def test_check_files_net_cdp_finally_does_not_mask_primary_failure(self) -> None:
        fake_ctx = unittest.mock.MagicMock()
        fake_ctx.srv.url.side_effect = lambda path: f"http://127.0.0.1:1234{path}"

        def ok_side_effect(tool, args=None, label=None, **kwargs):
            if tool == "network" and (args or {}).get("action") == "mock":
                raise harness_client.CheckFailed("primary network mock failure")
            if tool == "network" and (args or {}).get("action") == "clear_rules":
                raise harness_client.CheckFailed("cleanup clear_rules boom")
            if tool == "snapshot":
                return "- button 'Direct Upload' ref=e1\n- button 'Choose Via Button' ref=e2"
            if tool == "read":
                return "uploaded:sample.txt:20"
            if tool == "downloads":
                return "report.txt"
            if tool == "cookies":
                if (args or {}).get("action") == "get":
                    return "ck_val_1" if getattr(ok_side_effect, "has_ck", True) else ""
                if (args or {}).get("action") == "delete":
                    ok_side_effect.has_ck = False
                return "ok"
            if tool == "script":
                # Simulate download script writing expected files in the temp dir mentioned in code.
                code = (args or {}).get("code", "")
                for token in code.split('"'):
                    if token.endswith("report.txt"):
                        pathlib.Path(token).write_text("ORBIT_DOWNLOAD_OK", encoding="utf-8")
                    elif token.endswith("blob.txt"):
                        pathlib.Path(token).write_text("ORBIT_BLOB_OK", encoding="utf-8")
                return json.dumps({"dlRes": "ok", "listRes": "ok", "blobRes": "ok"})
            return "ok"

        fake_ctx.ok.side_effect = ok_side_effect
        stderr_buf = io.StringIO()
        with (
            unittest.mock.patch.object(verify, "ensure_tab", return_value="t1"),
            unittest.mock.patch.object(verify.sys, "stderr", stderr_buf),
        ):
            with self.assertRaisesRegex(harness_client.CheckFailed, "primary network mock failure"):
                verify.check_files_net_cdp(fake_ctx)
        self.assertIn("cleanup clear_rules boom", stderr_buf.getvalue())

    def test_validate_iframe_reading_checks_wait_flags_and_read_markers(self) -> None:
        good = {
            "w1": True,
            "w2": True,
            "w3": True,
            "iframeText": "Top\n\nIFRAME_L1_READY\n\nIFRAME_L2_READY\n\nIFRAME_REPLACED_READY",
        }
        verify._validate_iframe_reading(good)

        with self.assertRaisesRegex(harness_client.CheckFailed, "IFRAME_L2_READY"):
            verify._validate_iframe_reading({**good, "w2": False})

        with self.assertRaisesRegex(harness_client.CheckFailed, "IFRAME_L2_READY"):
            verify._validate_iframe_reading(
                {**good, "iframeText": "IFRAME_L1_READY\n\nIFRAME_REPLACED_READY"}
            )

        with self.assertRaisesRegex(harness_client.CheckFailed, "IFRAME_INITIAL"):
            verify._validate_iframe_reading(
                {**good, "iframeText": good["iframeText"] + "\n\nIFRAME_INITIAL"}
            )

    def test_agent_structure_fixture_route(self) -> None:
        with agent_fixtures.FixtureServer() as srv:
            with urllib.request.urlopen(srv.url("/agent-structure"), timeout=5.0) as resp:
                self.assertEqual(resp.status, 200)
                body = resp.read().decode("utf-8")
        for token in (
            'type="application/ld+json"',
            '"ItemList"',
            '"Product"',
            'placeholder="name@example.com"',
            "Load slots",
            "Confirm booking",
            "<th>SKU</th><th>Name</th><th>Stock</th>",
            'aria-label="Pagination"',
            'aria-current="page"',
            'rel="next"',
            'href="/agent-structure?page=2"',
        ):
            self.assertIn(token, body)

    def test_validate_page_structure(self) -> None:
        good = {
            "snap": (
                '- textbox "Email" (required, e.g. "name@example.com")\n'
                '- button "Confirm booking" (disabled)\n'
                "Table: SKU | Name | Stock (3 rows)\n"
                'Pagination: page 1, Next -> /agent-structure?page=2'
            ),
            "desc": {
                "url": "http://127.0.0.1:1/agent-structure",
                "title": "Orbit Agent Structure Fixture",
                "headings": ["Studio Booking", "Inventory"],
                "jsonLdTypes": ["ItemList", "Product"],
                "forms": {"fields": ["Email", "Phone"], "missing": ["Email"], "invalid": [], "buttons": ["Load slots", "Confirm booking"]},
                "collections": {"tables": [{"headers": ["SKU", "Name", "Stock"], "rowCount": 3}], "pagination": {"nextText": "Next"}},
                "alerts": [],
                "dialogs": [],
                "actions": [{"name": "Load slots", "enabled": True}, {"name": "Confirm booking", "enabled": False}],
            },
            "cols": {
                "tables": [
                    {
                        "heading": "Inventory",
                        "selector": "#inventory-table",
                        "headers": ["SKU", "Name", "Stock"],
                        "totalRows": 3,
                        "rows": [
                            {"SKU": "KB-01", "Name": "Keyboard", "Stock": "12"},
                            {"SKU": "MS-02", "Name": "Mouse", "Stock": "8"},
                            {"SKU": "MN-03", "Name": "Monitor", "Stock": "4"},
                        ],
                    }
                ],
                "pagination": {"current": "1", "nextText": "Next", "nextHref": "/agent-structure?page=2"},
                "jsonLd": [{"types": ["ItemList", "Product"], "count": 3}],
            },
            "loadChanges": {
                "changed": True,
                "appeared_buttons": ["09:00", "14:00"],
                "alerts": ["2 slots loaded"],
            },
            "slotChanges": {
                "changed": True,
                "enabled": ["Confirm booking"],
            },
            "invalidChanges": {
                "changed": True,
                "errors": ["Phone: Phone must start with + and 10-15 digits"],
            },
            "fixedChanges": {
                "changed": True,
                "cleared_errors": ["Phone: Phone must start with + and 10-15 digits"],
                "alerts": ["Booking confirmed for 09:00"],
            },
        }
        verify._validate_page_structure(good)

        # Missing collections
        with self.assertRaisesRegex(harness_client.CheckFailed, "collections"):
            verify._validate_page_structure({**good, "cols": {"tables": [], "pagination": {}, "jsonLd": []}})

        # Heuristic 'page' field rejected
        with self.assertRaisesRegex(harness_client.CheckFailed, "page"):
            verify._validate_page_structure({**good, "desc": {**good["desc"], "page": "checkout"}})

        # Missing loadChanges delta
        with self.assertRaisesRegex(harness_client.CheckFailed, "loadChanges|changed delta"):
            verify._validate_page_structure({**good, "loadChanges": {"changed": False}})

        # Missing enabled submit flip
        with self.assertRaisesRegex(harness_client.CheckFailed, "Confirm booking"):
            verify._validate_page_structure({**good, "slotChanges": {"changed": True, "enabled": []}})

        # Missing cleared_errors
        with self.assertRaisesRegex(harness_client.CheckFailed, "cleared_errors"):
            verify._validate_page_structure(
                {**good, "fixedChanges": {"changed": True, "alerts": ["Booking confirmed for 09:00"]}}
            )


class SmokeTestHelpersTests(unittest.TestCase):
    def test_all_24_smoke_checks_registered(self) -> None:
        self.assertEqual(len(smoke.CHECKS), 24)

    def test_the_check_that_takes_the_front_runs_last(self) -> None:
        self.assertEqual(smoke.CHECKS[-1][0], "foreground-launch")

    def test_find_crash_reports_matches_sedna_and_orbit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            reports = pathlib.Path(tmp)
            old_file = reports / "orbit-browser-old.ips"
            old_file.write_text("old", encoding="utf-8")
            os.utime(old_file, (1000, 1000))

            since = time.time() - 1.0
            sedna_new = reports / "Sedna-new.ips"
            orbit_new = reports / "orbit-browser-new.ips"
            unrelated = reports / "Other-new.ips"
            subdir = reports / "Sedna-dir"
            sedna_new.write_text("new", encoding="utf-8")
            orbit_new.write_text("new", encoding="utf-8")
            unrelated.write_text("new", encoding="utf-8")
            subdir.mkdir()

            found = [p.name for p in smoke._find_crash_reports(reports, since)]
            self.assertEqual(sorted(found), ["Sedna-new.ips", "orbit-browser-new.ips"])

    def test_app_stop_closes_log_even_when_end_process_group_raises(self) -> None:
        app = object.__new__(smoke.App)
        app.process = unittest.mock.MagicMock()
        app.log = unittest.mock.MagicMock()

        with unittest.mock.patch.object(smoke, "end_process_group", side_effect=RuntimeError("boom")):
            with self.assertRaisesRegex(RuntimeError, "boom"):
                app.stop()
        app.log.close.assert_called_once()

    def test_window_open_finally_does_not_mask_primary_failure(self) -> None:
        fake_page = unittest.mock.MagicMock()
        fake_page.eval.return_value = "opened"
        fake_popup = unittest.mock.MagicMock()
        fake_popup.viewport.return_value = (0, 0)

        fake_ctx = unittest.mock.MagicMock()
        fake_ctx.page.return_value = fake_page
        fake_ctx.new_target.return_value = {"id": "popup-1"}
        fake_ctx.attach.return_value = fake_popup
        fake_ctx.targets.side_effect = OSError("devtools gone")

        def fake_wait(probe, timeout, interval=0.1):
            if timeout == 3:
                return probe()
            if timeout == 5 and interval == 0.1:
                return "opened"
            return None

        with unittest.mock.patch.object(smoke, "wait_until", side_effect=fake_wait):
            with self.assertRaisesRegex(smoke.Failed, "zero bounds"):
                smoke.check_window_open(fake_ctx)


class JustfileTests(unittest.TestCase):
    def test_justfile_is_macos_only_and_has_default_cef(self) -> None:
        text = (ROOT / "justfile").read_text(encoding="utf-8")
        self.assertIn("home_directory()", text)
        self.assertIn("path_exists(", text)
        self.assertNotIn('test -d "$HOME/.local/share/cef-codecs"', text)
        for attr in ("[linux]", "[windows]"):
            self.assertNotIn(attr, text)


if __name__ == "__main__":
    unittest.main()

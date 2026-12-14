"""Contract tests for smoke_test.py, codec packaging, and harness_common helpers.

    python3 -m unittest discover -s scripts -p 'test_*.py'
"""

import json
import os
import pathlib
import plistlib
import re
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

sys.path.insert(0, str(pathlib.Path(__file__).parent))

import _harness_common  # noqa: E402
import codec_check  # noqa: E402
import smoke_test as smoke  # noqa: E402


class Sources(unittest.TestCase):
    """What the checks take for granted about the app, held against its
    source, so that a rename there fails here and not on a Mac."""

    app = smoke.ROOT / "app/src"
    script = pathlib.Path(smoke.__file__).read_text()

    def source(self, path):
        return (smoke.ROOT / path).read_text()

    @unittest.mock.patch.object(sys, "platform", "darwin")
    def test_profile_follows_the_bundle_identity_when_renamed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp) / "Renamed.app/Contents"
            root.mkdir(parents=True)
            exe = root / "MacOS/orbit-browser"
            default = pathlib.Path("Library/Application Support/Sedna")
            for suffix, name in [("", "Sedna"), (".preview", "Sedna Preview")]:
                (root / "Info.plist").write_bytes(plistlib.dumps({
                    "CFBundleIdentifier": "io.github.ashyh123.sedna" + suffix,
                }))
                profile = _harness_common.support_dir_for(exe, default)
                self.assertEqual(profile, default.with_name(name))
                smoke.write_test_extension(pathlib.Path(tmp) / profile)
                self.assertTrue((pathlib.Path(tmp) / profile / smoke.EXTENSIONS_DIR / "smoke/manifest.json").is_file())

    def test_every_command_a_check_runs_is_in_the_table(self):
        table = self.source("app/src/actions.rs").split("commands![", 1)[1]
        table = table.split("];", 1)[0]
        names = set(re.findall(r'\(\s*"([^"]+)",\s*"[^"]*",', table))
        used = set(re.findall(r'\.command\("([^"]+)"\)', self.script))
        used |= set(re.findall(r'\.orbit_page\("([^"]+)",', self.script))
        self.assertGreater(len(used), 10)
        self.assertLessEqual(used, names)

    def test_a_command_travels_as_a_request_from_the_dev_page(self):
        core = self.source("app/src/extensions/core.js")
        self.assertIn("new BroadcastChannel('orbit-pages')", core)
        self.assertIn("if (data.page) toBrowser({ page: data });", core)
        self.assertIn("window.__orbitPage", core)
        pages = self.source("app/src/browser/pages.rs")
        self.assertIn(
            '("dev", "command") if crate::dev::var_os("ORBIT_DEV_COMMANDS").is_some()', pages
        )
        self.assertIn('ORBIT_DEV_COMMANDS="1"', self.script)
        self.assertIn('{"page": "dev", "action": "command", "name": name}', self.script)

    def test_the_files_are_where_orbit_keeps_them(self):
        self.assertIn(f'join("{smoke.SESSION_FILE}")', self.source("app/src/session.rs"))
        self.assertIn(f'join("{smoke.PREFS_FILE}")', self.source("app/src/prefs.rs"))
        brand = self.source("crates/orbit-core/src/brand.rs")
        self.assertIn('\n        "Sedna"\n', brand)
        if sys.platform == "darwin":
            self.assertEqual(smoke.SUPPORT_DIR, "Library/Application Support/Sedna")
            self.assertIn("orbit_agent::protocol::profile_in(home)", brand)
            protocol = self.source("crates/orbit-agent/src/protocol.rs")
            self.assertIn('join("Application Support")', protocol)
            self.assertIn(".join(PROFILE_FOLDER)", protocol)
        elif sys.platform == "win32":
            self.assertEqual(smoke.SUPPORT_DIR, "AppData/Local/Sedna")
            self.assertIn('join("AppData").join("Local").join(NAME)', brand)
        else:
            self.assertEqual(smoke.SUPPORT_DIR, ".local/share/sedna")
            self.assertIn('join(".local").join("share").join("sedna")', brand)
        self.assertIn("crate::brand::profile_dir()", self.source("app/src/prefs.rs"))
        settings = self.source("app/src/settings.rs")
        self.assertIn(f'profile_dir()?.join("{smoke.SETTINGS_FILE}")', settings)
        extensions = self.source("crates/orbit-extensions/src/lib.rs")
        self.assertIn(f'ROOT_DIR: &str = "{smoke.EXTENSIONS_DIR}";', extensions)
        delay = f"Duration = std::time::Duration::from_secs({smoke.SAVE_DELAY});"
        saving = self.source("app/src/browser/session.rs")
        self.assertIn(f"const SAVE_DELAY: std::time::{delay}", saving)

    def test_the_keys_read_are_the_keys_written(self):
        session = self.source("crates/orbit-core/src/session.rs")
        keys = ("windows", "clean_exit", "spaces", "today", "closed", "active")
        for key in keys + ("current_space", "space", "url"):
            self.assertIn(f'"{key}":', session)
        for key in ("today", "pin", "favorite"):
            self.assertIn(f'json!({{ "{key}":', session)
        prefs = self.source("crates/orbit-core/src/prefs.rs")
        self.assertIn('"pinned_tabs": pins_json(&space.pins)', prefs)
        settings = self.source("crates/orbit-core/src/settings.rs")
        for key in ("suggestions", "onboarded"):
            self.assertIn(f'"{key}": self.{key}', settings)
        # link-route: the spaces' ids, the routes, and how a page sets them.
        self.assertIn('"id": space.id,', prefs)
        self.assertIn('"link_routes": routes_json(&self.link_routes)', settings)
        self.assertIn('"link_routes" => {', settings)
        self.assertIn('json!({ "site": route.site, "space": route.space })',
                      self.source("crates/orbit-core/src/routes.rs"))
        pages = self.source("app/src/browser/pages.rs")
        self.assertIn('("settings", "set") => change_setting(request, cx)', pages)
        # picture-in-picture-command: where a site's permissions are kept.
        sites = self.source("app/src/site_settings.rs")
        self.assertIn(f'join("{smoke.SITES_FILE}")', sites)
        sites_core = self.source("crates/orbit-core/src/site_settings.rs")
        self.assertIn('site.insert((*kind).into(), Value::Bool(allowed));', sites_core)

    def test_orbits_pages_have_what_the_checks_read(self):
        pages = {
            "settings.html": ('id="engine"', 'data-setting="suggestions"'),
            "history.html": ('id="days"',),
            "downloads.html": ('id="list"', 'id="empty"'),
            "reader.html": ('id="title"', 'id="body"', 'id="gone"'),
        }
        ext_crate = self.source("crates/orbit-extensions/src/lib.rs")
        self.assertIn('BRIDGE_DIR: &str = "orbit_bridge"', ext_crate)
        extensions = self.source("app/src/extensions.rs")
        self.assertIn('bridge.join("host.html")', extensions)
        for page, parts in pages.items():
            self.assertIn(f'"{page}"', extensions)
            text = self.source(f"app/src/extensions/{page}")
            for part in parts:
                self.assertIn(part, text, page)
        history = self.source("app/src/extensions/history.js")
        self.assertIn("orbit.node(orbit.isWeb(item.url) ? 'a' : 'span', 'title', title)", history)
        downloads = self.source("app/src/extensions/downloads.js")
        self.assertIn("orbit.node('div', 'title', item.name)", downloads)

    def test_the_log_lines_the_checks_look_for_are_still_written(self):
        pump = self.source("crates/gpui-cef/src/platform/cef/pump.rs")
        self.assertIn('log::info!("shutting CEF down")', pump)
        self.assertIn('"could not start: {detail}"', self.source("crates/orbit-core/src/crash.rs"))
        main = self.source("app/src/main.rs")
        self.assertIn('startup_mark("windows opened ahead")', main)
        self.assertIn('"startup: {step} at', main)


class CodecPackaging(unittest.TestCase):
    """The part of build-cef-codecs.sh that does not take a day."""

    script = pathlib.Path(smoke.__file__).parent / "build-cef-codecs.sh"

    def package(self, name, out):
        source = pathlib.Path(out) / "source"
        root = source / name
        framework = root / "Release/Chromium Embedded Framework.framework"
        (framework / "Resources").mkdir(parents=True)
        for folder in ("cmake", "include", "libcef_dll"):
            (root / folder).mkdir()
        (root / "CMakeLists.txt").write_text("project(cef)")
        (root / "CREDITS.html").write_text("credits")
        archive = pathlib.Path(out) / f"{name}.tar.bz2"
        subprocess.run(["tar", "-cjf", archive, "-C", source, name], check=True)
        return subprocess.run(
            ["bash", self.script, "--package", archive],
            capture_output=True,
            text=True,
            env={**os.environ, "ORBIT_CEF_OUTPUT": str(pathlib.Path(out) / "cef")},
        )

    def test_the_result_has_the_layout_cef_dll_sys_reads(self):
        version = re.search(r"^CEF_VERSION=(.+)$", self.script.read_text(), re.M).group(1)
        name = f"cef_binary_{version}+gabc+chromium-1_macosarm64_minimal"
        with tempfile.TemporaryDirectory() as out:
            result = self.package(name, out)
            self.assertEqual(result.returncode, 0, result.stderr)
            dest = pathlib.Path(out) / "cef" / version / "cef_macos_aarch64"
            archive = json.loads((dest / "archive.json").read_text())
            self.assertEqual(archive["name"], name)
            self.assertEqual(archive["type"], "minimal")
            for item in ("cmake", "include", "libcef_dll", "CMakeLists.txt"):
                self.assertTrue((dest / item).exists(), item)
            framework = dest / "Chromium Embedded Framework.framework"
            marker = json.loads((framework / "Resources/orbit-cef-build.json").read_text())
            self.assertIs(marker["proprietary_codecs"], True)
            self.assertEqual(marker["cef_version"], version)
            self.assertIn("export CEF_PATH=", result.stdout)

    def test_another_cef_version_is_refused(self):
        name = "cef_binary_1.2.3+gabc+chromium-1_macosarm64_minimal"
        with tempfile.TemporaryDirectory() as out:
            result = self.package(name, out)
        self.assertEqual(result.returncode, 1)
        self.assertIn("is not CEF", result.stderr)

    def test_the_marker_is_the_one_the_codec_check_and_xtask_read(self):
        self.assertIn("Resources/orbit-cef-build.json", pathlib.Path(codec_check.__file__).read_text())
        self.assertIn("orbit-cef-build.json", self.script.read_text())

    def test_h264_decode_frame_check_is_registered_and_parses_video_state(self):
        names = [name for name, _, _ in codec_check.CHECKS]
        self.assertIn("codec-h264-decode-frame", names)
        self.assertIn("codec-h264-decode-frame", codec_check.PROPRIETARY_CHECKS)

        fake_page = unittest.mock.MagicMock()
        fake_page.peek.return_value = {"ready": 4, "width": 320, "height": 240, "error": None}
        fake_ctx = unittest.mock.MagicMock()
        fake_ctx.page.return_value = fake_page
        fake_ctx.site.url.return_value = "http://127.0.0.1:1234/float.mp4"

        result = codec_check.check_h264_decode_frame(fake_ctx)
        self.assertEqual(result, "readyState=4 (320x240)")

        fake_page.peek.return_value = {"ready": 0, "width": 0, "height": 0, "error": 4}
        with self.assertRaisesRegex(smoke.Failed, "error code 4"):
            codec_check.check_h264_decode_frame(fake_ctx)


class HarnessCommonTests(unittest.TestCase):
    def test_harness_common_helpers(self) -> None:
        env = {"PATH": "/usr/bin", "http_proxy": "http://127.0.0.1:8888", "HTTPS_PROXY": "http://x"}
        cleaned = _harness_common.clean_proxy_env(env)
        self.assertEqual(cleaned, {"PATH": "/usr/bin"})

        attempts = {"n": 0}

        def _fn() -> int:
            attempts["n"] += 1
            return attempts["n"]

        self.assertEqual(_harness_common.poll_until(_fn, lambda v: v >= 3, timeout=1.0, interval=0.005), 3)
        with self.assertRaises(TimeoutError):
            _harness_common.poll_until(lambda: False, bool, timeout=0.05, interval=0.01, label="never")

    def test_new_session_kwargs_and_win32_teardown(self) -> None:
        with unittest.mock.patch.object(_harness_common.sys, "platform", "linux"):
            self.assertEqual(_harness_common.new_session_kwargs(), {"start_new_session": True})

        with unittest.mock.patch.object(_harness_common.sys, "platform", "win32"):
            kwargs = _harness_common.new_session_kwargs()
            self.assertIn("creationflags", kwargs)
            self.assertNotIn("start_new_session", kwargs)

            fake_proc = unittest.mock.MagicMock()
            fake_proc.pid = 4242
            fake_proc.poll.return_value = None
            with unittest.mock.patch.object(_harness_common.subprocess, "run") as mock_run:
                _harness_common.end_process_group(fake_proc, grace=0.0)
                fake_proc.terminate.assert_not_called()
                mock_run.assert_called_once_with(
                    ["taskkill", "/T", "/F", "/PID", "4242"],
                    capture_output=True,
                    timeout=10,
                )

    def test_isolated_home_env(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = pathlib.Path(tmp) / "h"
            with unittest.mock.patch.object(_harness_common.sys, "platform", "darwin"):
                self.assertEqual(_harness_common.isolated_home_env(home), {"HOME": str(home)})

            with unittest.mock.patch.object(_harness_common.sys, "platform", "linux"):
                self.assertEqual(
                    _harness_common.isolated_home_env(home),
                    {
                        "HOME": str(home),
                        "XDG_DATA_HOME": str(home / ".local" / "share"),
                        "XDG_STATE_HOME": str(home / ".local" / "state"),
                    },
                )

            with unittest.mock.patch.object(_harness_common.sys, "platform", "win32"):
                env = _harness_common.isolated_home_env(home)
                self.assertEqual(
                    env,
                    {
                        "HOME": str(home),
                        "USERPROFILE": str(home),
                        "LOCALAPPDATA": str(home / "AppData" / "Local"),
                        "APPDATA": str(home / "AppData" / "Roaming"),
                    },
                )
                self.assertTrue((home / "AppData" / "Local").is_dir())
                self.assertTrue((home / "AppData" / "Roaming").is_dir())

    def test_pipe_name_for_path(self) -> None:
        # Known FNV-1a 64-bit hash of b"C:\\temp\\cli.sock":
        # verified against crates/orbit-agent/src/socket.rs::pipe_name_for_path
        pipe = _harness_common.pipe_name_for_path(r"C:\temp\cli.sock")
        self.assertTrue(pipe.startswith(r"\\.\pipe\sedna-cli-"), pipe)
        self.assertRegex(pipe, r"^\\\\\.\\pipe\\sedna-cli-[0-9a-f]{16}$")

        # Empty string falls back to "pipe" and FNV-1a offset basis 0xcbf29ce484222325
        self.assertEqual(
            _harness_common.pipe_name_for_path(""),
            r"\\.\pipe\sedna-pipe-cbf29ce484222325",
        )

        # Dotfile keeps leading dot (sanitized to '-') and stem truncation at 32 chars
        dot_pipe = _harness_common.pipe_name_for_path("/tmp/.hidden")
        self.assertTrue(dot_pipe.startswith(r"\\.\pipe\sedna--hidden-"), dot_pipe)

        long_name = "a" * 40 + ".sock"
        long_pipe = _harness_common.pipe_name_for_path(f"/tmp/{long_name}")
        self.assertTrue(long_pipe.startswith(rf"\\.\pipe\sedna-{'a' * 32}-"), long_pipe)

        special_pipe = _harness_common.pipe_name_for_path(r"C:\dir\my cli@1.sock")
        self.assertTrue(special_pipe.startswith(r"\\.\pipe\sedna-my-cli-1-"), special_pipe)


if __name__ == "__main__":
    unittest.main()

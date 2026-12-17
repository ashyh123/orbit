"""End-to-end M3 lightweight local recipes verification."""

from __future__ import annotations

import http.server
import json
import pathlib
import shutil
import stat
import subprocess
import tempfile
import threading
import urllib.parse
from typing import Any

from .client import CheckFailed, OrbitAppRunner, require_ok, result_text
from .pa_scaffolding import (
    DASHBOARD_MARKER,
    TEST_COOKIE_VALUE,
    TEST_PASSWORD,
    TEST_USERNAME,
    TEST_WEBHOOK_SECRET,
    TOTP_BASE32_SECRET,
    verify_totp,
    verify_webhook_signature,
)


class _LocalRecipesState:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.status_version = 1
        self.webhook_deliveries: list[dict[str, Any]] = []
        self.webhook_errors: list[str] = []


class _LocalRecipesServer:
    """Tiny local HTTP server for `/login`, `/dashboard`, `/status`, and `/webhook`."""

    def __init__(self) -> None:
        self.state = _LocalRecipesState()
        state = self.state

        class _Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return

            def _send(
                self,
                status: int,
                body: bytes,
                content_type: str = "text/html; charset=utf-8",
                headers: dict[str, str] | None = None,
            ) -> None:
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                if headers:
                    for k, v in headers.items():
                        self.send_header(k, v)
                self.end_headers()
                self.wfile.write(body)

            def _is_authenticated(self) -> bool:
                cookie_hdr = self.headers.get("Cookie", "")
                for part in cookie_hdr.split(";"):
                    k, _, v = part.strip().partition("=")
                    if k == "sedna_sid" and v == TEST_COOKIE_VALUE:
                        return True
                return False

            def do_GET(self) -> None:  # noqa: N802
                path = urllib.parse.urlsplit(self.path).path
                if path == "/login":
                    html = (
                        "<!doctype html><html><head><title>Sedna Recipe Login</title></head><body>"
                        "<h1>Sign in</h1>"
                        '<form method="POST" action="/login">'
                        '<label>Username <input type="text" name="username" autocomplete="username"></label>'
                        '<label>Password <input type="password" name="password" autocomplete="current-password"></label>'
                        '<label>TOTP <input type="text" name="totp" autocomplete="one-time-code"></label>'
                        '<button type="submit">Sign in</button>'
                        "</form></body></html>"
                    ).encode("utf-8")
                    self._send(200, html)
                    return

                if path == "/dashboard":
                    if self._is_authenticated():
                        html = (
                            "<!doctype html><html><head><title>Dashboard</title></head><body>"
                            f"<main><h1>Dashboard</h1><p>{DASHBOARD_MARKER}</p></main>"
                            "</body></html>"
                        ).encode("utf-8")
                        self._send(200, html)
                    else:
                        self._send(302, b"", headers={"Location": "/login"})
                    return

                if path == "/status":
                    with state.lock:
                        version = state.status_version
                    body = json.dumps({"version": version}).encode("utf-8")
                    self._send(200, body, content_type="application/json")
                    return

                self._send(404, b"not found", content_type="text/plain")

            def do_POST(self) -> None:  # noqa: N802
                path = urllib.parse.urlsplit(self.path).path
                length = int(self.headers.get("Content-Length") or "0")
                raw = self.rfile.read(length) if length > 0 else b""

                if path == "/login":
                    form = urllib.parse.parse_qs(raw.decode("utf-8", errors="replace"))
                    user = (form.get("username") or [""])[0]
                    pw = (form.get("password") or [""])[0]
                    totp = (form.get("totp") or [""])[0]
                    ok = (
                        user == TEST_USERNAME
                        and pw == TEST_PASSWORD
                        and verify_totp(TOTP_BASE32_SECRET, totp)
                    )
                    if ok:
                        self._send(
                            302,
                            b"",
                            headers={
                                "Location": "/dashboard",
                                "Set-Cookie": f"sedna_sid={TEST_COOKIE_VALUE}; HttpOnly; Path=/; SameSite=Lax; Max-Age=3600",
                            },
                        )
                    else:
                        self._send(401, b"<html><body>Invalid credentials</body></html>")
                    return

                if path == "/webhook":
                    sig = self.headers.get("X-Sedna-Signature-256", "")
                    if not verify_webhook_signature(TEST_WEBHOOK_SECRET, raw, sig):
                        with state.lock:
                            state.webhook_errors.append(f"Invalid signature: {sig!r}")
                        self._send(401, b'{"ok":false}', content_type="application/json")
                        return
                    try:
                        payload = json.loads(raw.decode("utf-8"))
                    except Exception as exc:
                        with state.lock:
                            state.webhook_errors.append(f"Invalid JSON: {exc}")
                        self._send(400, b'{"ok":false}', content_type="application/json")
                        return
                    with state.lock:
                        state.webhook_deliveries.append({"signature": sig, "payload": payload})
                    self._send(200, b'{"ok":true}', content_type="application/json")
                    return

                self._send(404, b"not found", content_type="text/plain")

        self._httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self.port = int(self._httpd.server_address[1])
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)

    def __enter__(self) -> "_LocalRecipesServer":
        self._thread.start()
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self._httpd.shutdown()
        self._httpd.server_close()
        self._thread.join(timeout=3.0)

    def url(self, path: str, host: str = "127.0.0.1") -> str:
        return f"http://{host}:{self.port}{path}"


def _run_cli(
    runner: OrbitAppRunner,
    args: list[str],
    env: dict[str, str],
    *,
    timeout: int = 45,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(runner.cli), *args],
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )


def _assert_zero_files(directory: pathlib.Path, label: str) -> None:
    entries = list(directory.iterdir())
    if entries:
        raise CheckFailed(f"{label} should not write files in {directory}, found: {entries!r}")


def check_local_recipes(ctx: Any) -> None:
    """Verify M3 lightweight local recipes: secret guard, login recipe, vault isolation, and SHA-256 poll webhook."""
    if ctx.live or ctx.app is None:
        raise RuntimeError("local-recipes requires an isolated bundle run")

    vault_payload = {
        "profiles": {
            "main": [
                {
                    "id": "cred_local_127",
                    "domain": "127.0.0.1",
                    "label": "Local Test Login",
                    "username": TEST_USERNAME,
                    "password": TEST_PASSWORD,
                    "totp_secret": TOTP_BASE32_SECRET,
                }
            ]
        }
    }

    with tempfile.NamedTemporaryFile(
        mode="w", suffix=".json", prefix="sedna-m3-vault-", delete=False, encoding="utf-8"
    ) as tf:
        json.dump(vault_payload, tf)
        vault_path = pathlib.Path(tf.name)

    run_dir = ctx.app.out_dir / "local-recipes"
    skills_dir = ctx.app.out_dir / "local-recipes-skills"
    shutil.rmtree(skills_dir, ignore_errors=True)
    skills_dir.mkdir(parents=True, exist_ok=True)
    state_file = ctx.app.out_dir / "local-recipes-poll.state"
    state_file.unlink(missing_ok=True)

    try:
        with _LocalRecipesServer() as srv:
            login_url = srv.url("/login")
            status_url = srv.url("/status")
            webhook_url = srv.url("/webhook")

            seed = {
                "settings.json": json.dumps(
                    {
                        "onboarded": True,
                        "agents": True,
                        "agent_security_mode": "unrestricted",
                    }
                )
            }

            with OrbitAppRunner(
                ctx.app.bundle,
                run_dir,
                extra_env={
                    "ORBIT_DEV_VERIFY": "1",
                    "ORBIT_DEV_VAULT_FILE": str(vault_path),
                    "SEDNA_SKILLS_DIR": str(skills_dir),
                },
                keep_scratch=ctx.app.keep_scratch,
                seed_files=seed,
            ) as runner:
                cli_env = dict(runner.env, SEDNA_SKILLS_DIR=str(skills_dir))

                # 1. Reject inline plaintext password literal
                bad_pw = _run_cli(
                    runner,
                    [
                        "skill",
                        "save",
                        "bad-secret",
                        "--kind",
                        "login",
                        "-e",
                        'await p.fill("password", "super-secret-pw");',
                    ],
                    cli_env,
                )
                if bad_pw.returncode == 0:
                    raise CheckFailed("Expected bad-secret skill save to be rejected")
                _assert_zero_files(skills_dir, "bad-secret")

                # 2. Reject inline otpauth:// TOTP secret literal
                bad_otp = _run_cli(
                    runner,
                    [
                        "skill",
                        "save",
                        "bad-otp",
                        "--kind",
                        "login",
                        "-e",
                        'const u = "otpauth://totp/x?secret=JBSWY3DPEHPK3PXP";',
                    ],
                    cli_env,
                )
                if bad_otp.returncode == 0:
                    raise CheckFailed("Expected bad-otp skill save to be rejected")
                _assert_zero_files(skills_dir, "bad-otp")

                # 3. Save zero-plaintext login recipe, check 0600 perms, and run against /login -> /dashboard
                save_login = _run_cli(
                    runner,
                    [
                        "skill",
                        "save",
                        "login-demo",
                        "--kind",
                        "login",
                        "--domains",
                        "127.0.0.1",
                        "-e",
                        'const p = await orbit.open(params.url); await p.auth.login("cred_local_127"); return { ok: true, text: await p.read() };',
                    ],
                    cli_env,
                )
                if save_login.returncode != 0:
                    raise CheckFailed(
                        f"login-demo save failed ({save_login.returncode}): {save_login.stderr.strip()}"
                    )

                for fname in ("login-demo.js", "login-demo.meta.json"):
                    fpath = skills_dir / fname
                    if not fpath.exists():
                        raise CheckFailed(f"Missing saved skill file: {fpath}")
                    mode = stat.S_IMODE(fpath.stat().st_mode)
                    if mode != 0o600:
                        raise CheckFailed(f"Expected 0600 on {fpath}, got {oct(mode)}")
                    content = fpath.read_text(encoding="utf-8")
                    for secret in (TEST_PASSWORD, TOTP_BASE32_SECRET):
                        if secret in content:
                            raise CheckFailed(f"{fpath} leaked plaintext secret!")

                run_login = _run_cli(
                    runner,
                    [
                        "skill",
                        "run",
                        "login-demo",
                        "--args",
                        json.dumps({"url": login_url}),
                        "--json",
                    ],
                    cli_env,
                )
                if run_login.returncode != 0:
                    raise CheckFailed(
                        f"login-demo run failed ({run_login.returncode}): {run_login.stderr.strip() or run_login.stdout.strip()}"
                    )
                run_payload = json.loads(run_login.stdout)
                run_val = run_payload.get("value", run_payload)
                if not isinstance(run_val, dict) or run_val.get("ok") is not True:
                    raise CheckFailed(f"Unexpected login-demo output: {run_payload!r}")
                if DASHBOARD_MARKER not in str(run_val.get("text", "")):
                    raise CheckFailed(
                        f"login-demo did not reach {DASHBOARD_MARKER}: {run_val!r}"
                    )

                # 4. Ephemeral profile_mode refuses Vault login inside orbit.skill("login-demo", ...)
                with runner.mcp_client() as eph_mcp:
                    eph_open = eph_mcp.call_tool(
                        "open", {"url": login_url, "profile_mode": "ephemeral"}
                    )[0]
                    require_ok(eph_open, "open ephemeral for login-demo")
                    eph_res = eph_mcp.call_tool(
                        "script",
                        {
                            "code": (
                                "return await orbit.skill('login-demo', "
                                + json.dumps({"url": login_url})
                                + ");"
                            )
                        },
                    )[0]
                    if not eph_res.get("isError"):
                        raise CheckFailed(
                            f"Expected login-demo in ephemeral space to be refused by Vault isolation, got: {result_text(eph_res)!r}"
                        )

                # 5. Save poll-demo and verify SHA-256 diffing + HMAC webhook delivery
                save_poll = _run_cli(
                    runner,
                    [
                        "skill",
                        "save",
                        "poll-demo",
                        "--kind",
                        "poll",
                        "-e",
                        "const p = await orbit.open(params.url); const r = await p.fetch(params.url); return r.json();",
                    ],
                    cli_env,
                )
                if save_poll.returncode != 0:
                    raise CheckFailed(
                        f"poll-demo save failed ({save_poll.returncode}): {save_poll.stderr.strip()}"
                    )

                poll_args = [
                    "skill",
                    "poll",
                    "poll-demo",
                    "--once",
                    "--params",
                    json.dumps({"url": status_url}),
                    "--webhook",
                    webhook_url,
                    "--webhook-secret",
                    TEST_WEBHOOK_SECRET,
                    "--state-file",
                    str(state_file),
                    "--json",
                ]

                # Run 1 (v=1): changed=true, 1st HMAC webhook delivered
                p1 = _run_cli(runner, poll_args, cli_env)
                if p1.returncode != 0:
                    raise CheckFailed(f"poll-demo run 1 failed: {p1.stderr.strip() or p1.stdout.strip()}")
                j1 = json.loads(p1.stdout)
                if j1.get("changed") is not True:
                    raise CheckFailed(f"Expected run 1 changed=true, got: {j1!r}")
                with srv.state.lock:
                    if srv.state.webhook_errors:
                        raise CheckFailed(f"Webhook errors on run 1: {srv.state.webhook_errors}")
                    if len(srv.state.webhook_deliveries) != 1:
                        raise CheckFailed(
                            f"Expected 1 webhook after run 1, got {len(srv.state.webhook_deliveries)}"
                        )

                # Run 2 (v=1 unchanged): changed=false, NO second webhook
                p2 = _run_cli(runner, poll_args, cli_env)
                if p2.returncode != 0:
                    raise CheckFailed(f"poll-demo run 2 failed: {p2.stderr.strip() or p2.stdout.strip()}")
                j2 = json.loads(p2.stdout)
                if j2.get("changed") is not False:
                    raise CheckFailed(f"Expected run 2 changed=false, got: {j2!r}")
                with srv.state.lock:
                    if len(srv.state.webhook_deliveries) != 1:
                        raise CheckFailed(
                            f"Expected still 1 webhook after run 2, got {len(srv.state.webhook_deliveries)}"
                        )

                # Run 3 (v=2 changed): changed=true, 2nd HMAC webhook with version: 2
                with srv.state.lock:
                    srv.state.status_version = 2
                p3 = _run_cli(runner, poll_args, cli_env)
                if p3.returncode != 0:
                    raise CheckFailed(f"poll-demo run 3 failed: {p3.stderr.strip() or p3.stdout.strip()}")
                j3 = json.loads(p3.stdout)
                if j3.get("changed") is not True:
                    raise CheckFailed(f"Expected run 3 changed=true, got: {j3!r}")
                with srv.state.lock:
                    if srv.state.webhook_errors:
                        raise CheckFailed(f"Webhook errors on run 3: {srv.state.webhook_errors}")
                    if len(srv.state.webhook_deliveries) != 2:
                        raise CheckFailed(
                            f"Expected 2 webhooks after run 3, got {len(srv.state.webhook_deliveries)}"
                        )
                    last_result = (srv.state.webhook_deliveries[-1]["payload"] or {}).get("result") or {}
                    if last_result.get("version") != 2:
                        raise CheckFailed(
                            f"Expected version=2 in 2nd webhook payload, got: {srv.state.webhook_deliveries[-1]!r}"
                        )
    finally:
        vault_path.unlink(missing_ok=True)
        state_file.unlink(missing_ok=True)

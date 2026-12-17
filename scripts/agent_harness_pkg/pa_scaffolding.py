"""End-to-end M2 Personal Agent Scaffolding & Vault Broker verification."""

from __future__ import annotations

import base64
import hashlib
import hmac
import http.server
import json
import pathlib
import struct
import subprocess
import tempfile
import threading
import time
import urllib.parse
from typing import Any

from .client import (
    CheckFailed,
    OrbitAppRunner,
    parse_tab_id,
    require_ok,
    result_text,
)

TOTP_BASE32_SECRET = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
TEST_USERNAME = "alice@example.com"
TEST_PASSWORD = "s3dna-super-secret-pw!"
TEST_WEBHOOK_SECRET = "test-secret"
TEST_COOKIE_VALUE = "authenticated"
DASHBOARD_MARKER = "SECRET_DASHBOARD_OK"


def compute_totp(
    base32_secret: str,
    timestamp: int | None = None,
    step: int = 30,
    digits: int = 6,
) -> str:
    """Compute an RFC 6238 6-digit TOTP code from a Base32 secret."""
    normalized = "".join(base32_secret.strip().split()).upper()
    pad = (-len(normalized)) % 8
    key = base64.b32decode(normalized + ("=" * pad), casefold=True)
    ts = int(time.time()) if timestamp is None else int(timestamp)
    counter = ts // step
    msg = struct.pack(">Q", counter)
    digest = hmac.new(key, msg, hashlib.sha1).digest()
    offset = digest[-1] & 0x0F
    binary = struct.unpack(">I", digest[offset : offset + 4])[0] & 0x7FFFFFFF
    return str(binary % (10**digits)).zfill(digits)


def verify_totp(
    base32_secret: str,
    code: str,
    timestamp: int | None = None,
    window: int = 1,
) -> bool:
    """Verify a 6-digit TOTP code within +/- `window` 30s steps."""
    cleaned = code.strip()
    if len(cleaned) != 6 or not cleaned.isdigit():
        return False
    ts = int(time.time()) if timestamp is None else int(timestamp)
    for delta in range(-window, window + 1):
        if hmac.compare_digest(compute_totp(base32_secret, ts + delta * 30), cleaned):
            return True
    return False


def verify_webhook_signature(secret: str, raw_body: bytes, header_value: str) -> bool:
    """Verify `X-Sedna-Signature-256: sha256=<hex>` against `raw_body`."""
    expected = "sha256=" + hmac.new(
        secret.encode("utf-8"), raw_body, hashlib.sha256
    ).hexdigest()
    return hmac.compare_digest(expected, header_value.strip())


class _PaFixtureState:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.webhook_deliveries: list[dict[str, Any]] = []
        self.webhook_errors: list[str] = []
        self.webhook_event = threading.Event()
        self.login_attempts: list[dict[str, Any]] = []


class PaFixtureServer:
    """Local deterministic HTTP server for `/login`, `/dashboard`, and `/webhook`."""

    def __init__(self) -> None:
        self.state = _PaFixtureState()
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
                        "<!doctype html><html><head><title>Sedna Test Login</title></head><body>"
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
                    with state.lock:
                        state.login_attempts.append({"ok": ok, "username": user})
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
                        self._send(
                            401,
                            b"<html><body>Invalid credentials</body></html>",
                        )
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
                        state.webhook_deliveries.append(
                            {"signature": sig, "payload": payload}
                        )
                        state.webhook_event.set()
                    self._send(200, b'{"ok":true}', content_type="application/json")
                    return

                self._send(404, b"not found", content_type="text/plain")

        self._httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self.port = int(self._httpd.server_address[1])
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)

    def __enter__(self) -> "PaFixtureServer":
        self._thread.start()
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self._httpd.shutdown()
        self._httpd.server_close()
        self._thread.join(timeout=3.0)

    def url(self, path: str, host: str = "127.0.0.1") -> str:
        return f"http://{host}:{self.port}{path}"


def _result_json(res: dict[str, Any], label: str) -> dict[str, Any]:
    require_ok(res, label)
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    txt = result_text(res)
    try:
        parsed = json.loads(txt)
    except Exception as exc:
        raise CheckFailed(f"{label} did not return JSON: {txt!r}") from exc
    if not isinstance(parsed, dict):
        raise CheckFailed(f"{label} returned non-object JSON: {parsed!r}")
    return parsed


def _assert_no_secrets(obj: Any, label: str) -> None:
    dumped = json.dumps(obj, ensure_ascii=False)
    for secret in (TEST_PASSWORD, TOTP_BASE32_SECRET):
        if secret in dumped:
            raise CheckFailed(f"{label} leaked plaintext secret material!")


def _require_refused(res: dict[str, Any], label: str) -> None:
    if not res.get("isError"):
        raise CheckFailed(f"Expected {label} to be refused, got: {result_text(res)!r}")


def check_pa_scaffolding(ctx: Any) -> None:
    """Verify M2 PA scaffolding: Warm Space, Vault Broker isolation, blind login, context, and HMAC webhook."""
    if ctx.live or ctx.app is None:
        raise RuntimeError("pa-scaffolding requires an isolated bundle run")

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
            ],
            "profile.work": [
                {
                    "id": "cred_work_1",
                    "domain": "work.example.com",
                    "label": "Work Portal",
                    "username": "work@example.com",
                    "password": "work-secret-password-999",
                }
            ],
        }
    }

    with tempfile.NamedTemporaryFile(
        mode="w", suffix=".json", prefix="sedna-vault-", delete=False, encoding="utf-8"
    ) as tf:
        json.dump(vault_payload, tf)
        vault_path = pathlib.Path(tf.name)

    try:
        with PaFixtureServer() as srv:
            login_url = srv.url("/login", host="127.0.0.1")
            dashboard_url = srv.url("/dashboard", host="127.0.0.1")
            webhook_url = srv.url("/webhook", host="127.0.0.1")
            localhost_login_url = srv.url("/login", host="localhost")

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
                ctx.app.out_dir / "pa-scaffolding",
                extra_env={
                    "ORBIT_DEV_VERIFY": "1",
                    "ORBIT_DEV_VAULT_FILE": str(vault_path),
                },
                keep_scratch=ctx.app.keep_scratch,
                seed_files=seed,
            ) as runner:
                with runner.mcp_client() as mcp:
                    # 1. Open /login and set Space warm
                    open_res, _, _ = mcp.call_tool("open", {"url": login_url})
                    tab = parse_tab_id(require_ok(open_res, "open /login"))

                    warm_res, _, _ = mcp.call_tool(
                        "space", {"action": "set_warm", "enabled": True}
                    )
                    require_ok(warm_res, "space set_warm")
                    info_text = require_ok(
                        mcp.call_tool("space", {"action": "info"})[0],
                        "space info text",
                    )
                    if "warm=true" not in info_text:
                        raise CheckFailed(
                            f"Expected warm=true in space info text, got: {info_text!r}"
                        )
                    info_data = _result_json(
                        mcp.call_tool(
                            "script",
                            {"code": "return await orbit.space({ action: 'info' });"},
                        )[0],
                        "space info script",
                    )
                    if (info_data.get("space") or {}).get("keep_warm") is not True:
                        raise CheckFailed(
                            f"Expected keep_warm=true in space info, got: {info_data!r}"
                        )

                    # 2. auth(list) in Main returns sanitized handle and excludes profile.work
                    list_res = mcp.call_tool("auth", {"action": "list"})[0]
                    _assert_no_secrets(list_res, "auth list")
                    list_data = _result_json(list_res, "auth list")
                    if not list_data.get("vault_available"):
                        raise CheckFailed(f"Expected vault_available=true: {list_data!r}")
                    creds = list_data.get("credentials") or []
                    ids = [c.get("id") for c in creds]
                    if "cred_local_127" not in ids:
                        raise CheckFailed(f"Missing cred_local_127 in {creds!r}")
                    if "cred_work_1" in ids or any(
                        c.get("domain") == "work.example.com" for c in creds
                    ):
                        raise CheckFailed(f"Cross-profile credential leaked: {creds!r}")
                    local_cred = next(c for c in creds if c.get("id") == "cred_local_127")
                    if local_cred.get("has_totp") is not True:
                        raise CheckFailed(f"Expected has_totp=true: {local_cred!r}")

                    # 3. auth(login) fills username + password + live TOTP and lands on /dashboard
                    login_res = mcp.call_tool(
                        "auth",
                        {"action": "login", "id": "cred_local_127", "tab": tab},
                    )[0]
                    _assert_no_secrets(login_res, "auth login")
                    login_data = _result_json(login_res, "auth login")
                    if not (login_data.get("ok") and login_data.get("logged_in")):
                        raise CheckFailed(f"Expected ok & logged_in=true: {login_data!r}")

                    read_txt = require_ok(
                        mcp.call_tool("read", {"tab": tab})[0],
                        "read /dashboard",
                    )
                    if DASHBOARD_MARKER not in read_txt:
                        raise CheckFailed(
                            f"Expected {DASHBOARD_MARKER} on dashboard after login, got: {read_txt[:300]!r}"
                        )

                    # 4. auth(login) on mismatched domain (localhost vs 127.0.0.1) is REFUSED
                    require_ok(
                        mcp.call_tool("navigate", {"tab": tab, "url": localhost_login_url})[0],
                        "navigate localhost /login",
                    )
                    mismatch_res = mcp.call_tool(
                        "auth",
                        {"action": "login", "id": "cred_local_127", "tab": tab},
                    )[0]
                    _require_refused(mismatch_res, "auth login on mismatched domain")

                    # 6a. cookies(domains) discovers 127.0.0.1 without leaking cookie values
                    domains_data: dict[str, Any] = {}
                    domain_list: list[Any] = []
                    deadline = time.monotonic() + 5.0
                    while True:
                        domains_res = mcp.call_tool("cookies", {"action": "domains"})[0]
                        domains_data = _result_json(domains_res, "cookies domains")
                        if TEST_COOKIE_VALUE in json.dumps(domains_data):
                            raise CheckFailed("cookies(domains) leaked cookie value!")
                        domain_list = domains_data.get("domains") or []
                        if any("127.0.0.1" in str(d) for d in domain_list):
                            break
                        if time.monotonic() >= deadline:
                            raise CheckFailed(
                                f"Expected 127.0.0.1 in cookies domains: {domain_list!r}"
                            )
                        time.sleep(0.25)

                # 5. Ephemeral space returns vault_available=false, credentials=[] and refuses login
                with runner.mcp_client() as eph_mcp:
                    eph_open = eph_mcp.call_tool(
                        "open", {"url": login_url, "profile_mode": "ephemeral"}
                    )[0]
                    eph_tab = parse_tab_id(require_ok(eph_open, "open ephemeral"))

                    eph_list = _result_json(
                        eph_mcp.call_tool("auth", {"action": "list"})[0],
                        "ephemeral auth list",
                    )
                    if eph_list.get("vault_available") is not False or eph_list.get("credentials") != []:
                        raise CheckFailed(
                            f"Expected vault_available=false & credentials=[] in ephemeral: {eph_list!r}"
                        )

                    eph_login = eph_mcp.call_tool(
                        "auth",
                        {"action": "login", "id": "cred_local_127", "tab": eph_tab},
                    )[0]
                    _require_refused(eph_login, "ephemeral auth login")

                # 6b. sedna context --json discovers 127.0.0.1 without leaking cookie values
                ctx_proc = subprocess.run(
                    [str(runner.cli), "context", "--json"],
                    env=runner.env,
                    capture_output=True,
                    text=True,
                    timeout=30,
                    check=False,
                )
                if ctx_proc.returncode != 0:
                    raise CheckFailed(
                        f"sedna context failed ({ctx_proc.returncode}): {ctx_proc.stderr.strip()}"
                    )
                if TEST_COOKIE_VALUE in ctx_proc.stdout:
                    raise CheckFailed("sedna context leaked cookie value!")
                ctx_json = json.loads(ctx_proc.stdout)
                if not any("127.0.0.1" in str(d) for d in (ctx_json.get("domains") or [])):
                    raise CheckFailed(f"sedna context missing 127.0.0.1: {ctx_json!r}")

                # 7. sedna collect --webhook delivers HMAC-SHA256 signed payload with SECRET_DASHBOARD_OK
                collect_proc = subprocess.run(
                    [
                        str(runner.cli),
                        "collect",
                        dashboard_url,
                        "--webhook",
                        webhook_url,
                        "--webhook-secret",
                        TEST_WEBHOOK_SECRET,
                        "--json",
                    ],
                    env=runner.env,
                    capture_output=True,
                    text=True,
                    timeout=45,
                    check=False,
                )
                if collect_proc.returncode != 0:
                    raise CheckFailed(
                        f"sedna collect failed ({collect_proc.returncode}): {collect_proc.stderr.strip() or collect_proc.stdout.strip()}"
                    )
                if DASHBOARD_MARKER not in collect_proc.stdout:
                    raise CheckFailed(
                        f"sedna collect did not capture {DASHBOARD_MARKER}: {collect_proc.stdout[:400]!r}"
                    )

                if not srv.state.webhook_event.wait(timeout=5.0):
                    raise CheckFailed("Webhook server did not receive delivery")
                with srv.state.lock:
                    if srv.state.webhook_errors:
                        raise CheckFailed(f"Webhook verification errors: {srv.state.webhook_errors}")
                    if not srv.state.webhook_deliveries:
                        raise CheckFailed("No webhook deliveries recorded")
                    delivered = json.dumps(srv.state.webhook_deliveries[-1]["payload"])
                    if DASHBOARD_MARKER not in delivered:
                        raise CheckFailed(
                            f"Webhook payload missing {DASHBOARD_MARKER}: {delivered[:400]!r}"
                        )
    finally:
        vault_path.unlink(missing_ok=True)

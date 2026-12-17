"""Unit tests for the M2 PA scaffolding fixture server, TOTP, and webhook verification."""

from __future__ import annotations

import hashlib
import hmac
import json
import urllib.error
import urllib.parse
import urllib.request
import unittest

from agent_harness_pkg.pa_scaffolding import (
    DASHBOARD_MARKER,
    TEST_PASSWORD,
    TEST_USERNAME,
    TEST_WEBHOOK_SECRET,
    TOTP_BASE32_SECRET,
    PaFixtureServer,
    compute_totp,
    verify_totp,
    verify_webhook_signature,
)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # type: ignore[override]
        return None


class PaScaffoldingFixtureTests(unittest.TestCase):
    def test_totp_rfc6238_vector(self) -> None:
        # RFC 6238 SHA1 test vector for secret "12345678901234567890" at t=59 is 94287082 (8 digits) -> 287082 (6 digits)
        self.assertEqual(compute_totp(TOTP_BASE32_SECRET, timestamp=59), "287082")
        self.assertTrue(verify_totp(TOTP_BASE32_SECRET, "287082", timestamp=59))
        self.assertFalse(verify_totp(TOTP_BASE32_SECRET, "000000", timestamp=59))

    def test_login_dashboard_and_webhook_server(self) -> None:
        opener = urllib.request.build_opener(_NoRedirect())
        with PaFixtureServer() as srv:
            # Unauthenticated /dashboard redirects to /login
            with self.assertRaises(urllib.error.HTTPError) as ctx:
                opener.open(srv.url("/dashboard"), timeout=5.0)
            try:
                self.assertEqual(ctx.exception.code, 302)
                self.assertEqual(ctx.exception.headers["Location"], "/login")
            finally:
                ctx.exception.close()

            # Valid /login sets HttpOnly cookie and redirects to /dashboard
            code = compute_totp(TOTP_BASE32_SECRET)
            body = urllib.parse.urlencode(
                {"username": TEST_USERNAME, "password": TEST_PASSWORD, "totp": code}
            ).encode("utf-8")
            req = urllib.request.Request(srv.url("/login"), data=body, method="POST")
            with self.assertRaises(urllib.error.HTTPError) as ctx2:
                opener.open(req, timeout=5.0)
            try:
                self.assertEqual(ctx2.exception.code, 302)
                cookie_hdr = ctx2.exception.headers.get("Set-Cookie", "")
                self.assertIn("sedna_sid=authenticated", cookie_hdr)
                self.assertIn("HttpOnly", cookie_hdr)
            finally:
                ctx2.exception.close()

            # Authenticated /dashboard returns SECRET_DASHBOARD_OK
            dash_req = urllib.request.Request(
                srv.url("/dashboard"),
                headers={"Cookie": "sedna_sid=authenticated"},
            )
            with urllib.request.urlopen(dash_req, timeout=5.0) as resp:
                self.assertEqual(resp.status, 200)
                self.assertIn(DASHBOARD_MARKER, resp.read().decode("utf-8"))

            # /webhook verifies HMAC-SHA256 signature
            payload_bytes = json.dumps({"ok": True, "marker": DASHBOARD_MARKER}).encode("utf-8")
            sig = "sha256=" + hmac.new(
                TEST_WEBHOOK_SECRET.encode("utf-8"), payload_bytes, hashlib.sha256
            ).hexdigest()
            self.assertTrue(verify_webhook_signature(TEST_WEBHOOK_SECRET, payload_bytes, sig))
            wh_req = urllib.request.Request(
                srv.url("/webhook"),
                data=payload_bytes,
                headers={
                    "Content-Type": "application/json",
                    "X-Sedna-Signature-256": sig,
                },
                method="POST",
            )
            with urllib.request.urlopen(wh_req, timeout=5.0) as resp:
                self.assertEqual(resp.status, 200)
            self.assertEqual(len(srv.state.webhook_deliveries), 1)
            self.assertEqual(srv.state.webhook_errors, [])

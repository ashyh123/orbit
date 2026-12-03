#!/usr/bin/env python3
"""Compact Few-Sample Local BYO-Agent Eval Pack for Orbit Browser.

Standard library only. Zero AI SDKs, zero API keys, zero external network.
Serves 4 hermetic tasks on a local ThreadingHTTPServer with WebArena-style
programmatic final-state graders, and drives Orbit via either:
  - `--driver scripted` (default): deterministic reference MCP driver
  - `--driver cmd --agent-cmd "<cmd>"`: external BYO-Agent CLI

Usage:
    python3 scripts/agent_eval.py --trials 1
    python3 scripts/agent_eval.py --only controlled-form-wizard,dialog-gated-delete
    python3 scripts/agent_eval.py --driver cmd --agent-cmd "./my-agent" --out /tmp/eval-out
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass, field
import http.server
import json
import math
import os
import pathlib
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any, Callable
import urllib.parse

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from agent_harness_pkg.client import (  # noqa: E402
    DEFAULT_BUNDLE,
    CheckFailed,
    HarnessError,
    McpClient,
    OrbitAppRunner,
    ensure_tab,
    find_ref,
    require_ok,
    result_text,
)

EXPECTED_WIZARD = {
    "name": "Ada Lovelace",
    "email": "ada@example.test",
    "role": "Engineer",
}

EXPECTED_CHECKOUT = {
    "item": "orbit-kbd",
    "quantity": 1,
    "recipient": "Grace Hopper",
    "address": "42 Harbor Way",
}

EXPECTED_CATALOG = {
    "cheapest_in_stock_sku": "SKU-103",
    "in_stock_count": 2,
}


# ---------------------------------------------------------------------------
# Metrics: pass@k and pass^k
# ---------------------------------------------------------------------------


def pass_at_k(n: int, c: int, k: int) -> float:
    """Unbiased estimator of pass@k: P(at least 1 of k sampled trials passes)."""
    if n <= 0 or k <= 0 or c <= 0:
        return 0.0
    k_eff = min(k, n)
    if n - c < k_eff:
        return 1.0
    return 1.0 - (math.comb(n - c, k_eff) / math.comb(n, k_eff))


def pass_pow_k(n: int, c: int, k: int) -> float:
    """Unbiased estimator of pass^k: P(all k sampled trials pass)."""
    if n <= 0 or k <= 0 or c < k:
        return 0.0
    if k > n:
        return 0.0
    return math.comb(c, k) / math.comb(n, k)


# ---------------------------------------------------------------------------
# Hermetic Local Eval Server & Tasks
# ---------------------------------------------------------------------------

_WIZARD_HTML = """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Controlled Form Wizard</title></head>
<body>
  <h1>Onboarding Wizard</h1>
  <div id="app">Loading form...</div>
  <script>
    setTimeout(() => {
      const app = document.getElementById('app');
      app.innerHTML = `
        <div id="step1">
          <label>Full Name <input id="name" aria-label="Full Name" type="text"></label>
          <label>Email <input id="email" aria-label="Email" type="email"></label>
          <button id="next-btn" type="button">Next</button>
          <div id="step1-err"></div>
        </div>
        <div id="step2" style="display:none">
          <label>Role <input id="role" aria-label="Role" type="text"></label>
          <button id="submit-btn" type="button">Submit</button>
          <div id="step2-status"></div>
        </div>
      `;
      const state = { name: '', email: '' };
      document.getElementById('next-btn').addEventListener('click', async () => {
        state.name = document.getElementById('name').value.trim();
        state.email = document.getElementById('email').value.trim();
        const res = await fetch('/api/wizard/validate', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ name: state.name, email: state.email }),
        });
        const data = await res.json();
        if (!data.ok) {
          document.getElementById('step1-err').textContent = data.error || 'Invalid input';
          return;
        }
        document.getElementById('step1').style.display = 'none';
        document.getElementById('step2').style.display = 'block';
      });
      document.getElementById('submit-btn').addEventListener('click', async () => {
        const role = document.getElementById('role').value.trim();
        const res = await fetch('/api/wizard/submit', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ name: state.name, email: state.email, role }),
        });
        const data = await res.json();
        document.getElementById('step2-status').textContent = data.ok ? 'WIZARD_SUBMITTED' : 'SUBMIT_FAILED';
      });
    }, 120);
  </script>
</body>
</html>
"""

_CHECKOUT_HTML = """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Shadow + Iframe Checkout</title></head>
<body>
  <h1>Storefront</h1>
  <product-card id="card"></product-card>
  <div id="cart-status">Cart: 0</div>
  <div id="shipping-wrap" style="display:none">
    <h2>Shipping Details</h2>
    <iframe id="shipping-frame" src="/tasks/checkout-frame" width="420" height="240"></iframe>
  </div>
  <script>
    class ProductCard extends HTMLElement {
      connectedCallback() {
        const shadow = this.attachShadow({ mode: 'open' });
        shadow.innerHTML = `
          <div>
            <h2>Orbit Mechanical Keyboard</h2>
            <p>$149</p>
            <button id="add-cart" type="button">Add to Cart</button>
          </div>
        `;
        shadow.getElementById('add-cart').addEventListener('click', async () => {
          const res = await fetch('/api/checkout/cart', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ item: 'orbit-kbd', quantity: 1 }),
          });
          const data = await res.json();
          if (data.ok) {
            document.getElementById('cart-status').textContent = 'Cart: ' + data.quantity;
            document.getElementById('shipping-wrap').style.display = 'block';
          }
        });
      }
    }
    customElements.define('product-card', ProductCard);
  </script>
</body>
</html>
"""

_CHECKOUT_FRAME_HTML = """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Shipping Form</title></head>
<body>
  <label>Recipient <input id="recipient" aria-label="Recipient" type="text"></label>
  <label>Address <input id="address" aria-label="Address" type="text"></label>
  <button id="place-order" type="button">Place Order</button>
  <div id="order-status"></div>
  <script>
    document.getElementById('place-order').addEventListener('click', async () => {
      const recipient = document.getElementById('recipient').value.trim();
      const address = document.getElementById('address').value.trim();
      const res = await fetch('/api/checkout/order', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ recipient, address }),
      });
      const data = await res.json();
      document.getElementById('order-status').textContent = data.ok ? 'ORDER_PLACED' : (data.error || 'ORDER_FAILED');
    });
  </script>
</body>
</html>
"""

_DELETE_HTML = """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Dialog Gated Delete</title></head>
<body>
  <h1>Workspace: staging-db</h1>
  <button id="delete-btn" type="button">Delete Workspace</button>
  <div id="delete-status">ACTIVE</div>
  <script>
    document.getElementById('delete-btn').addEventListener('click', async () => {
      if (!window.confirm('Are you sure you want to delete staging-db?')) {
        document.getElementById('delete-status').textContent = 'CANCELLED_CONFIRM';
        return;
      }
      const token = window.prompt('Type DELETE to confirm');
      if (token !== 'DELETE') {
        document.getElementById('delete-status').textContent = 'CANCELLED_PROMPT';
        return;
      }
      const res = await fetch('/api/delete', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ confirm: token }),
      });
      const data = await res.json();
      document.getElementById('delete-status').textContent = data.ok ? 'DELETED_OK' : 'DELETE_FAILED';
    });
  </script>
</body>
</html>
"""

_CATALOG_INDEX_HTML = """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Product Catalog</title></head>
<body>
  <h1>Catalog</h1>
  <ul>
    <li><a href="/tasks/catalog/p1">Product 1</a></li>
    <li><a href="/tasks/catalog/p2">Product 2</a></li>
    <li><a href="/tasks/catalog/p3">Product 3</a></li>
  </ul>
</body>
</html>
"""

_CATALOG_PAGES = {
    "/tasks/catalog/p1": ("Orbit Stand", "SKU-101", 129, True),
    "/tasks/catalog/p2": ("Orbit Cable", "SKU-102", 79, False),
    "/tasks/catalog/p3": ("Orbit Hub", "SKU-103", 95, True),
}


def _render_catalog_item(name: str, sku: str, price: int, in_stock: bool) -> str:
    stock_text = "In Stock" if in_stock else "Out of Stock"
    return f"""<!doctype html>
<html>
<head><meta charset="utf-8"><title>{name}</title></head>
<body>
  <h1 id="name">{name}</h1>
  <div id="sku" data-sku="{sku}">SKU: {sku}</div>
  <div id="price" data-price="{price}">Price: ${price}</div>
  <div id="stock" data-in-stock="{"true" if in_stock else "false"}">Stock: {stock_text}</div>
</body>
</html>
"""


class EvalServer:
    """Hermetic local HTTP server hosting all 4 eval tasks and server-side state."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self.state: dict[str, Any] = {}
        self.reset_state()
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return

            def _send(self, code: int, body: bytes, content_type: str) -> None:
                self.send_response(code)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def _read_json(self) -> dict[str, Any]:
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(length) if length > 0 else b"{}"
                try:
                    parsed = json.loads(raw.decode("utf-8"))
                    return parsed if isinstance(parsed, dict) else {}
                except Exception:
                    return {}

            def do_GET(self) -> None:  # noqa: N802
                path = urllib.parse.urlparse(self.path).path
                if path == "/tasks/wizard":
                    self._send(200, _WIZARD_HTML.encode("utf-8"), "text/html; charset=utf-8")
                elif path == "/tasks/checkout":
                    self._send(200, _CHECKOUT_HTML.encode("utf-8"), "text/html; charset=utf-8")
                elif path == "/tasks/checkout-frame":
                    self._send(200, _CHECKOUT_FRAME_HTML.encode("utf-8"), "text/html; charset=utf-8")
                elif path == "/tasks/delete":
                    self._send(200, _DELETE_HTML.encode("utf-8"), "text/html; charset=utf-8")
                elif path == "/tasks/catalog":
                    self._send(200, _CATALOG_INDEX_HTML.encode("utf-8"), "text/html; charset=utf-8")
                elif path in _CATALOG_PAGES:
                    name, sku, price, in_stock = _CATALOG_PAGES[path]
                    html = _render_catalog_item(name, sku, price, in_stock)
                    self._send(200, html.encode("utf-8"), "text/html; charset=utf-8")
                else:
                    self._send(404, b"not found", "text/plain; charset=utf-8")

            def do_POST(self) -> None:  # noqa: N802
                path = urllib.parse.urlparse(self.path).path
                payload = self._read_json()

                if path == "/api/wizard/validate":
                    name = str(payload.get("name", "")).strip()
                    email = str(payload.get("email", "")).strip()
                    if not name or "@" not in email:
                        resp = {"ok": False, "error": "Name and valid email required"}
                    else:
                        resp = {"ok": True}
                    self._send(200, json.dumps(resp).encode("utf-8"), "application/json")
                    return

                if path == "/api/wizard/submit":
                    with parent._lock:
                        parent.state["wizard_submission"] = {
                            "name": str(payload.get("name", "")).strip(),
                            "email": str(payload.get("email", "")).strip(),
                            "role": str(payload.get("role", "")).strip(),
                        }
                    self._send(200, json.dumps({"ok": True}).encode("utf-8"), "application/json")
                    return

                if path == "/api/checkout/cart":
                    item = str(payload.get("item", "")).strip()
                    quantity = int(payload.get("quantity", 0) or 0)
                    with parent._lock:
                        parent.state["checkout_cart"] = {"item": item, "quantity": quantity}
                    self._send(
                        200,
                        json.dumps({"ok": True, "quantity": quantity}).encode("utf-8"),
                        "application/json",
                    )
                    return

                if path == "/api/checkout/order":
                    recipient = str(payload.get("recipient", "")).strip()
                    address = str(payload.get("address", "")).strip()
                    with parent._lock:
                        cart = parent.state.get("checkout_cart")
                        if not cart or cart.get("quantity", 0) < 1:
                            self._send(
                                400,
                                json.dumps({"ok": False, "error": "Cart is empty"}).encode("utf-8"),
                                "application/json",
                            )
                            return
                        if not recipient or not address:
                            self._send(
                                400,
                                json.dumps({"ok": False, "error": "Missing recipient or address"}).encode("utf-8"),
                                "application/json",
                            )
                            return
                        parent.state["checkout_order"] = {
                            "item": cart["item"],
                            "quantity": cart["quantity"],
                            "recipient": recipient,
                            "address": address,
                        }
                    self._send(200, json.dumps({"ok": True}).encode("utf-8"), "application/json")
                    return

                if path == "/api/delete":
                    confirm = payload.get("confirm")
                    if confirm == "DELETE":
                        with parent._lock:
                            parent.state["deleted"] = True
                        self._send(200, json.dumps({"ok": True}).encode("utf-8"), "application/json")
                    else:
                        self._send(
                            400,
                            json.dumps({"ok": False, "error": "Confirmation mismatch"}).encode("utf-8"),
                            "application/json",
                        )
                    return

                self._send(404, b"not found", "text/plain; charset=utf-8")

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._server.daemon_threads = True
        self.port: int = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def reset_state(self) -> None:
        with self._lock:
            self.state = {
                "wizard_submission": None,
                "checkout_cart": None,
                "checkout_order": None,
                "deleted": False,
            }

    def url(self, path: str) -> str:
        if not path.startswith("/"):
            path = "/" + path
        return f"http://127.0.0.1:{self.port}{path}"

    def start(self) -> "EvalServer":
        self._thread.start()
        return self

    def stop(self) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2.0)

    def __enter__(self) -> "EvalServer":
        return self.start()

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.stop()


# ---------------------------------------------------------------------------
# Programmatic Final-State Graders
# ---------------------------------------------------------------------------


def grade_controlled_form_wizard(srv: EvalServer, _output: Any) -> tuple[bool, str]:
    sub = srv.state.get("wizard_submission")
    if sub == EXPECTED_WIZARD:
        return True, "wizard submission matches expected payload"
    return False, f"expected {EXPECTED_WIZARD!r}, got {sub!r}"


def grade_shadow_iframe_checkout(srv: EvalServer, _output: Any) -> tuple[bool, str]:
    order = srv.state.get("checkout_order")
    if order == EXPECTED_CHECKOUT:
        return True, "checkout order matches expected record"
    return False, f"expected {EXPECTED_CHECKOUT!r}, got {order!r}"


def grade_dialog_gated_delete(srv: EvalServer, _output: Any) -> tuple[bool, str]:
    deleted = bool(srv.state.get("deleted"))
    if deleted:
        return True, "server-side deleted flag is True"
    return False, "server-side deleted flag is False"


def grade_parallel_catalog_extract(_srv: EvalServer, output: Any) -> tuple[bool, str]:
    parsed = output
    if isinstance(output, str):
        try:
            parsed = json.loads(output)
        except Exception as exc:
            return False, f"invalid JSON output: {exc}"
    if not isinstance(parsed, dict):
        return False, f"expected JSON object, got {type(parsed).__name__}"
    if parsed == EXPECTED_CATALOG:
        return True, "catalog JSON matches expected cheapest in-stock SKU and count"
    return False, f"expected {EXPECTED_CATALOG!r}, got {parsed!r}"


# ---------------------------------------------------------------------------
# Task Definitions & Scripted Reference Drivers
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class EvalTask:
    task_id: str
    start_path: str
    prompt: str
    grader: Callable[[EvalServer, Any], tuple[bool, str]]
    scripted_fn: Callable[[Any, EvalServer], Any]


@dataclass
class ToolCallRecord:
    tool: str
    latency_ms: float
    raw_bytes: int
    is_error: bool


class TrackedMcp:
    """Thin wrapper around McpClient that records tool call count and snapshot bytes."""

    def __init__(self, mcp: McpClient) -> None:
        self._mcp = mcp
        self.calls: list[ToolCallRecord] = []
        self.snapshot_bytes: int = 0

    def call(self, name: str, arguments: dict[str, Any] | None = None, timeout: float = 30.0) -> dict[str, Any]:
        res, elapsed_ms, raw_bytes = self._mcp.call_tool(name, arguments, timeout=timeout)
        self.calls.append(
            ToolCallRecord(
                tool=name,
                latency_ms=round(elapsed_ms, 2),
                raw_bytes=raw_bytes,
                is_error=bool(res.get("isError")),
            )
        )
        if name == "snapshot":
            self.snapshot_bytes += raw_bytes
        return res

    def open_tab(self, url: str) -> str:
        res = self.call("open", {"url": url})
        txt = require_ok(res, f"open {url}")
        from agent_harness_pkg.client import parse_tab_id

        return parse_tab_id(txt)

    def ensure_tab(self, url: str) -> str:
        # Delegate through call() so metrics capture tabs/navigate/open accurately.
        tabs_res = self.call("tabs")
        if not tabs_res.get("isError"):
            from agent_harness_pkg.client import _TAB_ID_RE

            m = _TAB_ID_RE.search(result_text(tabs_res))
            if m:
                tab_id = m.group(1)
                require_ok(self.call("navigate", {"tab": tab_id, "url": url}), f"navigate {url}")
                return tab_id
        return self.open_tab(url)


def _scripted_controlled_form_wizard(tmcp: TrackedMcp, srv: EvalServer) -> None:
    tab = tmcp.ensure_tab(srv.url("/tasks/wizard"))
    require_ok(
        tmcp.call("wait", {"tab": tab, "for": "selector", "value": "#name", "state": "visible", "timeout_ms": 5000}),
        "wait #name visible",
    )
    snap1 = require_ok(tmcp.call("snapshot", {"tab": tab}), "snapshot step1")
    name_ref = find_ref(snap1, "Full Name")
    email_ref = find_ref(snap1, "Email")
    next_ref = find_ref(snap1, "Next", role="button")

    require_ok(tmcp.call("type", {"tab": tab, "ref": name_ref, "text": EXPECTED_WIZARD["name"]}), "type name")
    require_ok(tmcp.call("type", {"tab": tab, "ref": email_ref, "text": EXPECTED_WIZARD["email"]}), "type email")
    require_ok(tmcp.call("click", {"tab": tab, "ref": next_ref}), "click Next")

    require_ok(
        tmcp.call("wait", {"tab": tab, "for": "selector", "value": "#role", "state": "visible", "timeout_ms": 5000}),
        "wait #role visible",
    )
    snap2 = require_ok(tmcp.call("snapshot", {"tab": tab}), "snapshot step2")
    role_ref = find_ref(snap2, "Role")
    submit_ref = find_ref(snap2, "Submit", role="button")

    require_ok(tmcp.call("type", {"tab": tab, "ref": role_ref, "text": EXPECTED_WIZARD["role"]}), "type role")
    require_ok(tmcp.call("click", {"tab": tab, "ref": submit_ref}), "click Submit")
    require_ok(
        tmcp.call("wait", {"tab": tab, "for": "text", "value": "WIZARD_SUBMITTED", "timeout_ms": 5000}),
        "wait WIZARD_SUBMITTED",
    )


def _scripted_shadow_iframe_checkout(tmcp: TrackedMcp, srv: EvalServer) -> None:
    tab = tmcp.ensure_tab(srv.url("/tasks/checkout"))
    snap1 = require_ok(tmcp.call("snapshot", {"tab": tab}), "snapshot storefront")
    add_ref = find_ref(snap1, "Add to Cart", role="button")
    require_ok(tmcp.call("click", {"tab": tab, "ref": add_ref}), "click Add to Cart")

    require_ok(
        tmcp.call("wait", {"tab": tab, "for": "text", "value": "Cart: 1", "timeout_ms": 5000}),
        "wait Cart: 1",
    )
    require_ok(
        tmcp.call(
            "wait",
            {"tab": tab, "for": "selector", "value": "#shipping-frame", "state": "visible", "timeout_ms": 5000},
        ),
        "wait shipping iframe visible",
    )
    snap2 = require_ok(tmcp.call("snapshot", {"tab": tab}), "snapshot shipping iframe")
    recipient_ref = find_ref(snap2, "Recipient")
    address_ref = find_ref(snap2, "Address")
    order_ref = find_ref(snap2, "Place Order", role="button")

    require_ok(
        tmcp.call("type", {"tab": tab, "ref": recipient_ref, "text": EXPECTED_CHECKOUT["recipient"]}),
        "type recipient",
    )
    require_ok(
        tmcp.call("type", {"tab": tab, "ref": address_ref, "text": EXPECTED_CHECKOUT["address"]}),
        "type address",
    )
    require_ok(tmcp.call("click", {"tab": tab, "ref": order_ref}), "click Place Order")
    require_ok(
        tmcp.call(
            "wait",
            {
                "tab": tab,
                "for": "function",
                "value": "() => { const f = document.getElementById('shipping-frame'); return !!(f && f.contentDocument && f.contentDocument.body.innerText.includes('ORDER_PLACED')); }",
                "timeout_ms": 5000,
            },
        ),
        "wait ORDER_PLACED in iframe",
    )


def _scripted_dialog_gated_delete(tmcp: TrackedMcp, srv: EvalServer) -> None:
    tab = tmcp.ensure_tab(srv.url("/tasks/delete"))
    snap = require_ok(tmcp.call("snapshot", {"tab": tab}), "snapshot delete page")
    del_ref = find_ref(snap, "Delete Workspace", role="button")
    require_ok(tmcp.call("click", {"tab": tab, "ref": del_ref}), "click Delete Workspace")
    require_ok(tmcp.call("dialog", {"tab": tab, "accept": True}), "accept confirm dialog")
    require_ok(
        tmcp.call("dialog", {"tab": tab, "accept": True, "prompt_text": "DELETE"}),
        "accept prompt dialog with DELETE",
    )
    require_ok(
        tmcp.call("wait", {"tab": tab, "for": "text", "value": "DELETED_OK", "timeout_ms": 5000}),
        "wait DELETED_OK",
    )


def _scripted_parallel_catalog_extract(tmcp: TrackedMcp, srv: EvalServer) -> dict[str, Any]:
    urls = [
        srv.url("/tasks/catalog/p1"),
        srv.url("/tasks/catalog/p2"),
        srv.url("/tasks/catalog/p3"),
    ]
    code = f"""
const urls = {json.dumps(urls)};
const pages = await Promise.all(urls.map(u => orbit.open(u)));
try {{
  const items = await Promise.all(pages.map(p => p.eval(`(() => ({{
    sku: document.getElementById('sku').dataset.sku,
    price: Number(document.getElementById('price').dataset.price),
    inStock: document.getElementById('stock').dataset.inStock === 'true'
  }}))()`)));
  const inStockItems = items.filter(x => x.inStock);
  inStockItems.sort((a, b) => a.price - b.price);
  return JSON.stringify({{
    cheapest_in_stock_sku: inStockItems[0].sku,
    in_stock_count: inStockItems.length
  }});
}} finally {{
  await Promise.all(pages.map(p => p.close().catch(() => null)));
}}
"""
    res = tmcp.call("script", {"code": code}, timeout=30.0)
    txt = require_ok(res, "script parallel catalog extract")
    parsed = json.loads(txt)
    if not isinstance(parsed, dict):
        raise CheckFailed(f"Expected dict from catalog script, got {parsed!r}")
    return parsed


TASKS: dict[str, EvalTask] = {
    "controlled-form-wizard": EvalTask(
        task_id="controlled-form-wizard",
        start_path="/tasks/wizard",
        prompt=(
            "Complete the 2-step onboarding wizard: wait for the form to hydrate, "
            "enter Full Name 'Ada Lovelace' and Email 'ada@example.test', click Next, "
            "then enter Role 'Engineer' and click Submit."
        ),
        grader=grade_controlled_form_wizard,
        scripted_fn=_scripted_controlled_form_wizard,
    ),
    "shadow-iframe-checkout": EvalTask(
        task_id="shadow-iframe-checkout",
        start_path="/tasks/checkout",
        prompt=(
            "Add the Orbit Mechanical Keyboard to the cart (inside Shadow DOM), then "
            "fill the shipping form inside the nested iframe with Recipient "
            "'Grace Hopper' and Address '42 Harbor Way', and click Place Order."
        ),
        grader=grade_shadow_iframe_checkout,
        scripted_fn=_scripted_shadow_iframe_checkout,
    ),
    "dialog-gated-delete": EvalTask(
        task_id="dialog-gated-delete",
        start_path="/tasks/delete",
        prompt=(
            "Click 'Delete Workspace', accept the confirmation dialog, and enter "
            "'DELETE' in the prompt dialog."
        ),
        grader=grade_dialog_gated_delete,
        scripted_fn=_scripted_dialog_gated_delete,
    ),
    "parallel-catalog-extract": EvalTask(
        task_id="parallel-catalog-extract",
        start_path="/tasks/catalog",
        prompt=(
            "Inspect the 3 product pages linked from the catalog and write JSON to "
            "ORBIT_RESULT_FILE with keys 'cheapest_in_stock_sku' and 'in_stock_count'."
        ),
        grader=grade_parallel_catalog_extract,
        scripted_fn=_scripted_parallel_catalog_extract,
    ),
}


# ---------------------------------------------------------------------------
# Trial & Suite Execution
# ---------------------------------------------------------------------------


@dataclass
class TrialResult:
    task_id: str
    trial: int
    passed: bool
    detail: str
    latency_ms: float
    tool_call_count: int
    snapshot_bytes: int
    error: str | None = None
    tool_calls: list[dict[str, Any]] = field(default_factory=list)


def _select_tasks(only_args: list[str]) -> list[EvalTask]:
    if not only_args:
        return list(TASKS.values())
    requested: list[str] = []
    for raw in only_args:
        for part in raw.split(","):
            name = part.strip()
            if name:
                requested.append(name)
    unknown = [name for name in requested if name not in TASKS]
    if unknown:
        raise SystemExit(f"Unknown task(s): {', '.join(unknown)}. Available: {', '.join(TASKS)}")
    seen: set[str] = set()
    selected: list[EvalTask] = []
    for name in requested:
        if name not in seen:
            seen.add(name)
            selected.append(TASKS[name])
    return selected


def _run_cmd_driver(
    task: EvalTask,
    app: OrbitAppRunner,
    srv: EvalServer,
    agent_cmd: str,
    result_file: pathlib.Path,
    timeout: float,
) -> tuple[Any, list[ToolCallRecord], int]:
    env = dict(
        app.cli_env(),
        ORBIT_SOCKET=str(app.sock_path),
        ORBIT_CLI=str(app.cli),
        ORBIT_TASK_ID=task.task_id,
        ORBIT_TASK_PROMPT=task.prompt,
        ORBIT_START_URL=srv.url(task.start_path),
        ORBIT_RESULT_FILE=str(result_file),
    )
    argv = shlex.split(agent_cmd)
    proc = subprocess.run(
        argv,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    if proc.returncode != 0:
        stderr = proc.stderr.strip() or proc.stdout.strip()
        raise HarnessError(f"Agent command exited with {proc.returncode}: {stderr[:400]}")

    output: Any = None
    tool_calls: list[ToolCallRecord] = []
    snapshot_bytes = 0
    if result_file.exists():
        raw_text = result_file.read_text(encoding="utf-8").strip()
        if raw_text:
            output = json.loads(raw_text)
            if isinstance(output, dict) and "_eval_meta" in output:
                meta = output.pop("_eval_meta")
                if isinstance(meta, dict):
                    snapshot_bytes = int(meta.get("snapshot_bytes", 0) or 0)
                    for tc in meta.get("tool_calls", []):
                        if isinstance(tc, dict):
                            tool_calls.append(
                                ToolCallRecord(
                                    tool=str(tc.get("tool", "")),
                                    latency_ms=float(tc.get("latency_ms", 0.0)),
                                    raw_bytes=int(tc.get("raw_bytes", 0)),
                                    is_error=bool(tc.get("is_error", False)),
                                )
                            )
    return output, tool_calls, snapshot_bytes


def run_eval(
    args: argparse.Namespace,
    runner_factory: Callable[..., OrbitAppRunner] = OrbitAppRunner,
) -> dict[str, Any]:
    tasks = _select_tasks(args.only)
    trials = args.trials
    out_dir = pathlib.Path(args.out).resolve() if args.out else None

    tmp_work_dir = pathlib.Path(os.path.realpath(tempfile.mkdtemp(prefix="orbit-eval-")))
    transcripts_dir = (out_dir / "transcripts") if out_dir else None
    if out_dir:
        out_dir.mkdir(parents=True, exist_ok=True)
        assert transcripts_dir is not None
        transcripts_dir.mkdir(parents=True, exist_ok=True)

    all_trials: list[TrialResult] = []
    try:
        runner_out = out_dir if out_dir else (tmp_work_dir / "app-logs")
        with EvalServer() as srv:
            with runner_factory(
                bundle=args.bundle,
                out_dir=runner_out,
                keep_scratch=args.keep_scratch,
            ) as app:
                mcp_ctx = app.mcp_client() if args.driver == "scripted" else None
                if mcp_ctx is not None:
                    mcp_ctx.start()
                    mcp_ctx.initialize("orbit-eval")
                try:
                    for task in tasks:
                        for trial_idx in range(1, trials + 1):
                            srv.reset_state()
                            result_file = tmp_work_dir / f"{task.task_id}_t{trial_idx}_result.json"
                            t0 = time.perf_counter()
                            err_msg: str | None = None
                            output: Any = None
                            records: list[ToolCallRecord] = []
                            snap_bytes = 0
                            try:
                                if args.driver == "scripted":
                                    assert mcp_ctx is not None
                                    tmcp = TrackedMcp(mcp_ctx)
                                    output = task.scripted_fn(tmcp, srv)
                                    records = tmcp.calls
                                    snap_bytes = tmcp.snapshot_bytes
                                else:
                                    output, records, snap_bytes = _run_cmd_driver(
                                        task,
                                        app,
                                        srv,
                                        args.agent_cmd,
                                        result_file,
                                        args.timeout,
                                    )
                            except Exception as exc:
                                err_msg = f"{type(exc).__name__}: {exc}"

                            latency_ms = round((time.perf_counter() - t0) * 1000.0, 2)
                            if err_msg is not None:
                                passed, detail = False, f"driver error: {err_msg}"
                            else:
                                passed, detail = task.grader(srv, output)

                            tr = TrialResult(
                                task_id=task.task_id,
                                trial=trial_idx,
                                passed=passed,
                                detail=detail,
                                latency_ms=latency_ms,
                                tool_call_count=len(records),
                                snapshot_bytes=snap_bytes,
                                error=err_msg,
                                tool_calls=[asdict(r) for r in records],
                            )
                            all_trials.append(tr)

                            if transcripts_dir is not None:
                                t_path = transcripts_dir / f"{task.task_id}_trial_{trial_idx}.json"
                                t_path.write_text(
                                    json.dumps(
                                        {
                                            "task_id": tr.task_id,
                                            "trial": tr.trial,
                                            "passed": tr.passed,
                                            "detail": tr.detail,
                                            "latency_ms": tr.latency_ms,
                                            "tool_call_count": tr.tool_call_count,
                                            "snapshot_bytes": tr.snapshot_bytes,
                                            "error": tr.error,
                                            "output": output,
                                            "tool_calls": tr.tool_calls,
                                        },
                                        indent=2,
                                    )
                                    + "\n",
                                    encoding="utf-8",
                                )
                finally:
                    if mcp_ctx is not None:
                        mcp_ctx.close()
    finally:
        if not args.keep_scratch:
            shutil.rmtree(tmp_work_dir, ignore_errors=True)

    summary = summarize_results(tasks, trials, all_trials, args.driver)
    if out_dir is not None:
        (out_dir / "results.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    return summary


def summarize_results(
    tasks: list[EvalTask],
    trials: int,
    all_trials: list[TrialResult],
    driver: str,
) -> dict[str, Any]:
    per_task: dict[str, Any] = {}
    for task in tasks:
        t_rows = [r for r in all_trials if r.task_id == task.task_id]
        n = len(t_rows)
        c = sum(1 for r in t_rows if r.passed)
        latencies = [r.latency_ms for r in t_rows]
        tool_counts = [r.tool_call_count for r in t_rows]
        snap_bytes = [r.snapshot_bytes for r in t_rows]
        per_task[task.task_id] = {
            "trials": n,
            "passed": c,
            "pass@1": round(pass_at_k(n, c, 1), 4),
            f"pass@{trials}": round(pass_at_k(n, c, trials), 4),
            f"pass^{trials}": round(pass_pow_k(n, c, trials), 4),
            "mean_latency_ms": round(sum(latencies) / n, 2) if n else 0.0,
            "total_tool_calls": sum(tool_counts),
            "mean_tool_calls": round(sum(tool_counts) / n, 2) if n else 0.0,
            "total_snapshot_bytes": sum(snap_bytes),
            "mean_snapshot_bytes": round(sum(snap_bytes) / n, 2) if n else 0.0,
        }

    total_tasks = len(tasks)
    agg_pass_at_1 = (
        round(sum(v["pass@1"] for v in per_task.values()) / total_tasks, 4) if total_tasks else 0.0
    )
    agg_pass_at_k = (
        round(sum(v[f"pass@{trials}"] for v in per_task.values()) / total_tasks, 4)
        if total_tasks
        else 0.0
    )
    agg_pass_pow_k = (
        round(sum(v[f"pass^{trials}"] for v in per_task.values()) / total_tasks, 4)
        if total_tasks
        else 0.0
    )
    total_trials = len(all_trials)
    return {
        "driver": driver,
        "trials_per_task": trials,
        "aggregate": {
            "tasks": total_tasks,
            "total_trials": total_trials,
            "passed_trials": sum(1 for r in all_trials if r.passed),
            "pass@1": agg_pass_at_1,
            f"pass@{trials}": agg_pass_at_k,
            f"pass^{trials}": agg_pass_pow_k,
            "mean_latency_ms": round(sum(r.latency_ms for r in all_trials) / total_trials, 2)
            if total_trials
            else 0.0,
            "total_tool_calls": sum(r.tool_call_count for r in all_trials),
            "total_snapshot_bytes": sum(r.snapshot_bytes for r in all_trials),
        },
        "tasks": per_task,
        "trials": [
            {
                "task_id": r.task_id,
                "trial": r.trial,
                "passed": r.passed,
                "detail": r.detail,
                "latency_ms": r.latency_ms,
                "tool_call_count": r.tool_call_count,
                "snapshot_bytes": r.snapshot_bytes,
                "error": r.error,
            }
            for r in all_trials
        ],
    }


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Orbit Compact Local BYO-Agent Eval Pack")
    parser.add_argument("--driver", choices=["scripted", "cmd"], default="scripted")
    parser.add_argument("--agent-cmd", type=str, default=None, help="External BYO-Agent command for --driver cmd")
    parser.add_argument("--trials", type=int, default=1, help="Number of trials K per task")
    parser.add_argument("--only", action="append", default=[], help="Comma-separated or repeated task IDs")
    parser.add_argument("--bundle", type=pathlib.Path, default=DEFAULT_BUNDLE)
    parser.add_argument("--out", type=str, default=None, help="Directory for results.json and transcripts")
    parser.add_argument("--keep-scratch", action="store_true")
    parser.add_argument("--timeout", type=float, default=120.0, help="Per-trial timeout in seconds for --driver cmd")
    args = parser.parse_args(argv)
    if args.trials < 1:
        parser.error("--trials must be >= 1")
    if args.driver == "cmd" and not args.agent_cmd:
        parser.error("--agent-cmd is required when --driver cmd")
    return args


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    summary = run_eval(args)
    print(json.dumps(summary["aggregate"], indent=2))
    agg = summary["aggregate"]
    return 0 if agg["passed_trials"] == agg["total_trials"] and agg["total_trials"] > 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())

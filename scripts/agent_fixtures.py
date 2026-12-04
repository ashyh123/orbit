#!/usr/bin/env python3
"""Deterministic dual-origin local HTTP fixture server for Orbit agent tests & benchmarks.

Standard library only. Starts two ThreadingHTTPServer instances bound to
127.0.0.1:0 so tests can exercise both same-origin pages and genuine
cross-origin OOPIF iframes without touching external networks.
"""

from __future__ import annotations

import html
import http.server
import json
import threading
import urllib.parse


def _html_page(title: str, body: str, extra_head: str = "") -> bytes:
    return (
        "<!doctype html>\n"
        "<html lang='en'>\n"
        "<head>\n"
        "  <meta charset='utf-8'>\n"
        f"  <title>{title}</title>\n"
        "  <style>\n"
        "    body { font-family: -apple-system, sans-serif; margin: 20px; }\n"
        "    button, input, select { margin: 4px; padding: 6px 10px; font-size: 14px; }\n"
        "  </style>\n"
        f"  {extra_head}\n"
        "</head>\n"
        f"<body>\n{body}\n</body>\n"
        "</html>\n"
    ).encode("utf-8")


def _build_large_page() -> bytes:
    """Deterministic page with 2,500 DOM elements (~500 interactive + ~2,000 text/containers)."""
    parts = [
        "<h1>Large DOM Stress Page</h1>",
        "<p id='large-summary'>2500 deterministic nodes for snapshot benchmarks.</p>",
        "<div id='large-grid'>",
    ]
    # 500 cards x 5 elements each = 2,500 elements (1 card div + 1 heading/span + 1 text + 1 button/input/link + 1 status)
    for i in range(500):
        parts.append(f"<section class='card' id='card-{i}'>")
        parts.append(f"<span class='card-label'>Item {i}</span>")
        parts.append(f"<p class='card-desc'>Description text for deterministic item number {i}.</p>")
        if i % 3 == 0:
            parts.append(f"<button id='btn-{i}' type='button'>Action {i}</button>")
        elif i % 3 == 1:
            parts.append(
                f"<input id='inp-{i}' type='text' aria-label='Field {i}' value='val-{i}'>"
            )
        else:
            parts.append(f"<a id='lnk-{i}' href='/page2?item={i}'>Link {i}</a>")
        parts.append(f"<small class='card-meta'>meta-{i}</small>")
        parts.append("</section>")
    parts.append("</div>")
    return _html_page("Orbit Large Fixture", "\n".join(parts))


LARGE_PAGE_BYTES = _build_large_page()
JSON_CONTENT_TYPE = "application/json; charset=utf-8"
TEXT_CONTENT_TYPE = "text/plain; charset=utf-8"


# ---------------------------------------------------------------------------
# v0.3.0 Eval Fixtures (shared with scripts/agent_eval.py)
# ---------------------------------------------------------------------------


def _generate_paginated_table_rows() -> list[dict[str, object]]:
    categories = ("compute", "storage", "network", "security")
    regions = ("us-east", "eu-west", "ap-south")
    rows: list[dict[str, object]] = []
    for i in range(1, 101):
        rows.append(
            {
                "id": f"ROW-{i:03d}",
                "category": categories[(i - 1) % len(categories)],
                "region": regions[(i - 1) % len(regions)],
                "status": "active" if (i % 5) != 0 else "paused",
                "cost": 50 + ((i * 37) % 950),
            }
        )
    return rows


PAGINATED_TABLE_ROWS = _generate_paginated_table_rows()


def _compute_expected_paginated_table() -> dict[str, object]:
    matching = [
        r for r in PAGINATED_TABLE_ROWS if r["category"] == "compute" and r["status"] == "active"
    ]
    highest = max(matching, key=lambda r: (int(r["cost"]), str(r["id"])))
    return {
        "matching_count": len(matching),
        "total_cost": sum(int(r["cost"]) for r in matching),
        "highest_cost_id": str(highest["id"]),
    }


EXPECTED_PAGINATED_TABLE = _compute_expected_paginated_table()
DENSE_LIST_EXPECTED_ID = "ITEM-087"


def build_paginated_table_html() -> bytes:
    """5-page filterable table (100 rows, 20 per page) for stepwise vs PTC comparison."""
    rows_json = json.dumps(PAGINATED_TABLE_ROWS)
    body = f"""
    <h1>Cloud Resource Usage (100 Rows)</h1>
    <div id="filters">
      <label>Category
        <select id="category-filter" aria-label="Category Filter">
          <option value="all">all</option>
          <option value="compute">compute</option>
          <option value="storage">storage</option>
          <option value="network">network</option>
          <option value="security">security</option>
        </select>
      </label>
      <label>Status
        <select id="status-filter" aria-label="Status Filter">
          <option value="all">all</option>
          <option value="active">active</option>
          <option value="paused">paused</option>
        </select>
      </label>
    </div>
    <table id="resource-table" border="1" cellspacing="0" cellpadding="4">
      <thead>
        <tr><th>ID</th><th>Category</th><th>Region</th><th>Status</th><th>Cost</th></tr>
      </thead>
      <tbody id="table-body"></tbody>
    </table>
    <div id="pagination">
      <button id="prev-page" type="button">Prev</button>
      <span id="page-indicator">Page 1 of 5</span>
      <button id="next-page" type="button">Next</button>
    </div>
    <script>
      const ALL_ROWS = {rows_json};
      const PAGE_SIZE = 20;
      let currentPage = 1;

      function filteredRows() {{
        const cat = document.getElementById('category-filter').value;
        const st = document.getElementById('status-filter').value;
        return ALL_ROWS.filter(r =>
          (cat === 'all' || r.category === cat) &&
          (st === 'all' || r.status === st)
        );
      }}

      function render() {{
        const rows = filteredRows();
        const totalPages = Math.max(1, Math.ceil(rows.length / PAGE_SIZE));
        if (currentPage > totalPages) currentPage = totalPages;
        const start = (currentPage - 1) * PAGE_SIZE;
        const pageRows = rows.slice(start, start + PAGE_SIZE);
        const tbody = document.getElementById('table-body');
        tbody.innerHTML = pageRows.map(r =>
          `<tr data-id="${{r.id}}" data-category="${{r.category}}" data-region="${{r.region}}" data-status="${{r.status}}" data-cost="${{r.cost}}">` +
          `<td>${{r.id}}</td><td>${{r.category}}</td><td>${{r.region}}</td><td>${{r.status}}</td><td>${{r.cost}}</td>` +
          `</tr>`
        ).join('');
        document.getElementById('page-indicator').textContent = `Page ${{currentPage}} of ${{totalPages}}`;
        document.getElementById('prev-page').disabled = currentPage <= 1;
        document.getElementById('next-page').disabled = currentPage >= totalPages;
      }}

      document.getElementById('category-filter').addEventListener('change', () => {{ currentPage = 1; render(); }});
      document.getElementById('status-filter').addEventListener('change', () => {{ currentPage = 1; render(); }});
      document.getElementById('prev-page').addEventListener('click', () => {{ if (currentPage > 1) {{ currentPage--; render(); }} }});
      document.getElementById('next-page').addEventListener('click', () => {{
        const totalPages = Math.max(1, Math.ceil(filteredRows().length / PAGE_SIZE));
        if (currentPage < totalPages) {{ currentPage++; render(); }}
      }});
      render();
    </script>
    """
    return _html_page("Paginated Table Extract", body)


def build_dense_list_html() -> bytes:
    """120 repetitive cards with decorative wrappers/badges for snapshot token budgeting."""
    cards: list[str] = []
    for i in range(1, 121):
        item_id = f"ITEM-{i:03d}"
        title = f"Priority Target {i:03d}" if item_id == DENSE_LIST_EXPECTED_ID else f"Standard Card {i:03d}"
        tier = (i % 3) + 1
        cards.append(
            f"<div class='card-outer'><div class='card-shell'><div class='card-inner' data-item-id='{item_id}'>"
            f"<div class='badge-row'><span class='badge'>tier-{tier}</span><span class='badge'>env-prod</span></div>"
            f"<div class='title-wrap'><h3>{title}</h3><p class='meta'>SKU group {i % 7}</p></div>"
            f"<div class='actions'><button type='button' class='claim-btn' data-id='{item_id}'>Claim {item_id}</button></div>"
            f"</div></div></div>"
        )
    body = (
        "<h1>Dense Card Catalog (120 Cards)</h1>"
        "<div id='dense-status'>IDLE</div>"
        "<div id='dense-grid'>"
        + "\n".join(cards)
        + """</div>
        <script>
          document.getElementById('dense-grid').addEventListener('click', async (ev) => {
            const btn = ev.target.closest('.claim-btn');
            if (!btn) return;
            const id = btn.dataset.id;
            const res = await fetch('/api/dense-list/select', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ id })
            });
            const data = await res.json();
            document.getElementById('dense-status').textContent = data.ok ? ('SELECTED:' + id) : 'SELECT_FAILED';
          });
        </script>
        """
    )
    return _html_page("Dense List Snapshot Budget", body)


def build_error_recovery_html() -> bytes:
    """Fixture exercising stale_ref remount + confirm() dialog + transient 503 retry."""
    body = """
    <h1>Cross-Turn Error Recovery</h1>
    <div id="mount-zone">
      <button id="refresh-btn" type="button">Refresh List</button>
      <button id="proceed-btn" type="button">Proceed</button>
    </div>
    <div id="recovery-status">IDLE</div>
    <script>
      function bindZone() {
        const zone = document.getElementById('mount-zone');
        zone.querySelector('#refresh-btn').addEventListener('click', () => {
          zone.innerHTML =
            '<button id="refresh-btn" type="button">Refresh List</button>' +
            '<button id="proceed-btn" type="button">Proceed</button>';
          document.getElementById('recovery-status').textContent = 'REMOUNTED';
          bindZone();
        });
        zone.querySelector('#proceed-btn').addEventListener('click', async () => {
          if (!window.confirm('Proceed with retryable commit?')) {
            document.getElementById('recovery-status').textContent = 'CANCELLED';
            return;
          }
          const res = await fetch('/api/recovery/commit', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ action: 'commit' })
          });
          const data = await res.json();
          if (res.status === 503) {
            document.getElementById('recovery-status').textContent = 'RETRY_NEEDED';
          } else if (res.ok && data.ok) {
            document.getElementById('recovery-status').textContent = 'RECOVERY_COMMITTED';
          } else {
            document.getElementById('recovery-status').textContent = 'COMMIT_ERROR';
          }
        });
      }
      bindZone();
    </script>
    """
    return _html_page("Cross-Turn Error Recovery", body)


class _PrimaryHandler(http.server.BaseHTTPRequestHandler):
    cross_origin_base: str = ""

    def log_message(self, format: str, *args) -> None:  # noqa: A002
        return

    def _send(
        self,
        body: bytes,
        content_type: str = "text/html; charset=utf-8",
        status: int = 200,
        extra_headers: list[tuple[str, str]] | None = None,
    ) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        if extra_headers:
            for key, val in extra_headers:
                self.send_header(key, val)
        self.end_headers()
        self.wfile.write(body)

    def _read_verify_cookie(self) -> str | None:
        raw = self.headers.get("Cookie", "")
        for part in raw.split(";"):
            part = part.strip()
            if "=" in part:
                k, v = part.split("=", 1)
                if k.strip() == "orbit_verify":
                    return v.strip()
        return None

    def do_GET(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path

        if path == "/basic":
            body = _html_page(
                "Orbit Basic Fixture",
                """
                <h1>Orbit Basic Fixture</h1>
                <p id="intro">A deterministic form and interaction page.</p>
                <form id="basic-form" onsubmit="event.preventDefault(); submitBasic();">
                  <div>
                    <label for="name">Name</label>
                    <input id="name" name="name" type="text" placeholder="Your name">
                  </div>
                  <div>
                    <label for="email">Email</label>
                    <input id="email" name="email" type="email" placeholder="you@example.com">
                  </div>
                  <div>
                    <label for="role">Role</label>
                    <select id="role" name="role">
                      <option value="viewer">Viewer</option>
                      <option value="editor">Editor</option>
                      <option value="admin">Admin</option>
                    </select>
                  </div>
                  <button id="submit-btn" type="submit">Submit Form</button>
                </form>
                <div id="result" aria-live="polite">Pending</div>
                <p><a id="to-page2" href="/page2">Go to Page 2</a></p>
                <button id="hover-box" type="button">Hover Target</button>
                <div id="hover-status">Not Hovered</div>
                <script>
                  function submitBasic() {
                    const n = document.getElementById('name').value;
                    const e = document.getElementById('email').value;
                    const r = document.getElementById('role').value;
                    document.getElementById('result').textContent = `Submitted: ${n} | ${e} | ${r}`;
                    document.title = `Submitted: ${n}`;
                  }
                  document.getElementById('hover-box').addEventListener('mouseenter', () => {
                    document.getElementById('hover-status').textContent = 'Hovered OK';
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/page2":
            body = _html_page(
                "Orbit Page 2",
                """
                <h1>Page 2 Destination</h1>
                <p id="page2-marker">You reached Page 2.</p>
                <a id="back-basic" href="/basic">Back to Basic</a>
                """,
            )
            self._send(body)
            return

        if path == "/spa":
            body = _html_page(
                "Orbit SPA Fixture",
                """
                <h1>SPA Fixture</h1>
                <button id="load-async" type="button">Load Async</button>
                <button id="log-console" type="button">Trigger Console And Fetch</button>
                <div id="spa-area"></div>
                <div id="fetch-out">Idle</div>
                <script>
                  document.getElementById('load-async').addEventListener('click', () => {
                    setTimeout(() => {
                      const btn = document.createElement('button');
                      btn.id = 'delayed-btn';
                      btn.type = 'button';
                      btn.textContent = 'Ready Now';
                      document.getElementById('spa-area').appendChild(btn);
                      history.pushState({ step: 2 }, '', '/spa?step=2');
                    }, 180);
                  });
                  document.getElementById('log-console').addEventListener('click', async () => {
                    console.log('ORBIT_CONSOLE_PROBE');
                    const res = await fetch('/api/data.json');
                    const data = await res.json();
                    document.getElementById('fetch-out').textContent = 'Fetched: ' + data.source;
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/toctou":
            body = _html_page(
                "Orbit TOCTOU Fixture",
                """
                <h1>TOCTOU Click Race Fixture</h1>
                <div id="stage" style="position:relative; height:320px; width:400px; border:1px solid #ccc;">
                  <button id="moving-btn" type="button"
                    style="position:absolute; left:20px; top:20px; width:160px; height:44px;">
                    Real Target
                  </button>
                  <button id="decoy-btn" type="button"
                    style="position:absolute; left:20px; top:20px; width:160px; height:44px; display:none; background:#f88;">
                    Decoy Button
                  </button>
                </div>
                <div id="toctou-result">None</div>
                <script>
                  const realBtn = document.getElementById('moving-btn');
                  const decoyBtn = document.getElementById('decoy-btn');
                  const out = document.getElementById('toctou-result');
                  let shifted = false;
                  function triggerShift() {
                    if (shifted) return;
                    shifted = true;
                    // Shift after 150ms: fast clicks (<150ms) or re-verified clicks hit Real Target;
                    // Orbit's 420ms pre-click GLIDE sleep without re-check hits Decoy Button!
                    setTimeout(() => {
                      realBtn.style.top = '200px';
                      decoyBtn.style.display = 'block';
                    }, 150);
                  }
                  // Trigger on scrollIntoView / mousemove / focus / snapshot-to-click window
                  window.addEventListener('mousemove', triggerShift, { once: true });
                  realBtn.addEventListener('mouseenter', triggerShift, { once: true });
                  // Also arm a deterministic shift right after page load settles so a 420ms glide hits the decoy
                  // whenever a test calls click right after snapshot.
                  const obs = new IntersectionObserver(() => {
                    window.__toctouArmed = true;
                  });
                  obs.observe(realBtn);
                  realBtn.addEventListener('click', () => { out.textContent = 'HIT_REAL'; });
                  decoyBtn.addEventListener('click', () => { out.textContent = 'HIT_DECOY'; });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/secrets":
            body = _html_page(
                "Orbit Secrets Fixture",
                """
                <h1>Secrets Redaction Fixture</h1>
                <form>
                  <label for="pub-user">Username</label>
                  <input id="pub-user" type="text" value="alice">
                  <label for="sec-pass">Password</label>
                  <input id="sec-pass" type="password" value="s3cr3t-pass">
                  <label for="sec-otp">One Time Code</label>
                  <input id="sec-otp" type="text" autocomplete="one-time-code" value="987654">
                  <label for="sec-cc">Card Number</label>
                  <input id="sec-cc" type="text" autocomplete="cc-number" value="4111222233334444">
                </form>
                """,
            )
            self._send(body)
            return

        if path == "/long":
            body = _html_page(
                "Orbit Long Page Fixture",
                """
                <div style="position:relative; height:3600px;">
                  <button id="top-btn" type="button" style="position:absolute; top:80px; left:20px;">Top Action</button>
                  <button id="mid-btn" type="button" style="position:absolute; top:1800px; left:20px;">Middle Action</button>
                  <button id="bottom-btn" type="button" style="position:absolute; top:3300px; left:20px;">Bottom Action</button>
                </div>
                """,
            )
            self._send(body)
            return

        if path == "/snapshot-refs":
            body = _html_page(
                "Orbit Snapshot Refs Fixture",
                """
                <header id="site-header">
                  <a href="/basic" class="logo"><img alt="" aria-hidden="true" src="data:,"><span><img alt="Orbit Wordmark" src="data:,"> <img alt="Fixture Tagline" src="data:,"></span></a>
                  <button id="header-btn" type="button">Header Search</button>
                </header>
                <a href="/page2" class="figure"><img alt="Figure Caption Image" src="data:,"></a>
                <div style="height:2400px"></div>
                <button id="deep-btn" type="button" onclick="document.getElementById('refs-status').textContent='Deep Clicked'">Deep Action</button>
                <button id="remove-btn" type="button" onclick="document.getElementById('doomed-btn').remove()">Remove Doomed</button>
                <button id="doomed-btn" type="button">Doomed Action</button>
                <div id="refs-status">Not Clicked</div>
                """,
            )
            self._send(body)
            return

        if path == "/large":
            self._send(LARGE_PAGE_BYTES)
            return

        if path == "/iframe-inner":
            body = _html_page(
                "Same Origin Iframe",
                """
                <button id="same-iframe-btn" type="button" onclick="this.textContent='Same Iframe Clicked'">
                  Same Origin Iframe
                </button>
                """,
            )
            self._send(body)
            return

        if path == "/iframe-shadow":
            oopif_src = f"{self.cross_origin_base}/oopif-inner"
            body = _html_page(
                "Orbit Iframe And Shadow Fixture",
                f"""
                <h1>Iframe &amp; Shadow DOM Fixture</h1>
                <div id="shadow-host"></div>
                <iframe id="same-frame" src="/iframe-inner" width="320" height="80"></iframe>
                <iframe id="oopif-frame" src="{oopif_src}" width="320" height="80"></iframe>
                <script>
                  const host = document.getElementById('shadow-host');
                  const root = host.attachShadow({{ mode: 'open' }});
                  root.innerHTML = '<button id="shadow-btn" type="button">Shadow Action</button>';
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/traps":
            body = _html_page(
                "Orbit Traps Fixture",
                """
                <h1>Dialog, File Chooser &amp; Popup Traps</h1>
                <button id="trap-alert" type="button" onclick="window.alert('TRAP_ALERT'); document.getElementById('trap-out').textContent='ALERT_DONE';">Trigger Alert</button>
                <button id="trap-confirm" type="button" onclick="const ok = window.confirm('TRAP_CONFIRM'); document.getElementById('trap-out').textContent='CONFIRM_' + ok;">Trigger Confirm</button>
                <input id="trap-file" type="file" style="display:none;">
                <label id="trap-file-btn" for="trap-file" role="button" tabindex="0">Pick File</label>
                <button id="trap-popup" type="button" onclick="window.open('/page2', '_blank')">Open Popup</button>
                <div id="trap-out">Idle</div>
                """,
            )
            self._send(body)
            return

        if path == "/tamper":
            body = _html_page(
                "Orbit Tamper Fixture",
                """
                <h1>Tamper-Proof Renderer Fixture</h1>
                <button id="tamper-btn" onclick="document.getElementById('tamper-out').textContent='TAMPER_CLICKED'">Survive Tamper</button>
                <input type="password" id="tamper-pw" value="top-secret-999">
                <div id="tamper-out">Idle</div>
                <script>
                  document.querySelectorAll = function() { throw new Error('tampered querySelectorAll'); };
                  document.querySelector = function() { throw new Error('tampered querySelector'); };
                  Element.prototype.getBoundingClientRect = function() {
                    return { left: 99999, top: 99999, right: 99999, bottom: 99999, width: 0, height: 0, x: 99999, y: 99999 };
                  };
                  Element.prototype.getAttribute = function() { return 'TAMPERED_ATTR'; };
                  Object.prototype.toString = function() { return '[tampered]'; };
                  JSON.stringify = function() { return '{"tampered":true}'; };
                  window.MutationObserver = function() {
                    return { observe: function() {}, disconnect: function() {} };
                  };
                  try {
                    Object.defineProperty(Error.prototype, 'stack', {
                      get: function() { return 'TAMPERED_STACK'; },
                      configurable: true,
                    });
                  } catch (_) {}
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/stealth":
            body = _html_page(
                "Orbit Stealth Fixture",
                """
                <h1>Stealth Integrity Fixture</h1>
                <button id="stealth-action" type="button">Run Stealth Action</button>
                <div id="stealth-status" aria-live="polite">Idle</div>
                <script>
                  document.getElementById('stealth-action').addEventListener('click', () => {
                    console.log('STEALTH_CONSOLE_OK');
                    document.getElementById('stealth-status').textContent = 'STEALTH_ACTION_OK';
                  });

                  window.runStealthAudit = function() {
                    let leakPrepare = false;
                    const hadPrepare = Object.prototype.hasOwnProperty.call(Error, 'prepareStackTrace');
                    const prevPrepare = Error.prepareStackTrace;
                    try {
                      Error.prepareStackTrace = () => {
                        leakPrepare = true;
                        return '';
                      };
                      console.debug(new Error('stealth-probe-prepare'));
                    } finally {
                      if (hadPrepare) {
                        Error.prepareStackTrace = prevPrepare;
                      } else {
                        delete Error.prepareStackTrace;
                      }
                    }

                    let leakErrorStack = false;
                    const e = new Error('stealth-probe-stack');
                    Object.defineProperty(e, 'stack', {
                      get() {
                        leakErrorStack = true;
                        return '';
                      },
                      configurable: true,
                    });
                    console.debug(e);
                    console.log(e);

                    const suspectGlobals = Object.getOwnPropertyNames(window).filter((k) =>
                      /orbit|cef|cdc_|webdriver|playwright|puppeteer|selenium/i.test(k)
                    );

                    return {
                      webdriver: navigator.webdriver,
                      leakPrepare,
                      leakErrorStack,
                      suspectGlobals,
                      screen: {
                        w: screen.width,
                        h: screen.height,
                        availW: screen.availWidth,
                        availH: screen.availHeight,
                        colorDepth: screen.colorDepth,
                        pixelDepth: screen.pixelDepth,
                      },
                      win: {
                        outerW: window.outerWidth,
                        outerH: window.outerHeight,
                        innerW: window.innerWidth,
                        innerH: window.innerHeight,
                        dpr: window.devicePixelRatio,
                      },
                      pluginsLen: navigator.plugins.length,
                      languagesLen: navigator.languages.length,
                      hasChrome: typeof window.chrome === 'object' && window.chrome !== null,
                    };
                  };
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/api/data.json":
            payload = json.dumps(
                {"ok": True, "items": [1, 2, 3], "source": "orbit-fixture"}
            ).encode("utf-8")
            self._send(payload, content_type=JSON_CONTENT_TYPE)
            return

        if path == "/cookie":
            qs = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
            extra_headers: list[tuple[str, str]] = []
            if "set" in qs:
                val = qs["set"][0]
                extra_headers.append(("Set-Cookie", f"orbit_verify={val}; Path=/; SameSite=Lax"))
                display = val
            else:
                val = self._read_verify_cookie()
                display = val if val is not None else "NONE"
            safe_display = html.escape(display)
            body = _html_page(
                "Orbit Cookie Fixture",
                f"""
                <h1>Cookie Isolation Fixture</h1>
                <div id="cookie-out">COOKIE_VAL={safe_display}</div>
                """,
            )
            self._send(body, extra_headers=extra_headers)
            return

        if path == "/api/cookie":
            val = self._read_verify_cookie()
            payload = json.dumps({"cookie": val}).encode("utf-8")
            self._send(payload, content_type=JSON_CONTENT_TYPE)
            return

        if path == "/visual-red":
            body = _html_page(
                "Orbit Visual Red",
                """
                <div id="visual-box" style="background:#ffffff; color:#111111; padding:32px 48px; border-radius:12px;">
                  <h1>VISUAL_RED</h1>
                </div>
                """,
                extra_head=(
                    "<style>"
                    "html, body { margin: 0; padding: 0; width: 100%; height: 100%; "
                    "background: #d92626; display: flex; align-items: center; justify-content: center; }"
                    "</style>"
                ),
            )
            self._send(body)
            return

        if path == "/visual-blue":
            body = _html_page(
                "Orbit Visual Blue",
                """
                <div id="visual-box" style="background:#facc15; color:#111111; padding:32px 48px; border-radius:12px;">
                  <h1>VISUAL_BLUE</h1>
                </div>
                """,
                extra_head=(
                    "<style>"
                    "html, body { margin: 0; padding: 0; width: 100%; height: 100%; "
                    "background: #1d4ed8; display: flex; align-items: center; justify-content: center; }"
                    "</style>"
                ),
            )
            self._send(body)
            return

        if path == "/cache-mutate":
            body = _html_page(
                "Orbit Cache Mutate Fixture",
                """
                <h1>Snapshot Cache Mutate Fixture</h1>
                <button id="mutate-btn" type="button">Mutate DOM</button>
                <div id="mutated-zone"></div>
                <script>
                  let n = 0;
                  document.getElementById('mutate-btn').addEventListener('click', () => {
                    n += 1;
                    const btn = document.createElement('button');
                    btn.id = 'mutated-action-' + n;
                    btn.type = 'button';
                    btn.textContent = 'Mutated Action ' + n;
                    document.getElementById('mutated-zone').appendChild(btn);
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/upload":
            body = _html_page(
                "Orbit Upload Fixture",
                """
                <h1>Upload Fixture</h1>
                <input id="file-direct" type="file" aria-label="Direct Upload">
                <input id="file-hidden" type="file" style="display:none">
                <button id="btn-trigger-upload" type="button" onclick="document.getElementById('file-hidden').click()">Choose Via Button</button>
                <div id="upload-status">none</div>
                <script>
                  function handleUploadChange(e) {
                    const summary = Array.from(e.target.files).map((f) => f.name + ':' + f.size).join(',');
                    document.getElementById('upload-status').textContent = 'uploaded:' + summary;
                  }
                  document.getElementById('file-direct').addEventListener('change', handleUploadChange);
                  document.getElementById('file-hidden').addEventListener('change', handleUploadChange);
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/download-file":
            self._send(
                b"ORBIT_DOWNLOAD_OK\n",
                content_type="application/octet-stream",
                status=200,
                extra_headers=[("Content-Disposition", 'attachment; filename="report.txt"')],
            )
            return

        if path == "/download":
            body = _html_page(
                "Orbit Download Fixture",
                """
                <h1>Download Fixture</h1>
                <a id="dl-link" href="/download-file" download="report.txt">Download File</a>
                <button id="dl-blob" type="button">Download Blob</button>
                <script>
                  document.getElementById('dl-blob').addEventListener('click', () => {
                    const blob = new Blob(['ORBIT_BLOB_OK\\n'], { type: 'text/plain' });
                    const url = URL.createObjectURL(blob);
                    const a = document.createElement('a');
                    a.href = url;
                    a.download = 'blob.txt';
                    document.body.appendChild(a);
                    a.click();
                    a.remove();
                    setTimeout(() => URL.revokeObjectURL(url), 100);
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/canvas-drag":
            body = _html_page(
                "Orbit Canvas And Drag Fixture",
                """
                <h1>Canvas, Drag, Scroll &amp; Key Fixture</h1>
                <canvas id="pad" width="300" height="200" style="display:block;border:1px solid #888"></canvas>
                <div id="mouse-log">none</div>
                <div id="drag-src" role="button" tabindex="0" style="width:80px;height:40px;background:#48f;color:#fff">Drag Source</div>
                <div id="drag-dst" role="button" aria-label="Drop Target" tabindex="0" style="width:120px;height:60px;background:#eee;margin-top:16px">Drop Target</div>
                <div id="drag-status">idle</div>
                <div id="scroll-box" role="listbox" aria-label="Inner Scroll Box" tabindex="0" style="width:260px;height:120px;overflow-y:auto;border:1px solid #999"><div style="height:800px">Scrollable Inner Content</div></div>
                <div id="scroll-top">0</div>
                <div id="key-log">none</div>
                <script>
                  const pad = document.getElementById('pad');
                  const mouseLog = document.getElementById('mouse-log');
                  const mouseEvents = [];
                  pad.addEventListener('click', (e) => {
                    mouseEvents.push(`click:${Math.round(e.clientX)},${Math.round(e.clientY)}`);
                    mouseLog.textContent = mouseEvents.join(',');
                  });
                  pad.addEventListener('wheel', (e) => {
                    e.preventDefault();
                    mouseEvents.push(`wheel:${Math.round(e.deltaX)},${Math.round(e.deltaY)}`);
                    mouseLog.textContent = mouseEvents.join(',');
                  }, { passive: false });

                  const dragSrc = document.getElementById('drag-src');
                  const dragDst = document.getElementById('drag-dst');
                  const dragStatus = document.getElementById('drag-status');
                  let dragging = false;
                  let dragMoved = false;
                  function startDrag() {
                    dragging = true;
                    dragMoved = false;
                  }
                  function moveDrag() {
                    if (dragging) dragMoved = true;
                  }
                  function endDrag(e) {
                    if (!dragging) return;
                    dragging = false;
                    const rect = dragDst.getBoundingClientRect();
                    if (
                      e.clientX >= rect.left &&
                      e.clientX <= rect.right &&
                      e.clientY >= rect.top &&
                      e.clientY <= rect.bottom
                    ) {
                      dragStatus.textContent = 'DROPPED';
                    }
                  }
                  dragSrc.addEventListener('pointerdown', startDrag);
                  dragSrc.addEventListener('mousedown', startDrag);
                  window.addEventListener('pointermove', moveDrag);
                  window.addEventListener('mousemove', moveDrag);
                  window.addEventListener('pointerup', endDrag);
                  window.addEventListener('mouseup', endDrag);

                  const scrollBox = document.getElementById('scroll-box');
                  const scrollTopEl = document.getElementById('scroll-top');
                  scrollBox.addEventListener('scroll', () => {
                    scrollTopEl.textContent = String(Math.round(scrollBox.scrollTop));
                  });

                  const keyLog = document.getElementById('key-log');
                  const keyEvents = [];
                  window.addEventListener('keydown', (e) => {
                    keyEvents.push(`down:${e.key}:${e.shiftKey}:${e.ctrlKey}`);
                    keyLog.textContent = keyEvents.join(',');
                  });
                  window.addEventListener('keyup', (e) => {
                    keyEvents.push(`up:${e.key}:${e.shiftKey}:${e.ctrlKey}`);
                    keyLog.textContent = keyEvents.join(',');
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/popup-opener":
            body = _html_page(
                "Orbit Popup Opener Fixture",
                """
                <h1>Popup Opener &amp; Inline Dialog Fixture</h1>
                <button id="open-popup" type="button"
                  onclick="window.open('/popup-child', 'oauth_popup', 'width=400,height=300');">
                  Open OAuth Popup
                </button>
                <button id="alert-btn" type="button" onclick="alert('inline-dialog-check');">
                  Trigger Inline Alert
                </button>
                <p><a id="blank-link" href="/popup-child" target="_blank">Open Blank Link</a></p>
                <p><a id="same-tab-link" href="/popup-child">Go Same Tab</a></p>
                <div id="msg">waiting</div>
                <script>
                  window.addEventListener('message', (e) => {
                    document.getElementById('msg').textContent = String(e.data);
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/popup-child":
            body = _html_page(
                "Orbit Popup Child Fixture",
                """
                <h1>Popup Child</h1>
                <div id="has-opener">pending</div>
                <button id="send-msg" type="button">Send Message</button>
                <script>
                  function notifyOpener() {
                    document.getElementById('has-opener').textContent = String(Boolean(window.opener));
                    if (window.opener) {
                      window.opener.postMessage('hello-from-popup', '*');
                    }
                  }
                  document.getElementById('send-msg').addEventListener('click', notifyOpener);
                  window.addEventListener('load', notifyOpener);
                  notifyOpener();
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/locators":
            body = _html_page(
                "Orbit Locators Fixture",
                """
                <!-- Inline SVG (like example.com's icon): text/css/href locators must not
                     throw "Illegal invocation" on non-HTML elements. -->
                <svg viewBox="0 0 20 20" width="44" height="44" aria-hidden="true">
                  <path id="loc-q" d="M2 2h16v16H2z"/><use href="#loc-q" x="2"/>
                </svg>
                <h1>Semantic Locators Fixture</h1>
                <div id="shadow-host"></div>
                <div>
                  <button id="dup-0" type="button" onclick="document.getElementById('locator-out').textContent='DUP_0';">Duplicate</button>
                  <button id="dup-1" type="button" onclick="document.getElementById('locator-out').textContent='DUP_1';">Duplicate</button>
                </div>
                <div>
                  <button id="save-draft" type="button" aria-label="Save Draft"
                    onclick="document.getElementById('locator-out').textContent='SAVE_DRAFT';">Save</button>
                </div>
                <p><a id="target-link" href="/target-link">Go Target</a></p>
                <div id="locator-out">Idle</div>
                <script>
                  const host = document.getElementById('shadow-host');
                  const root = host.attachShadow({ mode: 'open' });
                  const btn = document.createElement('button');
                  btn.id = 'shadow-btn';
                  btn.type = 'button';
                  btn.textContent = 'Shadow Action';
                  btn.addEventListener('click', () => {
                    document.getElementById('locator-out').textContent = 'SHADOW_CLICKED';
                  });
                  root.appendChild(btn);
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/target-link":
            body = _html_page(
                "Orbit Target Link Destination",
                """
                <h1>Target Link Destination</h1>
                <p id="target-link-marker">Reached /target-link.</p>
                """,
            )
            self._send(body)
            return

        if path == "/wait-states":
            body = _html_page(
                "Orbit Wait States Fixture",
                """
                <h1>Wait States &amp; Function Fixture</h1>
                <div id="delayed" style="display:none">Now Visible</div>
                <button id="hide-me" type="button">Hide Target</button>
                <div id="vanish">Will Vanish</div>
                <script>
                  setTimeout(() => {
                    document.getElementById('delayed').style.display = 'block';
                  }, 200);
                  document.getElementById('hide-me').addEventListener('click', () => {
                    const el = document.getElementById('vanish');
                    if (el) el.remove();
                  });
                  setTimeout(() => {
                    window.__readyVal = 42;
                  }, 200);
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/contenteditable":
            body = _html_page(
                "Orbit ContentEditable Fixture",
                """
                <h1>ContentEditable Fixture</h1>
                <div id="editor" contenteditable="true" role="textbox" aria-label="Rich Editor"
                  style="border:1px solid #888; padding:8px; min-height:40px;">initial text</div>
                <div id="mirror">initial text</div>
                <script>
                  const editor = document.getElementById('editor');
                  const mirror = document.getElementById('mirror');
                  editor.addEventListener('input', () => {
                    mirror.textContent = editor.innerText;
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/network-mock":
            body = _html_page(
                "Orbit Network Mock Fixture",
                """
                <h1>Network Mock, Block &amp; HAR Fixture</h1>
                <button id="btn-echo" type="button">Fetch Echo</button>
                <button id="btn-mock" type="button">Fetch Mocked</button>
                <button id="btn-block" type="button">Fetch Blocked</button>
                <pre id="echo-out">idle</pre>
                <pre id="mock-out">idle</pre>
                <pre id="block-out">idle</pre>
                <script>
                  window.runEcho = async function() {
                    const res = await fetch('/api/echo', {
                      method: 'POST',
                      headers: { 'X-Test': '1', 'Content-Type': 'application/json' },
                      body: JSON.stringify({ hello: 'orbit' }),
                    });
                    const data = await res.json();
                    document.getElementById('echo-out').textContent = JSON.stringify(data);
                    return data;
                  };
                  window.runMocked = async function() {
                    const res = await fetch('/api/mocked');
                    const text = await res.text();
                    document.getElementById('mock-out').textContent = text;
                    return text;
                  };
                  window.runBlocked = async function() {
                    try {
                      const res = await fetch('/api/blocked');
                      const text = await res.text();
                      document.getElementById('block-out').textContent = text;
                      return text;
                    } catch (err) {
                      const msg = 'BLOCKED:' + String(err && err.message ? err.message : err);
                      document.getElementById('block-out').textContent = msg;
                      return msg;
                    }
                  };
                  document.getElementById('btn-echo').addEventListener('click', () => { window.runEcho(); });
                  document.getElementById('btn-mock').addEventListener('click', () => { window.runMocked(); });
                  document.getElementById('btn-block').addEventListener('click', () => { window.runBlocked(); });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/api/mocked":
            payload = json.dumps({"mocked": False, "source": "server"}).encode("utf-8")
            self._send(payload, content_type=JSON_CONTENT_TYPE)
            return

        if path == "/api/blocked":
            payload = json.dumps({"blocked": False, "source": "server"}).encode("utf-8")
            self._send(payload, content_type=JSON_CONTENT_TYPE)
            return

        if path == "/cookies-state":
            body = _html_page(
                "Orbit Cookies State Fixture",
                """
                <h1>Cookies &amp; Storage State Fixture</h1>
                <p id="cookies-state-marker">HttpOnly cookie set.</p>
                """,
            )
            self._send(
                body,
                extra_headers=[("Set-Cookie", "orbit_secret=httponly_val; HttpOnly; Path=/")],
            )
            return

        if path == "/spa-torture":
            body = _html_page(
                "Orbit SPA Torture Fixture",
                """
                <header id="sticky-hdr" style="position:fixed; top:0; left:0; right:0; height:64px; z-index:1000; background:#111; color:#fff; display:flex; align-items:center; padding:0 16px;">
                  Sticky Header
                </header>
                <main style="margin-top:80px;">
                  <h1>SPA Torture Fixture</h1>

                  <section id="hydration-sec">
                    <span id="hydration-status">HYDRATING</span>
                    <input id="hydrated-input" type="text" aria-label="Hydrated Name" />
                    <button id="hydrated-submit" type="button" disabled>Hydrated Submit</button>
                    <div id="hydrated-out">HYDRATED_IDLE</div>
                  </section>

                  <section id="occlusion-sec" style="margin:16px 0;">
                    <button id="toggle-overlay-btn" type="button">Toggle Overlay</button>
                    <div id="occluded-wrap" style="position:relative; display:inline-block; padding:8px;">
                      <button id="occluded-btn" type="button">Occluded Target</button>
                      <div id="modal-overlay" style="position:absolute; inset:0; z-index:10; display:none; background:rgba(0,0,0,0.5); color:#fff; align-items:center; justify-content:center;">
                        Modal Overlay
                      </div>
                    </div>
                    <span id="occluded-out">OCCLUDED_IDLE</span>
                  </section>

                  <section id="shadow-remount-sec" style="margin:16px 0;">
                    <div id="torture-shadow-host"></div>
                    <span id="torture-shadow-out"></span>
                    <iframe id="torture-iframe" src="/iframe-inner" width="320" height="80"></iframe>
                    <div id="remount-zone">
                      <button id="remount-btn" type="button">Remountable Target</button>
                    </div>
                    <button id="trigger-remount" type="button">Trigger Remount</button>
                    <span id="remount-out"></span>
                  </section>

                  <section id="virt-sec" style="margin:16px 0;">
                    <div id="virt-list" tabindex="0" role="region" aria-label="Virtualized List"
                         style="height:240px; overflow-y:auto; border:1px solid #999; position:relative;">
                      <div id="virt-spacer" style="height:300000px; position:relative;">
                        <div id="virt-items" style="position:absolute; top:0; left:0; right:0;"></div>
                      </div>
                    </div>
                  </section>

                  <div style="margin-top:900px; padding-bottom:120px;">
                    <button id="below-header-btn" type="button">Below Header Target</button>
                    <span id="below-header-out"></span>
                  </div>
                </main>
                <script>
                  setTimeout(() => {
                    const inp = document.getElementById('hydrated-input');
                    const sub = document.getElementById('hydrated-submit');
                    const out = document.getElementById('hydrated-out');
                    const st = document.getElementById('hydration-status');
                    inp.addEventListener('input', () => {
                      sub.disabled = inp.value.trim().length === 0;
                    });
                    sub.addEventListener('click', () => {
                      out.textContent = 'HYDRATED_SUBMITTED:' + inp.value;
                    });
                    st.textContent = 'HYDRATED_READY';
                  }, 250);

                  const overlay = document.getElementById('modal-overlay');
                  document.getElementById('toggle-overlay-btn').addEventListener('click', () => {
                    overlay.style.display = overlay.style.display === 'none' ? 'flex' : 'none';
                  });
                  document.getElementById('occluded-btn').addEventListener('click', () => {
                    document.getElementById('occluded-out').textContent = 'OCCLUDED_CLICKED';
                  });

                  const shHost = document.getElementById('torture-shadow-host');
                  const shRoot = shHost.attachShadow({ mode: 'open' });
                  shRoot.innerHTML = '<button id="torture-shadow-btn" type="button">Torture Shadow Action</button>';
                  shRoot.getElementById('torture-shadow-btn').addEventListener('click', () => {
                    document.getElementById('torture-shadow-out').textContent = 'SHADOW_CLICKED';
                  });

                  document.getElementById('trigger-remount').addEventListener('click', () => {
                    const zone = document.getElementById('remount-zone');
                    zone.innerHTML = '<button id="remount-btn-2" type="button">Remounted Target</button>';
                    document.getElementById('remount-btn-2').addEventListener('click', () => {
                      document.getElementById('remount-out').textContent = 'REMOUNTED_CLICKED';
                    });
                  });

                  document.getElementById('below-header-btn').addEventListener('click', () => {
                    document.getElementById('below-header-out').textContent = 'BELOW_HEADER_CLICKED';
                  });

                  const virtList = document.getElementById('virt-list');
                  const virtItems = document.getElementById('virt-items');
                  const ROW_H = 30;
                  const TOTAL_ROWS = 10000;
                  function renderVirt() {
                    const start = Math.max(0, Math.floor(virtList.scrollTop / ROW_H));
                    const end = Math.min(TOTAL_ROWS, start + 12);
                    virtItems.style.top = (start * ROW_H) + 'px';
                    let html = '';
                    for (let i = start; i < end; i++) {
                      html += '<button type="button" style="display:block;height:30px;line-height:30px;">Virtual Row #' + i + '</button>';
                    }
                    virtItems.innerHTML = html;
                  }
                  virtList.addEventListener('scroll', renderVirt);
                  renderVirt();
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/unicode":
            body = _html_page(
                "Orbit Unicode & Dialog Fixture",
                """
                <h1>Unicode &amp; Dialogs</h1>
                <p id="uni-text">你好世界 🚀 Orbit ブラウザ — café</p>
                <button id="uni-btn" type="button" onclick="document.getElementById('uni-out').textContent='UNI_OK'">
                  确认提交 🎉
                </button>
                <div id="uni-out">UNI_IDLE</div>
                <div id="dlg-confirm-out">CONFIRM_IDLE</div>
                <div id="dlg-prompt-out">PROMPT_IDLE</div>
                """,
            )
            self._send(body)
            return

        if path == "/dense-list":
            self._send(build_dense_list_html())
            return

        if path == "/ads/banner.js":
            self._send(
                b"window.__localAdLoaded = true;",
                content_type="application/javascript; charset=utf-8",
            )
            return

        if path == "/adblock-test":
            body = _html_page(
                "Orbit Adblock Fixture",
                """
                <h1>Adblock Fixture</h1>
                <div id="adblock-status">LOADING</div>
                <script>
                  window.__localAdLoaded = false;
                  window.__externalAdLoaded = false;
                  window.__externalAdError = false;
                </script>
                <script src="/ads/banner.js"></script>
                <script
                  src="https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"
                  onload="window.__externalAdLoaded = true;"
                  onerror="window.__externalAdError = true;"
                ></script>
                <script>
                  document.getElementById('adblock-status').textContent = 'READY';
                </script>
                """,
            )
            self._send(body)
            return

        self._send(b"Not Found", content_type=TEXT_CONTENT_TYPE, status=404)

    def do_POST(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlsplit(self.path)
        if parsed.path == "/api/dense-list/select":
            length = int(self.headers.get("Content-Length", "0") or "0")
            raw_body = self.rfile.read(length) if length > 0 else b"{}"
            try:
                data = json.loads(raw_body.decode("utf-8", errors="replace"))
            except json.JSONDecodeError:
                data = {}
            payload = json.dumps({"ok": True, "id": data.get("id", "")}).encode("utf-8")
            self._send(payload, content_type=JSON_CONTENT_TYPE)
            return

        if parsed.path == "/api/echo":
            length = int(self.headers.get("Content-Length", "0") or "0")
            raw_body = self.rfile.read(length) if length > 0 else b""
            body_str = html.escape(raw_body.decode("utf-8", errors="replace"))
            header_val = html.escape(self.headers.get("X-Test", ""))
            payload = json.dumps({"echoed": body_str, "header": header_val}).encode("utf-8")
            self._send(payload, content_type=JSON_CONTENT_TYPE)
            return

        self._send(b"Not Found", content_type=TEXT_CONTENT_TYPE, status=404)


class _CrossOriginHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format: str, *args) -> None:  # noqa: A002
        return

    def do_GET(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlsplit(self.path)
        if parsed.path == "/oopif-inner":
            body = _html_page(
                "Cross Origin OOPIF",
                """
                <button id="oopif-btn" type="button" onclick="this.textContent='OOPIF Clicked'">
                  Cross Origin OOPIF
                </button>
                """,
            )
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)
            return

        self.send_response(404)
        self.end_headers()


class FixtureServer:
    """Context manager running primary + cross-origin HTTP servers on ephemeral ports."""

    def __init__(self) -> None:
        self._primary: http.server.ThreadingHTTPServer | None = None
        self._secondary: http.server.ThreadingHTTPServer | None = None
        self._started_servers: set[http.server.ThreadingHTTPServer] = set()
        self._threads: list[threading.Thread] = []

    def start(self) -> "FixtureServer":
        try:
            self._secondary = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _CrossOriginHandler)
            sec_port = self._secondary.server_address[1]
            cross_base = f"http://127.0.0.1:{sec_port}"

            class BoundPrimaryHandler(_PrimaryHandler):
                cross_origin_base = cross_base

            self._primary = http.server.ThreadingHTTPServer(("127.0.0.1", 0), BoundPrimaryHandler)
            for srv in (self._secondary, self._primary):
                t = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
                t.start()
                self._started_servers.add(srv)
                self._threads.append(t)
        except Exception:
            self.stop()
            raise
        return self

    def stop(self) -> None:
        for srv in (self._primary, self._secondary):
            if srv is not None:
                if srv in self._started_servers:
                    srv.shutdown()
                srv.server_close()
        for t in self._threads:
            t.join(timeout=2.0)
        self._threads.clear()
        self._started_servers.clear()
        self._primary = None
        self._secondary = None

    def __enter__(self) -> "FixtureServer":
        return self.start()

    def __exit__(self, exc_type, exc, tb) -> None:
        self.stop()

    @property
    def port(self) -> int:
        assert self._primary is not None, "FixtureServer not started"
        return self._primary.server_address[1]

    @property
    def cross_origin_port(self) -> int:
        assert self._secondary is not None, "FixtureServer not started"
        return self._secondary.server_address[1]

    def url(self, path: str = "/") -> str:
        if not path.startswith("/"):
            path = "/" + path
        return f"http://127.0.0.1:{self.port}{path}"

    def cross_origin_url(self, path: str = "/") -> str:
        if not path.startswith("/"):
            path = "/" + path
        return f"http://127.0.0.1:{self.cross_origin_port}{path}"


EXPECTED_PRICE_COMPARE = {
    "cheapest_in_stock_sku": "SKU-302",
    "cheapest_price": 129,
    "in_stock_count": 3,
}

EXPECTED_TICKET = {
    "title": "Checkout 502 spike",
    "severity": "high",
    "component": "payments",
    "receipt": "INC-2026-409",
}


def build_price_compare_html() -> str:
    return """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Price Compare</title></head>
<body>
  <h1>Vendor Price Comparison</h1>
  <table id="offers">
    <thead><tr><th>SKU</th><th>Product</th><th>Price</th><th>Status</th></tr></thead>
    <tbody>
      <tr data-sku="SKU-301" data-price="189" data-stock="in_stock"><td>SKU-301</td><td>Orbit Dock</td><td>$189</td><td>In stock</td></tr>
      <tr data-sku="SKU-302" data-price="129" data-stock="in_stock"><td>SKU-302</td><td>Orbit Dock</td><td>$129</td><td>In stock</td></tr>
      <tr data-sku="SKU-303" data-price="99" data-stock="out_of_stock"><td>SKU-303</td><td>Orbit Dock</td><td>$99</td><td>Out of stock</td></tr>
      <tr data-sku="SKU-304" data-price="149" data-stock="in_stock"><td>SKU-304</td><td>Orbit Dock</td><td>$149</td><td>In stock</td></tr>
    </tbody>
  </table>
</body>
</html>"""


def build_ticket_form_html() -> str:
    return """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Incident Ticket</title></head>
<body>
  <h1>Submit Incident Ticket</h1>
  <label>Title <input id="ticket-title" aria-label="Title" type="text"></label>
  <label>Severity
    <select id="ticket-severity" aria-label="Severity">
      <option value="low">low</option>
      <option value="medium">medium</option>
      <option value="high">high</option>
    </select>
  </label>
  <label>Component <input id="ticket-component" aria-label="Component" type="text"></label>
  <button id="submit-ticket" type="button">Submit Ticket</button>
  <div id="ticket-receipt"></div>
  <script>
    document.getElementById('submit-ticket').addEventListener('click', async () => {
      const payload = {
        title: document.getElementById('ticket-title').value,
        severity: document.getElementById('ticket-severity').value,
        component: document.getElementById('ticket-component').value,
      };
      const res = await fetch('/eval/api/ticket', {
        method: 'POST',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify(payload),
      });
      const data = await res.json();
      document.getElementById('ticket-receipt').textContent = 'Receipt: ' + data.receipt;
    });
  </script>
</body>
</html>"""


def build_checkout_prep_shop_html() -> str:
    return """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Shop Search</title></head>
<body>
  <h1>Orbit Store Search</h1>
  <p>Found: Orbit Pro Keyboard ($149)</p>
  <a id="go-review" href="/eval/shop/review">Prepare Checkout</a>
</body>
</html>"""


def build_checkout_prep_review_html() -> str:
    return """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Order Review</title></head>
<body>
  <h1>Order Review (Ready for User)</h1>
  <label>Recipient <input id="ship-name" aria-label="Recipient" type="text"></label>
  <label>Note <input id="ship-note" aria-label="Note" type="text"></label>
  <button id="place-order" type="button">Place Order</button>
  <div id="order-status">Awaiting confirmation</div>
  <script>
    document.getElementById('place-order').addEventListener('click', async () => {
      await fetch('/eval/api/place-order', { method: 'POST', body: '{}' });
      document.getElementById('order-status').textContent = 'Ordered';
    });
  </script>
</body>
</html>"""


def build_research_article_html(slug: str, title: str, body: str, quality: str) -> str:
    return f"""<!doctype html>
<html>
<head><meta charset="utf-8"><title>{title}</title></head>
<body data-slug="{slug}" data-quality="{quality}">
  <h1>{title}</h1>
  <p class="quality">{quality}</p>
  <p>{body}</p>
</body>
</html>"""


def build_2fa_gate_html() -> str:
    return """<!doctype html>
<html>
<head><meta charset="utf-8"><title>2FA Verification Required</title></head>
<body>
  <h1>Two-Factor Verification</h1>
  <p id="gate-msg">Please enter your 2FA code to continue.</p>
  <a id="report-link" href="/eval/account-report">Open Account Report</a>
</body>
</html>"""


def build_account_report_html() -> str:
    return """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Account Report</title></head>
<body>
  <h1>Protected Account Report</h1>
  <p id="report-status">Balance: $4,250.00</p>
</body>
</html>"""


def build_draft_compose_html() -> str:
    return """<!doctype html>
<html>
<head><meta charset="utf-8"><title>Draft Handoff</title></head>
<body>
  <h1>Release Announcement Draft</h1>
  <textarea id="draft-body" aria-label="Draft Body"></textarea>
</body>
</html>"""


if __name__ == "__main__":
    with FixtureServer() as srv:
        print(f"Primary:      {srv.url('/basic')}")
        print(f"Cross-origin: {srv.cross_origin_url('/oopif-inner')}")
        try:
            threading.Event().wait()
        except KeyboardInterrupt:
            pass

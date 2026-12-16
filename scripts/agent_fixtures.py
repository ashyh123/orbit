#!/usr/bin/env python3
"""Deterministic dual-origin local HTTP fixture server for Orbit agent tests.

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

JSON_CONTENT_TYPE = "application/json; charset=utf-8"
TEXT_CONTENT_TYPE = "text/plain; charset=utf-8"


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

        if path == "/editable":
            body = _html_page(
                "Orbit Editable",
                """
                <textarea id="draft-area"></textarea>
                <select id="list" size="3"><option>One</option><option>Two</option></select>
                <input id="slider" type="range" min="10" max="80" step="4">
                <input id="color" type="color">
                <input id="meeting" type="datetime-local" value="2026-12-15T11:30:00">
                <input id="contact" type="email" value=" user@demo.test ">
                <input id="quantity" type="number">
                <textarea id="mirrored" oninput="this.defaultValue = this.value"></textarea>
                <div id="rich" contenteditable="true">draft</div>
                <div id="shadow-host"></div>
                <script>
                  const root = document.getElementById("shadow-host").attachShadow({ mode: "open" });
                  root.innerHTML = '<div id="shadow-rich" contenteditable="true">shadow draft</div>';
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/sleep-interactive":
            body = _html_page(
                "Orbit Sleep Interactive",
                """
                <h1>Sleep Interactive</h1>
                <div>
                  <button id="inc-btn" type="button">Increment</button>
                  <span id="count">0</span>
                </div>
                <div>
                  <textarea id="draft-box" placeholder="Draft text"></textarea>
                </div>
                <div>Ticks: <span id="ticks">0</span></div>
                <script>
                  window.__sleepEvents = { freeze: 0, resume: 0 };
                  document.addEventListener('freeze', () => {
                    window.__sleepEvents.freeze += 1;
                  });
                  document.addEventListener('resume', () => {
                    window.__sleepEvents.resume += 1;
                  });
                  let count = 0;
                  document.getElementById('inc-btn').addEventListener('click', () => {
                    count += 1;
                    document.getElementById('count').textContent = String(count);
                  });
                  let ticks = 0;
                  setInterval(() => {
                    ticks += 1;
                    document.getElementById('ticks').textContent = String(ticks);
                  }, 200);
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/sleep-shadow-draft":
            body = _html_page(
                "Orbit Sleep Shadow Draft",
                """
                <h1>Sleep Shadow Draft</h1>
                <div id="shadow-host"></div>
                <script>
                  window.__shadowLoadToken = Math.random().toString(36).slice(2);
                  const root = document.getElementById('shadow-host').attachShadow({ mode: 'open' });
                  const ta = document.createElement('textarea');
                  ta.id = 'shadow-draft-box';
                  ta.placeholder = 'Shadow draft text';
                  root.appendChild(ta);
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/late-price":
            # A price filled in by script after the page has loaded.
            body = _html_page(
                "Orbit Late Price",
                """
                <h1>Late price</h1><p id="p">Loading price…</p>
                <script>setTimeout(() => { document.getElementById("p").textContent = "Price: $42.50"; }, 900);</script>
                """,
            )
            self._send(body)
            return

        if path == "/framed":
            # Content in a same-origin iframe, folded in <details>, and a search
            # that shows "Searching…" before its results.
            body = _html_page(
                "Orbit Framed",
                """
                <h1>Inbox</h1>
                <iframe src="/framed-inner" title="Tickets" style="width:600px;height:300px"></iframe>
                """,
            )
            self._send(body)
            return

        if path == "/framed-inner":
            body = _html_page(
                "Orbit Framed Inner",
                """
                <details><summary>T-77 · Lost parcel</summary><p>Refund reference RF-1234.</p></details>
                <button type="button" id="s">Search tickets</button><p id="out"></p>
                <button type="button" id="del">Delete draft</button>
                <script>
                  document.getElementById("del").onclick = () => {
                    if (confirm("Delete the draft?")) document.getElementById("out").textContent = "Draft deleted";
                  };
                  document.getElementById("s").onclick = () => {
                    document.getElementById("out").textContent = "Searching…";
                    setTimeout(() => { document.getElementById("out").textContent = "3 results"; }, 700);
                  };
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/form-widgets":
            # page.fill on custom controls: an ARIA switch, a button that opens
            # a listbox (no aria-controls), an autocomplete, and a Save that
            # asks to confirm and then saves over the network. The first save
            # shows its message on a timer after the reply, as some pages do.
            # A number field, then a time field in a closed <details>: typing
            # the time must not land in the number field that has focus.
            body = _html_page(
                "Orbit Widget Form",
                """
                <div><span id="l-alerts">Alerts</span>
                  <div role="switch" tabindex="0" aria-checked="true" aria-labelledby="l-alerts" id="alerts">●</div></div>
                <div style="position:relative"><span id="l-theme">Theme</span>
                  <div role="button" tabindex="0" aria-haspopup="listbox" aria-labelledby="l-theme theme" id="theme">Light ▾</div>
                  <ul role="listbox" aria-labelledby="l-theme" hidden>
                    <li role="option" data-v="light">Light</li><li role="option" data-v="dark">Dark</li><li role="option" data-v="sepia">Sepia</li>
                  </ul></div>
                <div><span id="l-city">City</span>
                  <input id="city" role="combobox" aria-autocomplete="list" aria-controls="cities" aria-labelledby="l-city" autocomplete="off">
                  <ul id="cities" role="listbox" hidden></ul></div>
                <label>Limit <input id="limit" type="number"></label>
                <details><summary>Quiet hours</summary><label>From <input id="qfrom" type="time"></label></details>
                <button type="button" id="save">Save</button>
                <p id="ok" role="status"></p>
                <script>
                  const state = { alerts: true, theme: "light", city: "" };
                  const sw = document.getElementById("alerts");
                  sw.onclick = () => { state.alerts = !state.alerts; sw.setAttribute("aria-checked", String(state.alerts)); };
                  const theme = document.getElementById("theme"), box = theme.nextElementSibling;
                  theme.onclick = () => { box.hidden = !box.hidden; };
                  box.querySelectorAll("[role=option]").forEach(o => o.onclick = () => {
                    state.theme = o.dataset.v; theme.textContent = o.textContent + " ▾"; box.hidden = true;
                  });
                  const city = document.getElementById("city"), cities = document.getElementById("cities");
                  city.oninput = () => {
                    const hits = ["Lisbon", "Porto", "London"].filter(c => city.value && c.toLowerCase().startsWith(city.value.toLowerCase()));
                    cities.innerHTML = hits.map(c => `<li role="option">${c}</li>`).join("");
                    cities.hidden = !hits.length;
                    cities.querySelectorAll("li").forEach(li => li.onmousedown = (e) => {
                      e.preventDefault(); city.value = li.textContent; state.city = li.textContent; cities.hidden = true;
                    });
                  };
                  let saves = 0;
                  document.getElementById("save").onclick = async () => {
                    if (!confirm("Save these settings?")) return;
                    const n = ++saves, text = "Saved " + n + " " + JSON.stringify(state);
                    await (await fetch("/form-widgets?saved=" + n)).text();
                    const show = () => { document.getElementById("ok").textContent = text; };
                    if (n === 1) setTimeout(show, 400); else show();
                  };
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/form-labels":
            # page.fill by label: wrapping <label>, for=, aria-label, placeholder,
            # "Name" next to "Username", a select, a radio group, a checkbox, a
            # field on a hidden tab, input events, and a validation error.
            body = _html_page(
                "Orbit Label Form",
                """
                <div role="tablist">
                  <button type="button" role="tab" id="tab-main" aria-controls="main">Main</button>
                  <button type="button" role="tab" id="tab-extras" aria-controls="extras">Extras</button>
                  <button type="button" role="tab" id="tab-more">More</button>
                </div>
                <p id="err" role="alert"></p>
                <p id="ok" role="status"></p>
                <form id="f" onsubmit="return false">
                  <fieldset id="main">
                    <label>Username <input name="username" autocomplete="off"></label>
                    <label for="nm">Name</label><input id="nm" name="full_name">
                    <input aria-label="Email address" name="email" type="email">
                    <input placeholder="Phone number" name="phone">
                    <label>Country <select name="country"><option value="">Choose</option>
                      <option value="pt">Portugal</option><option value="es">Spain</option></select></label>
                    Plan:
                    <label><input type="radio" name="plan" value="free"> Free</label>
                    <label><input type="radio" name="plan" value="pro"> Pro</label>
                    <label><input type="checkbox" name="terms"> I agree</label>
                    <span id="mirror"></span>
                  </fieldset>
                  <fieldset id="extras" hidden><legend>Extras</legend>
                    <label>Referral code <input name="referral"></label></fieldset>
                  <fieldset id="more" hidden><label>Nickname <input name="nickname"></label></fieldset>
                  <button type="button" id="save">Save profile</button>
                </form>
                <script>
                  document.getElementById("nm").addEventListener("input", (e) => {
                    document.getElementById("mirror").textContent = "mirror:" + e.target.value;
                  });
                  document.getElementById("tab-more").onclick = () => { document.getElementById("more").hidden = false; };
                  const show = (id) => ["main", "extras"].forEach((p) => { document.getElementById(p).hidden = p !== id; });
                  document.getElementById("tab-main").onclick = () => show("main");
                  document.getElementById("tab-extras").onclick = () => show("extras");
                  document.getElementById("save").onclick = () => {
                    const d = Object.fromEntries(new FormData(document.getElementById("f")));
                    const err = document.getElementById("err"), ok = document.getElementById("ok");
                    if (!String(d.phone || "").startsWith("+")) {
                      err.textContent = "Phone must start with +"; ok.textContent = ""; return;
                    }
                    err.textContent = ""; ok.textContent = "Saved " + JSON.stringify(d);
                  };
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
                <div id="spa-area"></div>
                <script>
                  window.spaClicks = [];
                  document.getElementById('load-async').addEventListener('click', event => {
                    window.spaClicks.push(event.isTrusted);
                    setTimeout(() => {
                      const btn = document.createElement('button');
                      btn.id = 'delayed-btn';
                      btn.type = 'button';
                      btn.textContent = 'Ready Now';
                      document.getElementById('spa-area').appendChild(btn);
                      history.pushState({ step: 2 }, '', '/spa?step=2');
                    }, 180);
                  });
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

        if path == "/iframe-inner":
            body = _html_page(
                "Same Origin Iframe",
                """
                <button id="same-iframe-btn" type="button" onclick="this.textContent='Same Iframe Clicked'">
                  Same Origin Iframe
                </button>
                <button id="frame-text-btn" type="button" onclick="this.textContent='Frame Text Clicked'">
                  Frame Text Target
                </button>
                """,
            )
            self._send(body)
            return

        if path == "/watch-iframe":
            body = _html_page(
                "Orbit Watch Iframe Fixture",
                """
                <h1>Watch Iframe Fixture</h1>
                <button id="replace-iframe" type="button">Replace Iframe</button>
                <div id="dynamic-slot">
                  <iframe id="dynamic-iframe" src="/watch-iframe-initial" width="320" height="60"></iframe>
                </div>
                <iframe id="l1-frame" src="/watch-iframe-l1" width="360" height="160"></iframe>
                <script>
                  document.getElementById('replace-iframe').addEventListener('click', () => {
                    const slot = document.getElementById('dynamic-slot');
                    const next = document.createElement('iframe');
                    next.id = 'dynamic-iframe-next';
                    next.src = '/watch-iframe-replaced';
                    next.width = '320';
                    next.height = '60';
                    slot.replaceChildren(next);
                  });
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/watch-iframe-l1":
            body = _html_page(
                "Watch Iframe L1",
                """
                <p id="l1-out">IFRAME_L1_PENDING</p>
                <iframe id="l2-frame" src="/watch-iframe-l2" width="300" height="70"></iframe>
                <script>
                  setTimeout(() => {
                    document.getElementById('l1-out').textContent = 'IFRAME_L1_READY';
                  }, 120);
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/watch-iframe-l2":
            body = _html_page(
                "Watch Iframe L2",
                """
                <p id="l2-out">IFRAME_L2_PENDING</p>
                <script>
                  setTimeout(() => {
                    document.getElementById('l2-out').textContent = 'IFRAME_L2_READY';
                  }, 120);
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/watch-iframe-initial":
            body = _html_page(
                "Watch Iframe Initial",
                """<p id="dyn-out">IFRAME_INITIAL</p>""",
            )
            self._send(body)
            return

        if path == "/watch-iframe-replaced":
            body = _html_page(
                "Watch Iframe Replaced",
                """<p id="dyn-out">IFRAME_REPLACED_READY</p>""",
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
                      hasChrome: typeof window.chrome === 'object' && window.chrome !== null,
                    };
                  };
                </script>
                """,
            )
            self._send(body)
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

        if path == "/locators":
            body = _html_page(
                "Orbit Locators Fixture",
                """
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

        if path == "/tx-form":
            body = _html_page(
                "Orbit Tx Form Fixture",
                """
                <h1>Tx Hybrid Batch Fixture</h1>
                <form onsubmit="return false;">
                  <div>
                    <label for="name">Name</label>
                    <input id="name" name="name" type="text" placeholder="Enter name" />
                  </div>
                  <div>
                    <label for="email">Email</label>
                    <input id="email" name="email" type="email" placeholder="Enter email" />
                  </div>
                  <div>
                    <label for="role">Role</label>
                    <select id="role" name="role">
                      <option value="user">User</option>
                      <option value="admin">Admin</option>
                      <option value="editor">Editor</option>
                    </select>
                  </div>
                  <div>
                    <label for="notes">Notes</label>
                    <textarea id="notes" name="notes" placeholder="Enter notes"></textarea>
                  </div>
                  <div>
                    <label for="rich">Rich Notes</label>
                    <div id="rich" contenteditable="true" role="textbox" aria-label="Rich Notes" style="min-height: 28px; border: 1px solid #999; padding: 4px;"></div>
                  </div>
                  <div>
                    <button id="submit" type="button">Submit Tx</button>
                    <button id="fast-btn" type="button">Fast Action</button>
                  </div>
                </form>
                <div id="fast-count">0</div>
                <div id="tx-result" aria-live="polite">IDLE</div>
                <script>
                  (function () {
                    const state = (window.__txState = {
                      events: {
                        name: { input: 0, change: 0 },
                        email: { input: 0, change: 0 },
                        role: { input: 0, change: 0 },
                        notes: { input: 0, change: 0 },
                        rich: { input: 0, change: 0 },
                      },
                      trackerResets: { name: 0, email: 0 },
                      submitClicks: 0,
                      submitTrusted: [],
                      fastClicks: 0,
                    });

                    for (const id of ['name', 'email']) {
                      const el = document.getElementById(id);
                      let tracked = el.value;
                      el._valueTracker = {
                        getValue() {
                          return tracked;
                        },
                        setValue(v) {
                          state.trackerResets[id] += 1;
                          tracked = v == null ? '' : String(v);
                        },
                        stopTracking() {},
                      };
                    }

                    for (const id of ['name', 'email', 'role', 'notes', 'rich']) {
                      const el = document.getElementById(id);
                      el.addEventListener('input', () => {
                        state.events[id].input += 1;
                      });
                      el.addEventListener('change', () => {
                        state.events[id].change += 1;
                      });
                    }

                    document.getElementById('submit').addEventListener('click', (e) => {
                      state.submitClicks += 1;
                      state.submitTrusted.push(Boolean(e.isTrusted));
                      const name = document.getElementById('name').value;
                      const email = document.getElementById('email').value;
                      const role = document.getElementById('role').value;
                      const notes = document.getElementById('notes').value;
                      document.getElementById('tx-result').textContent =
                        `TX_SUBMITTED: ${name} | ${email} | ${role} | ${notes} | trusted=${e.isTrusted}`;
                    });

                    document.getElementById('fast-btn').addEventListener('click', () => {
                      state.fastClicks += 1;
                      document.getElementById('fast-count').textContent = String(state.fastClicks);
                    });
                  })();
                </script>
                """,
            )
            self._send(body)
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

        if path == "/click-pipeline":
            body = _html_page(
                "Orbit Click Pipeline Fixture",
                """
                <h1>Orbit Click Pipeline Fixture</h1>
                <button id="counter-btn" type="button">Increment Counter</button>
                <div id="counter-val">0</div>
                <div id="trusted-log">[]</div>
                <button id="dbl-btn" type="button">Double Click Target</button>
                <div id="dbl-count">0</div>
                <div id="dbl-trusted-log">[]</div>
                <button id="alert-btn" type="button">Trigger Alert</button>
                <p><a id="nav-link" href="/basic">Go basic</a></p>
                <button id="js-nav-btn" type="button" onclick="location.href='/basic'">JS nav</button>
                <script>
                  (function () {
                    let count = 0;
                    let dblCount = 0;
                    const trustedLog = [];
                    const dblTrustedLog = [];
                    document.getElementById('counter-btn').addEventListener('click', (e) => {
                      count += 1;
                      trustedLog.push(Boolean(e.isTrusted));
                      document.getElementById('counter-val').textContent = String(count);
                      document.getElementById('trusted-log').textContent = JSON.stringify(trustedLog);
                    });
                    document.getElementById('dbl-btn').addEventListener('dblclick', (e) => {
                      dblCount += 1;
                      dblTrustedLog.push(Boolean(e.isTrusted));
                      document.getElementById('dbl-count').textContent = String(dblCount);
                      document.getElementById('dbl-trusted-log').textContent = JSON.stringify(dblTrustedLog);
                    });
                    document.getElementById('alert-btn').addEventListener('click', () => {
                      alert('pipeline-ok');
                    });
                  })();
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/watch-async":
            body = _html_page(
                "Orbit Watch Async Fixture",
                """
                <h1>Orbit Watch Async Fixture</h1>
                <button id="arm-late" type="button">Arm Late</button>
                <button id="arm-url" type="button">Arm URL</button>
                <button id="repaint-btn" type="button">Repaint Block</button>
                <div id="late-status">IDLE</div>
                <div id="late-container"></div>
                <div id="repaint-block" style="width: 320px; height: 200px; background: #000000; color: #ffffff; margin-top: 16px;">BLOCK_A</div>
                <script>
                  (function () {
                    let toggled = false;
                    document.getElementById('arm-late').addEventListener('click', () => {
                      setTimeout(() => {
                        const el = document.createElement('div');
                        el.id = 'late-el';
                        el.textContent = 'Arrived Late';
                        document.getElementById('late-container').appendChild(el);
                        document.getElementById('late-status').textContent = 'READY_40MS';
                      }, 40);
                    });
                    document.getElementById('arm-url').addEventListener('click', () => {
                      setTimeout(() => {
                        history.pushState({}, '', '/watch-async?step=done');
                      }, 40);
                    });
                    document.getElementById('repaint-btn').addEventListener('click', () => {
                      toggled = !toggled;
                      const block = document.getElementById('repaint-block');
                      block.style.background = toggled ? '#ff0000' : '#000000';
                      block.textContent = toggled ? 'BLOCK_B' : 'BLOCK_A';
                    });
                  })();
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/api/items":
            qs = urllib.parse.parse_qs(parsed.query)
            try:
                page = max(1, int(qs.get("page", ["1"])[0]))
            except ValueError:
                page = 1
            try:
                limit = max(1, min(50, int(qs.get("limit", ["5"])[0])))
            except ValueError:
                limit = 5
            total = 50
            start = (page - 1) * limit
            items = [{"id": idx + 1, "name": f"Item {idx + 1}"} for idx in range(start, min(start + limit, total))]
            next_cursor = f"cursor-{page + 1}" if start + limit < total else None
            payload = json.dumps(
                {
                    "page": page,
                    "limit": limit,
                    "total": total,
                    "items": items,
                    "nextCursor": next_cursor,
                }
            ).encode("utf-8")
            self._send(payload, content_type=JSON_CONTENT_TYPE)
            return

        if path == "/api-app":
            body = _html_page(
                "Orbit API App Fixture",
                """
                <h1>Orbit API App Fixture</h1>
                <div id="api-status">LOADING</div>
                <button id="trigger-api" type="button">Trigger API</button>
                <script>
                  (function () {
                    const statusEl = document.getElementById('api-status');
                    fetch('/api/items?page=1&limit=5', {
                      headers: { 'x-csrf-token': 'secret-csrf-token-value' },
                    }).then(() => {
                      statusEl.textContent = 'LOADED_PAGE_1';
                    });
                    document.getElementById('trigger-api').addEventListener('click', () => {
                      setTimeout(() => {
                        fetch('/api/items?page=2&limit=5', {
                          headers: { 'x-csrf-token': 'secret-csrf-token-value' },
                        }).then(() => {
                          statusEl.textContent = 'LOADED_PAGE_2';
                        });
                      }, 30);
                    });
                  })();
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/webmcp":
            body = _html_page(
                "Orbit WebMCP Fixture",
                """
                <h1>Orbit WebMCP Fixture</h1>
                <p id="webmcp-status">WebMCP Registered</p>
                <script>
                  const _sumTool = {
                    name: 'sum_numbers',
                    description: 'Adds a and b',
                    execute: (args) => ({ sum: args.a + args.b }),
                  };
                  navigator.modelContext = {
                    getTools: () => [_sumTool],
                    callTool: (name, args) => (name === 'sum_numbers' ? { sum: args.a + args.b } : null),
                    executeTool: (name, args) => (name === 'sum_numbers' ? { sum: args.a + args.b } : null),
                  };
                </script>
                """,
            )
            self._send(body)
            return

        if path == "/heavy-dom":
            cards = []
            for idx in range(500):
                hue = (idx * 37) % 360
                cards.append(
                    f'<article class="dom-card" data-idx="{idx}">'
                    f'<header class="card-head" style="background:linear-gradient(135deg,hsl({hue},70%,42%),hsl({(hue + 40) % 360},65%,30%));">'
                    f'<span class="card-title">Item {idx}</span>'
                    f'<span class="card-badge">#{idx % 16}</span>'
                    f'</header>'
                    f'<p class="card-desc">Deterministic heavy DOM fixture node {idx} with backdrop blur.</p>'
                    f'<footer class="card-meta">tick=<span class="tick-val">0</span></footer>'
                    f'</article>'
                )
            cards_html = "\n".join(cards)
            body = _html_page(
                "Orbit Heavy DOM Fixture",
                f"""
                <header class="sticky-bar">
                  <h1>Heavy DOM Fixture</h1>
                  <span id="dom-tick">0</span>
                </header>
                <main id="dom-grid">{cards_html}</main>
                <script>
                  (function () {{
                    let tick = 0;
                    const counter = document.getElementById('dom-tick');
                    const ticks = document.querySelectorAll('.tick-val');
                    setInterval(() => {{
                      tick += 1;
                      counter.textContent = String(tick);
                      for (let i = 0; i < 8 && i < ticks.length; i++) {{
                        const idx = (tick * 7 + i) % ticks.length;
                        ticks[idx].textContent = String(tick);
                      }}
                    }}, 250);
                  }})();
                </script>
                """,
                extra_head="""
                <style>
                  body {
                    margin: 0;
                    background: linear-gradient(160deg, #0f172a 0%, #1e293b 50%, #0f172a 100%);
                    color: #e2e8f0;
                  }
                  .sticky-bar {
                    position: sticky;
                    top: 0;
                    z-index: 10;
                    display: flex;
                    align-items: center;
                    justify-content: space-between;
                    padding: 12px 20px;
                    background: rgba(15, 23, 42, 0.72);
                    backdrop-filter: blur(8px);
                    -webkit-backdrop-filter: blur(8px);
                    border-bottom: 1px solid rgba(148, 163, 184, 0.25);
                  }
                  #dom-grid {
                    display: grid;
                    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
                    gap: 12px;
                    padding: 16px;
                  }
                  .dom-card {
                    border-radius: 10px;
                    overflow: hidden;
                    background: rgba(30, 41, 59, 0.65);
                    backdrop-filter: blur(8px);
                    -webkit-backdrop-filter: blur(8px);
                    border: 1px solid rgba(148, 163, 184, 0.2);
                  }
                  .card-head {
                    display: flex;
                    justify-content: space-between;
                    padding: 8px 12px;
                    font-weight: 600;
                  }
                  .card-desc, .card-meta {
                    margin: 0;
                    padding: 8px 12px;
                    font-size: 12px;
                  }
                </style>
                """,
            )
            self._send(body)
            return

        if path == "/heavy-canvas":
            body = _html_page(
                "Orbit Heavy Canvas Fixture",
                """
                <canvas id="perf-canvas"></canvas>
                <script>
                  (function () {
                    const canvas = document.getElementById('perf-canvas');
                    const ctx = canvas.getContext('2d');
                    let seed = 1337;
                    function nextRand() {
                      seed = (seed * 1664525 + 1013904223) >>> 0;
                      return seed / 4294967296;
                    }
                    const particles = Array.from({ length: 180 }, (_, i) => ({
                      x: nextRand(),
                      y: nextRand(),
                      vx: (nextRand() - 0.5) * 0.004,
                      vy: (nextRand() - 0.5) * 0.004,
                      r: 2 + (i % 5),
                      hue: (i * 19) % 360,
                    }));
                    function resize() {
                      const dpr = Math.min(window.devicePixelRatio || 1, 2);
                      canvas.width = Math.max(1, Math.floor(window.innerWidth * dpr));
                      canvas.height = Math.max(1, Math.floor(window.innerHeight * dpr));
                    }
                    resize();
                    window.addEventListener('resize', resize);
                    let frame = 0;
                    function draw() {
                      frame += 1;
                      const w = canvas.width;
                      const h = canvas.height;
                      ctx.fillStyle = '#090d16';
                      ctx.fillRect(0, 0, w, h);
                      ctx.strokeStyle = 'rgba(56, 189, 248, 0.14)';
                      ctx.lineWidth = 1;
                      const step = 48;
                      const offset = frame % step;
                      ctx.beginPath();
                      for (let x = offset; x < w; x += step) {
                        ctx.moveTo(x, 0);
                        ctx.lineTo(x, h);
                      }
                      for (let y = offset; y < h; y += step) {
                        ctx.moveTo(0, y);
                        ctx.lineTo(w, y);
                      }
                      ctx.stroke();
                      for (let i = 0; i < particles.length; i++) {
                        const p = particles[i];
                        p.x = (p.x + p.vx + 1) % 1;
                        p.y = (p.y + p.vy + 1) % 1;
                        ctx.fillStyle = `hsl(${p.hue}, 80%, 60%)`;
                        ctx.beginPath();
                        ctx.arc(p.x * w, p.y * h, p.r, 0, Math.PI * 2);
                        ctx.fill();
                      }
                      requestAnimationFrame(draw);
                    }
                    requestAnimationFrame(draw);
                  })();
                </script>
                """,
                extra_head="""
                <style>
                  html, body { margin: 0; padding: 0; overflow: hidden; background: #090d16; }
                  #perf-canvas { display: block; width: 100vw; height: 100vh; }
                </style>
                """,
            )
            self._send(body)
            return

        if path == "/heavy-media-sim":
            tiles = "\n".join(
                f'<div class="sim-tile" style="animation-delay:-{(idx % 20) * 50}ms;'
                f'background:hsl({(idx * 23) % 360},75%,50%);"></div>'
                for idx in range(144)
            )
            body = _html_page(
                "Orbit Heavy Media Sim Fixture",
                f"""
                <div id="sim-status">step=0</div>
                <div id="sim-grid">{tiles}</div>
                <script>
                  (function () {{
                    let step = 0;
                    let acc = 1;
                    const status = document.getElementById('sim-status');
                    setInterval(() => {{
                      step += 1;
                      for (let i = 0; i < 400; i++) {{
                        acc = (acc * 1103515245 + 12345 + i) & 0x7fffffff;
                      }}
                      status.textContent = `step=${{step}} checksum=${{acc}}`;
                    }}, 50);
                  }})();
                </script>
                """,
                extra_head="""
                <style>
                  body { margin: 0; background: #111827; color: #f8fafc; overflow: hidden; }
                  #sim-status { padding: 8px 12px; font-family: monospace; font-size: 12px; }
                  #sim-grid {
                    display: grid;
                    grid-template-columns: repeat(12, 1fr);
                    gap: 8px;
                    padding: 12px;
                  }
                  .sim-tile {
                    height: 52px;
                    border-radius: 6px;
                    will-change: transform, opacity;
                    animation: orbitPulse 900ms ease-in-out infinite alternate;
                  }
                  @keyframes orbitPulse {
                    0% { transform: translate3d(0, 0, 0) scale(0.92) rotate(-2deg); opacity: 0.35; }
                    100% { transform: translate3d(6px, -4px, 0) scale(1.06) rotate(2deg); opacity: 1.0; }
                  }
                </style>
                """,
            )
            self._send(body)
            return

        if path == "/agent-structure":
            body = _html_page(
                "Orbit Agent Structure Fixture",
                """
                <h1>Studio Booking</h1>
                <form id="booking-form" novalidate>
                  <div>
                    <label for="booking-email">Email</label>
                    <input id="booking-email" name="email" type="email" required placeholder="name@example.com">
                  </div>
                  <div>
                    <label for="booking-phone">Phone</label>
                    <input id="booking-phone" name="phone" type="tel" pattern="^\\+[0-9]{10,15}$" placeholder="+15551234567">
                  </div>
                  <div>
                    <button id="load-slots" type="button">Load slots</button>
                  </div>
                  <div id="slots" role="group" aria-label="Available time slots"></div>
                  <p id="form-error" role="alert"></p>
                  <p id="form-status" role="status"></p>
                  <button id="confirm-booking" type="submit" disabled>Confirm booking</button>
                </form>

                <h2>Inventory</h2>
                <table id="inventory-table">
                  <thead>
                    <tr><th>SKU</th><th>Name</th><th>Stock</th></tr>
                  </thead>
                  <tbody>
                    <tr><td>KB-01</td><td>Keyboard</td><td>12</td></tr>
                    <tr><td>MS-02</td><td>Mouse</td><td>8</td></tr>
                    <tr><td>MN-03</td><td>Monitor</td><td>4</td></tr>
                  </tbody>
                </table>
                <nav aria-label="Pagination">
                  <span aria-current="page">1</span>
                  <a rel="next" href="/agent-structure?page=2">Next</a>
                </nav>

                <script>
                  let selectedSlot = "";
                  const slotsEl = document.getElementById("slots");
                  const statusEl = document.getElementById("form-status");
                  const errorEl = document.getElementById("form-error");
                  const confirmBtn = document.getElementById("confirm-booking");
                  const phoneEl = document.getElementById("booking-phone");
                  const phonePattern = /^\\+[0-9]{10,15}$/;

                  document.getElementById("load-slots").addEventListener("click", () => {
                    slotsEl.innerHTML = "";
                    for (const slot of ["09:00", "14:00"]) {
                      const btn = document.createElement("button");
                      btn.type = "button";
                      btn.className = "slot-btn";
                      btn.textContent = slot;
                      btn.setAttribute("aria-pressed", "false");
                      btn.addEventListener("click", () => {
                        selectedSlot = slot;
                        for (const other of slotsEl.querySelectorAll("button")) {
                          other.setAttribute("aria-pressed", other === btn ? "true" : "false");
                        }
                        confirmBtn.disabled = false;
                        statusEl.textContent = `Selected slot ${slot}`;
                      });
                      slotsEl.appendChild(btn);
                    }
                    statusEl.textContent = "2 slots loaded";
                  });

                  document.getElementById("booking-form").addEventListener("submit", (event) => {
                    event.preventDefault();
                    const phone = phoneEl.value.trim();
                    if (!phonePattern.test(phone)) {
                      const msg = "Phone must start with + and 10-15 digits";
                      phoneEl.setAttribute("aria-invalid", "true");
                      phoneEl.setCustomValidity(msg);
                      errorEl.textContent = msg;
                      statusEl.textContent = "";
                      return;
                    }
                    phoneEl.removeAttribute("aria-invalid");
                    phoneEl.setCustomValidity("");
                    errorEl.textContent = "";
                    statusEl.textContent = `Booking confirmed for ${selectedSlot || "09:00"}`;
                  });
                </script>
                """,
                extra_head="""
                <script type="application/ld+json">
                {
                  "@context": "https://schema.org",
                  "@type": "ItemList",
                  "name": "Studio Inventory",
                  "itemListElement": [
                    { "@type": "Product", "sku": "KB-01", "name": "Keyboard" },
                    { "@type": "Product", "sku": "MS-02", "name": "Mouse" },
                    { "@type": "Product", "sku": "MN-03", "name": "Monitor" }
                  ]
                }
                </script>
                """,
            )
            self._send(body)
            return

        self._send(b"Not Found", content_type=TEXT_CONTENT_TYPE, status=404)

    def do_POST(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlsplit(self.path)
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
                t = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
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


if __name__ == "__main__":
    with FixtureServer() as srv:
        print(f"Primary:      {srv.url('/basic')}")
        print(f"Cross-origin: {srv.cross_origin_url('/oopif-inner')}")
        try:
            threading.Event().wait()
        except KeyboardInterrupt:
            pass

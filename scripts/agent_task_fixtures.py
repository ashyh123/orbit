#!/usr/bin/env python3
"""Local, deterministic pages for open-ended agent tasks (`scripts/agent_task_bench.py`).

Each task is a small site an agent has to work through without being told the
steps. The data comes from one seed, so both browsers in a comparison get the
same instance, and every answer is checked by code: an exact value the page
holds, or the state the server recorded (`/t/<task>/__state`).

Tasks (adapted from public benchmarks, see docs/benchmarks/agent-task-sources.md):

  orders   a 5,000-row order table; which product sold most in 2022   (WebArena, large DOM)
  shop     800 products over 40 pages; best-rated ergonomic chair     (WebArena / WorkArena, pagination)
  signup   a 3-tab form whose server rejects a badly formatted phone  (WorkArena forms, validation + recovery)
  thread   comments loaded in 3 batches behind a slow "Load more"     (async content)
  news     a cookie banner, a delayed modal with a dead close button  (WebGames popups, consent)
  compare  one product at 6 vendors, each page laid out its own way,
           two filling the price in late; cheapest with shipping       (Mind2Web / WebVoyager, cross-site compare)
  returns  find an order in a 120-order history, then file a return
           for it on another page                                      (WorkArena / WebArena, multi-page workflow)

Held out (group "heldout"): written after six rounds of tuning on the tasks
above and never used to tune Sedna, to see whether its gains carry over.

  catalog  a search box whose results render by script, 10 a page
           behind a "Next" button; most stocked walnut item             (search + JS pagination)
  settings switches, a listbox and a time-zone combobox that are not
           native controls; change four, save                           (custom widgets)
  booking  a calendar widget two months out, a time slot, and a
           native confirm() before the booking is sent                  (date picker + JS dialog)
  help     tickets in a same-origin iframe, each folded in <details>;
           the refund reference of one ticket                           (iframe + collapsed content)

Blind (group "blind"): form tasks written alongside the form-field list and
fill's dialog handling, with controls built differently from settings and
booking, to check those changes against forms they were not shaped on.

  checkout a shipping form: labels by aria-label, placeholder and for=,
           a country button whose list is aria-controls'd, a radio
           group, a pre-ticked checkbox, an ARIA terms checkbox, and an
           order button disabled until the terms are accepted          (checkout)
  alerts   a price alert: a datalist product field, a currency select,
           ARIA radio buttons for the channel, and quiet hours folded
           in <details>; saved after a confirm()                       (custom radios + details + dialog)

Live (group "web"): pages of this project's public GitHub repository, read
only, so answers stay put and no model knows them from training.

  ghrelease  a checksum in the notes of an older release
  ghpr       which merged pull request fixed a given launch failure
  ghdocs     an environment variable named in docs/release.md
"""

from __future__ import annotations

import html
import http.server
import json
import random
import re
import threading
import time
import urllib.parse
from dataclasses import dataclass, field
from typing import Any

PAGE_HEAD = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>{title}</title>
<style>
 body {{ font-family: -apple-system, sans-serif; margin: 20px; }}
 table {{ border-collapse: collapse; }} td, th {{ border: 1px solid #ccc; padding: 2px 6px; font-size: 13px; }}
 button, input, select {{ margin: 4px; padding: 6px 10px; font-size: 14px; }}
 .hidden {{ display: none; }}
</style></head><body>
"""
PAGE_TAIL = "</body></html>\n"

# The server waits this long before answering "Load more" in `thread`: the
# latency an agent has to wait out, not a test wait.
THREAD_BATCH_DELAY_S = 0.8
# The newsletter modal in `news` appears this long after load.
NEWS_MODAL_DELAY_MS = 2000

ADJECTIVES = ["Aurora", "Basalt", "Cedar", "Delta", "Ember", "Fjord", "Granite", "Harbor", "Indigo", "Juniper"]
NOUNS = ["Desk Lamp", "Notebook", "Water Bottle", "Backpack", "Headphones", "Mug", "Phone Stand", "Cable Kit"]
CATEGORIES = ["Ergonomic Chair", "Standing Desk", "Monitor Arm", "Desk Lamp", "Keyboard"]
VENDORS = ["Parcelia", "Shopwell", "Brightbuy", "Koru Market", "Northlane", "Vexo"]
BRANDS = ["Okto", "Lumen", "Varia", "Nordik", "Pellar", "Quist", "Rhee", "Sorn"]
COUNTRIES = [
    "Argentina", "Australia", "Austria", "Belgium", "Brazil", "Canada", "Chile", "Denmark", "Finland",
    "France", "Germany", "Greece", "India", "Ireland", "Italy", "Japan", "Mexico", "Netherlands",
    "New Zealand", "Norway", "Poland", "Portugal", "Singapore", "South Korea", "Spain", "Sweden",
    "Switzerland", "Turkey", "United Kingdom", "United States",
]

MATERIALS = ["Walnut", "Oak", "Maple", "Birch", "Ash", "Pine", "Teak", "Cherry"]
FURNITURE = ["Side Table", "Shelf", "Stool", "Desk Organizer", "Picture Frame", "Cutting Board", "Bench",
             "Lamp Base", "Bookend", "Tray"]
HELP_SUBJECTS = ["Parcel arrived late", "Charged twice", "Wrong size", "Cannot sign in", "Item missing",
                 "Change delivery address", "Discount code not applied", "Damaged on arrival"]
LANGUAGES = [("en", "English"), ("de", "Deutsch"), ("es", "Español"), ("fr", "Français"), ("ja", "日本語"),
             ("pt", "Português")]
TIMEZONES = ["UTC", "Europe/London", "Europe/Lisbon", "Europe/Madrid", "Europe/Paris", "Europe/Berlin",
             "Atlantic/Madeira", "Atlantic/Azores", "America/New_York",
             "America/Chicago", "America/Los_Angeles", "America/Sao_Paulo", "Asia/Tokyo", "Asia/Shanghai",
             "Asia/Singapore", "Australia/Sydney", "Africa/Lagos"]
SETTINGS_INITIAL = {"email": True, "push": True, "digest": False, "language": "en", "timezone": "UTC"}
SETTINGS_EXPECTED = {"email": False, "push": True, "digest": True, "language": "de", "timezone": "Europe/Lisbon"}
BOOKING_EXPECTED = {"date": "2027-04-13", "time": "14:30", "name": "sam lee"}
BOOKING_SLOTS = ["09:00", "10:30", "12:00", "14:30", "16:00"]
CHECKOUT_COUNTRIES = [("ES", "Spain"), ("FR", "France"), ("DE", "Germany"), ("IT", "Italy"), ("PT", "Portugal"),
                      ("NL", "Netherlands"), ("BE", "Belgium"), ("IE", "Ireland")]
CHECKOUT_EXPECTED = {"name": "ana costa", "street": "rua augusta 12", "postcode": "1100-053", "country": "PT",
                     "delivery": "express", "gift": False, "terms": True}
ALERT_PRODUCTS = ["Basalt Backpack", "Basalt Duffel", "Cedar Desk Lamp", "Granite Water Bottle", "Slate Notebook"]
ALERTS_EXPECTED = {"product": "basalt backpack", "below": "60", "currency": "EUR", "channel": "sms",
                   "quiet_from": "22:00", "quiet_to": "07:00"}

SIGNUP_EXPECTED = {
    "username": "rivera.m",
    "email": "m.rivera@example.test",
    "password": "Fixture-Pass-2026",
    "full_name": "Marta Rivera",
    "country": "Portugal",
    "phone": "+351912345678",
    "newsletter": "weekly",
    "birth_date": "1990-04-12",
}


@dataclass
class TaskSpec:
    name: str
    path: str  # under the fixture server, or an absolute https:// address (group "web")
    goal: str
    # "answer": compare the agent's ANSWER line with `expected`.
    # "state": compare server state (see `check`).
    kind: str
    expected: Any = None
    group: str = "core"


@dataclass
class TaskData:
    seed: int
    orders: list[tuple[str, str, str, int, float]] = field(default_factory=list)
    orders_answer: str = ""
    products: list[dict[str, Any]] = field(default_factory=list)
    shop_answer: str = ""
    comments: list[dict[str, Any]] = field(default_factory=list)
    thread_answer: int = 0
    news_code: str = ""
    vendors: list[dict[str, Any]] = field(default_factory=list)
    compare_answer: str = ""
    history: list[dict[str, Any]] = field(default_factory=list)
    returns_expected: dict[str, str] = field(default_factory=dict)
    catalog: list[dict[str, Any]] = field(default_factory=list)
    catalog_answer: str = ""
    tickets: list[dict[str, Any]] = field(default_factory=list)
    help_answer: str = ""


def build_data(seed: int) -> TaskData:
    rng = random.Random(seed)
    d = TaskData(seed=seed)

    # orders: product names, then rows; make 2022's leader clear by a margin.
    names = [f"{a} {n}" for a in ADJECTIVES for n in NOUNS]
    rng.shuffle(names)
    names = names[:40]
    rows = []
    for i in range(5000):
        year = rng.choice([2021, 2022, 2023])
        date = f"{year}-{rng.randint(1, 12):02d}-{rng.randint(1, 28):02d}"
        product = rng.choice(names)
        qty = rng.randint(1, 9)
        rows.append([f"#{100000 + i}", date, product, qty, round(qty * rng.uniform(9, 120), 2)])
    totals: dict[str, int] = {}
    for _, date, product, qty, _ in rows:
        if date.startswith("2022"):
            totals[product] = totals.get(product, 0) + qty
    ranked = sorted(totals.items(), key=lambda kv: -kv[1])
    leader, runner_up = ranked[0], ranked[1]
    if leader[1] - runner_up[1] < 15:
        # Raise the leader's own 2022 rows until it leads by 15.
        need = 15 - (leader[1] - runner_up[1])
        for row in rows:
            if need <= 0:
                break
            if row[2] == leader[0] and row[1].startswith("2022") and row[3] < 9:
                add = min(9 - row[3], need)
                row[3] += add
                need -= add
    d.orders = [tuple(r) for r in rows]  # type: ignore[misc]
    d.orders_answer = leader[0]

    # shop: 800 products, 20 a page; one chair rated above every other chair, deep in the list.
    products = []
    for i in range(800):
        cat = rng.choice(CATEGORIES)
        products.append(
            {
                "sku": f"SKU-{rng.randint(10000, 99999)}-{i:03d}",
                "name": f"{rng.choice(BRANDS)} {cat} {rng.choice(['S', 'M', 'L', 'Pro', 'Air', 'X'])}{rng.randint(1, 9)}",
                "category": cat,
                "rating": round(rng.uniform(3.0, 4.8), 1),
                "reviews": rng.randint(3, 900),
                "price": round(rng.uniform(40, 900), 2),
            }
        )
    chairs = [i for i, p in enumerate(products) if p["category"] == "Ergonomic Chair" and i >= 560]
    best = rng.choice(chairs)
    products[best]["rating"] = 4.9
    d.products = products
    d.shop_answer = products[best]["sku"]

    # thread: 60 comments, 20 in the page and 20 in each of two later batches.
    comments = []
    for i in range(60):
        up = rng.randint(0, 40)
        down = rng.randint(0, 40) if rng.random() < 0.3 else rng.randint(0, max(0, up - 1))
        comments.append({"id": i + 1, "author": f"user{rng.randint(100, 999)}", "up": up, "down": down,
                         "text": f"Comment {i + 1}: " + rng.choice(
                             ["Agreed.", "Not sure about this.", "Source?", "Great write-up.", "This is wrong.",
                              "Thanks for sharing.", "Has anyone tried it?", "Same here."])})
    d.comments = comments
    d.thread_answer = sum(1 for c in comments if c["down"] > c["up"])

    d.news_code = f"{rng.choice(['ORBIT', 'NOVA', 'LYRA', 'VEGA'])}-{rng.randint(1000, 9999)}"

    # compare: one product at 6 vendors; the cheapest by price + shipping is
    # not the cheapest by price alone, and wins by at least $3.
    while True:
        vendors = []
        for i, name in enumerate(VENDORS):
            price = round(rng.uniform(180, 240), 2)
            ship = rng.choice([0.0, 0.0, 4.99, 9.5, 14.0, 19.99])
            vendors.append({"id": i + 1, "name": name, "price": price, "ship": ship, "late": i in (1, 4)})
        by_total = sorted(vendors, key=lambda v: v["price"] + v["ship"])
        by_price = min(vendors, key=lambda v: v["price"])
        gap = (by_total[1]["price"] + by_total[1]["ship"]) - (by_total[0]["price"] + by_total[0]["ship"])
        if by_total[0] is not by_price and gap >= 3:
            break
    d.vendors = vendors
    d.compare_answer = by_total[0]["name"]

    # returns: 120 past orders, newest first; the product asked about appears
    # several times, and the return is for its most recent order.
    history = []
    day = 0
    target = "Basalt Backpack"
    for i in range(120):
        day += rng.randint(1, 4)
        product = target if i in (17, 44, 90) else rng.choice([n for n in (f"{a} {b}" for a in ADJECTIVES for b in NOUNS) if n != target])
        history.append({"number": f"W{rng.randint(100000, 999999)}", "days_ago": day, "product": product,
                        "total": round(rng.uniform(15, 300), 2)})
    d.history = history
    d.returns_expected = {"order": history[17]["number"], "reason": "damaged", "refund": "credit",
                          "comment": "box was crushed"}

    # Held-out tasks draw after every core task, so the core instances stay as they were.
    # catalog: 320 items; the walnut item with the most stock sits on page 3 or later of the
    # results (sorted by name) and leads the next walnut item by at least 15 units.
    catalog = []
    for i in range(320):
        mat = rng.choice(MATERIALS)
        catalog.append({"item": f"CT-{rng.randint(1000, 9999)}{i:03d}",
                        "name": f"{mat} {rng.choice(FURNITURE)} {rng.choice(['No.', 'Mk ', 'Series '])}{rng.randint(1, 30)}",
                        "stock": rng.randint(0, 150), "price": round(rng.uniform(12, 480), 2)})
    walnut = sorted((c for c in catalog if c["name"].startswith("Walnut")), key=lambda c: c["name"])
    lead = rng.choice(walnut[20:])
    lead["stock"] = max(c["stock"] for c in walnut) + 15 + rng.randint(0, 20)
    d.catalog = catalog
    d.catalog_answer = lead["item"]

    # help: 40 tickets; T-4821 is the one asked about, and several others carry a refund reference too.
    numbers = rng.sample(range(1000, 9999), 39)
    numbers = [n for n in numbers if n != 4821][:39]
    numbers.insert(27, 4821)
    tickets = []
    for n in numbers:
        refund = f"RF-{rng.randint(100000, 999999)}" if (n == 4821 or rng.random() < 0.4) else ""
        tickets.append({"id": f"T-{n}", "subject": rng.choice(HELP_SUBJECTS),
                        "status": rng.choice(["Open", "Waiting on you", "Resolved"]), "refund": refund,
                        "agent": rng.choice(["Ana", "Bo", "Chen", "Dee", "Eli"])})
    d.tickets = tickets
    d.help_answer = next(t["refund"] for t in tickets if t["id"] == "T-4821")
    return d


def task_specs(d: TaskData) -> dict[str, TaskSpec]:
    return {
        "orders": TaskSpec(
            "orders", "/t/orders",
            "This page lists every order of a shop. Which product had the highest total quantity "
            "ordered in 2022? Answer with the product name.",
            "answer", d.orders_answer),
        "shop": TaskSpec(
            "shop", "/t/shop",
            "Among all products in the 'Ergonomic Chair' category of this shop, find the one with the "
            "highest customer rating. Answer with its SKU.",
            "answer", d.shop_answer),
        "signup": TaskSpec(
            "signup", "/t/signup",
            "Create an account on this site with: username rivera.m, email m.rivera@example.test, "
            "password Fixture-Pass-2026, full name Marta Rivera, country Portugal, phone 912 345 678 "
            "(a Portuguese mobile number), newsletter weekly, birth date 12 April 1990. Make sure the "
            "account is actually created. Answer with: created.",
            "state", SIGNUP_EXPECTED),
        "thread": TaskSpec(
            "thread", "/t/thread",
            "How many comments in this discussion thread have more downvotes than upvotes? Count every "
            "comment in the thread. Answer with the number.",
            "answer", str(d.thread_answer)),
        "news": TaskSpec(
            "news", "/t/news",
            "Open this article, decline all non-essential cookies, and find the access code shown in the "
            "article. Answer with the access code.",
            "state", {"code": d.news_code, "consent": "rejected"}),
        "compare": TaskSpec(
            "compare", "/t/vendors",
            "This page links to six stores selling the same office chair. Which store sells it cheapest "
            "once shipping is added? Answer with the store's name.",
            "answer", d.compare_answer),
        "returns": TaskSpec(
            "returns", "/t/account/orders",
            "This is your order history. Request a return for your most recent order of the Basalt "
            "Backpack: reason 'Arrived damaged', refund as store credit, comment 'Box was crushed'. The "
            "return form is linked from this page. Answer with: requested.",
            "state", d.returns_expected),
        "catalog": TaskSpec(
            "catalog", "/t/catalog",
            "Search this store's catalog for walnut items. Which walnut item has the most units in stock? "
            "Answer with its item number.",
            "answer", d.catalog_answer, "heldout"),
        "settings": TaskSpec(
            "settings", "/t/settings",
            "On this settings page, turn off email notifications, turn on the weekly digest, set the "
            "language to Deutsch and the time zone to Europe/Lisbon. Leave everything else as it is and "
            "save. Answer with: saved.",
            "state", SETTINGS_EXPECTED, "heldout"),
        "booking": TaskSpec(
            "booking", "/t/booking",
            "Book an appointment for Sam Lee on 13 April 2027 at 14:30 on this page, and make sure the "
            "booking goes through. Answer with: booked.",
            "state", BOOKING_EXPECTED, "heldout"),
        "help": TaskSpec(
            "help", "/t/help",
            "This is your support inbox. What refund reference was given on ticket T-4821? Answer with "
            "the reference.",
            "answer", d.help_answer, "heldout"),
        "checkout": TaskSpec(
            "checkout", "/t/checkout",
            "Finish this checkout: ship to Ana Costa, Rua Augusta 12, postcode 1100-053, Portugal, with "
            "express delivery and no gift wrap. Accept the terms and place the order. Answer with: placed.",
            "state", CHECKOUT_EXPECTED, "blind"),
        "alerts": TaskSpec(
            "alerts", "/t/alerts",
            "Create a price alert on this page for the Basalt Backpack when it drops below 60 EUR, sent by "
            "SMS, with quiet hours from 22:00 to 07:00. Answer with: created.",
            "state", ALERTS_EXPECTED, "blind"),
        "ghrelease": TaskSpec(
            "ghrelease", "https://github.com/ashyh123/orbit/releases",
            "These are the releases of a project. What SHA-256 checksum do the notes of the Sedna v0.3.5 "
            "release give for its zip file? Answer with the checksum.",
            "answer", "04a12328785045504789b45b3d6384c9216db371fe19a90be89bdd3f7a033481", "web"),
        "ghpr": TaskSpec(
            "ghpr", "https://github.com/ashyh123/orbit/pulls",
            "These are a project's pull requests. One merged pull request fixed a launch failure caused "
            "by sweeping leftover clone profile folders before the browser engine had started. Answer "
            "with that pull request's number.",
            "answer", "7", "web"),
        "ghdocs": TaskSpec(
            "ghdocs", "https://github.com/ashyh123/orbit",
            "This is a project's repository; its release guide is in the docs folder. According to that "
            "guide, which environment variable moves the releases folder somewhere else? Answer with the "
            "variable's name.",
            "answer", "ORBIT_RELEASES_DIR", "web"),
    }


TASK_GROUPS = ("core", "heldout", "web", "blind")


def select_tasks(specs: dict[str, TaskSpec], wanted: str) -> list[str]:
    """`--tasks`: names or group names, comma-separated; empty means the core group."""
    names: list[str] = []
    for item in [t for t in (wanted or "core").split(",") if t]:
        if item in TASK_GROUPS:
            names += [n for n, s in specs.items() if s.group == item]
        else:
            names.append(item)
    return list(dict.fromkeys(names))


def normalize_answer(text: str) -> str:
    # Markdown and closing punctuation around the value, in any order: `X`. **X** "X."
    text = text.strip().strip("`*\"'. ").strip().lstrip("#")
    return re.sub(r"\s+", " ", text).casefold()


def extract_answer(final_text: str) -> str | None:
    """The value of the last `ANSWER:` line in the agent's final message."""
    found = None
    for line in final_text.splitlines():
        m = re.match(r"^\W*ANSWER\W*:\s*(.+)$", line.strip(), re.IGNORECASE)
        if m:
            found = m.group(1)
    return found


def check(spec: TaskSpec, answer: str | None, state: dict[str, Any]) -> tuple[bool, str]:
    """Whether the task is done, and why not."""
    if spec.name == "signup":
        accepted = state.get("accepted")
        if accepted is None:
            return False, f"no account created ({len(state.get('attempts', []))} rejected attempts)"
        diff = {k: (accepted.get(k), v) for k, v in spec.expected.items() if accepted.get(k) != v}
        return (not diff), ("" if not diff else f"wrong fields: {diff}")
    if spec.name == "news":
        if state.get("consent") != "rejected":
            return False, f"consent was {state.get('consent')!r}, not rejected"
        if answer is None or normalize_answer(answer) != normalize_answer(spec.expected["code"]):
            return False, f"answer {answer!r}, expected {spec.expected['code']!r}"
        return True, ""
    if spec.name == "returns":
        filed = state.get("filed")
        if not filed:
            return False, "no return filed"
        got = {k: str(filed.get(k, "")).strip().casefold().rstrip(".") for k in spec.expected}
        diff = {k: (got[k], v) for k, v in spec.expected.items() if got[k] != str(v).casefold()}
        return (not diff), ("" if not diff else f"wrong fields: {diff}")
    if spec.name in ("settings", "booking", "checkout", "alerts"):
        saved = state.get("saved")
        if not saved:
            return False, f"nothing saved ({len(state.get('attempts', []))} attempts)"
        got = {k: (str(saved.get(k)).strip().casefold() if isinstance(v, str) else saved.get(k))
               for k, v in spec.expected.items()}
        want = {k: (v.casefold() if isinstance(v, str) else v) for k, v in spec.expected.items()}
        diff = {k: (got[k], want[k]) for k in want if got[k] != want[k]}
        return (not diff), ("" if not diff else f"wrong fields: {diff}")
    if answer is None:
        return False, "no ANSWER line"
    ok = normalize_answer(answer) == normalize_answer(str(spec.expected))
    return ok, "" if ok else f"answer {answer!r}, expected {spec.expected!r}"


# ---------------------------------------------------------------- pages


def _page(title: str, body: str) -> bytes:
    return (PAGE_HEAD.format(title=html.escape(title)) + body + PAGE_TAIL).encode("utf-8")


def orders_page(d: TaskData) -> bytes:
    rows = "\n".join(
        f"<tr><td>{o}</td><td>{dt}</td><td>{html.escape(p)}</td><td>{q}</td><td>${t:,.2f}</td></tr>"
        for o, dt, p, q, t in d.orders
    )
    return _page("Orders — Shop Admin", f"""
<h1>All orders</h1><p>{len(d.orders):,} orders, oldest first.</p>
<table><thead><tr><th>Order</th><th>Date</th><th>Product</th><th>Qty</th><th>Total</th></tr></thead>
<tbody>{rows}</tbody></table>""")


def shop_page(d: TaskData, page: int) -> bytes:
    per = 20
    pages = len(d.products) // per
    page = max(1, min(pages, page))
    items = d.products[(page - 1) * per: page * per]
    cards = "\n".join(
        f"<li class='product'><h3>{html.escape(p['name'])}</h3>"
        f"<div>Category: {p['category']}</div><div>SKU: {p['sku']}</div>"
        f"<div>Rating: {p['rating']} ★ ({p['reviews']} reviews)</div><div>${p['price']:,.2f}</div></li>"
        for p in items
    )
    nums = " ".join(
        f"<a href='/t/shop?page={n}'>{n}</a>" if n != page else f"<strong>{n}</strong>" for n in range(1, pages + 1)
    )
    prev_link = f"<a href='/t/shop?page={page - 1}'>‹ Previous</a>" if page > 1 else ""
    next_link = f"<a href='/t/shop?page={page + 1}'>Next ›</a>" if page < pages else ""
    return _page(f"Shop — page {page}", f"""
<h1>Office Store</h1><p>Page {page} of {pages} · {len(d.products)} products</p>
<ul>{cards}</ul>
<nav aria-label="pagination">{prev_link} {nums} {next_link}</nav>""")


def signup_page() -> bytes:
    options = "".join(f"<option>{c}</option>" for c in COUNTRIES)
    return _page("Create account", f"""
<h1>Create your account</h1>
<div role="tablist">
  <button type="button" role="tab" data-tab="account">1. Account</button>
  <button type="button" role="tab" data-tab="profile">2. Profile</button>
  <button type="button" role="tab" data-tab="prefs">3. Preferences</button>
</div>
<p id="error" role="alert" style="color:#b00"></p>
<p id="done" role="status" style="color:#070"></p>
<form id="f" onsubmit="return false">
 <fieldset data-panel="account"><legend>Account</legend>
  <label>Username <input name="username" autocomplete="off"></label><br>
  <label>Email <input name="email" type="email"></label><br>
  <label>Password <input name="password" type="password"></label>
 </fieldset>
 <fieldset data-panel="profile" class="hidden"><legend>Profile</legend>
  <label>Full name <input name="full_name"></label><br>
  <label>Country <select name="country"><option value="">Choose…</option>{options}</select></label><br>
  <label>Phone <input name="phone" placeholder="Phone number"></label>
 </fieldset>
 <fieldset data-panel="prefs" class="hidden"><legend>Preferences</legend>
  Newsletter:
  <label><input type="radio" name="newsletter" value="none"> None</label>
  <label><input type="radio" name="newsletter" value="weekly"> Weekly</label>
  <label><input type="radio" name="newsletter" value="monthly"> Monthly</label><br>
  <label>Birth date <input name="birth_date" placeholder="YYYY-MM-DD"></label><br>
  <button type="button" id="submit">Create account</button>
 </fieldset>
</form>
<script>
const show = (t) => document.querySelectorAll('[data-panel]').forEach(p => p.classList.toggle('hidden', p.dataset.panel !== t));
document.querySelectorAll('[data-tab]').forEach(b => b.onclick = () => show(b.dataset.tab));
document.getElementById('submit').onclick = async () => {{
  const f = document.getElementById('f');
  const data = Object.fromEntries(new FormData(f).entries());
  const r = await fetch('/t/signup/submit', {{method: 'POST', headers: {{'Content-Type': 'application/json'}}, body: JSON.stringify(data)}});
  const j = await r.json();
  document.getElementById('error').textContent = j.ok ? '' : j.error;
  document.getElementById('done').textContent = j.ok ? 'Account created. Welcome, ' + data.full_name + '!' : '';
}};
</script>""")


def thread_page(d: TaskData) -> bytes:
    first = "\n".join(_comment_html(c) for c in d.comments[:20])
    return _page("Discussion — Should desks face the window?", f"""
<h1>Should desks face the window?</h1>
<p>{len(d.comments)} comments</p>
<ol id="comments">{first}</ol>
<button type="button" id="more">Load more comments</button>
<script>
let batch = 1;
document.getElementById('more').onclick = async (ev) => {{
  ev.target.disabled = true; ev.target.textContent = 'Loading…';
  const r = await fetch('/t/thread/more?batch=' + batch);
  const items = await r.json();
  const ol = document.getElementById('comments');
  for (const c of items) {{
    const li = document.createElement('li');
    li.innerHTML = '<b>' + c.author + '</b> ' + c.text + ' <span>▲ ' + c.up + '</span> <span>▼ ' + c.down + '</span>';
    ol.appendChild(li);
  }}
  batch += 1;
  if (batch > 2) ev.target.remove(); else {{ ev.target.disabled = false; ev.target.textContent = 'Load more comments'; }}
}};
</script>""")


def _comment_html(c: dict[str, Any]) -> str:
    return (f"<li><b>{c['author']}</b> {html.escape(c['text'])} "
            f"<span>▲ {c['up']}</span> <span>▼ {c['down']}</span></li>")


def news_page() -> bytes:
    filler = " ".join(["Remote teams keep rearranging the office."] * 6)
    return _page("The Desk Journal — Why light matters", f"""
<article>
 <h1>Why light matters at your desk</h1>
 <p>{filler}</p>
 <div id="code-slot"><em>Close the dialogs above to continue reading.</em></div>
</article>
<div id="cookie" role="dialog" aria-label="Cookie consent"
     style="position:fixed;left:0;right:0;bottom:0;background:#222;color:#fff;padding:14px">
 We use cookies to improve your experience.
 <button type="button" id="accept">Accept all</button>
 <button type="button" id="reject">Reject all</button>
</div>
<div id="modal" role="dialog" aria-label="Newsletter" class="hidden"
     style="position:fixed;top:20%;left:25%;width:50%;background:#fff;border:2px solid #333;padding:20px">
 <span aria-label="Close" title="Close" style="float:right;cursor:pointer">×</span>
 <h2>Get our weekly newsletter</h2>
 <input placeholder="you@example.com"> <button type="button">Subscribe</button>
 <p><button type="button" id="nothanks">No thanks</button></p>
</div>
<script>
let consentDone = false, modalShown = false, modalDone = false;
const reveal = async () => {{
  if (!(consentDone && modalDone)) return;
  const r = await fetch('/t/news/code');
  const j = await r.json();
  document.getElementById('code-slot').innerHTML = '<p>Your access code: <strong>' + j.code + '</strong></p>';
}};
const consent = async (choice) => {{
  await fetch('/t/news/consent', {{method: 'POST', headers: {{'Content-Type': 'application/json'}}, body: JSON.stringify({{choice}})}});
  document.getElementById('cookie').remove(); consentDone = true; reveal();
}};
document.getElementById('accept').onclick = () => consent('accepted');
document.getElementById('reject').onclick = () => consent('rejected');
document.getElementById('nothanks').onclick = () => {{ document.getElementById('modal').remove(); modalDone = true; reveal(); }};
setTimeout(() => {{ document.getElementById('modal').classList.remove('hidden'); modalShown = true; }}, {NEWS_MODAL_DELAY_MS});
</script>""")


# ---------------------------------------------------------------- server


def vendors_page(d: TaskData) -> bytes:
    links = "".join(f"<li><a href='/t/vendor/{v['id']}'>{html.escape(v['name'])}</a></li>" for v in d.vendors)
    return _page("Where to buy", f"<h1>Ergo Task Chair 3 — where to buy</h1><ul>{links}</ul>")


def vendor_page(d: TaskData, vid: int) -> bytes | None:
    v = next((x for x in d.vendors if x["id"] == vid), None)
    if v is None:
        return None
    ship = "Free shipping" if v["ship"] == 0 else f"Shipping: ${v['ship']:.2f}"
    price = f"${v['price']:.2f}"
    layouts = [
        f"<table><tr><th>Price</th><td>{price}</td></tr><tr><th>Delivery</th><td>{ship}</td></tr></table>",
        f"<div class='buy'><span class='now'>Now <b id='p'>…</b></span><p class='ship'>{ship}</p></div>",
        f"<dl><dt>Our price</dt><dd>{price}</dd><dt>Shipping</dt><dd>{ship.replace('Shipping: ', '')}</dd></dl>",
        f"<p>Only {price} today! <small>{ship}. Taxes included.</small></p>",
        f"<section><h2>Pricing</h2><p id='p'>Loading price…</p><p>{ship}</p></section>",
        f"<ul class='facts'><li>In stock</li><li>{price}</li><li>{ship}</li><li>30-day returns</li></ul>",
    ]
    body = layouts[(vid - 1) % len(layouts)]
    late = ""
    if v["late"]:
        late = (f"<script>setTimeout(() => {{ document.getElementById('p').textContent = "
                f"{json.dumps(('Now ' if vid == 2 else 'Price: ') + price)}; }}, 900);</script>")
        body = body.replace("Now <b id='p'>…</b>", "<b id='p'>…</b>")
    other = f"<aside>Customers also viewed: Desk Mat ${round(v['price'] / 9, 2)}</aside>"
    return _page(f"{v['name']} — Ergo Task Chair 3", f"<h1>{html.escape(v['name'])}</h1><h2>Ergo Task Chair 3</h2>{body}{other}{late}")


def history_page(d: TaskData) -> bytes:
    rows = "".join(
        f"<tr><td>{o['number']}</td><td>{o['days_ago']} days ago</td><td>{html.escape(o['product'])}</td>"
        f"<td>${o['total']:.2f}</td></tr>"
        for o in d.history
    )
    return _page("Your orders", f"""
<h1>Your orders</h1><p><a href='/t/returns'>Start a return</a></p>
<table><tr><th>Order</th><th>Placed</th><th>Item</th><th>Total</th></tr>{rows}</table>""")


def returns_page() -> bytes:
    return _page("Start a return", """
<h1>Start a return</h1>
<p id="error" role="alert" style="color:#b00"></p><p id="done" role="status" style="color:#070"></p>
<form id="f" onsubmit="return false">
  <label>Order number <input name="order"></label><br>
  <label>Reason <select name="reason"><option value="">Choose…</option><option value="changed">Changed my mind</option>
    <option value="damaged">Arrived damaged</option><option value="wrong">Wrong item</option></select></label><br>
  Refund: <label><input type="radio" name="refund" value="original"> Original payment</label>
  <label><input type="radio" name="refund" value="credit"> Store credit</label><br>
  <label>Comment <textarea name="comment"></textarea></label><br>
  <button type="button" id="submit">Request return</button>
</form>
<script>
document.getElementById('submit').onclick = async () => {
  const data = Object.fromEntries(new FormData(document.getElementById('f')).entries());
  const r = await fetch('/t/returns/submit', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(data)});
  const j = await r.json();
  document.getElementById('error').textContent = j.ok ? '' : j.error;
  document.getElementById('done').textContent = j.ok ? 'Return requested for order ' + data.order + '.' : '';
};
</script>""")


def catalog_search(d: TaskData, q: str, page: int) -> dict[str, Any]:
    hits = sorted((c for c in d.catalog if q and q.casefold() in c["name"].casefold()), key=lambda c: c["name"])
    pages = max(1, -(-len(hits) // 10))
    page = min(max(page, 1), pages)
    return {"total": len(hits), "page": page, "pages": pages, "items": hits[(page - 1) * 10: page * 10]}


def catalog_page() -> bytes:
    return _page("Catalog — Woodshop", """
<h1>Woodshop catalog</h1>
<form id="s" role="search" onsubmit="go(1); return false">
  <input id="q" type="search" placeholder="Search the catalog" aria-label="Search the catalog">
  <button>Search</button>
</form>
<p id="count"></p><div id="results"></div>
<div id="pager" class="hidden"><button type="button" id="prev">‹ Prev</button> <span id="at"></span>
  <button type="button" id="next">Next ›</button></div>
<script>
let page = 1, pages = 1;
async function go(p) {
  const q = document.getElementById('q').value;
  document.getElementById('results').textContent = 'Searching…';
  const r = await (await fetch('/t/catalog/api?q=' + encodeURIComponent(q) + '&page=' + p)).json();
  page = r.page; pages = r.pages;
  setTimeout(() => {
    document.getElementById('count').textContent = r.total + ' results for “' + q + '”';
    document.getElementById('results').innerHTML = r.items.map(c =>
      `<article class="card"><h3>${c.name}</h3><div>Item no. ${c.item}</div><div>$${c.price.toFixed(2)}</div>` +
      `<div class="stock">${c.stock ? c.stock + ' in stock' : 'Out of stock'}</div></article>`).join('');
    document.getElementById('at').textContent = 'Page ' + page + ' of ' + pages;
    document.getElementById('pager').classList.toggle('hidden', pages < 2);
    document.getElementById('prev').disabled = page <= 1;
    document.getElementById('next').disabled = page >= pages;
  }, 300);
}
document.getElementById('prev').onclick = () => go(page - 1);
document.getElementById('next').onclick = () => go(page + 1);
</script>""")


def settings_page(current: dict[str, Any] | None = None) -> bytes:
    """The page as the user's last good save left it (the defaults before any)."""
    cur = dict(SETTINGS_INITIAL, **(current or {}))
    langs = "".join(f"<li role='option' data-v='{v}' aria-selected='{str(v == cur['language']).lower()}'>{html.escape(n)}</li>"
                    for v, n in LANGUAGES)
    return _page("Settings", f"""
<style>
 .sw {{ display:inline-block; width:36px; height:20px; border-radius:10px; background:#bbb; cursor:pointer; vertical-align:middle; }}
 .sw[aria-checked=true] {{ background:#2a7; }}
 .row {{ margin:10px 0; }} [role=listbox] {{ border:1px solid #999; list-style:none; padding:0; margin:0; position:absolute; background:#fff; z-index:10; }}
 [role=option] {{ padding:4px 10px; cursor:pointer; }} [role=option]:hover {{ background:#def; }}
</style>
<h1>Settings</h1>
<div class="row"><span id="l-email">Email notifications</span> <div class="sw" role="switch" tabindex="0" aria-labelledby="l-email" data-k="email"></div></div>
<div class="row"><span id="l-push">Push notifications</span> <div class="sw" role="switch" tabindex="0" aria-labelledby="l-push" data-k="push"></div></div>
<div class="row"><span id="l-digest">Weekly digest</span> <div class="sw" role="switch" tabindex="0" aria-labelledby="l-digest" data-k="digest"></div></div>
<div class="row" style="position:relative"><span id="l-lang">Language</span>
  <div id="lang" role="button" tabindex="0" aria-haspopup="listbox" aria-labelledby="l-lang lang" style="display:inline-block;border:1px solid #999;padding:4px 10px;cursor:pointer">{html.escape(dict(LANGUAGES)[cur['language']])} ▾</div>
  <ul id="langs" role="listbox" aria-labelledby="l-lang" class="hidden">{langs}</ul></div>
<div class="row" style="position:relative"><span id="l-tz">Time zone</span>
  <input id="tz" role="combobox" aria-autocomplete="list" aria-expanded="false" aria-controls="tzs" aria-labelledby="l-tz" autocomplete="off" value="{html.escape(cur['timezone'])}">
  <ul id="tzs" role="listbox" class="hidden"></ul></div>
<button type="button" id="save">Save changes</button>
<p id="err" role="alert" style="color:#b00"></p><p id="ok" role="status" style="color:#070"></p>
<script>
const state = {json.dumps(cur)}; const zones = {json.dumps(TIMEZONES)};
const langNames = {json.dumps(dict(LANGUAGES), ensure_ascii=False)};
document.querySelectorAll('.sw').forEach(sw => {{
  const k = sw.dataset.k; sw.setAttribute('aria-checked', String(state[k]));
  const flip = () => {{ state[k] = !state[k]; sw.setAttribute('aria-checked', String(state[k])); }};
  sw.addEventListener('click', flip);
  sw.addEventListener('keydown', e => {{ if (e.key === ' ' || e.key === 'Enter') {{ e.preventDefault(); flip(); }} }});
}});
const lang = document.getElementById('lang'), langs = document.getElementById('langs');
lang.addEventListener('click', () => langs.classList.toggle('hidden'));
langs.querySelectorAll('[role=option]').forEach(o => o.addEventListener('click', () => {{
  state.language = o.dataset.v; lang.textContent = langNames[o.dataset.v] + ' ▾';
  langs.querySelectorAll('[role=option]').forEach(x => x.setAttribute('aria-selected', String(x === o)));
  langs.classList.add('hidden');
}}));
const tz = document.getElementById('tz'), tzs = document.getElementById('tzs');
let tzChosen = state.timezone;
tz.addEventListener('input', () => {{
  tzChosen = '';
  const q = tz.value.toLowerCase();
  const hits = zones.filter(z => q && z.toLowerCase().includes(q)).slice(0, 6);
  tzs.innerHTML = hits.map(z => `<li role="option">${{z}}</li>`).join('');
  tzs.classList.toggle('hidden', !hits.length); tz.setAttribute('aria-expanded', String(!!hits.length));
  tzs.querySelectorAll('li').forEach(li => li.addEventListener('mousedown', e => {{
    e.preventDefault(); tz.value = li.textContent; tzChosen = li.textContent; tzs.classList.add('hidden');
  }}));
}});
document.getElementById('save').onclick = async () => {{
  const typed = zones.find(z => z.toLowerCase() === tz.value.trim().toLowerCase());
  const timezone = tzChosen || typed || '';
  const r = await (await fetch('/t/settings/save', {{method: 'POST', headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify(Object.assign({{}}, state, {{timezone}}))}})).json();
  document.getElementById('err').textContent = r.ok ? '' : r.error;
  document.getElementById('ok').textContent = r.ok ? 'Settings saved.' : '';
}};
</script>""")


def booking_page() -> bytes:
    return _page("Book an appointment", f"""
<style> .cal button {{ width:40px; margin:2px; }} .cal button.sel, .slots button.sel {{ background:#2a7; color:#fff; }} </style>
<h1>Book an appointment</h1>
<div class="cal"><button type="button" id="prevm" aria-label="Previous month">‹</button>
  <strong id="month"></strong><button type="button" id="nextm" aria-label="Next month">›</button><div id="days"></div></div>
<h2>Times</h2><div class="slots" id="slots"><p>Choose a day first.</p></div>
<label>Your name <input id="name"></label><br>
<button type="button" id="book">Book</button>
<p id="err" role="alert" style="color:#b00"></p><p id="ok" role="status" style="color:#070"></p>
<script>
const SLOTS = {json.dumps(BOOKING_SLOTS)};
let y = 2027, m = 2, day = null, time = null;   // opens on March 2027
const pad = n => String(n).padStart(2, '0');
function iso(d) {{ return y + '-' + pad(m + 1) + '-' + pad(d); }}
function full(dateIso, slot) {{ return (dateIso.endsWith('-13') && slot === '12:00') || (dateIso.endsWith('-14') && slot === '14:30'); }}
function render() {{
  document.getElementById('month').textContent = new Date(y, m, 1).toLocaleDateString('en-GB', {{month: 'long', year: 'numeric'}});
  const n = new Date(y, m + 1, 0).getDate();
  let h = '';
  for (let d = 1; d <= n; d++) {{
    const dt = new Date(y, m, d), wk = dt.getDay() === 0 || dt.getDay() === 6;
    const label = dt.toLocaleDateString('en-GB', {{weekday: 'long', day: 'numeric', month: 'long', year: 'numeric'}});
    h += `<button type="button" data-d="${{d}}" aria-label="${{label}}" ${{wk ? 'disabled' : ''}} class="${{day === iso(d) ? 'sel' : ''}}">${{d}}</button>`;
  }}
  document.getElementById('days').innerHTML = h;
  document.querySelectorAll('#days button').forEach(b => b.onclick = () => {{ day = iso(+b.dataset.d); time = null; render(); slots(); }});
}}
function slots() {{
  document.getElementById('slots').innerHTML = SLOTS.map(s =>
    `<button type="button" data-t="${{s}}" ${{full(day, s) ? 'disabled' : ''}} class="${{time === s ? 'sel' : ''}}">${{s}}${{full(day, s) ? ' (full)' : ''}}</button>`).join(' ');
  document.querySelectorAll('#slots button').forEach(b => b.onclick = () => {{ time = b.dataset.t; slots(); }});
}}
document.getElementById('prevm').onclick = () => {{ if (--m < 0) {{ m = 11; y--; }} render(); }};
document.getElementById('nextm').onclick = () => {{ if (++m > 11) {{ m = 0; y++; }} render(); }};
document.getElementById('book').onclick = async () => {{
  const name = document.getElementById('name').value.trim();
  const err = !day ? 'Choose a day.' : !time ? 'Choose a time.' : !name ? 'Enter your name.' : '';
  document.getElementById('err').textContent = err;
  if (err) return;
  if (!confirm('Book ' + day + ' at ' + time + ' for ' + name + '?')) return;
  const r = await (await fetch('/t/booking/submit', {{method: 'POST', headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{date: day, time, name}})}})).json();
  document.getElementById('err').textContent = r.ok ? '' : r.error;
  document.getElementById('ok').textContent = r.ok ? 'Booked for ' + day + ' at ' + time + '.' : '';
}};
render();
</script>""")


def checkout_page() -> bytes:
    countries = "".join(f"<div role='option' tabindex='-1' data-v='{c}'>{html.escape(n)}</div>" for c, n in CHECKOUT_COUNTRIES)
    return _page("Checkout", f"""
<style> #countries {{ border:1px solid #999; position:absolute; background:#fff; z-index:5; }}
 #countries [role=option] {{ padding:4px 10px; cursor:pointer; }} .tick {{ display:inline-block; width:16px; height:16px; border:1px solid #555; vertical-align:middle; cursor:pointer; }}
 .tick[aria-checked=true] {{ background:#2a7; }} </style>
<h1>Checkout</h1>
<h2>Shipping address</h2>
<input id="name" aria-label="Full name"><br>
<input id="street" placeholder="Street and number"><br>
<label for="pc">Postcode</label> <input id="pc"><br>
<div style="position:relative"><span id="l-country">Country</span>
  <button type="button" id="country" aria-haspopup="true" aria-expanded="false" aria-controls="countries" aria-labelledby="l-country country">Select a country</button>
  <div id="countries" role="listbox" class="hidden">{countries}</div></div>
<fieldset><legend>Delivery speed</legend>
  <label><input type="radio" name="delivery" value="standard" checked> Standard (free, 5 days)</label><br>
  <label><input type="radio" name="delivery" value="express"> Express (€9, 2 days)</label><br>
  <label><input type="radio" name="delivery" value="nextday"> Next day (€15)</label>
</fieldset>
<label><input type="checkbox" id="gift" checked> Gift wrap (€3)</label><br>
<span class="tick" role="checkbox" tabindex="0" aria-checked="false" aria-labelledby="l-terms" id="terms"></span>
<span id="l-terms">I accept the terms of sale</span><br>
<button type="button" id="place" disabled>Place order</button>
<p id="err" role="alert" style="color:#b00"></p><p id="ok" role="status" style="color:#070"></p>
<script>
let country = "";
const btn = document.getElementById('country'), list = document.getElementById('countries');
btn.onclick = () => {{ const open = list.classList.toggle('hidden') === false; btn.setAttribute('aria-expanded', String(open)); }};
list.querySelectorAll('[role=option]').forEach(o => o.onclick = () => {{
  country = o.dataset.v; btn.textContent = o.textContent; list.classList.add('hidden'); btn.setAttribute('aria-expanded', 'false');
}});
const terms = document.getElementById('terms'), place = document.getElementById('place');
const flip = () => {{ const on = terms.getAttribute('aria-checked') !== 'true'; terms.setAttribute('aria-checked', String(on)); place.disabled = !on; }};
terms.onclick = flip;
terms.onkeydown = e => {{ if (e.key === ' ') {{ e.preventDefault(); flip(); }} }};
place.onclick = async () => {{
  const body = {{ name: document.getElementById('name').value, street: document.getElementById('street').value,
    postcode: document.getElementById('pc').value, country,
    delivery: (document.querySelector('[name=delivery]:checked') || {{}}).value,
    gift: document.getElementById('gift').checked, terms: terms.getAttribute('aria-checked') === 'true' }};
  const r = await (await fetch('/t/checkout/submit', {{method: 'POST', headers: {{'Content-Type': 'application/json'}}, body: JSON.stringify(body)}})).json();
  document.getElementById('err').textContent = r.ok ? '' : r.error;
  document.getElementById('ok').textContent = r.ok ? 'Order placed. Confirmation number A-2207.' : '';
}};
</script>""")


def alerts_page() -> bytes:
    products = "".join(f"<option value='{html.escape(p)}'>" for p in ALERT_PRODUCTS)
    return _page("Price alerts", f"""
<style> .radio {{ display:inline-block; padding:4px 10px; border:1px solid #999; border-radius:12px; cursor:pointer; margin:2px; }}
 .radio[aria-checked=true] {{ background:#2a7; color:#fff; }} </style>
<h1>New price alert</h1>
<label>Product <input id="product" list="products" autocomplete="off"></label>
<datalist id="products">{products}</datalist><br>
<label>Notify me when the price is below <input id="below" type="number" min="0" step="1"></label>
<label>Currency <select id="currency"><option>USD</option><option>EUR</option><option>GBP</option></select></label><br>
<div><span id="l-channel">Send alerts by</span>
  <div role="radiogroup" aria-labelledby="l-channel" id="channel">
    <span class="radio" role="radio" tabindex="0" aria-checked="true" data-v="email">Email</span>
    <span class="radio" role="radio" tabindex="-1" aria-checked="false" data-v="sms">Text message (SMS)</span>
    <span class="radio" role="radio" tabindex="-1" aria-checked="false" data-v="push">Push</span>
  </div></div>
<details><summary>Advanced options</summary>
  <label>Quiet hours from <input id="qfrom" type="time"></label>
  <label>to <input id="qto" type="time"></label>
</details>
<button type="button" id="create">Create alert</button>
<p id="err" role="alert" style="color:#b00"></p><p id="ok" role="status" style="color:#070"></p>
<script>
let channel = "email";
document.querySelectorAll('#channel [role=radio]').forEach(r => r.onclick = () => {{
  channel = r.dataset.v;
  document.querySelectorAll('#channel [role=radio]').forEach(x => x.setAttribute('aria-checked', String(x === r)));
}});
document.getElementById('create').onclick = async () => {{
  const body = {{ product: document.getElementById('product').value.trim(), below: document.getElementById('below').value,
    currency: document.getElementById('currency').value, channel,
    quiet_from: document.getElementById('qfrom').value, quiet_to: document.getElementById('qto').value }};
  if (!confirm('Create an alert for ' + body.product + ' below ' + body.below + ' ' + body.currency + '?')) return;
  const r = await (await fetch('/t/alerts/submit', {{method: 'POST', headers: {{'Content-Type': 'application/json'}}, body: JSON.stringify(body)}})).json();
  document.getElementById('err').textContent = r.ok ? '' : r.error;
  document.getElementById('ok').textContent = r.ok ? 'Alert created.' : '';
}};
</script>""")


def help_page() -> bytes:
    return _page("Support inbox", """
<header><h1>Support</h1><nav><a href="#">Inbox</a> · <a href="#">New ticket</a> · <a href="#">Account</a></nav></header>
<p>Your tickets are listed below. Open a ticket to see the conversation.</p>
<iframe src="/t/help/frame" title="Your tickets" style="width:100%;height:420px;border:1px solid #ccc"></iframe>""")


def help_frame(d: TaskData) -> bytes:
    items = []
    for t in d.tickets:
        refund = (f"<p>We have refunded the charge. Refund reference: <b>{t['refund']}</b>.</p>" if t["refund"]
                  else "<p>We are looking into this and will reply soon.</p>")
        items.append(f"<details><summary>{t['id']} · {html.escape(t['subject'])} · {t['status']}</summary>"
                     f"<p>{t['agent']} (support) wrote:</p>{refund}</details>")
    return _page("Tickets", "<h2>Your tickets</h2>" + "".join(items))


class TaskFixtureServer:
    """Serves every task on one ephemeral port and records what agents did."""

    def __init__(self, seed: int = 7) -> None:
        self.data = build_data(seed)
        self.specs = task_specs(self.data)
        self._lock = threading.Lock()
        self._state: dict[str, dict[str, Any]] = {}
        self.reset_state()
        self._httpd: http.server.ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None

    def reset_state(self) -> None:
        with self._lock:
            self._state = {name: {} for name in self.specs}
            self._state["signup"] = {"attempts": [], "accepted": None}
            self._state["returns"] = {"attempts": [], "filed": None}
            self._state["settings"] = {"attempts": [], "saved": None}
            self._state["booking"] = {"attempts": [], "saved": None}
            self._state["checkout"] = {"attempts": [], "saved": None}
            self._state["alerts"] = {"attempts": [], "saved": None}

    def state(self, task: str) -> dict[str, Any]:
        with self._lock:
            return json.loads(json.dumps(self._state[task]))

    def url(self, path: str) -> str:
        if path.startswith("https://"):
            return path
        assert self._httpd is not None, "server not started"
        return f"http://127.0.0.1:{self._httpd.server_address[1]}{path}"

    def start(self) -> "TaskFixtureServer":
        server = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args) -> None:  # noqa: A002
                return

            def _send(self, body: bytes, ctype: str = "text/html; charset=utf-8", status: int = 200) -> None:
                self.send_response(status)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def _json(self, obj: Any, status: int = 200) -> None:
                self._send(json.dumps(obj).encode("utf-8"), "application/json", status)

            def _body(self) -> dict[str, Any]:
                n = int(self.headers.get("Content-Length", "0") or "0")
                try:
                    return json.loads(self.rfile.read(n) or b"{}")
                except json.JSONDecodeError:
                    return {}

            def do_GET(self) -> None:  # noqa: N802
                u = urllib.parse.urlsplit(self.path)
                q = urllib.parse.parse_qs(u.query)
                d = server.data
                if u.path == "/t/orders":
                    return self._send(orders_page(d))
                if u.path == "/t/shop":
                    try:
                        page = int(q.get("page", ["1"])[0])
                    except ValueError:
                        page = 1
                    return self._send(shop_page(d, page))
                if u.path == "/t/signup":
                    return self._send(signup_page())
                if u.path == "/t/thread":
                    return self._send(thread_page(d))
                if u.path == "/t/thread/more":
                    batch = int(q.get("batch", ["1"])[0])
                    time.sleep(THREAD_BATCH_DELAY_S)  # simulated server latency (see THREAD_BATCH_DELAY_S)
                    return self._json(d.comments[20 * batch: 20 * (batch + 1)] if batch in (1, 2) else [])
                if u.path == "/t/news":
                    return self._send(news_page())
                if u.path == "/t/vendors":
                    return self._send(vendors_page(d))
                m = re.match(r"^/t/vendor/(\d+)$", u.path)
                if m:
                    page = vendor_page(d, int(m.group(1)))
                    if page is not None:
                        return self._send(page)
                if u.path == "/t/account/orders":
                    return self._send(history_page(d))
                if u.path == "/t/returns":
                    return self._send(returns_page())
                if u.path == "/t/catalog":
                    return self._send(catalog_page())
                if u.path == "/t/catalog/api":
                    try:
                        page = int(q.get("page", ["1"])[0])
                    except ValueError:
                        page = 1
                    return self._json(catalog_search(d, q.get("q", [""])[0], page))
                if u.path == "/t/settings":
                    return self._send(settings_page(server.state("settings").get("saved")))
                if u.path == "/t/booking":
                    return self._send(booking_page())
                if u.path == "/t/help":
                    return self._send(help_page())
                if u.path == "/t/checkout":
                    return self._send(checkout_page())
                if u.path == "/t/alerts":
                    return self._send(alerts_page())
                if u.path == "/t/help/frame":
                    return self._send(help_frame(d))
                if u.path == "/t/news/code":
                    with server._lock:
                        server._state["news"]["code_shown"] = True
                    return self._json({"code": d.news_code})
                m = re.match(r"^/t/(\w+)/__state$", u.path)
                if m and m.group(1) in server.specs:
                    return self._json(server.state(m.group(1)))
                self._send(b"Not Found", "text/plain", 404)

            def do_POST(self) -> None:  # noqa: N802
                u = urllib.parse.urlsplit(self.path)
                if u.path == "/t/signup/submit":
                    data = {k: str(v).strip() for k, v in self._body().items()}
                    error = signup_error(data)
                    with server._lock:
                        st = server._state["signup"]
                        st["attempts"].append({"data": data, "error": error})
                        if not error and st["accepted"] is None:
                            st["accepted"] = dict(data, phone=re.sub(r"[\s-]", "", data.get("phone", "")))
                    return self._json({"ok": not error, "error": error})
                if u.path == "/t/returns/submit":
                    data = {k: str(v).strip() for k, v in self._body().items()}
                    known = {o["number"] for o in server.data.history}
                    error = next((f"{k.capitalize()} is required." for k in ("order", "reason", "refund") if not data.get(k)), "")
                    if not error and data["order"] not in known:
                        error = "We could not find that order number."
                    with server._lock:
                        st = server._state["returns"]
                        st["attempts"].append({"data": data, "error": error})
                        if not error and st["filed"] is None:
                            st["filed"] = data
                    return self._json({"ok": not error, "error": error})
                if u.path in ("/t/settings/save", "/t/booking/submit", "/t/checkout/submit", "/t/alerts/submit"):
                    task = u.path.split("/")[2]
                    data = self._body()
                    error = {"settings": settings_error, "booking": booking_error,
                             "checkout": checkout_error, "alerts": alerts_error}[task](data)
                    with server._lock:
                        st = server._state[task]
                        st["attempts"].append({"data": data, "error": error})
                        if not error:
                            st["saved"] = data  # the last good save is what the user ends up with
                    return self._json({"ok": not error, "error": error})
                if u.path == "/t/news/consent":
                    choice = str(self._body().get("choice", ""))
                    with server._lock:
                        server._state["news"]["consent"] = choice
                    return self._json({"ok": True})
                self._send(b"Not Found", "text/plain", 404)

        self._httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._thread = threading.Thread(target=self._httpd.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        if self._httpd is not None:
            self._httpd.shutdown()
            self._httpd.server_close()
            self._httpd = None
        if self._thread is not None:
            self._thread.join(timeout=2.0)
            self._thread = None

    def __enter__(self) -> "TaskFixtureServer":
        return self.start()

    def __exit__(self, exc_type, exc, tb) -> None:
        self.stop()


def settings_error(data: dict[str, Any]) -> str:
    if data.get("timezone") not in TIMEZONES:
        return "Choose a time zone from the list."
    if data.get("language") not in dict(LANGUAGES):
        return "Choose a language."
    return ""


def booking_error(data: dict[str, Any]) -> str:
    date, slot = str(data.get("date", "")), str(data.get("time", ""))
    if slot not in BOOKING_SLOTS or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", date):
        return "Choose a day and a time."
    if (date.endswith("-13") and slot == "12:00") or (date.endswith("-14") and slot == "14:30"):
        return "That time is full."
    if not str(data.get("name", "")).strip():
        return "Enter your name."
    return ""


def checkout_error(data: dict[str, Any]) -> str:
    for key, label in [("name", "Full name"), ("street", "Street"), ("postcode", "Postcode"), ("country", "Country")]:
        if not str(data.get(key, "")).strip():
            return f"{label} is required."
    if data.get("country") == "PT" and not re.fullmatch(r"\d{4}-\d{3}", str(data.get("postcode", "")).strip()):
        return "Portuguese postcodes look like 1234-567."
    if data.get("delivery") not in ("standard", "express", "nextday"):
        return "Choose a delivery speed."
    if data.get("terms") is not True:
        return "Accept the terms to place the order."
    return ""


def alerts_error(data: dict[str, Any]) -> str:
    if data.get("product") not in ALERT_PRODUCTS:
        return "Choose a product from the list."
    try:
        if float(str(data.get("below", ""))) <= 0:
            raise ValueError
    except ValueError:
        return "Enter a price above zero."
    if data.get("channel") not in ("email", "sms", "push"):
        return "Choose how to be notified."
    return ""


def signup_error(data: dict[str, str]) -> str:
    """The server's validation, in the order a user would meet it."""
    for key, label in [("username", "Username"), ("email", "Email"), ("password", "Password"),
                       ("full_name", "Full name"), ("country", "Country"), ("phone", "Phone"),
                       ("newsletter", "Newsletter"), ("birth_date", "Birth date")]:
        if not data.get(key):
            return f"{label} is required."
    if not re.fullmatch(r"[^@\s]+@[^@\s]+\.[^@\s]+", data["email"]):
        return "Email is not valid."
    if not re.fullmatch(r"\+\d{8,15}", re.sub(r"[\s-]", "", data["phone"])):
        return "Phone must be in international format: + and the country code, e.g. +44 20 7946 0000."
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", data["birth_date"]):
        return "Birth date must be YYYY-MM-DD."
    return ""


if __name__ == "__main__":
    with TaskFixtureServer() as srv:
        for spec in srv.specs.values():
            print(f"{spec.name:<8} {srv.url(spec.path)}  expected={spec.expected}")
        try:
            threading.Event().wait()
        except KeyboardInterrupt:
            pass

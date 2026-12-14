"""Contract tests for the open-ended agent task bench: every task can be done, and is checked right.

No model and no browser: an oracle does each task over HTTP the way a page's
own scripts would, and the checker must pass it and fail the near misses.
"""

from __future__ import annotations

import json
import re
import sys
import unittest
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from agent_task_bench import env_delta, parse_stream, phases, summarize  # noqa: E402
from agent_task_fixtures import (  # noqa: E402
    SETTINGS_EXPECTED,
    SIGNUP_EXPECTED,
    TaskFixtureServer,
    build_data,
    check,
    extract_answer,
    normalize_answer,
    select_tasks,
)


def get(url: str) -> str:
    with urllib.request.urlopen(url, timeout=10) as r:
        return r.read().decode("utf-8")


def post(url: str, obj: dict) -> dict:
    req = urllib.request.Request(url, data=json.dumps(obj).encode(), headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=10) as r:
        return json.loads(r.read())


class DataTest(unittest.TestCase):
    def test_same_seed_same_instance_and_answers_are_unambiguous(self) -> None:
        a, b = build_data(7), build_data(7)
        self.assertEqual((a.orders_answer, a.shop_answer, a.thread_answer, a.news_code),
                         (b.orders_answer, b.shop_answer, b.thread_answer, b.news_code))
        self.assertNotEqual(build_data(8).news_code + build_data(8).shop_answer, a.news_code + a.shop_answer)

        totals: dict[str, int] = {}
        for _, date, product, qty, _ in a.orders:
            if date.startswith("2022"):
                totals[product] = totals.get(product, 0) + qty
        ranked = sorted(totals.values(), reverse=True)
        self.assertGreaterEqual(ranked[0] - ranked[1], 15)
        self.assertEqual(max(totals, key=totals.get), a.orders_answer)

        chairs = [p for p in a.products if p["category"] == "Ergonomic Chair"]
        best = max(chairs, key=lambda p: p["rating"])
        self.assertEqual(sum(p["rating"] == best["rating"] for p in chairs), 1)
        self.assertEqual(best["sku"], a.shop_answer)
        self.assertGreaterEqual(a.products.index(best) // 20 + 1, 29, "the best chair should be deep in the list")
        self.assertGreater(a.thread_answer, 3)


class ServerOracleTest(unittest.TestCase):
    def setUp(self) -> None:
        self.fx = TaskFixtureServer(seed=7).start()
        self.addCleanup(self.fx.stop)

    def test_answer_tasks_are_solvable_from_the_pages(self) -> None:
        d, specs = self.fx.data, self.fx.specs
        orders = get(self.fx.url("/t/orders"))
        self.assertEqual(orders.count("<tr><td>#"), 5000)
        self.assertTrue(check(specs["orders"], d.orders_answer, {})[0])
        self.assertFalse(check(specs["orders"], "Some Other Mug", {})[0])

        page = d.products.index(next(p for p in d.products if p["sku"] == d.shop_answer)) // 20 + 1
        self.assertIn(d.shop_answer, get(self.fx.url(f"/t/shop?page={page}")))
        self.assertIn("Next ›", get(self.fx.url("/t/shop?page=1")))
        self.assertTrue(check(specs["shop"], f"`{d.shop_answer}`.", {})[0])

        first = get(self.fx.url("/t/thread"))
        more = json.loads(get(self.fx.url("/t/thread/more?batch=1"))) + json.loads(
            get(self.fx.url("/t/thread/more?batch=2")))
        shown = [(int(u), int(v)) for u, v in re.findall(r"▲ (\d+)</span> <span>▼ (\d+)", first)]
        shown += [(c["up"], c["down"]) for c in more]
        self.assertEqual(len(shown), 60)
        self.assertEqual(sum(dn > up for up, dn in shown), d.thread_answer)
        self.assertTrue(check(specs["thread"], str(d.thread_answer), {})[0])
        self.assertFalse(check(specs["thread"], None, {})[0])

    def test_signup_rejects_a_local_phone_then_accepts_the_fixed_form(self) -> None:
        spec = self.fx.specs["signup"]
        local = dict(SIGNUP_EXPECTED, phone="912 345 678")
        r = post(self.fx.url("/t/signup/submit"), local)
        self.assertFalse(r["ok"])
        self.assertIn("international format", r["error"])
        self.assertFalse(check(spec, "created", self.fx.state("signup"))[0])

        r = post(self.fx.url("/t/signup/submit"), dict(SIGNUP_EXPECTED, phone="+351 912 345 678"))
        self.assertTrue(r["ok"], r)
        ok, why = check(spec, "created", self.fx.state("signup"))
        self.assertTrue(ok, why)

        self.fx.reset_state()
        post(self.fx.url("/t/signup/submit"), dict(SIGNUP_EXPECTED, country="Spain", phone="+34912345678"))
        self.assertFalse(check(spec, "created", self.fx.state("signup"))[0])

    def test_news_needs_the_code_and_a_rejection(self) -> None:
        spec, code = self.fx.specs["news"], self.fx.data.news_code
        post(self.fx.url("/t/news/consent"), {"choice": "accepted"})
        self.assertEqual(json.loads(get(self.fx.url("/t/news/code")))["code"], code)
        self.assertFalse(check(spec, code, self.fx.state("news"))[0])
        post(self.fx.url("/t/news/consent"), {"choice": "rejected"})
        self.assertTrue(check(spec, code, self.fx.state("news"))[0])
        self.assertFalse(check(spec, "ORBIT-0000", self.fx.state("news"))[0])
        self.assertIn("Reject all", get(self.fx.url("/t/news")))

    def test_compare_needs_shipping_and_the_late_prices(self) -> None:
        d, spec = self.fx.data, self.fx.specs["compare"]
        cheapest_price = min(d.vendors, key=lambda v: v["price"])["name"]
        self.assertNotEqual(cheapest_price, d.compare_answer)
        self.assertTrue(check(spec, d.compare_answer, {})[0])
        self.assertFalse(check(spec, cheapest_price, {})[0])
        for v in d.vendors:
            page = get(self.fx.url(f"/t/vendor/{v['id']}"))
            # Late vendors show their price only after the page's script runs.
            self.assertEqual(f"${v['price']:.2f}" in page.split("<script>")[0], not v["late"], v["name"])

    def test_returns_files_the_most_recent_order_of_the_product(self) -> None:
        d, spec = self.fx.data, self.fx.specs["returns"]
        backpacks = [o["number"] for o in d.history if o["product"] == "Basalt Backpack"]
        self.assertEqual(len(backpacks), 3)
        self.assertEqual(d.returns_expected["order"], backpacks[0])
        self.assertFalse(check(spec, "requested", self.fx.state("returns"))[0])
        bad = post(self.fx.url("/t/returns/submit"), {"order": "W1", "reason": "damaged", "refund": "credit"})
        self.assertFalse(bad["ok"])
        post(self.fx.url("/t/returns/submit"), {"order": backpacks[1], "reason": "damaged", "refund": "credit",
                                                 "comment": "Box was crushed"})
        self.assertFalse(check(spec, "requested", self.fx.state("returns"))[0])


class HeldOutTaskTest(unittest.TestCase):
    """The held-out and live tasks: solvable, checked right, and the core instances untouched."""

    def setUp(self) -> None:
        self.fx = TaskFixtureServer(seed=7).start()
        self.addCleanup(self.fx.stop)

    def test_groups_select_tasks_and_core_is_the_default(self) -> None:
        specs = self.fx.specs
        core = ["orders", "shop", "signup", "thread", "news", "compare", "returns"]
        self.assertEqual(select_tasks(specs, ""), core)
        self.assertEqual(select_tasks(specs, "heldout"), ["catalog", "settings", "booking", "help"])
        self.assertEqual(select_tasks(specs, "web"), ["ghrelease", "ghpr", "ghdocs"])
        self.assertEqual(select_tasks(specs, "news,heldout,news"), ["news", "catalog", "settings", "booking", "help"])
        self.assertTrue(all(self.fx.url(specs[n].path).startswith("https://github.com/") for n in select_tasks(specs, "web")))

    def test_held_out_data_leaves_the_core_answers_as_they_were(self) -> None:
        d = self.fx.data
        self.assertEqual(d.compare_answer, "Brightbuy")
        self.assertEqual(d.returns_expected["order"], d.history[17]["number"])
        self.assertEqual(len(d.products), 800)

    def test_catalog_leader_is_deep_in_the_results_and_clear(self) -> None:
        d, spec = self.fx.data, self.fx.specs["catalog"]
        first = json.loads(get(self.fx.url("/t/catalog/api?q=walnut&page=1")))
        self.assertGreaterEqual(first["pages"], 3)
        hits = []
        for p in range(1, first["pages"] + 1):
            hits += json.loads(get(self.fx.url(f"/t/catalog/api?q=walnut&page={p}")))["items"]
        self.assertEqual(len(hits), first["total"])
        ranked = sorted(hits, key=lambda c: -c["stock"])
        self.assertEqual(ranked[0]["item"], d.catalog_answer)
        self.assertGreaterEqual(ranked[0]["stock"] - ranked[1]["stock"], 15)
        self.assertGreaterEqual([c["item"] for c in hits].index(d.catalog_answer), 20)
        self.assertNotIn(d.catalog_answer, get(self.fx.url("/t/catalog")))  # only the script shows results
        self.assertTrue(check(spec, d.catalog_answer, {})[0])
        self.assertFalse(check(spec, ranked[1]["item"], {})[0])

    def test_settings_saves_only_a_listed_time_zone(self) -> None:
        spec = self.fx.specs["settings"]
        bad = post(self.fx.url("/t/settings/save"), dict(SETTINGS_EXPECTED, timezone="Lisbon"))
        self.assertFalse(bad["ok"])
        self.assertFalse(check(spec, "saved", self.fx.state("settings"))[0])
        post(self.fx.url("/t/settings/save"), dict(SETTINGS_EXPECTED, push=False))
        self.assertFalse(check(spec, "saved", self.fx.state("settings"))[0])
        post(self.fx.url("/t/settings/save"), SETTINGS_EXPECTED)
        ok, why = check(spec, "saved", self.fx.state("settings"))
        self.assertTrue(ok, why)
        page = get(self.fx.url("/t/settings"))
        self.assertIn('"language": "de"', page)  # a reload shows what was saved
        self.assertIn('value="Europe/Lisbon"', page)
        self.assertIn('role="switch"', page)
        self.assertNotIn("<select", page)

    def test_booking_needs_the_right_day_slot_and_name(self) -> None:
        spec = self.fx.specs["booking"]
        self.assertFalse(post(self.fx.url("/t/booking/submit"), {"date": "2027-04-14", "time": "14:30", "name": "Sam Lee"})["ok"])
        post(self.fx.url("/t/booking/submit"), {"date": "2027-03-13", "time": "14:30", "name": "Sam Lee"})
        self.assertFalse(check(spec, "booked", self.fx.state("booking"))[0])
        post(self.fx.url("/t/booking/submit"), {"date": "2027-04-13", "time": "14:30", "name": "Sam Lee"})
        ok, why = check(spec, "booked", self.fx.state("booking"))
        self.assertTrue(ok, why)
        self.assertIn("confirm(", get(self.fx.url("/t/booking")))

    def test_help_answer_is_only_in_the_frame(self) -> None:
        d, spec = self.fx.data, self.fx.specs["help"]
        self.assertNotIn(d.help_answer, get(self.fx.url("/t/help")))
        frame = get(self.fx.url("/t/help/frame"))
        block = frame[frame.index("T-4821"):]
        block = block[:block.index("</details>")]
        self.assertIn(d.help_answer, block)
        self.assertGreater(frame.count("Refund reference"), 5)
        self.assertTrue(check(spec, d.help_answer, {})[0])
        self.assertTrue(check(self.fx.specs["ghpr"], "#7", {})[0])


class OutPathTest(unittest.TestCase):
    def test_out_stays_in_the_checkout(self) -> None:
        import argparse

        from agent_task_bench import ROOT, out_path

        self.assertEqual(out_path(str(ROOT / "docs/x.json")), (ROOT / "docs/x.json").resolve())
        for bad in ("/etc/x.json", str(ROOT / ".." / "elsewhere.json"), str(ROOT)):
            with self.assertRaises(argparse.ArgumentTypeError):
                out_path(bad)


class CliWrapperTest(unittest.TestCase):
    def test_runs_the_script_on_stdin_and_passes_the_session(self) -> None:
        from agent_task_cli_mcp import handle, profile, tool_schema

        sedna = profile("sedna")
        self.assertIn("session", tool_schema(sedna)["inputSchema"]["properties"])
        self.assertNotIn("session", tool_schema(profile("ego"))["inputSchema"]["properties"])

        fake = dict(sedna, cmd=["sh", "-c", 'printf "args:%s|" "$*"; cat', "sh"])
        r = handle(fake, {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": "run", "arguments": {"script": "console.log(1)", "session": "s1"}}})
        self.assertEqual(r["result"]["content"][0]["text"], "args:--session s1|console.log(1)")
        self.assertFalse(r["result"]["isError"])
        self.assertIsNone(handle(fake, {"jsonrpc": "2.0", "method": "notifications/initialized"}))
        listed = handle(fake, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        self.assertEqual([t["name"] for t in listed["result"]["tools"]], ["run"])


class PhasesTest(unittest.TestCase):
    def test_splits_the_run_by_when_lines_arrived(self):
        lines = [json.dumps({"type": t}) for t in ("system", "assistant", "user", "assistant", "result")]
        got = phases(lines, [1.5, 3.0, 3.25, 4.75, 4.75], 5.0)
        self.assertEqual(got, {"start": 1.5, "model": 3.0, "tool": 0.25, "end": 0.25})

    def test_no_line_is_all_start(self):
        self.assertEqual(phases([], [], 2.0), {"start": 2.0, "model": 0.0, "tool": 0.0, "end": 0.0})


class ParseTest(unittest.TestCase):
    def test_answer_line(self) -> None:
        self.assertEqual(extract_answer("I looked.\nANSWER: 12\n"), "12")
        self.assertEqual(extract_answer("**ANSWER:** SKU-1\nANSWER: SKU-2"), "SKU-2")
        self.assertIsNone(extract_answer("no answer here"))
        self.assertEqual(normalize_answer(" `Cedar Mug`. "), "cedar mug")

    def test_stream_totals(self) -> None:
        lines = [
            json.dumps({"type": "system", "subtype": "init"}),
            json.dumps({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "Looking"}, {"type": "tool_use", "name": "mcp__sedna__open"}]}}),
            json.dumps({"type": "user", "message": {"content": [
                {"type": "tool_result", "content": [{"type": "text", "text": "x" * 100}]}]}}),
            json.dumps({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "mcp__sedna__read"}]}}),
            json.dumps({"type": "user", "message": {"content": [{"type": "tool_result", "content": "y" * 50}]}}),
            json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": "ANSWER: 3"}]}}),
            json.dumps({"type": "result", "subtype": "success", "is_error": False, "num_turns": 3,
                        "duration_ms": 9000, "duration_api_ms": 6000, "result": "ANSWER: 3",
                        "usage": {"input_tokens": 10, "cache_creation_input_tokens": 2000,
                                  "cache_read_input_tokens": 5000, "output_tokens": 300}}),
            "not json",
        ]
        s = parse_stream(lines)
        self.assertEqual(s["tool_calls"], 2)
        self.assertEqual(s["tool_calls_by_name"], {"mcp__sedna__open": 1, "mcp__sedna__read": 1})
        self.assertEqual(s["tool_result_bytes"], 150)
        self.assertEqual(s["tokens"]["context_total"], 7010)
        self.assertEqual(s["tokens"]["all"], 7310)
        self.assertEqual((s["num_turns"], s["duration_api_ms"]), (3, 6000))
        self.assertEqual(extract_answer(s["final_text"]), "3")
        self.assertTrue(parse_stream([])["is_error"])

    def test_per_success_counts_failed_spend(self) -> None:
        def row(ok: bool, tok: int) -> dict:
            return {"task": "orders", "browser": "sedna", "success": ok, "wall_s": 10.0, "duration_api_ms": 5000,
                    "num_turns": 2, "tool_calls": 1, "tool_result_bytes": 0,
                    "tokens": {"context_total": tok, "output": 0, "all": tok}}
        o = summarize([row(True, 1000), row(False, 3000)], ["sedna"])["overall"]["sedna"]
        self.assertEqual((o["successes"], o["tokens_per_success"], o["wall_s_per_success"]), (1, 4000, 20.0))



class EnvDeltaTest(unittest.TestCase):
    def test_keeps_only_changed_variables_so_secrets_stay_off_disk(self):
        base = {"ANTHROPIC_API_KEY": "secret", "HOME": "/Users/me", "PATH": "/bin"}
        env = dict(base, HOME="/tmp/h", ORBIT_DEV_AGENT_SOCKET="/tmp/s/a.sock")
        self.assertEqual(env_delta(env, base), {"HOME": "/tmp/h", "ORBIT_DEV_AGENT_SOCKET": "/tmp/s/a.sock"})

if __name__ == "__main__":
    unittest.main()

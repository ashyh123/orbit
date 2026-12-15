"""Statistics, aggregation, and benchmark comparison helpers."""

from __future__ import annotations

import math
import random
import statistics
from collections.abc import Iterator
from typing import Any


def percentile(samples: list[float], pct: float) -> float:
    if not samples:
        return 0.0
    ordered = sorted(samples)
    if len(ordered) == 1:
        return ordered[0]
    rank = (pct / 100.0) * (len(ordered) - 1)
    lo = math.floor(rank)
    hi = math.ceil(rank)
    if lo == hi:
        return ordered[lo]
    frac = rank - lo
    return ordered[lo] + (ordered[hi] - ordered[lo]) * frac


def summarize_samples(
    samples_ms: list[float],
    payload_bytes: list[int] | None = None,
) -> dict[str, Any]:
    out: dict[str, Any] = {
        "runs": len(samples_ms),
        "p50_ms": round(percentile(samples_ms, 50), 2),
        "p95_ms": round(percentile(samples_ms, 95), 2),
        "min_ms": round(min(samples_ms), 2) if samples_ms else 0.0,
        "max_ms": round(max(samples_ms), 2) if samples_ms else 0.0,
        "samples_ms": [round(x, 2) for x in samples_ms],
    }
    if payload_bytes is not None and payload_bytes:
        bytes_p50 = int(round(percentile([float(b) for b in payload_bytes], 50)))
        out["payload_bytes_p50"] = bytes_p50
        out["est_tokens_p50"] = bytes_p50 // 4
    return out


def _measured(metric: Any) -> bool:
    # Older baselines only stored the median. A summary of zero samples
    # also has a p50_ms field, but it isn't a measurement.
    if not isinstance(metric, dict):
        return False
    median = metric.get("p50_ms")
    return (
        type(median) in (float, int) and math.isfinite(median) and median >= 0
        and ("runs" not in metric or (type(metric["runs"]) is int and metric["runs"] > 0))
        and ("samples_ms" not in metric or bool(metric["samples_ms"]))
    )


def _comparable_metrics(
    baseline: dict[str, Any], current: dict[str, Any]
) -> Iterator[tuple[str, dict[str, Any], dict[str, Any]]]:
    base_metrics = baseline.get("metrics", {})
    for name, curr in current.get("metrics", {}).items():
        base = base_metrics.get(name)
        if _measured(base) and _measured(curr) and base["p50_ms"] > 0:
            yield name, base, curr


NO_COMPARISON = "No comparable metrics. Check the selected tests, sample counts and baseline."


def compare_benchmarks(
    baseline: dict[str, Any],
    current: dict[str, Any],
    regression_pct: float = 20.0,
) -> tuple[bool, list[dict[str, Any]]]:
    """Compare current benchmark metrics against baseline.

    Returns `(passed, rows)`. An empty comparison or a median regression
    above `regression_pct` fails the comparison.
    """
    rows: list[dict[str, Any]] = []
    passed = True

    for name, base, curr in _comparable_metrics(baseline, current):
        base_p50, curr_p50 = base["p50_ms"], curr["p50_ms"]
        delta_pct = ((curr_p50 - base_p50) / base_p50) * 100.0
        speedup = base_p50 / curr_p50 if curr_p50 > 0 else float("inf")
        regressed = delta_pct > regression_pct
        if regressed:
            passed = False

        base_bytes = base.get("payload_bytes_p50")
        curr_bytes = curr.get("payload_bytes_p50")
        bytes_delta_pct = None
        if base_bytes and curr_bytes is not None:
            bytes_delta_pct = round(((curr_bytes - base_bytes) / base_bytes) * 100.0, 1)

        rows.append(
            {
                "metric": name,
                "baseline_p50_ms": base_p50,
                "current_p50_ms": curr_p50,
                "delta_pct": round(delta_pct, 1),
                "speedup": round(speedup, 2),
                "bytes_delta_pct": bytes_delta_pct,
                "regressed": regressed,
            }
        )
    return bool(rows) and passed, rows


def format_compare_table(rows: list[dict[str, Any]], regression_pct: float) -> str:
    if not rows:
        return NO_COMPARISON
    lines = [
        f"{'Metric':<24} {'Base P50':>10} {'Curr P50':>10} {'Speedup':>9} {'Bytes':>9} {'Status':>8}",
        "-" * 76,
    ]
    for r in rows:
        bytes_str = f"{r['bytes_delta_pct']:+.1f}%" if r["bytes_delta_pct"] is not None else "-"
        status = f"REGR>{regression_pct:.0f}%" if r["regressed"] else "ok"
        lines.append(
            f"{r['metric']:<24} {r['baseline_p50_ms']:>8.1f}ms {r['current_p50_ms']:>8.1f}ms "
            f"{r['speedup']:>8.2f}x {bytes_str:>9} {status:>8}"
        )
    return "\n".join(lines)


# --- Distribution-aware summaries and comparison for `agent_bench.py` ---------
#
# Medians of a handful of runs hide the noise that decides whether a change is
# real. The bench therefore keeps every sample, reports a bootstrap confidence
# interval of the median, and calls a change a regression only when the median
# moved past a threshold *and* a Mann-Whitney U test says the two sets of
# samples differ (the same pairing Mozilla's Perfherder and Chromium's Pinpoint
# use: an effect size and a significance test, never one alone).


def bootstrap_median_ci(
    samples: list[float],
    confidence: float = 0.95,
    resamples: int = 2000,
    seed: int = 0,
) -> tuple[float, float]:
    """Percentile-bootstrap confidence interval of the median."""
    if not samples:
        return (0.0, 0.0)
    if len(samples) == 1:
        return (samples[0], samples[0])
    rng = random.Random(seed)
    n = len(samples)
    medians = sorted(statistics.median(rng.choices(samples, k=n)) for _ in range(resamples))
    tail = (1.0 - confidence) / 2.0
    return (percentile(medians, tail * 100.0), percentile(medians, (1.0 - tail) * 100.0))


def mann_whitney_u(a: list[float], b: list[float]) -> float:
    """Two-sided p-value of the Mann-Whitney U test (normal approximation, tie-corrected).

    Returns 1.0 when either side is empty or every value is tied.
    """
    n1, n2 = len(a), len(b)
    if n1 == 0 or n2 == 0:
        return 1.0
    pooled = sorted([(v, 0) for v in a] + [(v, 1) for v in b])
    ranks = [0.0] * len(pooled)
    tie_term = 0.0
    i = 0
    while i < len(pooled):
        j = i
        while j + 1 < len(pooled) and pooled[j + 1][0] == pooled[i][0]:
            j += 1
        avg_rank = (i + j) / 2.0 + 1.0
        for k in range(i, j + 1):
            ranks[k] = avg_rank
        t = j - i + 1
        tie_term += t**3 - t
        i = j + 1
    r1 = sum(r for r, (_, side) in zip(ranks, pooled) if side == 0)
    u1 = r1 - n1 * (n1 + 1) / 2.0
    n = n1 + n2
    mean_u = n1 * n2 / 2.0
    var_u = n1 * n2 / 12.0 * ((n + 1) - tie_term / (n * (n - 1)))
    if var_u <= 0:
        return 1.0
    # Continuity correction toward the mean.
    z = (abs(u1 - mean_u) - 0.5) / math.sqrt(var_u)
    z = max(z, 0.0)
    return math.erfc(z / math.sqrt(2.0))


def describe_samples(
    samples_ms: list[float],
    payload_bytes: list[int] | None = None,
    calls: int | None = None,
) -> dict[str, Any]:
    """Superset of `summarize_samples`: same keys, plus spread and a median CI.

    Keeping the `p50_ms`/`samples_ms`/`payload_bytes_p50` keys means older
    baselines in `docs/benchmarks/agent/` still compare against new runs.
    """
    out = summarize_samples(samples_ms, payload_bytes)
    if not samples_ms:
        return out
    lo, hi = bootstrap_median_ci(samples_ms)
    med = statistics.median(samples_ms)
    out.update(
        {
            "p90_ms": round(percentile(samples_ms, 90), 2),
            "mean_ms": round(statistics.fmean(samples_ms), 2),
            "mad_ms": round(statistics.median(abs(x - med) for x in samples_ms), 2),
            "ci95_p50_ms": [round(lo, 2), round(hi, 2)],
        }
    )
    # p99 of fewer than 100 samples is just the maximum; do not pretend otherwise.
    if len(samples_ms) >= 100:
        out["p99_ms"] = round(percentile(samples_ms, 99), 2)
    if calls is not None:
        out["calls"] = calls
    return out


def compare_distributions(
    baseline: dict[str, Any],
    current: dict[str, Any],
    regression_pct: float = 10.0,
    alpha: float = 0.01,
) -> tuple[bool, list[dict[str, Any]]]:
    """Compare two `agent_bench` (or older bench) reports metric by metric.

    A metric is `regressed` when its median grew by more than `regression_pct`
    and the sample sets differ with p < `alpha`; `improved` mirrors that. When
    a side lacks raw samples, only the threshold is applied (`p_value` None).
    """
    rows: list[dict[str, Any]] = []
    passed = True
    for name, base, curr in _comparable_metrics(baseline, current):
        base_p50, curr_p50 = base["p50_ms"], curr["p50_ms"]
        delta_pct = (curr_p50 - base_p50) / base_p50 * 100.0
        a, b = base.get("samples_ms") or [], curr.get("samples_ms") or []
        p_value = mann_whitney_u(a, b) if (len(a) >= 3 and len(b) >= 3) else None
        significant = p_value is None or p_value < alpha
        if delta_pct > regression_pct and significant:
            verdict = "regressed"
            passed = False
        elif delta_pct < -regression_pct and significant:
            verdict = "improved"
        else:
            verdict = "same"
        base_bytes, curr_bytes = base.get("payload_bytes_p50"), curr.get("payload_bytes_p50")
        rows.append(
            {
                "metric": name,
                "baseline_p50_ms": base_p50,
                "current_p50_ms": curr_p50,
                "delta_pct": round(delta_pct, 1),
                "p_value": None if p_value is None else round(p_value, 4),
                "bytes_delta_pct": (
                    round((curr_bytes - base_bytes) / base_bytes * 100.0, 1)
                    if base_bytes and curr_bytes is not None
                    else None
                ),
                "verdict": verdict,
            }
        )
    return bool(rows) and passed, rows


def format_distribution_table(rows: list[dict[str, Any]]) -> str:
    if not rows:
        return NO_COMPARISON
    lines = [
        f"{'Metric':<28} {'Base P50':>10} {'Curr P50':>10} {'Delta':>8} {'p':>8} {'Bytes':>8} {'Verdict':>10}",
        "-" * 88,
    ]
    for r in rows:
        p = f"{r['p_value']:.3f}" if r["p_value"] is not None else "-"
        by = f"{r['bytes_delta_pct']:+.1f}%" if r["bytes_delta_pct"] is not None else "-"
        lines.append(
            f"{r['metric']:<28} {r['baseline_p50_ms']:>8.2f}ms {r['current_p50_ms']:>8.2f}ms "
            f"{r['delta_pct']:>+7.1f}% {p:>8} {by:>8} {r['verdict']:>10}"
        )
    return "\n".join(lines)

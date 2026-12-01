"""Statistics, aggregation, and benchmark comparison helpers."""

from __future__ import annotations

import math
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


def compare_benchmarks(
    baseline: dict[str, Any],
    current: dict[str, Any],
    regression_pct: float = 20.0,
) -> tuple[bool, list[dict[str, Any]]]:
    """Compare current benchmark metrics against baseline.

    Returns `(passed, rows)` where `passed` is False if any shared metric's
    `p50_ms` regressed by more than `regression_pct`%.
    """
    base_metrics = baseline.get("metrics", {})
    curr_metrics = current.get("metrics", {})
    rows: list[dict[str, Any]] = []
    passed = True

    for name, curr in curr_metrics.items():
        if name not in base_metrics:
            continue
        base = base_metrics[name]
        base_p50 = float(base.get("p50_ms", 0.0))
        curr_p50 = float(curr.get("p50_ms", 0.0))
        if base_p50 > 0:
            delta_pct = ((curr_p50 - base_p50) / base_p50) * 100.0
            speedup = base_p50 / curr_p50 if curr_p50 > 0 else float("inf")
        else:
            delta_pct = 0.0
            speedup = 1.0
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
    return passed, rows


def format_compare_table(rows: list[dict[str, Any]], regression_pct: float) -> str:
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

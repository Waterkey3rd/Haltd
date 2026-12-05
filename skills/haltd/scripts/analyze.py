#!/usr/bin/env python3
"""Stdlib-only waveform analysis and assertion evaluator for haltd CSV traces."""

from __future__ import annotations

import argparse
import csv
import json
import math
from pathlib import Path
import statistics
import sys
from typing import Any

from capture import load_spec


def load_csv_series(csv_path: Path) -> tuple[list[float], dict[str, list[float]]]:
    """Read `t_s` and numeric columns from a haltd CSV file, applying ZOH to blank cells."""
    times: list[float] = []
    columns: dict[str, list[float]] = {}
    last_values: dict[str, float] = {}

    with csv_path.open("r", encoding="utf-8", newline="") as handle:
        reader = csv.DictReader(handle)
        if reader.fieldnames is None or len(reader.fieldnames) < 2:
            raise ValueError("CSV must contain time column and at least one signal column")
        time_col = reader.fieldnames[0]
        signal_cols = list(reader.fieldnames[1:])
        for name in signal_cols:
            columns[name] = []

        for row in reader:
            t_raw = (row.get(time_col) or "").strip()
            if not t_raw:
                continue
            times.append(float(t_raw))
            for name in signal_cols:
                cell = (row.get(name) or "").strip()
                if cell:
                    val = float(cell)
                    last_values[name] = val
                else:
                    val = last_values.get(name, math.nan)
                columns[name].append(val)

    if not times:
        raise ValueError("CSV contains no sample rows")
    return times, columns


def _slice_window(
    times: list[float],
    values: list[float],
    window_s: list[float] | None,
) -> tuple[list[float], list[float]]:
    if not window_s or len(window_s) != 2:
        t_out: list[float] = []
        v_out: list[float] = []
        for t, v in zip(times, values):
            if not math.isnan(v):
                t_out.append(t)
                v_out.append(v)
        return t_out, v_out
    t0, t1 = float(window_s[0]), float(window_s[1])
    t_out = []
    v_out = []
    for t, v in zip(times, values):
        if t0 <= t <= t1 and not math.isnan(v):
            t_out.append(t)
            v_out.append(v)
    return t_out, v_out


def compute_signal_stats(times: list[float], values: list[float]) -> dict[str, float]:
    """Compute basic descriptive statistics on valid samples."""
    valid = [v for v in values if not math.isnan(v)]
    if not valid:
        raise ValueError("no valid samples in selected window")
    mean_v = statistics.fmean(valid)
    rms_noise = math.sqrt(statistics.fmean([(v - mean_v) ** 2 for v in valid]))
    return {
        "count": float(len(valid)),
        "min": min(valid),
        "max": max(valid),
        "mean": mean_v,
        "rms_noise": rms_noise,
        "final": valid[-1],
    }


def compute_step_metrics(
    times: list[float],
    signal: list[float],
    ref: list[float] | None,
    window_s: list[float] | None,
) -> dict[str, float]:
    """Compute step-response metrics: rise_time_s, overshoot_pct, settling_time_s, steady_state_error."""
    win_t, win_y = _slice_window(times, signal, window_s)
    if not win_y:
        raise ValueError("no samples available for step analysis")

    y0 = signal[0] if not math.isnan(signal[0]) else win_y[0]
    if ref is not None:
        _, ref_valid = _slice_window(times, ref, window_s)
        target = ref_valid[-1] if ref_valid else win_y[-1]
    else:
        tail_n = max(1, len(win_y) // 5)
        target = statistics.fmean(win_y[-tail_n:])

    tail_n = max(1, len(win_y) // 5)
    steady_val = statistics.fmean(win_y[-tail_n:])
    steady_state_error = abs(steady_val - target)

    step = target - y0
    if abs(step) < 1e-12:
        return {
            "steady_state_error": steady_state_error,
            "overshoot_pct": 0.0,
            "rise_time_s": 0.0,
            "settling_time_s": 0.0,
        }

    direction = 1.0 if step > 0 else -1.0
    signed_progress = [(y - y0) * direction for y in win_y]
    step_mag = abs(step)

    peak = max(signed_progress)
    overshoot_pct = max(0.0, (peak - step_mag) / step_mag * 100.0)

    t_10: float | None = None
    t_90: float | None = None
    for t, prog in zip(win_t, signed_progress):
        if t_10 is None and prog >= 0.1 * step_mag:
            t_10 = t
        if t_90 is None and prog >= 0.9 * step_mag:
            t_90 = t
            break
    rise_time_s = (t_90 - t_10) if (t_10 is not None and t_90 is not None) else math.inf

    band = max(0.02 * step_mag, 1e-9)
    settling_time_s = win_t[-1] - win_t[0]
    last_out_idx = -1
    for idx, y in enumerate(win_y):
        if abs(y - target) > band:
            last_out_idx = idx
    if last_out_idx < 0:
        settling_time_s = 0.0
    elif last_out_idx + 1 < len(win_t):
        settling_time_s = win_t[last_out_idx + 1] - win_t[0]

    return {
        "steady_state_error": steady_state_error,
        "overshoot_pct": overshoot_pct,
        "rise_time_s": rise_time_s,
        "settling_time_s": settling_time_s,
    }


def _compare(actual: float, op: str, threshold: float) -> bool:
    if math.isnan(actual) or math.isinf(actual):
        return False
    if op == "<=":
        return actual <= threshold
    if op == "<":
        return actual < threshold
    if op == ">=":
        return actual >= threshold
    if op == ">":
        return actual > threshold
    if op == "==":
        return abs(actual - threshold) <= 1e-9
    if op == "!=":
        return abs(actual - threshold) > 1e-9
    raise ValueError(f"unsupported comparison operator: {op!r}")


def evaluate_spec(
    times: list[float],
    columns: dict[str, list[float]],
    spec: dict[str, Any],
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Compute per-signal stats and evaluate assertions from a loaded spec."""
    analysis: dict[str, Any] = {
        "duration_s": times[-1] - times[0],
        "rows": len(times),
        "signals": {},
    }
    for name, vals in columns.items():
        try:
            analysis["signals"][name] = compute_signal_stats(times, vals)
        except ValueError as exc:
            analysis["signals"][name] = {"error": str(exc)}

    results: list[dict[str, Any]] = []
    all_passed = True
    for rule in spec.get("assertions") or []:
        expr = str(rule["expr"])
        metric = str(rule["metric"])
        op = str(rule["op"])
        threshold = float(rule["threshold"])
        window_s = rule.get("window_s")
        ref_expr = rule.get("ref_expr")

        if expr not in columns:
            all_passed = False
            results.append(
                {
                    "expr": expr,
                    "metric": metric,
                    "passed": False,
                    "error": f"signal {expr!r} missing from CSV",
                }
            )
            continue

        sig_vals = columns[expr]
        ref_vals = columns.get(str(ref_expr)) if ref_expr else None
        if ref_expr and ref_vals is None:
            all_passed = False
            results.append(
                {
                    "expr": expr,
                    "metric": metric,
                    "passed": False,
                    "error": f"reference signal {ref_expr!r} missing from CSV",
                }
            )
            continue

        try:
            if metric in ("min", "max", "mean", "rms_noise", "final"):
                _, win_vals = _slice_window(times, sig_vals, window_s)
                stats = compute_signal_stats(times, win_vals)
                actual = stats[metric]
            elif metric in ("steady_state_error", "overshoot_pct", "rise_time_s", "settling_time_s"):
                if metric == "steady_state_error" and ref_vals is not None and window_s:
                    _, sig_win = _slice_window(times, sig_vals, window_s)
                    _, ref_win = _slice_window(times, ref_vals, window_s)
                    if not sig_win or not ref_win:
                        raise ValueError("empty comparison window")
                    actual = abs(statistics.fmean(sig_win) - statistics.fmean(ref_win))
                else:
                    step = compute_step_metrics(times, sig_vals, ref_vals, window_s)
                    actual = step[metric]
            else:
                raise ValueError(f"unknown metric: {metric!r}")

            passed = _compare(actual, op, threshold)
            if not passed:
                all_passed = False
            results.append(
                {
                    "expr": expr,
                    "metric": metric,
                    "actual": None if math.isinf(actual) else actual,
                    "op": op,
                    "threshold": threshold,
                    "passed": passed,
                }
            )
        except ValueError as exc:
            all_passed = False
            results.append({"expr": expr, "metric": metric, "passed": False, "error": str(exc)})

    verify_report = {
        "ok": all_passed,
        "passedCount": sum(1 for r in results if r.get("passed")),
        "totalCount": len(results),
        "assertions": results,
    }
    return analysis, verify_report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Analyze haltd CSV waveforms (stdlib only)")
    parser.add_argument("--csv", type=Path, required=True, help="Input CSV path")
    parser.add_argument("--spec", type=Path, default=None, help="Optional verify.yaml spec")
    parser.add_argument("--out-dir", type=Path, default=None, help="Directory to write analysis/verify JSON")
    parser.add_argument("--json", action="store_true", help="Print JSON summary to stdout")
    args = parser.parse_args(argv)

    try:
        times, columns = load_csv_series(args.csv)
        spec = load_spec(args.spec) if args.spec is not None else {"assertions": []}
        analysis, verify_report = evaluate_spec(times, columns, spec)
    except (OSError, ValueError) as exc:
        print(json.dumps({"ok": False, "exitCode": 1, "code": "ANALYSIS_ERROR", "message": str(exc)}))
        return 1

    if args.out_dir is not None:
        args.out_dir.mkdir(parents=True, exist_ok=True)
        (args.out_dir / "analysis.json").write_text(
            json.dumps(analysis, indent=2) + "\n", encoding="utf-8"
        )
        (args.out_dir / "verify_result.json").write_text(
            json.dumps(verify_report, indent=2) + "\n", encoding="utf-8"
        )

    output = {"ok": verify_report["ok"], "analysis": analysis, "verify": verify_report}
    print(json.dumps(output, indent=None if args.json else 2))
    return 0 if verify_report["ok"] else 5


if __name__ == "__main__":
    sys.exit(main())

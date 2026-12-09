#!/usr/bin/env python3
"""Tables, slopes and departure flags from a scale.py run.

usage: scale_report.py DIR [--md FILE] [--csv FILE] [--png DIR]

Writes DIR/scale.md (one Markdown table per scenario, engine and memory
cap, a row per size: medians over repeats) and DIR/scale.csv (the same
values, one line per size), and, when matplotlib is installed, a log-log
PNG per scenario into DIR (or --png DIR).

Per series (a column of a table) the report fits a log-log slope over the
sizes whose data is under half the memory the run had (`data/RAM < 0.5`:
the cap, else the machine's memory), where the working set fits and the
series shows the structure's own growth. A size is flagged as a departure
when its median lies outside the fitted line's band by more than its repeat
spread (max - min over repeats, at least 5 %), or when the local slope
from the size before exceeds the fitted slope by more than 0.2. A step in
lookup time is attributed to the hardware (cache, memory) when device bytes
read per lookup jump while read calls per lookup stay flat, and to the
structure when read calls or pages visited per lookup rise.
"""
import argparse, csv, json, math, statistics, sys
from collections import defaultdict
from pathlib import Path

# Per scenario: [(column, unit, scale, digits, metrics to try, per-op)]. The
# first metric present in a row is used; per-op columns get departure flags.
COMMON_HEAD = [
    ("file MB", "MB", 1e-6, 1, ["bytes"], False),
    ("bytes/logical", "", 1, 2, ["bytes_per_logical"], True),
]
COMMON_TAIL = [
    ("height", "", 1, 0, ["end_height", "load_height"], False),
    ("RSS MB", "MB", 1, 0, ["max_vmhwm_mb", "writer_peak_rss_mb"], False),
    ("cgroup peak MB", "MB", 1, 0, ["cgroup_peak_mb"], False),
]
SCENARIO = {
    "oltp": [
        ("insert us/op", "us", 1, 2, ["load_op_us"], True),
        ("txn ms/op", "ms", 1e-3, 3, ["txn_op_us"], True),
        ("read calls/op", "", 1, 2, ["cold_point_reads"], True),
        ("lookup us/op", "us", 1, 2, ["cold_point_op_us"], True),
        ("lookup p99 us", "us", 1, 1, ["cold_point_p99_us"], True),
        ("device bytes/op", "B", 1, 0, ["cold_point_disk_bytes"], True),
        ("pages/lookup", "", 1, 2, ["reader_pages_per_lookup"], True),
    ],
    "grid": [
        ("insert ms/step", "ms", 1e-3, 1, ["write_op_us"], True),
        ("read calls/slab", "", 1, 0, ["query_reads"], True),
        ("slab ms", "ms", 1e-3, 1, ["query_op_us"], True),
        ("device bytes/slab", "B", 1, 0, ["query_disk_bytes"], True),
    ],
    "analytics": [
        ("insert us/row", "us", 1, 3, ["write_op_us"], True),
        ("read calls/query", "", 1, 0, ["query_reads"], True),
        ("query ms", "ms", 1e-3, 1, ["query_op_us"], True),
        ("device bytes/query", "B", 1, 0, ["query_disk_bytes"], True),
    ],
    "mixed": [
        ("insert ms/window", "ms", 1e-3, 3, ["write_op_us"], True),
        ("read calls/window", "", 1, 1, ["query_reads"], True),
        ("catch-up us/window", "us", 1, 0, ["query_op_us"], True),
        ("device bytes/window", "B", 1, 0, ["query_disk_bytes"], True),
    ],
    "cells": [
        ("insert us/cell", "us", 1, 3, ["load_op_us"], True),
        ("update ms/batch", "ms", 1e-3, 3, ["write_op_us"], True),
        ("read calls/op", "", 1, 2, ["follower_read_reads"], True),
        ("lookup us/op", "us", 1, 2, ["follower_read_us"], True),
        ("device bytes/op", "B", 1, 0, ["follower_read_disk_bytes"], True),
    ],
}
SCENARIO["oltp-sparse"] = SCENARIO["oltp"]
SCENARIO["mixed-live"] = SCENARIO["mixed"]
SCENARIO["sim"] = [(c.replace("/batch", "/step"), *rest)
                   for c, *rest in SCENARIO["cells"]]

BAND_MIN = 0.05
LOCAL_SLOPE = 0.2


def columns(label):
    return COMMON_HEAD + SCENARIO.get(label, []) + COMMON_TAIL


def value(row, metrics):
    for m in metrics:
        if m == "max_vmhwm_mb":
            hwm = [v for k, v in row.items() if k.endswith("_vmhwm_mb") and isinstance(v, (int, float))]
            if hwm:
                return max(hwm)
            continue
        v = row.get(m)
        if isinstance(v, (int, float)) and not isinstance(v, bool):
            return float(v)
    return None


def ram_mb(row):
    cap = str(row.get("memcap") or "none")
    total = (row.get("machine") or {}).get("mem_total_mb")
    if cap != "none" and cap[-1:] in "KMG":
        mb = float(cap[:-1]) * {"K": 1 / 1024, "M": 1, "G": 1024}[cap[-1]]
        return min(mb, total) if total else mb
    return total


def fit(points):
    """Least-squares slope and intercept of log(y) on log(x), or None."""
    pts = [(math.log(x), math.log(y)) for x, y in points if x > 0 and y and y > 0]
    if len(pts) < 2:
        return None
    mx = statistics.fmean(p[0] for p in pts)
    my = statistics.fmean(p[1] for p in pts)
    sxx = sum((p[0] - mx) ** 2 for p in pts)
    if sxx == 0:
        return None
    b = sum((p[0] - mx) * (p[1] - my) for p in pts) / sxx
    return b, my - b * mx


def series(groups, cols):
    """Per size: (median, spread) per column. `groups` maps size -> rows."""
    out = {}
    for size, rows in sorted(groups.items()):
        cells = []
        for col in cols:
            vals = [v for v in (value(r, col[4]) for r in rows) if v is not None]
            if not vals:
                cells.append((None, None))
                continue
            med = statistics.median(vals)
            spread = (max(vals) - min(vals)) / abs(med) if med else 0.0
            cells.append((med, spread))
        out[size] = cells
    return out


def analyse(table, cols, ram):
    """Slopes per column and flags per (size, column)."""
    sizes = sorted(table)
    fit_sizes = [s for s in sizes if ram and s * 1000 / ram < 0.5] if ram else sizes
    slopes, flags = [], defaultdict(list)
    for j, col in enumerate(cols):
        pts = [(s, table[s][j][0]) for s in fit_sizes if table[s][j][0] is not None]
        f = fit(pts)
        slopes.append(f[0] if f else None)
        if not col[5] or f is None:
            continue
        b, a = f
        prev = None
        for s in sizes:
            v, spread = table[s][j]
            if v is None or v <= 0:
                prev = None
                continue
            pred = math.exp(a + b * math.log(s))
            band = max(spread or 0.0, BAND_MIN)
            if abs(v - pred) / pred > band:
                flags[s].append(f"{col[0]}: {v / pred:.2f}x the fit")
            if prev is not None and s > prev[0]:
                local = math.log(v / prev[1]) / math.log(s / prev[0])
                if local - b > LOCAL_SLOPE:
                    flags[s].append(f"{col[0]}: local slope {local:.2f} vs {b:.2f}")
            prev = (s, v)
    return fit_sizes, slopes, flags


def attribute(table, cols, sizes):
    """Per size after the first: why lookup time stepped up, if it did."""
    names = [c[0] for c in cols]
    look = next((i for i, n in enumerate(names) if n.startswith(("lookup us", "slab ms", "query ms",
                                                                 "catch-up"))), None)
    calls = next((i for i, n in enumerate(names) if n.startswith("read calls")), None)
    dev = next((i for i, n in enumerate(names) if n.startswith("device bytes")), None)
    pages = next((i for i, n in enumerate(names) if n.startswith("pages/lookup")), None)
    if look is None:
        return {}
    out = {}
    for prev, s in zip(sizes, sizes[1:]):
        get = lambda i, at: table[at][i][0] if i is not None else None  # noqa: E731
        t0, t1 = get(look, prev), get(look, s)
        if not t0 or not t1 or t1 / t0 < 1.25:
            continue
        rise = lambda i: (get(i, prev) or 0) > 0 and (get(i, s) or 0) / get(i, prev) > 1.1  # noqa: E731
        flat = lambda i: not rise(i)  # noqa: E731
        d0, d1 = get(dev, prev) or 0, get(dev, s) or 0
        dev_jump = d1 > max(2 * d0, 512)
        if (calls is not None and rise(calls)) or (pages is not None and rise(pages)):
            out[s] = "structure: read calls or pages per lookup rose"
        elif dev_jump and (calls is None or flat(calls)):
            out[s] = "hardware: device bytes per lookup jumped, read calls flat"
        else:
            out[s] = "unattributed"
    return out


def fmt(v, digits, scale):
    if v is None:
        return ""
    v *= scale
    return f"{v:,.{digits}f}" if abs(v) >= 10 ** -digits or v == 0 else f"{v:.2g}"


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("dir")
    ap.add_argument("--md")
    ap.add_argument("--csv")
    ap.add_argument("--png")
    a = ap.parse_args()
    d = Path(a.dir)
    rows = [json.loads(line) for line in (d / "results.jsonl").read_text().splitlines() if line.strip()]
    groups = defaultdict(lambda: defaultdict(list))
    skipped = {}
    failed = []
    for r in rows:
        if r.get("discarded"):
            continue
        k = (r["label"], r["format"], str(r.get("memcap") or "none"))
        if r.get("skipped"):
            skipped[(k, r["data_gb"])] = r["skipped"]
            continue
        if r.get("failed"):
            failed.append(r)
            continue
        groups[k][float(r["data_gb"])].append(r)
    md = ["# Scaling study", ""]
    first = next((r for r in rows if r.get("machine")), {})
    if first:
        m = first["machine"]
        md += [f"Machine: {m.get('cpu', m.get('arch'))}, {m.get('cpus')} CPUs, "
               f"{(m.get('mem_total_mb') or 0) / 1024:.1f} GiB, {m.get('os')} {m.get('release')}; "
               f"revision `{(first.get('git_sha') or '?')[:12]}`.", ""]
    md += ["Medians over repeats. Per-op columns: per account, row, cell, step, window, slab or query of "
           "the phase. `slope` is the log-log slope over the sizes marked `*` (data under half the "
           "memory the run had).", ""]
    csv_rows = []
    pngs = []
    for (label, engine, cap), by_size in sorted(groups.items()):
        cols = columns(label)
        table = series(by_size, cols)
        sizes = sorted(table)
        any_row = next(iter(by_size.values()))[0]
        ram = ram_mb(any_row)
        fit_sizes, slopes, flags = analyse(table, cols, ram)
        steps = attribute(table, cols, sizes)
        keep = [j for j in range(len(cols)) if any(table[s][j][0] is not None for s in sizes)]
        md += [f"## {label} / {engine}, memory cap {cap}", ""]
        md.append("| GB | " + " | ".join(cols[j][0] for j in keep) + " | repeats | flags |")
        md.append("|---:|" + "---:|" * len(keep) + "---:|---|")
        for s in sizes:
            mark = "*" if s in fit_sizes else ""
            notes = flags.get(s, []) + ([steps[s]] if s in steps else [])
            md.append(f"| {s:g}{mark} | " + " | ".join(fmt(table[s][j][0], cols[j][3], cols[j][2]) for j in keep)
                      + f" | {len(by_size[s])} | {'; '.join(notes)} |")
            csv_rows.append({"label": label, "format": engine, "memcap": cap, "data_gb": s,
                             "fit": bool(mark), "repeats": len(by_size[s]),
                             **{cols[j][0]: table[s][j][0] for j in keep},
                             **{f"{cols[j][0]} spread": table[s][j][1] for j in keep},
                             "flags": "; ".join(notes)})
        md.append("| slope | " + " | ".join("" if slopes[j] is None else f"{slopes[j]:.2f}" for j in keep)
                  + " | | |")
        for (k, size), why in sorted(skipped.items()):
            if k == (label, engine, cap):
                md.append(f"\nSkipped at {size:g} GB: {why}.")
        md.append("")
        pngs.append((label, engine, cap, table, cols, keep))
    for (k, size), why in sorted(skipped.items()):
        if k not in groups:
            md.append(f"- {k[0]} / {k[1]}, cap {k[2]}, {size:g} GB skipped: {why}")
    for r in failed:
        md.append(f"- FAILED {r['label']} / {r['format']}, {r['data_gb']:g} GB, cap {r.get('memcap')}: "
                  f"{' '.join(r.get('error') or [])}")
    md_path = Path(a.md) if a.md else d / "scale.md"
    md_path.write_text("\n".join(md).rstrip() + "\n")
    csv_path = Path(a.csv) if a.csv else d / "scale.csv"
    fields = []
    for r in csv_rows:
        fields += [f for f in r if f not in fields]
    with csv_path.open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=fields)
        w.writeheader()
        w.writerows(csv_rows)
    print(f"wrote {md_path} and {csv_path}")
    try:
        import matplotlib
        matplotlib.use("Agg")
        import matplotlib.pyplot as plt
    except ImportError:
        return
    png_dir = Path(a.png) if a.png else d
    for label, engine, cap, table, cols, keep in pngs:
        per_op = [j for j in keep if cols[j][5]]
        if not per_op:
            continue
        fig, ax = plt.subplots(figsize=(7, 4.5))
        sizes = sorted(table)
        for j in per_op:
            pts = [(s, table[s][j][0]) for s in sizes if table[s][j][0]]
            if len(pts) >= 2:
                ax.plot([p[0] for p in pts], [p[1] for p in pts], marker="o", label=cols[j][0])
        ax.set_xscale("log")
        ax.set_yscale("log")
        ax.set_xlabel("data GB")
        ax.set_title(f"{label} / {engine}, cap {cap}")
        ax.legend(fontsize=7)
        out = png_dir / f"scale-{label}-{engine}-{cap}.png"
        fig.tight_layout()
        fig.savefig(out, dpi=110)
        plt.close(fig)
        print(f"wrote {out}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Scaling study: run scenarios of run.py's plan at several data sizes and
memory caps, repeated, and record one row per run in DIR/results.jsonl.

usage: scale.py [--sizes 0.25,0.5,1,2,4,10] [--memcaps none,1G,...]
                [--repeats 3] [--only LABEL,...] [--formats varlit,...]
                [--out DIR] [--gate] [--resume] [--seed N]

Each repeat runs the sizes in a shuffled order (seeded by --seed and the
repeat), and at each size every memory cap, then every selected scenario and
engine. `none` runs uncapped; a cap such as `1G` caps the process and its
page cache as run.py does (see run.py `cap_command`; on Linux set
`FB_CGROUP` to a cgroup directory you may write to run without root or a
user systemd). A cap replaces run.py's own (grid's 4 GiB).

Before each run a preflight skips what cannot run, recording the reason in
the row (`skipped`): free disk below 1.5 x the size + 2 GB, or grid below
2.15 GB (its smallest shape, 8 time steps). Above 10 GB, `mixed-live`
emits 10 GB of windows (`FB_WINDOWS`), since it runs in real time.

Every row adds to the scenario's own metrics: `data_gb`, `memcap`, `rep`,
`wall_s`, `cgroup_peak_mb` (when a cgroup this script made held the run),
`disk_probe_s` (the run.py disk probe before the size), `git_sha` and
`machine`. With --resume, runs already in results.jsonl (same label, engine,
size, cap and repeat) are not run again. With --gate, the script waits for a
healthy disk before each size and runs the size again when the disk slowed
down during it.

Tables and slopes: python3 scale_report.py DIR
"""
import argparse, json, os, platform, random, shutil, subprocess, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import run as harness  # noqa: E402  (run.py: PLAN, BIN, control, ...)

GRID_MIN_GB = 2.15
LIVE_MAX_GB = 10.0


def git_sha():
    try:
        return subprocess.run(["git", "rev-parse", "HEAD"], cwd=HERE, capture_output=True,
                              text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def machine():
    """What the numbers depend on, without naming the host."""
    info = {"os": platform.system(), "release": platform.release(), "arch": platform.machine(),
            "cpus": os.cpu_count(), "python": platform.python_version()}
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                info["mem_total_mb"] = int(line.split()[1]) / 1024
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                info["cpu"] = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    if "mem_total_mb" not in info and sys.platform == "darwin":
        try:
            info["mem_total_mb"] = int(subprocess.run(["sysctl", "-n", "hw.memsize"], capture_output=True,
                                                      text=True).stdout) / 2**20
        except (OSError, ValueError):
            pass
    return info


def key(r):
    return (r["label"], r["format"], float(r["data_gb"]), r.get("memcap") or "none", int(r["rep"]))


def preflight(label, data_gb, out):
    """Why a run cannot go ahead, or None."""
    if label == "grid" and data_gb < GRID_MIN_GB:
        return f"grid's smallest shape is 8 time steps ({GRID_MIN_GB} GB)"
    free_gb = shutil.disk_usage(out).free / 1e9
    need = 1.5 * data_gb + 2
    if free_gb < need:
        return f"free disk {free_gb:.1f} GB < 1.5 x {data_gb} GB + 2 GB"
    return None


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--sizes", default="0.25,0.5,1,2,4,10", help="comma list of data sizes, GB")
    ap.add_argument("--memcaps", default="none", help="comma list: none or a cap such as 1G, 512M")
    ap.add_argument("--repeats", type=int, default=3)
    ap.add_argument("--only", help="comma list of plan labels")
    ap.add_argument("--formats", default="varlit", help="comma list of engines")
    ap.add_argument("--out", default=str(HERE / "target/scale"))
    ap.add_argument("--gate", action="store_true", help="wait for a healthy disk before each size")
    ap.add_argument("--resume", action="store_true", help="skip runs already recorded in DIR")
    ap.add_argument("--seed", type=int, default=81)
    ap.add_argument("--device-flush", choices=["full", "os"], default="full")
    a = ap.parse_args()
    sizes = [float(s) for s in a.sizes.split(",")]
    caps = a.memcaps.split(",")
    for cap in caps:
        if cap != "none" and (cap[-1:] not in harness.UNITS or not cap[:-1].replace(".", "", 1).isdigit()):
            ap.error(f"memory cap {cap!r}: use none or a number with K, M or G")
    only = a.only.split(",") if a.only else None
    formats = a.formats.split(",")
    plan = [p for p in harness.PLAN if not only or p[0] in only]
    if only and len(plan) != len(only):
        ap.error(f"unknown label in --only; plan labels: {[p[0] for p in harness.PLAN]}")
    if not harness.BIN.exists():
        sys.exit(f"build the harness first: cargo build --release --manifest-path {HERE / 'Cargo.toml'}")
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    results = out / "results.jsonl"
    done = set()
    if a.resume and results.exists():
        for line in results.read_text().splitlines():
            r = json.loads(line) if line.strip() else {}
            # A run skipped for lack of disk is tried again.
            if r and not r.get("discarded") and not str(r.get("skipped", "")).startswith("free disk"):
                done.add(key(r))
    elif results.exists() and results.stat().st_size:
        sys.exit(f"{results} exists: pass --resume to continue it, or choose another --out")
    sha, host = git_sha(), machine()
    for rep in range(a.repeats):
        order = sizes[:]
        random.Random(a.seed * 1000 + rep).shuffle(order)
        for data_gb in order:
            while True:
                if a.gate:
                    harness.wait_healthy(out)
                probe = harness.control(out)
                rows = []
                for cap in caps:
                    for label, scen, extra, engines in plan:
                        for fmt in engines:
                            if fmt not in formats:
                                continue
                            row = {"label": label, "scenario": scen, "format": fmt, "data_gb": data_gb,
                                   "memcap": cap, "rep": rep}
                            if key(row) in done:
                                continue
                            rows.append(one(row, extra, out, a, probe, sha, host))
                if a.gate and rows and harness.control(out) >= 0.7:
                    print(f"disk degraded during {data_gb} GB rep{rep}; redoing", flush=True)
                    for r in rows:
                        r["discarded"] = "disk degraded"
                    append(results, rows)
                    continue
                append(results, rows)
                done.update(key(r) for r in rows)
                break
    print(f"wrote {results}; tables: python3 {HERE / 'scale_report.py'} {out}")


def append(path, rows):
    with path.open("a") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")


def one(row, extra, out, a, probe, sha, host):
    label, fmt, data_gb, cap, rep = row["label"], row["format"], row["data_gb"], row["memcap"], row["rep"]
    row.update(disk_probe_s=probe, git_sha=sha, machine=host)
    reason = preflight(label, data_gb, out)
    if reason:
        print(f"skip rep{rep} {label} {fmt} {data_gb} GB cap {cap}: {reason}", flush=True)
        row["skipped"] = reason
        return row
    d = out / f"{label}-{fmt}-{data_gb}-{cap}-{rep}"
    shutil.rmtree(d, ignore_errors=True)
    env = dict(os.environ, FB_DATA_GB=str(data_gb), FB_DEVICE_FLUSH=a.device_flush, **extra)
    if label == "mixed-live" and data_gb > LIVE_MAX_GB:
        windows = int(LIVE_MAX_GB * 1e9 / 1.04e6)
        env["FB_WINDOWS"] = str(windows)
        row["windows_capped"] = windows
    cmd = [str(harness.BIN), "bench", row["scenario"], fmt, str(d)]
    group, run_cap = None, None
    if cap != "none":
        cmd, run_cap, group = harness.cap_command(cmd, cap, run_id=f"{os.getpid()}-{label}-{rep}")
        row["memcap_applied"] = run_cap
    t = time.time()
    p = harness.run(cmd, env, run_cap)
    row["wall_s"] = time.time() - t
    peak = harness.cgroup_finish(group)
    shutil.rmtree(d, ignore_errors=True)
    if peak is not None:
        row["cgroup_peak_mb"] = peak / 2**20
    if p.returncode != 0:
        print(f"FAIL rep{rep} {label} {fmt} {data_gb} GB cap {cap}\n{p.stderr[-2000:]}", file=sys.stderr,
              flush=True)
        row.update(failed=True, error=p.stderr.strip().splitlines()[-1:] or ["?"])
        return row
    metrics = json.loads(p.stdout.strip().splitlines()[-1])
    metrics.update(row)
    print(f"rep{rep} {label:12} {fmt:8} {data_gb:6} GB cap {cap:5} {row['wall_s']:7.1f}s", flush=True)
    return metrics


if __name__ == "__main__":
    main()

# Cross-format benchmark at 10 GB, release 0.13.0

Varlit, SQLite, HDF5 and Parquet on the eight scenarios of
[`tools/format-bench`](README.md), each scaled to 10 GB of logical data, on
the 0.13.0 library code (`e7e453c`). One run per engine and scenario
(`python3 run.py --data-gb 10 --repeats 1`), tables from `report.py`
unchanged. All 29 benchmark processes exited successfully, so every oracle
check passed. The harness has its own lock file, which at `e7e453c` still
resolved the dependencies from before the 0.13.0 update (`crc32fast` 1.5.5,
`zerocopy` 0.8.63, `zstd` 0.14.3 with zstd 1.5.7); `04dc0ac` moved it to
the released versions. The A/B below measures that change.

The pass before it,
[results-10gb-20261201-prefetch.md](results-10gb-20261201-prefetch.md), ran
the same library code at `86a9d2f`, before the dependency update, on a
different host (kernel build `fc-v1045`; this one is `fc-v1362`). Between
the two passes SQLite's own numbers moved by up to 60 % in some rows
(`mixed-live` late windows 34.54 to 13.85 %), so the two passes are not
comparable row by row. Compare engines within one pass, and revisions with
the A/B below.

## Hardware and software

| | |
| --- | --- |
| Host | Cloud session container, Firecracker microVM on KVM |
| CPU | Intel Xeon Processor @ 2.10 GHz, 4 vCPUs, 1 thread per core, L3 260 MiB |
| Memory | 15 GiB, no swap |
| Disk | virtio block device `/dev/vda`, ext4 (`rw,relatime,discard`), mq-deadline scheduler; 22 GB writable for the session at the start |
| Disk probe | 1000 × 4 KiB `pwrite` + `fdatasync`: 0.386, 0.294, 0.232 s before the pass; 0.239 s after |
| OS | Linux 6.18.44 (`fc-v1362`) |
| Toolchain | rustc 1.100.0, release builds |
| Durability | `device_flush: full`; on Linux this is the plain `fsync`/`fdatasync` for every engine |
| Cold reads | page cache evicted with `posix_fadvise(DONTNEED)`; `evict-check` went from 100 % to 0 % resident |

The run was not gated (`--gate` off). The grid scenario runs under a 4 GiB
memory cap; the other scenarios run without a cap. Nothing else ran on the
host during the pass.

## Results

Times are wall clock; MB is the file size on disk at the end.

### grid: 6-D f32 array, growing time axis, 4 GiB memory cap (HDF5's case) (10 GB)

| engine | all reads s | time series ms | 16 sub-cubes ms | ensemble means ms | write s | MB |
|---|---|---|---|---|---|---|
| varlit | 1.55 | 48 | 841 | 41 | 25.1 | 9979 |
| hdf5 | 1.13 | 45 | 544 | 55 | 21.8 | 9935 |
| sqlite | 1.49 | 60 | 778 | 38 | 41.5 | 11352 |
| parquet | 3.36 | 117 | 1897 | 99 | 45.5 | 9996 |

### oltp: accounts with dense ids, durable transfers (SQLite's case) (10 GB)

| engine | 1000 txn s | txn p99 ms | 20k cold points s | 20k warm points s | 200 branch sums s | load s | MB |
|---|---|---|---|---|---|---|---|
| varlit | 0.65 | 1.92 | 1.14 | 0.110 | 0.119 | 33.0 | 10859 |
| sqlite | 1.59 | 25.28 | 2.06 | 0.111 | 0.073 | 256.2 | 11685 |
| hdf5 | 2.17 | 5.10 | 7.69 | 2.199 | 0.235 | 33.0 | 10017 |
| parquet | 6.96 | 12.52 | 227.66 | 213.613 | 2.231 | 46.5 | 11628 |

### oltp-sparse: the same accounts with sparse 64-bit keys (10 GB)

| engine | 1000 txn s | txn p99 ms | 20k cold points s | 20k warm points s | 200 branch sums s | load s | MB |
|---|---|---|---|---|---|---|---|
| varlit | 1.05 | 1.96 | 1.81 | 0.169 | 0.159 | 234.3 | 13688 |
| sqlite | 1.31 | 17.78 | 1.59 | 0.089 | 0.056 | 215.4 | 13758 |
| hdf5 | 8.28 | 15.45 | 16.51 | 8.058 | 0.196 | 27.7 | 11556 |

### analytics: append-only 12-column table, cold queries (Parquet's case) (10 GB)

| engine | Q1 group-by s | Q2 20 ranges s | write s | MB |
|---|---|---|---|---|
| varlit | 4.232 | 0.081 | 32.2 | 6140 |
| parquet | 4.390 | 0.058 | 35.0 | 6108 |
| sqlite | 69.713 | 0.104 | 102.0 | 11427 |
| hdf5 | 5.102 | 0.086 | 23.7 | 6218 |

### mixed: three typed streams flat out, four live followers (Varlit's case) (10 GB)

| engine | x real time | publish p99 ms | inconsistent views | late reader catch-up s | write s | MB |
|---|---|---|---|---|---|---|
| varlit | 5.27 | 37.99 | 0 | 11.29 | 18.3 | 9972 |
| sqlite | 1.92 | 120.60 | 0 | 11.45 | 50.1 | 9988 |
| hdf5 | 4.74 | 59.64 | 67 | 12.35 | 20.3 | 9992 |
| parquet | 1.28 | 199.57 | 0 | 39.59 | 75.1 | 20083 |

### mixed-live: the same in real time, 10 ms freshness, every window durable (10 GB)

| engine | late windows % | B-only follower late % | seen before durable % | inconsistent views | publish p99 ms | MB |
|---|---|---|---|---|---|---|
| varlit | 3.82 | 3.69 | 0.01 | 0 | 5.86 | 9972 |
| sqlite | 13.85 | 12.00 | 22.24 | 0 | 24.49 | 9988 |
| hdf5 | 1.37 | 1.21 | 90.38 | 94 | 7.23 | 9992 |
| parquet | 92.78 | 78.18 | 21.85 | 0 | 142.89 | 20156 |

### cells: fixed 1 KiB cells updated in place, 64 per atomic update, four followers (10 GB)

| engine | updates/s | follower lag p99 ms | torn + corrupt reads | growth MB | initial load s | MB |
|---|---|---|---|---|---|---|
| varlit | 468 | 5.88 | 0 | 17 | 15.0 | 10101 |
| sqlite | 327 | 2.26 | 0 | -1 | 77.1 | 13369 |
| hdf5 | 197 | 4.59 | 2663 | 0 | 45.9 | 10077 |

### sim: grid fields and variable particle lists, 1024 cells a step, two followers (10 GB)

| engine | steps/s | publish p99 ms | follower lag p99 ms | torn + corrupt reads | growth MB | initial load s | MB |
|---|---|---|---|---|---|---|---|
| varlit | 10.4 | 26.48 | 30.47 | 0 | 954 | 72.3 | 12656 |
| sqlite | 15.3 | 766.40 | 32.27 | 0 | 666 | 77.2 | 11760 |
| hdf5 | 3.2 | 269.45 | 19.63 | 574156 | 70 | 189.1 | 10532 |

## Observations

- **oltp.** Varlit took 0.65 s for 1000 durable transfers (SQLite 1.59 s)
  with a p99 of 1.92 ms (SQLite 25.28 ms), and 33.0 s to load (SQLite
  256.2 s). Cold point reads took 1.14 s (SQLite 2.06 s) and warm point reads
  0.110 s (SQLite 0.111 s). SQLite took less time on branch sums (0.073 s
  against 0.119 s).
- **oltp-sparse.** Varlit took 1.05 s for the transfers (SQLite 1.31 s) with a
  p99 of 1.96 ms (SQLite 17.78 ms). SQLite took less time on cold point reads
  (1.59 s against 1.81 s), warm point reads (0.089 s against 0.169 s), branch
  sums (0.056 s against 0.159 s) and the load (215.4 s against 234.3 s).
- **grid.** HDF5 took the least time for all reads (1.13 s; SQLite 1.49 s,
  Varlit 1.55 s, Parquet 3.36 s), the time series (45 ms; Varlit 48 ms), the
  sub-cubes (544 ms; SQLite 778 ms, Varlit 841 ms) and the write (21.8 s;
  Varlit 25.1 s). SQLite took the least for the ensemble means (38 ms; Varlit
  41 ms).
- **analytics.** Varlit took 4.232 s for the group-by (Parquet 4.390 s) and
  0.081 s for the range queries (Parquet 0.058 s).
- **mixed / mixed-live.** Varlit kept up at 5.27 × real time with the lowest
  publish p99 (37.99 ms), showed no inconsistent views and 0.01 % of windows
  before they were durable. HDF5 showed 67 and 94 inconsistent views and
  exposed 90 % of windows before they were durable. In `mixed-live` HDF5 had
  fewer late windows (1.37 % against Varlit's 3.82 %).
- **cells.** Varlit made 468 updates per second, SQLite 327, HDF5 197; SQLite
  had the lower follower lag p99 (2.26 ms against 5.88 ms). The Varlit file
  grew 17 MB during the updates: write-ahead ring segments, which
  `ring_growth` bounds (see the
  [format author guide](../../docs/format-author-guide.md)). HDF5 followers
  read 2663 torn or corrupt cells.
- **sim.** SQLite made 15.3 steps per second, Varlit 10.4, HDF5 3.2. Varlit's
  publish p99 was 26 ms (SQLite 766 ms). In the pass before, on the other
  host, SQLite made 8.7 and Varlit 13.4; the A/B below shows no change in
  Varlit's `sim` from the dependency update (−1.8 %, ranges overlapping).
  HDF5 followers read 574156 torn or corrupt values.

## Varlit A/B: dependency update

The 0.13.0 dependency update moves `crc32fast` to 1.5.6, `zerocopy` to
0.8.66 and `zstd` to 0.14.5 (zstd 1.6.0). Base is the harness built at
`e7e453c` (old versions in the harness lock file), head the harness built at
`04dc0ac` (new versions); the library and harness source are the same. Both
were built with `--no-default-features`, and the two binaries differ. `ab.py`
ran each side three times per scenario, alternating, at 1 GB. All 42
processes exited successfully.

old-deps vs new-deps, 3 alternating runs per side, 1 GB per scenario. Median (min to max); change is head vs base. Flagged only when the ranges do not overlap and the medians differ by 5 % or more.

### oltp: accounts with dense ids, durable transfers (SQLite's case)

| metric | base | head | change | |
|---|---|---|---|---|
| 1000 txn s | 0.32 (0.26 to 0.34) | 0.32 (0.27 to 0.34) | +0.3% |  |
| txn p99 ms | 0.74 (0.74 to 1.82) | 0.50 (0.46 to 0.61) | -32.4% | improvement |
| 20k cold points s | 0.97 (0.88 to 23.04) | 0.79 (0.78 to 0.85) | -17.7% | improvement |
| 20k warm points s | 0.077 (0.067 to 0.088) | 0.072 (0.072 to 0.085) | -5.3% |  |
| 200 branch sums s | 0.063 (0.060 to 0.078) | 0.059 (0.058 to 0.085) | -5.5% |  |
| load s | 2.7 (2.7 to 2.8) | 2.8 (2.7 to 2.9) | +2.4% |  |
| MB | 1101 (1101 to 1101) | 1101 (1101 to 1101) | +0.0% |  |

### oltp-sparse: the same accounts with sparse 64-bit keys

| metric | base | head | change | |
|---|---|---|---|---|
| 1000 txn s | 0.81 (0.80 to 0.96) | 0.84 (0.77 to 1.01) | +3.3% |  |
| txn p99 ms | 1.36 (1.27 to 2.23) | 2.32 (0.88 to 3.57) | +69.7% |  |
| 20k cold points s | 0.96 (0.95 to 1.15) | 0.93 (0.76 to 1.01) | -3.1% |  |
| 20k warm points s | 0.095 (0.090 to 0.097) | 0.093 (0.091 to 0.136) | -2.1% |  |
| 200 branch sums s | 0.088 (0.082 to 0.092) | 0.087 (0.086 to 0.103) | -0.3% |  |
| load s | 14.1 (13.9 to 15.1) | 14.9 (13.9 to 16.4) | +6.1% |  |
| MB | 1391 (1391 to 1391) | 1391 (1391 to 1391) | +0.0% |  |

### analytics: append-only 12-column table, cold queries (Parquet's case)

| metric | base | head | change | |
|---|---|---|---|---|
| Q1 group-by s | 0.419 (0.363 to 0.482) | 0.374 (0.368 to 0.380) | -10.6% |  |
| Q2 20 ranges s | 0.064 (0.063 to 0.080) | 0.070 (0.068 to 0.088) | +9.3% |  |
| write s | 3.9 (3.8 to 4.1) | 3.9 (3.8 to 4.5) | +1.9% |  |
| MB | 612 (612 to 612) | 612 (612 to 612) | +0.0% |  |

### mixed: three typed streams flat out, four live followers (Varlit's case)

| metric | base | head | change | |
|---|---|---|---|---|
| x real time | 5.59 (4.87 to 5.60) | 5.47 (3.72 to 5.52) | -2.2% |  |
| publish p99 ms | 20.72 (20.21 to 22.37) | 21.17 (19.79 to 279.69) | +2.2% |  |
| inconsistent views | 0 (0 to 0) | 0 (0 to 0) | +0.0% |  |
| late reader catch-up s | 1.15 (1.15 to 1.33) | 1.22 (1.16 to 1.25) | +5.7% |  |
| write s | 1.7 (1.7 to 2.0) | 1.8 (1.7 to 2.6) | +2.2% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### mixed-live: the same in real time, 10 ms freshness, every window durable

| metric | base | head | change | |
|---|---|---|---|---|
| late windows % | 0.10 (0.10 to 0.73) | 0.49 (0.28 to 1.12) | +366.7% |  |
| B-only follower late % | 0.10 (0.10 to 0.62) | 0.52 (0.21 to 1.14) | +400.0% |  |
| seen before durable % | 0.00 (0.00 to 0.02) | 0.00 (0.00 to 0.02) | +0.0% |  |
| inconsistent views | 0 (0 to 0) | 0 (0 to 0) | +0.0% |  |
| publish p99 ms | 3.74 (3.33 to 4.37) | 4.12 (3.31 to 4.36) | +10.2% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### cells: fixed 1 KiB cells updated in place, 64 per atomic update, four followers

| metric | base | head | change | |
|---|---|---|---|---|
| updates/s | 627 (615 to 634) | 627 (566 to 646) | +0.1% |  |
| follower lag p99 ms | 2.49 (1.94 to 2.77) | 2.23 (2.13 to 2.33) | -10.4% |  |
| growth MB | 35 (35 to 35) | 35 (35 to 35) | +0.0% |  |
| initial load s | 2.3 (2.2 to 2.3) | 2.3 (2.2 to 2.4) | +1.8% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### sim: grid fields and variable particle lists, 1024 cells a step, two followers

| metric | base | head | change | |
|---|---|---|---|---|
| steps/s | 19.2 (19.0 to 20.1) | 19.1 (17.0 to 19.2) | -0.6% |  |
| publish p99 ms | 24.26 (17.63 to 27.32) | 28.15 (18.06 to 37.19) | +16.0% |  |
| follower lag p99 ms | 27.11 (20.15 to 30.81) | 32.28 (24.00 to 40.10) | +19.1% |  |
| growth MB | 308 (308 to 308) | 308 (308 to 308) | +0.0% |  |
| initial load s | 7.1 (6.4 to 7.3) | 7.4 (6.8 to 7.9) | +4.2% |  |
| MB | 1493 (1493 to 1493) | 1493 (1493 to 1493) | +0.0% |  |

No row was flagged as a regression. The two `oltp` rows flagged as
improvements have a base run far off the others (cold point reads 23.04 s
against 0.88 and 0.97 s), and the A/A below flagged rows of the same size in
the other direction with no change in code, so neither is attributed to the
update.

## A/A: the noise of a three-run A/B on this host

Before the harness lock file was updated, an A/B of the harness built at
`353aaba` against the one built at `e7e453c` was meant to measure the
dependency update. The two binaries were byte-identical, so it compared one
binary with itself, three runs per side, then six for `oltp`:

pre-deps vs e7e453c, 3 alternating runs per side, 1 GB per scenario. Median (min to max); change is head vs base. Flagged only when the ranges do not overlap and the medians differ by 5 % or more.

### oltp: accounts with dense ids, durable transfers (SQLite's case)

| metric | base | head | change | |
|---|---|---|---|---|
| 1000 txn s | 0.28 (0.23 to 0.29) | 0.31 (0.30 to 0.48) | +9.5% | regression |
| txn p99 ms | 0.42 (0.39 to 0.43) | 0.55 (0.43 to 4.20) | +28.8% | regression |
| 20k cold points s | 0.77 (0.59 to 0.80) | 0.88 (0.83 to 0.95) | +14.8% | regression |
| 20k warm points s | 0.062 (0.060 to 0.071) | 0.072 (0.062 to 0.078) | +16.3% |  |
| 200 branch sums s | 0.060 (0.057 to 0.066) | 0.060 (0.057 to 0.071) | +0.9% |  |
| load s | 2.9 (2.7 to 3.1) | 2.8 (2.7 to 3.1) | -4.5% |  |
| MB | 1101 (1101 to 1101) | 1101 (1101 to 1101) | +0.0% |  |

### oltp-sparse: the same accounts with sparse 64-bit keys

| metric | base | head | change | |
|---|---|---|---|---|
| 1000 txn s | 0.86 (0.82 to 0.87) | 0.89 (0.87 to 0.94) | +3.5% |  |
| txn p99 ms | 1.03 (0.95 to 1.20) | 1.04 (0.99 to 1.65) | +0.7% |  |
| 20k cold points s | 0.92 (0.90 to 0.93) | 0.93 (0.90 to 0.95) | +1.0% |  |
| 20k warm points s | 0.092 (0.088 to 0.116) | 0.088 (0.088 to 0.098) | -4.8% |  |
| 200 branch sums s | 0.088 (0.087 to 0.129) | 0.094 (0.085 to 0.117) | +7.5% |  |
| load s | 13.6 (13.6 to 14.0) | 13.7 (13.5 to 13.9) | +0.4% |  |
| MB | 1391 (1391 to 1391) | 1391 (1391 to 1391) | +0.0% |  |

### analytics: append-only 12-column table, cold queries (Parquet's case)

| metric | base | head | change | |
|---|---|---|---|---|
| Q1 group-by s | 0.458 (0.374 to 0.550) | 0.371 (0.351 to 0.402) | -19.2% |  |
| Q2 20 ranges s | 0.066 (0.063 to 0.077) | 0.066 (0.063 to 0.067) | +0.1% |  |
| write s | 4.0 (3.8 to 4.1) | 4.0 (3.9 to 4.3) | +0.3% |  |
| MB | 612 (612 to 612) | 612 (612 to 612) | +0.0% |  |

### mixed: three typed streams flat out, four live followers (Varlit's case)

| metric | base | head | change | |
|---|---|---|---|---|
| x real time | 5.48 (5.04 to 5.52) | 5.43 (5.04 to 5.68) | -0.9% |  |
| publish p99 ms | 23.74 (22.47 to 32.92) | 22.00 (20.90 to 50.32) | -7.3% |  |
| inconsistent views | 0 (0 to 0) | 0 (0 to 0) | +0.0% |  |
| late reader catch-up s | 1.17 (1.13 to 1.23) | 1.19 (1.13 to 1.19) | +1.9% |  |
| write s | 1.8 (1.7 to 1.9) | 1.8 (1.7 to 1.9) | +0.9% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### mixed-live: the same in real time, 10 ms freshness, every window durable

| metric | base | head | change | |
|---|---|---|---|---|
| late windows % | 0.59 (0.00 to 1.73) | 0.75 (0.00 to 0.95) | +26.5% |  |
| B-only follower late % | 0.52 (0.00 to 1.77) | 0.73 (0.00 to 0.94) | +40.0% |  |
| seen before durable % | 0.02 (0.00 to 0.02) | 0.00 (0.00 to 0.00) | -100.0% |  |
| inconsistent views | 0 (0 to 0) | 0 (0 to 0) | +0.0% |  |
| publish p99 ms | 3.90 (3.09 to 4.96) | 4.31 (2.77 to 5.77) | +10.6% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### cells: fixed 1 KiB cells updated in place, 64 per atomic update, four followers

| metric | base | head | change | |
|---|---|---|---|---|
| updates/s | 651 (642 to 703) | 713 (644 to 739) | +9.6% |  |
| follower lag p99 ms | 2.09 (1.90 to 3.11) | 2.59 (1.90 to 4.46) | +24.2% |  |
| growth MB | 35 (35 to 35) | 35 (35 to 35) | +0.0% |  |
| initial load s | 2.3 (2.3 to 2.3) | 2.3 (2.3 to 2.4) | +0.5% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### sim: grid fields and variable particle lists, 1024 cells a step, two followers

| metric | base | head | change | |
|---|---|---|---|---|
| steps/s | 19.9 (18.9 to 20.4) | 19.5 (18.9 to 19.6) | -1.8% |  |
| publish p99 ms | 22.30 (20.71 to 25.90) | 23.61 (23.07 to 24.77) | +5.9% |  |
| follower lag p99 ms | 26.29 (24.14 to 28.50) | 26.90 (25.77 to 27.90) | +2.3% |  |
| growth MB | 308 (308 to 308) | 308 (308 to 308) | +0.0% |  |
| initial load s | 6.7 (6.7 to 6.9) | 6.8 (6.6 to 6.9) | +1.4% |  |
| MB | 1493 (1493 to 1493) | 1493 (1493 to 1493) | +0.0% |  |

pre-deps vs e7e453c, 6 alternating runs per side, 1 GB per scenario. Median (min to max); change is head vs base. Flagged only when the ranges do not overlap and the medians differ by 5 % or more.

### oltp: accounts with dense ids, durable transfers (SQLite's case)

| metric | base | head | change | |
|---|---|---|---|---|
| 1000 txn s | 0.26 (0.23 to 0.28) | 0.27 (0.23 to 0.34) | +4.4% |  |
| txn p99 ms | 0.44 (0.37 to 0.51) | 0.53 (0.38 to 0.70) | +20.6% |  |
| 20k cold points s | 0.83 (0.61 to 0.90) | 0.82 (0.74 to 0.89) | -1.1% |  |
| 20k warm points s | 0.060 (0.058 to 0.062) | 0.064 (0.059 to 0.086) | +7.3% |  |
| 200 branch sums s | 0.057 (0.056 to 0.058) | 0.059 (0.058 to 0.083) | +3.7% |  |
| load s | 2.8 (2.7 to 3.0) | 2.8 (2.7 to 2.9) | +1.2% |  |
| MB | 1101 (1101 to 1101) | 1101 (1101 to 1101) | +0.0% |  |

With identical code, three runs per side flagged three `oltp` rows as
regressions (transfer p99 +28.8 %, cold point reads +14.8 %), and six runs per
side flagged none. A single flag from a three-run A/B on this host is not
evidence of a change.

## Reproducing

```
cargo build --release --locked --manifest-path tools/format-bench/Cargo.toml
tools/format-bench/target/release/varlit-format-bench evict-check RUN_DIR
cd tools/format-bench
python3 run.py --data-gb 10 --repeats 1 --out RUN_DIR
python3 report.py RUN_DIR
python3 ab.py --base BASE_BIN --head HEAD_BIN --base-label old-deps \
  --head-label new-deps --data-gb 1 --repeats 3 \
  --only oltp,oltp-sparse,analytics,mixed,mixed-live,cells,sim --out AB_DIR
```

The run needs about 22 GB of free disk; files are removed after each engine.
The raw `results.jsonl` files were kept in the session only.

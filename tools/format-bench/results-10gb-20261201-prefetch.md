# Cross-format benchmark at 10 GB, 2026-12-01 (slot prefetch)

Superseded by [results-10gb-0.13.0.md](results-10gb-0.13.0.md), which ran the
released code (`e7e453c`, the same library code with updated dependencies).
This pass and its A/B against `d2b34df` remain the measurement of the slot
prefetch for cold matrix cell reads.

Varlit, SQLite, HDF5 and Parquet on the eight scenarios of
[`tools/format-bench`](README.md), each scaled to 10 GB of logical data, on
the library and harness at `86a9d2f` (the slot prefetch). One run per engine and scenario
(`python3 run.py --data-gb 10 --repeats 1`), tables from `report.py`
unchanged. All 29 benchmark processes exited successfully, so every oracle
check passed.

The pass before it, [results-10gb-20261201.md](results-10gb-20261201.md), ran
at `d2b34df` on the same session's host (kernel build `fc-v1045`) a few hours
earlier; the change between the two is the slot prefetch for cold matrix cell
reads (see the A/B below). Compare engines within one pass, and revisions
with the A/B.

## Hardware and software

| | |
| --- | --- |
| Host | Cloud session container, Firecracker microVM on KVM |
| CPU | Intel Xeon Processor @ 2.10 GHz, 4 vCPUs, 1 thread per core, L3 260 MiB |
| Memory | 15 GiB, no swap |
| Disk | virtio block device `/dev/vda`, ext4 (`rw,relatime,discard`), mq-deadline scheduler; 22 GB writable for the session at the start |
| Disk probe | 1000 × 4 KiB `pwrite` + `fdatasync`: 0.194, 0.233, 0.205 s before the pass; 0.180 s after |
| OS | Linux 6.18.44 (`fc-v1045`) |
| Toolchain | rustc 1.100.0, release builds |
| Durability | `device_flush: full`; on Linux this is the plain `fsync`/`fdatasync` for every engine |
| Cold reads | page cache evicted with `posix_fadvise(DONTNEED)`; `evict-check` went from 100 % to 0 % resident |

The run was not gated (`--gate` off). The grid scenario runs under a 4 GiB
memory cap; the other scenarios run without a cap. A low-priority test build
(`nice -n 19`, two jobs, a few minutes) ran on the same host while the
`cells` and `sim` scenarios of the pass were running.

## Results

Times are wall clock; MB is the file size on disk at the end.

### grid: 6-D f32 array, growing time axis, 4 GiB memory cap (favors HDF5)

| engine | all reads s | time series ms | 16 sub-cubes ms | ensemble means ms | write s | MB |
|---|---|---|---|---|---|---|
| varlit | 1.71 | 47 | 955 | 53 | 22.8 | 9979 |
| hdf5 | 1.97 | 43 | 1011 | 68 | 22.0 | 9935 |
| sqlite | 1.77 | 68 | 937 | 53 | 60.9 | 11352 |
| parquet | 2.38 | 68 | 1191 | 74 | 38.6 | 9996 |

### oltp: accounts with dense ids, durable transfers (favors SQLite)

| engine | 1000 txn s | txn p99 ms | 20k cold points s | 20k warm points s | 200 branch sums s | load s | MB |
|---|---|---|---|---|---|---|---|
| varlit | 0.40 | 1.26 | 1.29 | 0.110 | 0.087 | 31.3 | 10859 |
| sqlite | 1.25 | 21.47 | 1.25 | 0.099 | 0.075 | 190.9 | 11685 |
| hdf5 | 2.42 | 8.32 | 6.85 | 2.051 | 0.238 | 28.7 | 10017 |
| parquet | 6.70 | 11.70 | 138.00 | 126.483 | 1.226 | 41.7 | 11628 |

### oltp-sparse: the same accounts with sparse 64-bit keys

| engine | 1000 txn s | txn p99 ms | 20k cold points s | 20k warm points s | 200 branch sums s | load s | MB |
|---|---|---|---|---|---|---|---|
| varlit | 1.40 | 2.81 | 2.28 | 0.134 | 0.157 | 163.5 | 13688 |
| sqlite | 1.93 | 24.44 | 1.56 | 0.131 | 0.072 | 212.3 | 13758 |
| hdf5 | 9.16 | 13.76 | 19.40 | 9.362 | 0.265 | 35.7 | 11556 |

### analytics: append-only 12-column table, cold queries (favors Parquet)

| engine | Q1 group-by s | Q2 20 ranges s | write s | MB |
|---|---|---|---|---|
| varlit | 4.424 | 0.077 | 35.2 | 6140 |
| parquet | 4.509 | 0.068 | 37.9 | 6108 |
| sqlite | 85.238 | 0.128 | 99.6 | 11427 |
| hdf5 | 5.445 | 0.089 | 25.0 | 6218 |

### mixed: three typed streams flat out, four live followers (favors Varlit)

| engine | x real time | publish p99 ms | inconsistent views | late reader catch-up s | write s | MB |
|---|---|---|---|---|---|---|
| varlit | 4.11 | 44.79 | 0 | 14.60 | 23.4 | 9972 |
| sqlite | 1.69 | 145.12 | 0 | 13.48 | 57.0 | 9988 |
| hdf5 | 3.33 | 86.09 | 44 | 17.04 | 28.9 | 9992 |
| parquet | 1.03 | 272.06 | 0 | 44.67 | 93.3 | 20083 |

### mixed-live: the same in real time, 10 ms freshness, every window durable

| engine | late windows % | B-only follower late % | seen before durable % | inconsistent views | publish p99 ms | MB |
|---|---|---|---|---|---|---|
| varlit | 2.86 | 2.72 | 0.01 | 0 | 5.80 | 9972 |
| sqlite | 34.54 | 31.59 | 30.12 | 0 | 58.99 | 9988 |
| hdf5 | 5.13 | 4.83 | 89.87 | 146 | 12.78 | 9992 |
| parquet | 100.00 | 99.86 | 13.35 | 0 | 228.46 | 20098 |

### cells: fixed 1 KiB cells updated in place, 64 per atomic update, four followers

| engine | updates/s | follower lag p99 ms | torn + corrupt reads | growth MB | initial load s | MB |
|---|---|---|---|---|---|---|
| varlit | 355 | 4.33 | 0 | 17 | 24.7 | 10101 |
| sqlite | 365 | 3.30 | 0 | -1 | 88.3 | 13369 |
| hdf5 | 129 | 5.15 | 3456 | 0 | 67.1 | 10077 |

### sim: grid fields and variable particle lists, 1024 cells a step, two followers

| engine | steps/s | publish p99 ms | follower lag p99 ms | torn + corrupt reads | growth MB | initial load s | MB |
|---|---|---|---|---|---|---|---|
| varlit | 13.4 | 58.78 | 64.96 | 0 | 954 | 75.0 | 12656 |
| sqlite | 8.7 | 2215.32 | 67.49 | 0 | 666 | 89.0 | 11760 |
| hdf5 | 2.8 | 328.76 | 22.77 | 710328 | 70 | 173.4 | 10532 |


## Observations

- **oltp.** Varlit took 0.40 s for 1000 durable transfers (SQLite 1.25 s) with
  a p99 of 1.26 ms (SQLite 21.47 ms), and 31.3 s to load (SQLite 190.9 s).
  Cold point reads were even: 1.29 s against SQLite's 1.25 s. In the pass
  before the prefetch they took 2.00 s (SQLite 1.19 s).
- **oltp-sparse.** Varlit took 1.40 s for the transfers (SQLite 1.93 s) with a
  p99 of 2.81 ms (SQLite 24.44 ms). SQLite took less time on cold point reads
  (1.56 s against 2.28 s) and branch sums (0.072 s against 0.157 s).
- **grid.** Varlit measured the lowest time for all reads (1.71 s; SQLite
  1.77 s, HDF5 1.97 s) and tied SQLite on the ensemble means (53 ms); HDF5 the lowest for the time
  series (43 ms against 47 ms) and the write (22.0 s against 22.8 s); SQLite
  the lowest for the sub-cubes (937 ms against 955 ms).
- **analytics.** Varlit took 4.424 s for the group-by (Parquet 4.509 s) and
  0.077 s for the range queries (Parquet 0.068 s).
- **mixed / mixed-live.** Varlit showed no inconsistent views and 0.01 % of
  windows before they were durable; HDF5 showed 44 and 146 inconsistent views
  and exposed 90 % of windows before they were durable.
- **cells.** SQLite made 365 updates per second, Varlit 355, HDF5 129. The
  Varlit file grew 17 MB during the updates: write-ahead ring segments, which
  `ring_growth` bounds (see the
  [format author guide](../../docs/format-author-guide.md)). HDF5 followers
  read 3456 torn or corrupt cells.
- **sim.** Varlit made 13.4 steps per second (SQLite 8.7, HDF5 2.8) with a
  publish p99 of 59 ms (SQLite 2215 ms). In the pass before, SQLite made 20.4
  steps per second; Varlit made 13.4 in both. HDF5 followers read 710328
  torn or corrupt values.

## Varlit A/B: 0.13.0 against `d2b34df`

Varlit only, on this host, right after the pass. Base `d2b34df` and head
(the 0.13.0 code) were each built with their own harness
(`--no-default-features`), then `ab.py` ran each side three times per
scenario, alternating, at 1 GB. All 42 processes exited successfully.

d2b34df vs 353aaba, 3 alternating runs per side, 1 GB per scenario. Median (min to max); change is head vs base. Flagged only when the ranges do not overlap and the medians differ by 5 % or more.

### oltp: accounts with dense ids, durable transfers (SQLite's case)

| metric | base | head | change | |
|---|---|---|---|---|
| 1000 txn s | 0.34 (0.30 to 0.37) | 0.32 (0.31 to 0.37) | -6.7% |  |
| txn p99 ms | 0.88 (0.53 to 1.57) | 0.71 (0.62 to 0.72) | -20.1% |  |
| 20k cold points s | 1.42 (1.42 to 1.46) | 0.92 (0.89 to 0.94) | -35.4% | improvement |
| 20k warm points s | 0.064 (0.061 to 0.064) | 0.069 (0.068 to 0.074) | +8.5% | regression |
| 200 branch sums s | 0.057 (0.055 to 0.069) | 0.067 (0.067 to 0.073) | +17.2% |  |
| load s | 3.2 (3.1 to 3.3) | 3.1 (3.0 to 3.2) | -2.7% |  |
| MB | 1101 (1101 to 1101) | 1101 (1101 to 1101) | +0.0% |  |

### oltp-sparse: the same accounts with sparse 64-bit keys

| metric | base | head | change | |
|---|---|---|---|---|
| 1000 txn s | 1.07 (1.04 to 1.11) | 1.03 (1.00 to 1.07) | -3.0% |  |
| txn p99 ms | 2.22 (2.14 to 2.83) | 1.84 (1.65 to 3.30) | -16.8% |  |
| 20k cold points s | 1.09 (1.04 to 1.11) | 1.12 (1.04 to 1.27) | +2.1% |  |
| 20k warm points s | 0.107 (0.096 to 0.129) | 0.104 (0.100 to 0.131) | -2.2% |  |
| 200 branch sums s | 0.110 (0.102 to 0.137) | 0.099 (0.098 to 0.106) | -10.4% |  |
| load s | 13.9 (13.5 to 15.0) | 14.1 (13.0 to 14.9) | +1.4% |  |
| MB | 1391 (1391 to 1391) | 1391 (1391 to 1391) | +0.0% |  |

### analytics: append-only 12-column table, cold queries (Parquet's case)

| metric | base | head | change | |
|---|---|---|---|---|
| Q1 group-by s | 0.443 (0.424 to 0.524) | 0.468 (0.447 to 0.476) | +5.5% |  |
| Q2 20 ranges s | 0.075 (0.074 to 0.101) | 0.082 (0.071 to 0.107) | +9.2% |  |
| write s | 4.2 (4.1 to 4.5) | 4.2 (4.1 to 4.5) | -1.6% |  |
| MB | 612 (612 to 612) | 612 (612 to 612) | +0.0% |  |

### mixed: three typed streams flat out, four live followers (Varlit's case)

| metric | base | head | change | |
|---|---|---|---|---|
| x real time | 4.46 (4.40 to 4.69) | 4.42 (4.11 to 4.58) | -0.8% |  |
| publish p99 ms | 25.65 (25.17 to 25.76) | 27.87 (27.20 to 36.43) | +8.7% | regression |
| inconsistent views | 0 (0 to 0) | 0 (0 to 0) | +0.0% |  |
| late reader catch-up s | 1.36 (1.33 to 1.43) | 1.35 (1.34 to 1.41) | -1.1% |  |
| write s | 2.2 (2.1 to 2.2) | 2.2 (2.1 to 2.3) | +0.8% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### mixed-live: the same in real time, 10 ms freshness, every window durable

| metric | base | head | change | |
|---|---|---|---|---|
| late windows % | 0.03 (0.00 to 0.31) | 0.58 (0.02 to 1.23) | +1575.0% |  |
| B-only follower late % | 0.00 (0.00 to 0.31) | 0.52 (0.00 to 0.94) | +0.0% |  |
| seen before durable % | 0.00 (0.00 to 0.00) | 0.00 (0.00 to 0.00) | +0.0% |  |
| inconsistent views | 0 (0 to 0) | 0 (0 to 0) | +0.0% |  |
| publish p99 ms | 4.24 (4.03 to 5.17) | 3.88 (3.85 to 4.82) | -8.6% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### cells: fixed 1 KiB cells updated in place, 64 per atomic update, four followers

| metric | base | head | change | |
|---|---|---|---|---|
| updates/s | 610 (599 to 615) | 615 (538 to 625) | +0.9% |  |
| follower lag p99 ms | 2.50 (2.43 to 2.65) | 2.99 (2.70 to 7.93) | +19.9% | regression |
| growth MB | 35 (35 to 35) | 35 (35 to 35) | +0.0% |  |
| initial load s | 2.6 (2.5 to 2.8) | 2.5 (2.5 to 2.5) | -2.6% |  |
| MB | 997 (997 to 997) | 997 (997 to 997) | +0.0% |  |

### sim: grid fields and variable particle lists, 1024 cells a step, two followers

| metric | base | head | change | |
|---|---|---|---|---|
| steps/s | 17.0 (15.7 to 17.3) | 16.6 (16.0 to 17.1) | -2.4% |  |
| publish p99 ms | 48.45 (30.61 to 49.31) | 49.72 (46.88 to 49.82) | +2.6% |  |
| follower lag p99 ms | 51.51 (38.69 to 52.62) | 52.80 (49.43 to 53.13) | +2.5% |  |
| growth MB | 308 (308 to 308) | 308 (308 to 308) | +0.0% |  |
| initial load s | 6.8 (6.7 to 6.9) | 6.5 (6.3 to 6.7) | -4.7% |  |
| MB | 1493 (1493 to 1493) | 1493 (1493 to 1493) | +0.0% |  |


The prefetch took 35 % off cold point reads (1.42 to 0.92 s). It costs a
system call per cell read when the page is cached: warm point reads took
8.5 % longer (0.064 to 0.069 s for 20,000 reads). Two other rows are
flagged. `mixed` publish p99 (+8.7 %, 25.7 to 27.9 ms) uses no matrix, so the
change does not touch it. `cells` follower lag p99 (+19.9 %) has one head run
at 7.93 ms and the other two at 2.70 and 2.99 ms (base 2.43 to 2.65 ms). Its
followers read with `read_matrix_run_bytes_into`, which does not issue the
hint; on that path the change adds only the bookkeeping of the chunk offset
cache when a pass settles. The cause of the slower run is open.

## Reproducing

```
cargo build --release --locked --manifest-path tools/format-bench/Cargo.toml
tools/format-bench/target/release/varlit-format-bench evict-check RUN_DIR
cd tools/format-bench
python3 run.py --data-gb 10 --repeats 1 --out RUN_DIR
python3 report.py RUN_DIR
python3 ab.py --base BASE_BIN --head HEAD_BIN --base-label d2b34df \
  --head-label 0.13.0 --data-gb 1 --repeats 3 \
  --only oltp,oltp-sparse,analytics,mixed,mixed-live,cells,sim --out AB_DIR
```

The run needs about 22 GB of free disk; files are removed after each engine.
The raw `results.jsonl` files were kept in the session only.

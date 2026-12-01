# Benchmarks: purpose, method and results

This page is the entry point for Varlit's performance numbers: why they are
measured, how, and what the latest runs found. The harness and its full
scenario definitions are in [`tools/format-bench`](../tools/format-bench/README.md).

## Read this first: Varlit is a different file format in each scenario

SQLite, HDF5 and Parquet each write one file format, and any reader of that
format opens any of their files. Varlit does not: it is a library for
declaring file formats. Each scenario declares its own format with
`varlit_format!` (its own magic, block types and storage layout: matrix
blocks, keyed storage, finite-keyed records or a native append log), and
each Varlit number below was measured on the format declared for that
scenario.

A Varlit file is read by the reader generated from the same declaration.
A reader generated for another scenario's format refuses the file
(`InvalidMagic`, and `SchemaHashMismatch` where the format pins its schema
hash); there is no general reader that opens every scenario's file. The
comparison is therefore between one general-purpose format per engine and a
Varlit format built for each workload.

| Scenario | Varlit format used (magic) | Storage layout | Declaration |
| --- | --- | --- | --- |
| grid | `GRID6F32` | matrix block, one array chunk per cell, the first axis grows | [`grid/vl_matrix.rs`](../tools/format-bench/src/grid/vl_matrix.rs) |
| oltp | `BANKMTX1` | matrix blocks, one account per cell, branch index as two more matrix blocks | [`oltp/vl_matrix.rs`](../tools/format-bench/src/oltp/vl_matrix.rs) |
| oltp-sparse | `BANKROW1` | keyed storage (`keyed_storage: in_place`), one record per account key | [`oltp/vl_keyed.rs`](../tools/format-bench/src/oltp/vl_keyed.rs) |
| analytics | one format per candidate layout | finite-keyed records, one per column chunk, zstd, zone-map record per row group | [`analytics/vl.rs`](../tools/format-bench/src/analytics/vl.rs) |
| mixed, mixed-live | `MIXEDNSB` | native append log, one record per type per burst, explicit transaction markers with a single-barrier durable commit | [`mixed/vl_native.rs`](../tools/format-bench/src/mixed/vl_native.rs) |
| cells | `CELLGRID` | matrix block, 1 KiB cells overwritten in place | [`cells/varlit_matrix.rs`](../tools/format-bench/src/cells/varlit_matrix.rs) |
| sim | `SIMGRID1` (`SIMROWS1` for the `keyed` candidates) | a matrix block for the fixed fields and keyed storage for the particle lists, sharing one write-ahead ring (or keyed storage alone, one record per cell) | [`sim/vl.rs`](../tools/format-bench/src/sim/vl.rs) |

## Purpose

1. **Know where Varlit stands, honestly.** Each competing format is measured
   on the workload it was designed for: HDF5 on chunked n-d arrays, SQLite on
   transactional point updates, Parquet on column analytics. Varlit is not
   expected to win those; the point is to know by how much it loses, and to
   find what to fix.
2. **Check Varlit's own cases.** High-rate typed streams with live followers
   (`mixed`, `mixed-live`), bounded cells updated in place (`cells`) and
   checkpoints of a running simulation (`sim`) are what Varlit is for.
   There it must win on throughput and freshness while never showing a
   reader an inconsistent or torn state.
3. **Catch regressions between Varlit revisions.** `ab.py` runs two builds
   alternately on one machine and flags a change only when the run ranges do
   not overlap and the medians differ by 5 % or more.

Correctness is part of every number: each run is checked against an
in-memory oracle, and a mismatch fails the run instead of producing a figure.

## Method

| Scenario | Designed for | What is measured |
| --- | --- | --- |
| `grid` | HDF5 | 6-D f32 array with a growing time axis; cold full reads, time series, sub-cubes, ensemble means, write |
| `oltp` | SQLite | accounts with dense ids; 1000 durable transfers (total and p99), cold and warm point reads, branch sums, load |
| `oltp-sparse` | SQLite | the same accounts with sparse 64-bit keys |
| `analytics` | Parquet | append-only 12-column table; cold group-by and range queries, write |
| `mixed` | Varlit | three typed streams written flat out, four live followers; throughput, publish p99, inconsistent views |
| `mixed-live` | Varlit | the same in real time with a 10 ms freshness bound and every window durable; late windows, views seen before durable |
| `cells` | Varlit matrix | fixed 1 KiB cells updated in place, 64 per atomic update, four followers; update rate, follower lag, torn or corrupt reads |
| `sim` | Varlit matrix and keyed storage | a grid whose cells carry a fixed field and a particle list that changes length; 1024 cells per atomic, durable step, two followers; steps per second, follower lag, space growth, torn or corrupt reads. `FB_OBJECTS` adds objects that appear and disappear |

Every setting
(environment variables, candidate layouts) is listed in the harness
[README](../tools/format-bench/README.md#settings).

Rules that apply to every engine:

- **Same durability.** A write counts only once it is durable, and every
  engine syncs at the same level, chosen with `--device-flush`: `full` (the
  default) flushes the drive cache (`F_FULLFSYNC` on macOS, SQLite with
  `fullfsync`), `os` stops at the operating system's sync for all of them.
  The two differ only on macOS.
- **Cold reads are cold.** The page cache is evicted before cold reads
  (`posix_fadvise` on Linux, `msync(MS_INVALIDATE)` on macOS, an unbuffered
  open on Windows); `varlit-format-bench evict-check` proves it on the host.
- **Real disks.** Runs use a real disk, never tmpfs; `--gate` repeats a run
  whose disk probe slowed down during it.
- **Medians of repeats**, with every raw record kept in `results.jsonl`.
- Numbers from different machines or operating systems are not comparable
  row by row; compare engines within one run, and revisions with `ab.py`.

## Latest results

Two runs, one per machine. Each table lists, per metric, the value every
engine measured in each run. Compare engines within one run only: the two
machines differ in hardware, data size and sync cost, so a value from one run
says nothing about the other.

| Run | Machine | Data | Repeats | Varlit | Full report |
| --- | --- | --- | --- | --- | --- |
| macOS 1 GB (2026-12-01) | Mac mini, Apple M4 (10 cores), 16 GiB, internal SSD, APFS | 1 GB per scenario (grid 2 GiB) | 3, median | `d2b34df`, before the cold-read prefetch | [results-mac/20261201.md](../tools/format-bench/results-mac/20261201.md) |
| Linux 10 GB (2026-12-01) | Cloud VM, Intel Xeon 2.10 GHz (4 vCPUs), 15 GiB, virtio disk, ext4 | 10 GB per scenario | 1 | 0.13.0 | [results-10gb-0.13.0.md](../tools/format-bench/results-10gb-0.13.0.md) |

Both runs use `device_flush: full` (on macOS, `F_FULLFSYNC` and SQLite
`fullfsync`). Every benchmark process exited successfully, so every oracle
check passed (87 on macOS, 29 on Linux), and the page cache check went from
100 % to 0 % resident on both. Neither run was gated: the Mac's disk probe
(3.9 s per 1000 full flushes) exceeds the gate. On macOS `grid` ran without a
memory cap; on Linux it ran under a 4 GiB cap. A `-` means the engine is not
run in that scenario.

The macOS run predates the last change of 0.13.0: a cold matrix cell read
now asks for the cell's slot before it reads the tile header, so the two
pages are fetched together. On Linux that took 35 % off `oltp` cold point
reads at 1 GB and 36 % at 10 GB (2.00 to 1.29 s); the macOS `oltp` cold point
values below do not include it. The `cells` growth is write-ahead ring
segments, bounded by `ring_growth` (default 12 % of the file; see the
[format author guide](format-author-guide.md)).

### grid

6-D f32 array with a growing time axis; reads are cold.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| All reads (s, lower is better) | macOS 1 GB | 2.49 | 2.91 | 1.32 | 2.55 |
| All reads (s, lower is better) | Linux 10 GB | 1.71 | 1.77 | 1.97 | 2.38 |
| Time series (ms, lower is better) | macOS 1 GB | 27 | 29 | 26 | 27 |
| Time series (ms, lower is better) | Linux 10 GB | 47 | 68 | 43 | 68 |
| 16 sub-cubes (ms, lower is better) | macOS 1 GB | 1702 | 2020 | 910 | 1741 |
| 16 sub-cubes (ms, lower is better) | Linux 10 GB | 955 | 937 | 1011 | 1191 |
| Ensemble means (ms, lower is better) | macOS 1 GB | 55 | 123 | 41 | 80 |
| Ensemble means (ms, lower is better) | Linux 10 GB | 53 | 53 | 68 | 74 |
| Write (s, lower is better) | macOS 1 GB | 7.9 | 15.6 | 3.3 | 7.7 |
| Write (s, lower is better) | Linux 10 GB | 22.8 | 60.9 | 22.0 | 38.6 |
| File size (MB) | macOS 1 GB | 2171 | 2459 | 2164 | 2161 |
| File size (MB) | Linux 10 GB | 9979 | 11352 | 9935 | 9996 |

### oltp

Accounts with dense ids; durable transfers, point reads, aggregates.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| 1000 transfers (s, lower is better) | macOS 1 GB | 4.41 | 5.23 | 6.60 | 10.27 |
| 1000 transfers (s, lower is better) | Linux 10 GB | 0.40 | 1.25 | 2.42 | 6.70 |
| Transfer p99 (ms, lower is better) | macOS 1 GB | 9.09 | 59.62 | 10.04 | 13.45 |
| Transfer p99 (ms, lower is better) | Linux 10 GB | 1.26 | 21.47 | 8.32 | 11.70 |
| 20k cold point reads (s, lower is better) | macOS 1 GB | 3.59 | 1.79 | 2.88 | 10.75 |
| 20k cold point reads (s, lower is better) | Linux 10 GB | 1.29 | 1.25 | 6.85 | 138.00 |
| 20k warm point reads (s, lower is better) | macOS 1 GB | 0.035 | 0.049 | 0.800 | 5.644 |
| 20k warm point reads (s, lower is better) | Linux 10 GB | 0.110 | 0.099 | 2.051 | 126.483 |
| 200 branch sums (s, lower is better) | macOS 1 GB | 0.034 | 0.025 | 0.077 | 0.140 |
| 200 branch sums (s, lower is better) | Linux 10 GB | 0.087 | 0.075 | 0.238 | 1.226 |
| Load (s, lower is better) | macOS 1 GB | 1.2 | 9.4 | 1.1 | 2.2 |
| Load (s, lower is better) | Linux 10 GB | 31.3 | 190.9 | 28.7 | 41.7 |
| File size (MB) | macOS 1 GB | 1101 | 1136 | 1002 | 1167 |
| File size (MB) | Linux 10 GB | 10859 | 11685 | 10017 | 11628 |

### oltp-sparse

The same accounts with sparse 64-bit keys (Parquet not run).

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| 1000 transfers (s, lower is better) | macOS 1 GB | 5.12 | 4.98 | 7.89 | - |
| 1000 transfers (s, lower is better) | Linux 10 GB | 1.40 | 1.93 | 9.16 | - |
| Transfer p99 (ms, lower is better) | macOS 1 GB | 7.04 | 44.33 | 12.97 | - |
| Transfer p99 (ms, lower is better) | Linux 10 GB | 2.81 | 24.44 | 13.76 | - |
| 20k cold point reads (s, lower is better) | macOS 1 GB | 2.03 | 1.59 | 6.13 | - |
| 20k cold point reads (s, lower is better) | Linux 10 GB | 2.28 | 1.56 | 19.40 | - |
| 20k warm point reads (s, lower is better) | macOS 1 GB | 0.058 | 0.052 | 3.678 | - |
| 20k warm point reads (s, lower is better) | Linux 10 GB | 0.134 | 0.131 | 9.362 | - |
| 200 branch sums (s, lower is better) | macOS 1 GB | 0.059 | 0.028 | 0.079 | - |
| 200 branch sums (s, lower is better) | Linux 10 GB | 0.157 | 0.072 | 0.265 | - |
| Load (s, lower is better) | macOS 1 GB | 9.3 | 10.5 | 1.0 | - |
| Load (s, lower is better) | Linux 10 GB | 163.5 | 212.3 | 35.7 | - |
| File size (MB) | macOS 1 GB | 1404 | 1344 | 1156 | - |
| File size (MB) | Linux 10 GB | 13688 | 13758 | 11556 | - |

### analytics

Append-only 12-column table; cold queries.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Q1 group-by (s, lower is better) | macOS 1 GB | 0.265 | 3.937 | 0.296 | 0.272 |
| Q1 group-by (s, lower is better) | Linux 10 GB | 4.424 | 85.238 | 5.445 | 4.509 |
| Q2 20 range queries (s, lower is better) | macOS 1 GB | 0.039 | 0.005 | 0.039 | 0.034 |
| Q2 20 range queries (s, lower is better) | Linux 10 GB | 0.077 | 0.128 | 0.089 | 0.068 |
| Write (s, lower is better) | macOS 1 GB | 1.5 | 5.0 | 1.0 | 1.4 |
| Write (s, lower is better) | Linux 10 GB | 35.2 | 99.6 | 25.0 | 37.9 |
| File size (MB) | macOS 1 GB | 625 | 1141 | 630 | 617 |
| File size (MB) | Linux 10 GB | 6140 | 11427 | 6218 | 6108 |

### mixed

Three typed streams written as fast as possible, four live followers.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Throughput (multiple of real time, higher is better) | macOS 1 GB | 9.30 | 2.73 | 9.20 | 1.29 |
| Throughput (multiple of real time, higher is better) | Linux 10 GB | 4.11 | 1.69 | 3.33 | 1.03 |
| Publish p99 (ms, lower is better) | macOS 1 GB | 39.60 | 70.31 | 45.07 | 161.27 |
| Publish p99 (ms, lower is better) | Linux 10 GB | 44.79 | 145.12 | 86.09 | 272.06 |
| Inconsistent views seen by followers (should be 0) | macOS 1 GB | 0 | 0 | 9 | 0 |
| Inconsistent views seen by followers (should be 0) | Linux 10 GB | 0 | 0 | 44 | 0 |
| Late reader catch-up (s, lower is better) | macOS 1 GB | 0.44 | 0.92 | 0.51 | 1.77 |
| Late reader catch-up (s, lower is better) | Linux 10 GB | 14.60 | 13.48 | 17.04 | 44.67 |
| Write (s, lower is better) | macOS 1 GB | 1.0 | 3.5 | 1.0 | 7.5 |
| Write (s, lower is better) | Linux 10 GB | 23.4 | 57.0 | 28.9 | 93.3 |
| File size (MB) | macOS 1 GB | 998 | 1004 | 1003 | 2007 |
| File size (MB) | Linux 10 GB | 9972 | 9988 | 9992 | 20083 |

### mixed-live

The same streams in real time, 10 ms freshness bound, every window durable.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Late windows (%, lower is better) | macOS 1 GB | 2.53 | 69.54 | 0.40 | 100.00 |
| Late windows (%, lower is better) | Linux 10 GB | 2.86 | 34.54 | 5.13 | 100.00 |
| B-only follower late (%, lower is better) | macOS 1 GB | 2.19 | 67.33 | 0.21 | 100.00 |
| B-only follower late (%, lower is better) | Linux 10 GB | 2.72 | 31.59 | 4.83 | 99.86 |
| Windows seen before durable (%, should be 0) | macOS 1 GB | 0.00 | 23.83 | 100.00 | 21.66 |
| Windows seen before durable (%, should be 0) | Linux 10 GB | 0.01 | 30.12 | 89.87 | 13.35 |
| Inconsistent views (should be 0) | macOS 1 GB | 0 | 0 | 5 | 0 |
| Inconsistent views (should be 0) | Linux 10 GB | 0 | 0 | 146 | 0 |
| Publish p99 (ms, lower is better) | macOS 1 GB | 9.67 | 41.01 | 10.51 | 59.28 |
| Publish p99 (ms, lower is better) | Linux 10 GB | 5.80 | 58.99 | 12.78 | 228.46 |
| File size (MB) | macOS 1 GB | 1007 | 1005 | 1009 | 2010 |
| File size (MB) | Linux 10 GB | 9972 | 9988 | 9992 | 20098 |

### cells

Fixed 1 KiB cells updated in place, 64 per atomic update, four followers (Parquet cannot update in place).

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Updates per second (higher is better) | macOS 1 GB | 228 | 188 | 316 | - |
| Updates per second (higher is better) | Linux 10 GB | 355 | 365 | 129 | - |
| Follower lag p99 (ms, lower is better) | macOS 1 GB | 4.78 | 7.96 | 0.85 | - |
| Follower lag p99 (ms, lower is better) | Linux 10 GB | 4.33 | 3.30 | 5.15 | - |
| Torn or corrupt reads (should be 0) | macOS 1 GB | 0 | 0 | 1773 | - |
| Torn or corrupt reads (should be 0) | Linux 10 GB | 0 | 0 | 3456 | - |
| File growth during updates (MB, lower is better) | macOS 1 GB | 50 | -1 | 0 | - |
| File growth during updates (MB, lower is better) | Linux 10 GB | 17 | -1 | 0 | - |
| Initial load (s, lower is better) | macOS 1 GB | 1.5 | 5.7 | 3.5 | - |
| Initial load (s, lower is better) | Linux 10 GB | 24.7 | 88.3 | 67.1 | - |
| File size (MB) | macOS 1 GB | 1013 | 1258 | 959 | - |
| File size (MB) | Linux 10 GB | 10101 | 13369 | 10077 | - |

### sim

Grid fields and variable particle lists, 1024 cells a step, two followers (Parquet not run).

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Steps per second (higher is better) | macOS 1 GB | 8.3 | 15.6 | 1.5 | - |
| Steps per second (higher is better) | Linux 10 GB | 13.4 | 8.7 | 2.8 | - |
| Publish p99 (ms, lower is better) | macOS 1 GB | 61.09 | 1359.58 | 1784.22 | - |
| Publish p99 (ms, lower is better) | Linux 10 GB | 58.78 | 2215.32 | 328.76 | - |
| Follower lag p99 (ms, lower is better) | macOS 1 GB | 62.64 | 37.42 | 6.48 | - |
| Follower lag p99 (ms, lower is better) | Linux 10 GB | 64.96 | 67.49 | 22.77 | - |
| Torn or corrupt reads (should be 0) | macOS 1 GB | 0 | 0 | 303640 | - |
| Torn or corrupt reads (should be 0) | Linux 10 GB | 0 | 0 | 710328 | - |
| File growth during steps (MB, lower is better) | macOS 1 GB | 302 | 251 | 17 | - |
| File growth during steps (MB, lower is better) | Linux 10 GB | 954 | 666 | 70 | - |
| Initial load (s, lower is better) | macOS 1 GB | 7.1 | 5.6 | 11.0 | - |
| Initial load (s, lower is better) | Linux 10 GB | 75.0 | 89.0 | 173.4 | - |
| File size (MB) | macOS 1 GB | 1506 | 1351 | 1061 | - |
| File size (MB) | Linux 10 GB | 12656 | 11760 | 10532 | - |

## Where Varlit is behind

Every metric (file size aside) where another engine measured a better value
than Varlit in the tables above. Where that engine also failed a correctness
check in the same scenario, the failure is listed beside its value.

| Scenario | Metric | Run | Varlit | Best value |
| --- | --- | --- | --- | --- |
| grid | All reads (s) | macOS 1 GB | 2.49 | HDF5 1.32 |
| grid | Time series (ms) | macOS 1 GB | 27 | HDF5 26 |
| grid | Time series (ms) | Linux 10 GB | 47 | HDF5 43 |
| grid | 16 sub-cubes (ms) | macOS 1 GB | 1702 | HDF5 910 |
| grid | 16 sub-cubes (ms) | Linux 10 GB | 955 | SQLite 937 |
| grid | Ensemble means (ms) | macOS 1 GB | 55 | HDF5 41 |
| grid | Write (s) | macOS 1 GB | 7.9 | HDF5 3.3 |
| grid | Write (s) | Linux 10 GB | 22.8 | HDF5 22.0 |
| oltp | 20k cold point reads (s) | macOS 1 GB | 3.59 | SQLite 1.79 |
| oltp | 20k cold point reads (s) | Linux 10 GB | 1.29 | SQLite 1.25 |
| oltp | 20k warm point reads (s) | Linux 10 GB | 0.110 | SQLite 0.099 |
| oltp | 200 branch sums (s) | macOS 1 GB | 0.034 | SQLite 0.025 |
| oltp | 200 branch sums (s) | Linux 10 GB | 0.087 | SQLite 0.075 |
| oltp | Load (s) | macOS 1 GB | 1.2 | HDF5 1.1 |
| oltp | Load (s) | Linux 10 GB | 31.3 | HDF5 28.7 |
| oltp-sparse | 1000 transfers (s) | macOS 1 GB | 5.12 | SQLite 4.98 |
| oltp-sparse | 20k cold point reads (s) | macOS 1 GB | 2.03 | SQLite 1.59 |
| oltp-sparse | 20k cold point reads (s) | Linux 10 GB | 2.28 | SQLite 1.56 |
| oltp-sparse | 20k warm point reads (s) | macOS 1 GB | 0.058 | SQLite 0.052 |
| oltp-sparse | 20k warm point reads (s) | Linux 10 GB | 0.134 | SQLite 0.131 |
| oltp-sparse | 200 branch sums (s) | macOS 1 GB | 0.059 | SQLite 0.028 |
| oltp-sparse | 200 branch sums (s) | Linux 10 GB | 0.157 | SQLite 0.072 |
| oltp-sparse | Load (s) | macOS 1 GB | 9.3 | HDF5 1.0 |
| oltp-sparse | Load (s) | Linux 10 GB | 163.5 | HDF5 35.7 |
| analytics | Q2 20 range queries (s) | macOS 1 GB | 0.039 | SQLite 0.005 |
| analytics | Q2 20 range queries (s) | Linux 10 GB | 0.077 | Parquet 0.068 |
| analytics | Write (s) | macOS 1 GB | 1.5 | HDF5 1.0 |
| analytics | Write (s) | Linux 10 GB | 35.2 | HDF5 25.0 |
| mixed | Late reader catch-up (s) | Linux 10 GB | 14.60 | SQLite 13.48 |
| mixed-live | Late windows (%) | macOS 1 GB | 2.53 | HDF5 0.40; windows seen before durable: 100.00; inconsistent views: 5 |
| mixed-live | B-only follower late (%) | macOS 1 GB | 2.19 | HDF5 0.21; windows seen before durable: 100.00; inconsistent views: 5 |
| cells | Updates per second | macOS 1 GB | 228 | HDF5 316; torn or corrupt reads: 1773 |
| cells | Updates per second | Linux 10 GB | 355 | SQLite 365 |
| cells | Follower lag p99 (ms) | macOS 1 GB | 4.78 | HDF5 0.85; torn or corrupt reads: 1773 |
| cells | Follower lag p99 (ms) | Linux 10 GB | 4.33 | SQLite 3.30 |
| cells | File growth during updates (MB) | macOS 1 GB | 50 | SQLite -1 |
| cells | File growth during updates (MB) | Linux 10 GB | 17 | SQLite -1 |
| sim | Steps per second | macOS 1 GB | 8.3 | SQLite 15.6 |
| sim | Follower lag p99 (ms) | macOS 1 GB | 62.64 | HDF5 6.48; torn or corrupt reads: 303640 |
| sim | Follower lag p99 (ms) | Linux 10 GB | 64.96 | HDF5 22.77; torn or corrupt reads: 710328 |
| sim | File growth during steps (MB) | macOS 1 GB | 302 | HDF5 17; torn or corrupt reads: 303640 |
| sim | File growth during steps (MB) | Linux 10 GB | 954 | HDF5 70; torn or corrupt reads: 710328 |
| sim | Initial load (s) | macOS 1 GB | 7.1 | SQLite 5.6 |

Varlit's `mixed` throughput on the Mac ranged from 5.74 to 10.38 times real
time across the three A/B runs of `d2b34df` (and from 3.2 to 10.4 in the
previous Mac run); the cause is open.

## Rerunning

```sh
cargo build --release --locked --manifest-path tools/format-bench/Cargo.toml
tools/format-bench/target/release/varlit-format-bench evict-check /abs/real-disk/dir
python3 tools/format-bench/run.py --data-gb 1 --repeats 3 --gate --out /abs/real-disk/dir
python3 tools/format-bench/report.py /abs/real-disk/dir
```

Add results for a new host under `tools/format-bench/results-<host>/` and a
row to this page.

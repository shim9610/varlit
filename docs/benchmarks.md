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
| mixed, mixed-live | `MIXEDNSB` | native append log, one record per type per burst, explicit transaction markers with a single-barrier durable commit, transactions kept whole (`max_transaction_bytes: inf`) | [`mixed/vl_native.rs`](../tools/format-bench/src/mixed/vl_native.rs) |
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

### Scaling study

The tables below compare engines at one size. A scaling study asks a
different question of one engine: how its costs per operation change as the
data grows from well inside memory to several times the memory it may use,
and, where a cost bends, whether the structure (more pages visited, more read
calls per lookup) or the hardware (the working set leaving the page cache,
more bytes read from the device per lookup) caused it. `scale.py` runs the
scenarios at several sizes (`--sizes 0.25,0.5,1,2,4,10`) and memory caps
(`--memcaps none,1G`), repeated with the sizes in a shuffled order; the
harness
[README](../tools/format-bench/README.md#scaling-study) lists its options and
recorded fields. Per run it records:

- per phase (load, update, queries) the time, read and write system calls,
  major faults and device bytes read per operation, and the resident set and
  its peak during the phase (Linux);
- file bytes per logical byte;
- for Varlit, the engine counters `StorageStats` and `KeyedStorageStats`
  report (see the [API reference](api-reference.md#storage-engine-counters)):
  the keyed tree height, pages visited and read per lookup, splits,
  checkpoints and ring frames;
- the peak memory of the cgroup that held a capped run, the disk probe, the
  revision and the machine.

`scale_report.py` fits a log-log slope per series over the sizes whose data
is under half the memory the run had, and flags the sizes that leave the
fitted band by more than the spread of their repeats or whose local slope
exceeds the fit by more than 0.2. A flagged step in lookup time is attributed
to the hardware when device bytes per lookup jump while read calls stay flat,
and to the structure when read calls or pages visited per lookup rise.

The first full study ran at `4f9b4ea` on a 4-vCPU Linux cloud VM: Varlit
only, 0.25 to 10 GB, uncapped and under a 1 GiB cgroup v1 cap, three
repeats
([results](../tools/format-bench/results-linux/20261217-scaling.md)). The VM
flushes cheaply (ext4 `nobarrier`), so durable-write costs are understated
there; how they change with size still holds.

- In every scenario, file size grows linearly with the data and insert cost
  per operation stays flat.
- Read calls per lookup stay flat in `oltp`, `cells`, `mixed` and
  `mixed-live`. In `oltp-sparse` and `sim`, the keyed tree gains a level
  between 4 and 10 GB, adding one page per lookup, as a B-tree should.
  `analytics` queries grow with the data because each one covers a fixed
  share of the table.
- Under the 1 GiB cap, random lookups slow down once the file passes about
  1 GB, and read calls stay flat. The device reads the pages the cache no
  longer holds, so the cost comes from the hardware, not the structure.
- In `sim`, the step that checkpoints the full write-ahead ring pauses
  longer as the file grows. Step p99 is 66 ms at 0.25 GB and 540 ms at
  10 GB, with the median flat. The total checkpoint work stays about the
  same, but it is done in fewer, longer pauses. This is the pause described
  under [sim](#sim) below. Calling `checkpoint()` every step still bounds
  it at 4 GB: step p99 drops from 245 to 94 ms and 1,000 steps take the same
  time (47.3 s against 48.7 s). At 1 GB the same call gave 47 to 52 ms.
  `checkpoint_bytes` bounds the automatic one ([sim](#sim)).

## Latest results

Two runs of 0.13.0, one per machine. Each table lists, per metric, the value
every engine measured in each run. Compare engines within one run only: the
two machines differ in hardware, data size and sync cost, so a value from one
run says nothing about the other.

| Run | Machine | Data | Repeats | Full report |
| --- | --- | --- | --- | --- |
| macOS 1 GB (2026-12-08) | Mac mini, Apple M4 (10 cores), 16 GiB, internal SSD, APFS | 1 GB per scenario (grid 2 GiB) | 1 | [results-mac/0.13.0.md](../tools/format-bench/results-mac/0.13.0.md) |
| Linux 10 GB (2026-12-08) | Cloud VM, Intel Xeon 2.10 GHz (4 vCPUs), 15 GiB, virtio disk, ext4 | 10 GB per scenario | 1 | [results-10gb-0.13.0.md](../tools/format-bench/results-10gb-0.13.0.md) |

Both runs use `device_flush: full` (on macOS, `F_FULLFSYNC` and SQLite
`fullfsync`). Every benchmark process exited successfully, so every oracle
check passed (29 on each), and the page cache check went from 100 % to 0 %
resident on both. Neither run was gated: the Mac's disk probe (3.9 s per 1000
full flushes before the run, 5.3 s after) exceeds the gate. On macOS `grid` ran without a
memory cap; on Linux it ran under a 4 GiB cap. A `-` means the engine is not
run in that scenario.

0.13.0 asks for a matrix cell's slot before it reads the tile header, so a
cold single-cell read fetches both pages together. Against the commit before
it (`d2b34df`, 3 runs per side at 1 GB), `oltp` cold point reads took 35 %
less time on Linux (1.42 to 0.92 s) and 18.6 % less on macOS by median (3.56
to 2.90 s, with overlapping ranges); the A/Bs are in
[results-10gb-20261201-prefetch.md](../tools/format-bench/results-10gb-20261201-prefetch.md)
and [results-mac/20261202-prefetch.md](../tools/format-bench/results-mac/20261202-prefetch.md). The hint is a system call per read, and
costs more on macOS: warm point reads took 8.5 % longer on Linux and 27 %
longer on macOS (0.034 to 0.044 s for 20,000 reads), branch sums 26.5 %
longer on macOS. The `cells` growth is write-ahead ring segments, bounded by
`ring_growth` (default 12 % of the file; see the
[format author guide](format-author-guide.md)).

The macOS 20k cold point read rows of `oltp` and `oltp-sparse` (marked
2026-12-17) were measured again with the cold read path chosen for issue #75,
on the same Mac mini under macOS 27.2.1, as medians of 5 runs; the other
macOS rows are from the 0.13.0 run. That path is the one 0.13.0 has: on
macOS, `F_RDADVISE` before the read. Against no hint and against the kernel's
read-ahead turned off (`F_RDAHEAD`), 6 interleaved runs each, it is the
fastest for cold `oltp` point reads (2.86 s against 3.42 s without the hint)
and cold `analytics` queries (6 to 10 %), and ties on `oltp-sparse` and
`grid`; see
[results-mac/20261217-cold-read.md](../tools/format-bench/results-mac/20261217-cold-read.md).

Both runs are of the 0.13.0 library code (Linux `e7e453c`, macOS `6b57691`)
with the harness lock file from before the dependency update (`crc32fast`
1.5.5, `zerocopy` 0.8.63, `zstd` 0.14.3). Varlit-only A/Bs of the update
(`crc32fast` 1.5.6, `zerocopy` 0.8.66, `zstd` 0.14.5) flagged no regression
on Linux (3 runs per side; see the Linux report) and no row at all on macOS
(5 runs per side,
[results-mac/0.13.0-deps.md](../tools/format-bench/results-mac/0.13.0-deps.md)).
On macOS the medians of `mixed` and `sim` move by tens of percent between
runs of the same build, so their medians alone are not evidence of a change.

### grid

6-D f32 array with a growing time axis; reads are cold.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| All reads (s, lower is better) | macOS 1 GB | 1.98 | 2.91 | 1.28 | 2.78 |
| All reads (s, lower is better) | Linux 10 GB | 1.55 | 1.49 | 1.13 | 3.36 |
| Time series (ms, lower is better) | macOS 1 GB | 21 | 32 | 19 | 22 |
| Time series (ms, lower is better) | Linux 10 GB | 48 | 60 | 45 | 117 |
| 16 sub-cubes (ms, lower is better) | macOS 1 GB | 1359 | 2050 | 946 | 1902 |
| 16 sub-cubes (ms, lower is better) | Linux 10 GB | 841 | 778 | 544 | 1897 |
| Ensemble means (ms, lower is better) | macOS 1 GB | 42 | 106 | 46 | 65 |
| Ensemble means (ms, lower is better) | Linux 10 GB | 41 | 38 | 55 | 99 |
| Write (s, lower is better) | macOS 1 GB | 1.3 | 14.9 | 3.4 | 6.8 |
| Write (s, lower is better) | Linux 10 GB | 25.1 | 41.5 | 21.8 | 45.5 |
| File size (MB) | macOS 1 GB | 2171 | 2471 | 2165 | 2161 |
| File size (MB) | Linux 10 GB | 9979 | 11352 | 9935 | 9996 |

### oltp

Accounts with dense ids; durable transfers, point reads, aggregates.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| 1000 transfers (s, lower is better) | macOS 1 GB | 4.76 | 6.60 | 6.74 | 9.89 |
| 1000 transfers (s, lower is better) | Linux 10 GB | 0.65 | 1.59 | 2.17 | 6.96 |
| Transfer p99 (ms, lower is better) | macOS 1 GB | 8.86 | 79.77 | 14.41 | 14.53 |
| Transfer p99 (ms, lower is better) | Linux 10 GB | 1.92 | 25.28 | 5.10 | 12.52 |
| 20k cold point reads (s, lower is better) | macOS 1 GB, 2026-12-17 | 2.83 | 1.47 | 2.64 | 11.03 |
| 20k cold point reads (s, lower is better) | Linux 10 GB | 1.14 | 2.06 | 7.69 | 227.66 |
| 20k warm point reads (s, lower is better) | macOS 1 GB | 0.045 | 0.049 | 0.812 | 5.700 |
| 20k warm point reads (s, lower is better) | Linux 10 GB | 0.110 | 0.111 | 2.199 | 213.613 |
| 200 branch sums (s, lower is better) | macOS 1 GB | 0.047 | 0.025 | 0.075 | 0.138 |
| 200 branch sums (s, lower is better) | Linux 10 GB | 0.119 | 0.073 | 0.235 | 2.231 |
| Load (s, lower is better) | macOS 1 GB | 3.6 | 10.5 | 0.9 | 2.3 |
| Load (s, lower is better) | Linux 10 GB | 33.0 | 256.2 | 33.0 | 46.5 |
| File size (MB) | macOS 1 GB | 1101 | 1128 | 1002 | 1173 |
| File size (MB) | Linux 10 GB | 10859 | 11685 | 10017 | 11628 |

### oltp-sparse

The same accounts with sparse 64-bit keys (Parquet not run).

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| 1000 transfers (s, lower is better) | macOS 1 GB | 5.06 | 4.83 | 8.10 | - |
| 1000 transfers (s, lower is better) | Linux 10 GB | 1.05 | 1.31 | 8.28 | - |
| Transfer p99 (ms, lower is better) | macOS 1 GB | 10.15 | 42.08 | 13.06 | - |
| Transfer p99 (ms, lower is better) | Linux 10 GB | 1.96 | 17.78 | 15.45 | - |
| 20k cold point reads (s, lower is better) | macOS 1 GB, 2026-12-17 | 2.01 | 1.60 | 5.79 | - |
| 20k cold point reads (s, lower is better) | Linux 10 GB | 1.81 | 1.59 | 16.51 | - |
| 20k warm point reads (s, lower is better) | macOS 1 GB | 0.060 | 0.050 | 3.657 | - |
| 20k warm point reads (s, lower is better) | Linux 10 GB | 0.169 | 0.089 | 8.058 | - |
| 200 branch sums (s, lower is better) | macOS 1 GB | 0.058 | 0.026 | 0.080 | - |
| 200 branch sums (s, lower is better) | Linux 10 GB | 0.159 | 0.056 | 0.196 | - |
| Load (s, lower is better) | macOS 1 GB | 9.2 | 10.6 | 1.0 | - |
| Load (s, lower is better) | Linux 10 GB | 234.3 | 215.4 | 27.7 | - |
| File size (MB) | macOS 1 GB | 1395 | 1343 | 1156 | - |
| File size (MB) | Linux 10 GB | 13688 | 13758 | 11556 | - |

### analytics

Append-only 12-column table; cold queries.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Q1 group-by (s, lower is better) | macOS 1 GB | 0.250 | 3.819 | 0.291 | 0.284 |
| Q1 group-by (s, lower is better) | Linux 10 GB | 4.232 | 69.713 | 5.102 | 4.390 |
| Q2 20 range queries (s, lower is better) | macOS 1 GB | 0.036 | 0.005 | 0.039 | 0.034 |
| Q2 20 range queries (s, lower is better) | Linux 10 GB | 0.081 | 0.104 | 0.086 | 0.058 |
| Write (s, lower is better) | macOS 1 GB | 1.5 | 5.1 | 1.0 | 1.4 |
| Write (s, lower is better) | Linux 10 GB | 32.2 | 102.0 | 23.7 | 35.0 |
| File size (MB) | macOS 1 GB | 624 | 1142 | 635 | 617 |
| File size (MB) | Linux 10 GB | 6140 | 11427 | 6218 | 6108 |

### mixed

Three typed streams written as fast as possible, four live followers.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Throughput (multiple of real time, higher is better) | macOS 1 GB | 9.44 | 2.78 | 10.02 | 1.73 |
| Throughput (multiple of real time, higher is better) | Linux 10 GB | 5.27 | 1.92 | 4.74 | 1.28 |
| Publish p99 (ms, lower is better) | macOS 1 GB | 37.57 | 67.27 | 40.80 | 146.57 |
| Publish p99 (ms, lower is better) | Linux 10 GB | 37.99 | 120.60 | 59.64 | 199.57 |
| Inconsistent views seen by followers (should be 0) | macOS 1 GB | 0 | 0 | 3 | 0 |
| Inconsistent views seen by followers (should be 0) | Linux 10 GB | 0 | 0 | 67 | 0 |
| Late reader catch-up (s, lower is better) | macOS 1 GB | 0.49 | 0.94 | 0.50 | 1.66 |
| Late reader catch-up (s, lower is better) | Linux 10 GB | 11.29 | 11.45 | 12.35 | 39.59 |
| Write (s, lower is better) | macOS 1 GB | 1.0 | 3.5 | 1.0 | 5.6 |
| Write (s, lower is better) | Linux 10 GB | 18.3 | 50.1 | 20.3 | 75.1 |
| File size (MB) | macOS 1 GB | 1013 | 1004 | 999 | 2007 |
| File size (MB) | Linux 10 GB | 9972 | 9988 | 9992 | 20083 |

### mixed-live

The same streams in real time, 10 ms freshness bound, every window durable.

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Late windows (%, lower is better) | macOS 1 GB | 1.39 | 74.86 | 0.42 | 100.00 |
| Late windows (%, lower is better) | Linux 10 GB | 3.82 | 13.85 | 1.37 | 92.78 |
| B-only follower late (%, lower is better) | macOS 1 GB | 1.14 | 71.80 | 0.42 | 100.00 |
| B-only follower late (%, lower is better) | Linux 10 GB | 3.69 | 12.00 | 1.21 | 78.18 |
| Windows seen before durable (%, should be 0) | macOS 1 GB | 0.00 | 26.64 | 100.00 | 20.81 |
| Windows seen before durable (%, should be 0) | Linux 10 GB | 0.01 | 22.24 | 90.38 | 21.85 |
| Inconsistent views (should be 0) | macOS 1 GB | 0 | 0 | 6 | 0 |
| Inconsistent views (should be 0) | Linux 10 GB | 0 | 0 | 94 | 0 |
| Publish p99 (ms, lower is better) | macOS 1 GB | 5.93 | 42.68 | 10.88 | 133.86 |
| Publish p99 (ms, lower is better) | Linux 10 GB | 5.86 | 24.49 | 7.23 | 142.89 |
| File size (MB) | macOS 1 GB | 1008 | 1002 | 1009 | 2009 |
| File size (MB) | Linux 10 GB | 9972 | 9988 | 9992 | 20156 |

### cells

Fixed 1 KiB cells updated in place, 64 per atomic update, four followers (Parquet cannot update in place).

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Updates per second (higher is better) | macOS 1 GB | 277 | 259 | 312 | - |
| Updates per second (higher is better) | Linux 10 GB | 468 | 327 | 197 | - |
| Follower lag p99 (ms, lower is better) | macOS 1 GB | 4.91 | 7.74 | 0.92 | - |
| Follower lag p99 (ms, lower is better) | Linux 10 GB | 5.88 | 2.26 | 4.59 | - |
| Torn or corrupt reads (should be 0) | macOS 1 GB | 0 | 0 | 1487 | - |
| Torn or corrupt reads (should be 0) | Linux 10 GB | 0 | 0 | 2663 | - |
| File growth during updates (MB, lower is better) | macOS 1 GB | 50 | -1 | 0 | - |
| File growth during updates (MB, lower is better) | Linux 10 GB | 17 | -1 | 0 | - |
| Initial load (s, lower is better) | macOS 1 GB | 1.5 | 3.3 | 3.5 | - |
| Initial load (s, lower is better) | Linux 10 GB | 15.0 | 77.1 | 45.9 | - |
| File size (MB) | macOS 1 GB | 1013 | 1265 | 955 | - |
| File size (MB) | Linux 10 GB | 10101 | 13369 | 10077 | - |

### sim

Grid fields and variable particle lists, 1024 cells a step, two followers (Parquet not run).

| Metric | Run | Varlit | SQLite | HDF5 | Parquet |
| --- | --- | --- | --- | --- | --- |
| Steps per second (higher is better) | macOS 1 GB | 5.8 | 10.8 | 1.5 | - |
| Steps per second (higher is better) | Linux 10 GB | 10.4 | 15.3 | 3.2 | - |
| Publish p99 (ms, lower is better) | macOS 1 GB | 61.82 | 1961.38 | 1811.56 | - |
| Publish p99 (ms, lower is better) | Linux 10 GB | 26.48 | 766.40 | 269.45 | - |
| Follower lag p99 (ms, lower is better) | macOS 1 GB | 63.89 | 81.85 | 6.61 | - |
| Follower lag p99 (ms, lower is better) | Linux 10 GB | 30.47 | 32.27 | 19.63 | - |
| Torn or corrupt reads (should be 0) | macOS 1 GB | 0 | 0 | 304508 | - |
| Torn or corrupt reads (should be 0) | Linux 10 GB | 0 | 0 | 574156 | - |
| File growth during steps (MB, lower is better) | macOS 1 GB | 302 | 234 | 17 | - |
| File growth during steps (MB, lower is better) | Linux 10 GB | 954 | 666 | 70 | - |
| Initial load (s, lower is better) | macOS 1 GB | 10.7 | 5.2 | 11.2 | - |
| Initial load (s, lower is better) | Linux 10 GB | 72.3 | 77.2 | 189.1 | - |
| File size (MB) | macOS 1 GB | 1506 | 1349 | 1058 | - |
| File size (MB) | Linux 10 GB | 12656 | 11760 | 10532 | - |

Where a `sim` step's time goes, measured on Linux at 1 GB on 2026-12-08
(cloud VM, 1,000 steps, about 42 s):

- About 730 steps take 13 to 17 ms. About 270 steps, one in three or four,
  take about 100 ms: the write-ahead ring (16 MiB) is full and a checkpoint
  runs. Those steps are about 30 of the 42 seconds.
- One checkpoint is about 85 ms: about 50 ms is the device flush of the
  roughly 7,200 scattered pages it wrote, about 16 ms the writes
  themselves, about 10 ms reading the ring back.
- Ring size did not change throughput: 16, 32 and 64 MiB rings all ran at
  22 to 24 steps a second (three runs each), so the default stays 16 MiB.
- Incremental keyed checkpoints (copying only the oldest generations
  needed) showed no confirmed gain: 26.7 to 27.3 steps a second before,
  25.3 to 29.6 after; publish p99 57 to 69 ms before, 36 to 75 ms after
  (four runs each).
- The batch calls did not change throughput either: single puts, a batch
  and a batch sorted by key all ran within each other's range. They are a
  convenience (see the [API reference](api-reference.md)).
- A checkpoint the caller times (`VarlitFile::checkpoint`, run with
  `FB_CHECKPOINT_EVERY=1`) moves the pause out of the full-ring steps.
  Measured on Linux at 1 GB on 2026-12-12, three runs each, against the same
  build without the call: steps a second 27.6 to 28.4 (24.9 to 27.1
  without), the whole step p99 with the checkpoint 47 to 52 ms (113 to
  134 ms measured on 2026-12-11), follower lag p99 8.5 to 9.4 ms (19 to
  26 ms), publish p99 5.1 to 6.0 ms (5.2 to 6.7 ms), the step median 34 to
  35 ms (about 15 ms), no torn or corrupt reads. The checkpoints took 22 to
  23 s of the 35 to 36 s. A call every 2 steps gave a step p99 of 81 to
  84 ms, every 4 steps 128 to 159 ms.
- `checkpoint_bytes` bounds what one automatic checkpoint puts in place.
  Measured on Linux at 4 GB (60 steps a run) and in `cells` at 1 GB (6,000
  batches of 64 cells) on 2026-12-31, three runs each. The VM's disk slows
  about tenfold after sustained load; the ranges below are the runs it did
  not slow, and the number of runs is given:

  | Setting | `sim` slowest step | `sim` median step | `sim` steps/s | `sim` file growth | `cells` batches/s | `cells` staging p99 |
  | --- | --- | --- | --- | --- | --- | --- |
  | unset | 270 to 276 ms (2 runs) | 19 to 20 ms | 20.5 | 90 MB | 576 to 578 (2 runs) | 1.1 ms |
  | `8_388_608` | 121 to 124 ms (2 runs) | 47 to 49 ms | 17.3 | 126 MB | not run | not run |
  | `4_194_304` | 83 to 90 ms (2 runs) | 69 to 70 ms | 15.6 to 15.9 | 125 MB | 416 to 443 (3 runs) | 94 to 98 ms |

  `sim` wrote about the same number of ranges in place either way (121,036
  to 124,462), in 8, 30 and 54 checkpoints. In `cells` the pauses are too few
  for the p99 when unset: 8 in 6,000 batches, each about 570 ms, against
  many of about 95 ms. With the setting most `sim` steps run a small
  checkpoint, so the median step is slower while the slowest is faster. The writer never idles in either benchmark, so the
  lower rates are the most the setting costs these workloads.
- The lazy checkpoint, early ring growth and write-back hint tried for #73
  were reverted: they raised publish p99 from 5.3 to 217.5 ms and file
  growth from 308 to 413 MB
  ([design note](design/one-publication.md#outcome)).

## Where Varlit is behind

Every metric (file size aside) where another engine measured a better value
than Varlit in the tables above. Where that engine also failed a correctness
check in the same scenario, the failure is listed beside its value.

| Scenario | Metric | Run | Varlit | Best value |
| --- | --- | --- | --- | --- |
| grid | All reads (s) | macOS 1 GB | 1.98 | HDF5 1.28 |
| grid | All reads (s) | Linux 10 GB | 1.55 | HDF5 1.13 |
| grid | Time series (ms) | macOS 1 GB | 21 | HDF5 19 |
| grid | Time series (ms) | Linux 10 GB | 48 | HDF5 45 |
| grid | 16 sub-cubes (ms) | macOS 1 GB | 1359 | HDF5 946 |
| grid | 16 sub-cubes (ms) | Linux 10 GB | 841 | HDF5 544 |
| grid | Ensemble means (ms) | Linux 10 GB | 41 | SQLite 38 |
| grid | Write (s) | Linux 10 GB | 25.1 | HDF5 21.8 |
| oltp | 20k cold point reads (s) | macOS 1 GB, 2026-12-17 | 2.83 | SQLite 1.47 |
| oltp | 200 branch sums (s) | macOS 1 GB | 0.047 | SQLite 0.025 |
| oltp | 200 branch sums (s) | Linux 10 GB | 0.119 | SQLite 0.073 |
| oltp | Load (s) | macOS 1 GB | 3.6 | HDF5 0.9 |
| oltp-sparse | 1000 transfers (s) | macOS 1 GB | 5.06 | SQLite 4.83 |
| oltp-sparse | 20k cold point reads (s) | macOS 1 GB, 2026-12-17 | 2.01 | SQLite 1.60 |
| oltp-sparse | 20k cold point reads (s) | Linux 10 GB | 1.81 | SQLite 1.59 |
| oltp-sparse | 20k warm point reads (s) | macOS 1 GB | 0.060 | SQLite 0.050 |
| oltp-sparse | 20k warm point reads (s) | Linux 10 GB | 0.169 | SQLite 0.089 |
| oltp-sparse | 200 branch sums (s) | macOS 1 GB | 0.058 | SQLite 0.026 |
| oltp-sparse | 200 branch sums (s) | Linux 10 GB | 0.159 | SQLite 0.056 |
| oltp-sparse | Load (s) | macOS 1 GB | 9.2 | HDF5 1.0 |
| oltp-sparse | Load (s) | Linux 10 GB | 234.3 | HDF5 27.7 |
| analytics | Q2 20 range queries (s) | macOS 1 GB | 0.036 | SQLite 0.005 |
| analytics | Q2 20 range queries (s) | Linux 10 GB | 0.081 | Parquet 0.058 |
| analytics | Write (s) | macOS 1 GB | 1.5 | HDF5 1.0 |
| analytics | Write (s) | Linux 10 GB | 32.2 | HDF5 23.7 |
| mixed | Throughput (multiple of real time) | macOS 1 GB | 9.44 | HDF5 10.02; inconsistent views: 3 |
| mixed-live | Late windows (%) | macOS 1 GB | 1.39 | HDF5 0.42; windows seen before durable: 100.00; inconsistent views: 6 |
| mixed-live | Late windows (%) | Linux 10 GB | 3.82 | HDF5 1.37; windows seen before durable: 90.38; inconsistent views: 94 |
| mixed-live | B-only follower late (%) | macOS 1 GB | 1.14 | HDF5 0.42; windows seen before durable: 100.00; inconsistent views: 6 |
| mixed-live | B-only follower late (%) | Linux 10 GB | 3.69 | HDF5 1.21; windows seen before durable: 90.38; inconsistent views: 94 |
| cells | Updates per second | macOS 1 GB | 277 | HDF5 312; torn or corrupt reads: 1487 |
| cells | Follower lag p99 (ms) | macOS 1 GB | 4.91 | HDF5 0.92; torn or corrupt reads: 1487 |
| cells | Follower lag p99 (ms) | Linux 10 GB | 5.88 | SQLite 2.26 |
| cells | File growth during updates (MB) | macOS 1 GB | 50 | SQLite -1 |
| cells | File growth during updates (MB) | Linux 10 GB | 17 | SQLite -1 |
| sim | Steps per second | macOS 1 GB | 5.8 | SQLite 10.8 |
| sim | Steps per second | Linux 10 GB | 10.4 | SQLite 15.3 |
| sim | Follower lag p99 (ms) | macOS 1 GB | 63.89 | HDF5 6.61; torn or corrupt reads: 304508 |
| sim | Follower lag p99 (ms) | Linux 10 GB | 30.47 | HDF5 19.63; torn or corrupt reads: 574156 |
| sim | File growth during steps (MB) | macOS 1 GB | 302 | HDF5 17; torn or corrupt reads: 304508 |
| sim | File growth during steps (MB) | Linux 10 GB | 954 | HDF5 70; torn or corrupt reads: 574156 |
| sim | Initial load (s) | macOS 1 GB | 10.7 | SQLite 5.2 |

## Rerunning

```sh
cargo build --release --locked --manifest-path tools/format-bench/Cargo.toml
tools/format-bench/target/release/varlit-format-bench evict-check /abs/real-disk/dir
python3 tools/format-bench/run.py --data-gb 1 --repeats 3 --gate --out /abs/real-disk/dir
python3 tools/format-bench/report.py /abs/real-disk/dir
# scaling study, Varlit only
python3 tools/format-bench/scale.py --sizes 0.25,0.5,1,2,4,10 --memcaps none,1G \
    --repeats 3 --formats varlit --gate --resume --out /abs/real-disk/scale
python3 tools/format-bench/scale_report.py /abs/real-disk/scale
```

Add results for a new host under `tools/format-bench/results-<host>/` and a
row to this page.

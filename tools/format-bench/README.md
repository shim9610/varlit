# Cross-format benchmark: Varlit vs SQLite vs HDF5 vs Parquet

Standalone diagnostic crate (outside the workspace). Each engine contributes
the situation it was designed for: chunked n-d arrays (HDF5, `grid`),
transactional point updates (SQLite, `oltp`), column analytics (Parquet,
`analytics`), high-rate heterogeneous streams followed by several readers
(Varlit, `mixed`) and in-place updates of a bounded cell grid with followers
(the Varlit matrix, `cells`). A scenario is defined by its data and the application's
requirements; each engine is configured with the layout, sync policy and read
path listed below for that scenario. Results are verified against an in-memory
oracle; a mismatch makes that benchmark process fail.

```sh
cargo build --release --manifest-path tools/format-bench/Cargo.toml
python3 tools/format-bench/run.py --repeats 3 --gate --out /abs/real-disk/dir
python3 tools/format-bench/report.py /abs/real-disk/dir      # results tables
tools/format-bench/target/release/varlit-format-bench bench <scenario> <format> <fresh-dir>
```

The crate is its own workspace, so the binary lands under
`tools/format-bench/target/`. `run.py` runs every scenario of its plan: `grid`,
`oltp`, `oltp-sparse`, `analytics`, `mixed`, `mixed-live`, `cells` and `sim`. Select
with `--only <labels>` and `--formats <engines>`, and size the data with
`--data-gb` (default 10). `sweep_mixed.py` and `sweep_cells.py` run parameter
sweeps of `mixed` and `cells`. Build with `--no-default-features` to leave out
HDF5, which builds its C library with CMake.

### Comparing two Varlit revisions

`ab.py --base BIN --head BIN [--repeats N] [--only ..]` runs the harness built
against two library revisions alternately on one machine, Varlit engine only.
A change is flagged only when the two run ranges do not overlap, the medians
differ by 5 % or more and there were at least three runs. The manual
*Performance A/B* workflow (`.github/workflows/perf.yml`) builds both revisions
and runs it on hosted Linux and Windows runners; treat its numbers as a
comparison on that runner, not absolute figures.

Use a real disk, not tmpfs: durable publication (fsync) is part of the work.
`--gate` runs a disk probe (1000 x 4 KiB write + `fdatasync`) before and after
every repeat and redoes a repeat if the probe slowed down during it (consumer
SSDs can slow down after tens of GB of writes; this happened twice while
developing the harness).

Engines: SQLite (rusqlite `bundled`), HDF5 1.14 (`hdf5-metno` `static`, with
the Blosc-zstd filter), Parquet (arrow-rs 60), Varlit from this checkout. Each
engine has one writer thread; `mixed` adds producer threads, and `mixed`/`cells`
followers are separate processes.

## Platforms

The harness builds and runs on Linux, macOS and Windows; CI builds it on all
three and runs a small pass (`bench harness` jobs), so a platform assumption
fails there. What differs by platform is recorded in every result under
`platform`:

| | Linux / FreeBSD | macOS | Windows |
| --- | --- | --- | --- |
| Cold reads (`cold_*`, `grid`): page cache evicted by | `posix_fadvise(DONTNEED)` | `mmap` + `msync(MS_INVALIDATE)` | a `FILE_FLAG_NO_BUFFERING` open, which purges the file's cached pages |
| `grid` 4 GiB memory cap | process and page cache (systemd scope or cgroup, Linux) | none: macOS enforces no memory limit for an unprivileged process; reads still start evicted | process committed memory (Job Object); the page cache is system-wide, reads start evicted |
| Peak RSS | `getrusage` | `getrusage` | `GetProcessMemoryInfo` |
| Durable sync | `fdatasync`/`fsync` | `--device-flush full` (default): `F_FULLFSYNC` for every Rust engine and SQLite with `fullfsync` and `checkpoint_fullfsync` on; `--device-flush os`: a plain `fsync(2)` for all of them, SQLite's default | `FlushFileBuffers` |

`varlit-format-bench evict-check <dir>` writes a file, reads it, evicts it
and reports the resident fraction before and after (`mincore` on Unix); CI
runs it on every platform and requires the file to leave the cache.

`--device-flush` (environment `FB_DEVICE_FLUSH`, recorded in every result
under `platform.device_flush`) applies one durability level to every engine:
Varlit through `FormatSpec::with_device_flush`, SQLite through `fullfsync`,
Parquet, the HDF5 adapter's fsync and the tile prototype through one sync
helper. Mixing them, SQLite with a plain `fsync(2)` against Rust engines
paying `F_FULLFSYNC`, would measure the engines under different durability.
Numbers from different operating systems or machines are not comparable row
by row.

## How results are measured

- Write time includes durable completion (fsync / `sync()` / commit).
- Reads, except in `grid`, are steady state: queries on an open handle with the
  OS cache warm. `grid` reads once from a cold cache.
  Open time is excluded because handles are meant to stay open. Cold-cache and
  open numbers are still recorded in `results.json` (`cold_*`, `*_open_ms`).
- `MB` is allocated disk space for all files, sidecars included.
- `+trusted` opens every Varlit reader with
  `ReadLimits::MISSING.with_read_validation(ReadValidation::TRUSTED)`: no data CRC
  and no optional structure checks. SQLite, HDF5 and Parquet (as configured
  here) do not checksum data, so this is the like-for-like read row. Writes are
  identical with or without it.

## Scenarios and layouts

### grid (favors HDF5): 6-D chunked array larger than memory

Model output as climate and simulation codes write it: f32
`[time 64, ensemble 8, variable 4, level 16, lat 256, lon 512]` (17.2 GB),
written one time step at a time, growing the time axis (the file is not
sized up front). run.py runs this scenario in a cgroup with
`MemoryMax=4G` (page cache counts toward it; Linux only, see [Platforms](#platforms)), so the data
is about four times the memory the engine can use. `FB_GRID=small` selects a
268 MB shape for smoke tests.

Every engine stores the same chunk shape `[1, 2, 1, 4, 32, 32]` (32 KiB, one
time step per chunk). Any fixed chunking makes some directions expensive, so
instead of chosen queries the reader measures every direction: 8 lines along
each of the 6 axes, 4 planes over each of the 15 axis pairs, 16 random
sub-cubes `[8, 4, 2, 4, 64, 64]` and 4 ensemble means of a lat x lon plane.
One pass after evicting the page cache.

| format | layout |
|---|---|
| varlit | matrix block, one chunk per cell; the chunk grid maps to the 2-D keyspace as scan = (time, ensemble, variable) chunk, ch = (level, lat, lon) chunk, so chunks adjacent along lon are one `read_matrix_run_bytes_into`. Time is the outer part of scan, so a new time step appends scan rows: `with_growing_matrix_dimension("cs", 1)` (one scan row, 16.8 MB, per growing chunk record; 1/2/4/16 rows read 2.17/2.19/2.22/2.20 s and buffer up to 780 MB). Only the first axis can grow |
| hdf5 | native 6-D chunked dataset with an unlimited time axis, extended (`H5Dset_extent`) before each step; every selection is one hyperslab `H5Dread` |
| sqlite | one BLOB per chunk keyed by its linear chunk id (rowid), so each run of adjacent chunks is one rowid range scan; 32 KiB pages (best of 4/16/32/64 KiB), WAL with `synchronous=NORMAL`, durable by a final checkpoint, mmap on read |
| parquet | one row per chunk, one row group per time step, one page per chunk, page index, `RowSelectionPolicy::Selectors` (the default mask policy decodes every page) |

The append-log `varlit-indexed` layout of the old 2-D grid is gone: 524,288
chunks exceed the finite key domain limit (4096 per block).

### oltp (favors SQLite): 1M accounts, dense ids

Load 1M accounts (ids 0..n, random `branch` among 10,000). Then 1000 durable
transactions, each applying the net balance deltas of 10 random transfers
(~20 accounts). Then 20,000 point lookups and 200 per-branch SUM/COUNT.

| format | layout |
|---|---|
| varlit | matrix block, one account per cell (its 44 packed bytes) at row `id / 1024`, column `id % 1024`, so the default 32 x 32 tile fills; loaded a row at a time with `write_matrix_run_bytes`; a transaction reads, rewrites and commits each touched cell, then `sync()`; branch index as CSR in two more matrix blocks |
| sqlite | INTEGER PRIMARY KEY, index on branch built after load, `UPDATE ... SET balance = balance + ?`, WAL + FULL |
| hdf5 | one dataset per column, CSR branch index; point-selection read + write per transaction, flush + fsync (no transactional atomicity) |
| parquet | sorted base file with page index; one delta file per transaction (fsync + rename); reader replays deltas; branch index file |

### oltp-sparse: the same accounts with sparse keys

Everything as in `oltp`, but account keys are spread over the 64-bit space
(`key_of`: increasing keys about 2^24 apart with a random low part), so a
structure addressed by key cannot hold them and every engine needs a key
lookup. Accounts still arrive in key order.

| format | layout |
|---|---|
| varlit | keyed storage (`keyed_storage: in_place`, a B-tree of 4 KiB pages): one `fixed` record per account keyed by its key; a transaction gets and puts each touched account, then `sync()`; branch -> keys records |
| sqlite | as in `oltp`: the key is the INTEGER PRIMARY KEY |
| hdf5 | as in `oltp`, plus a sorted `key` dataset; a key's row is found by binary search over it |
| parquet | not run: no layout for lookups by sparse key |

### analytics (favors Parquet): wide table

4M rows x 12 columns. Q1 = `SUM(price*qty) WHERE qty > 50 GROUP BY category`
(3 of 12 columns). Q2 = 20 x `COUNT, SUM(price)` over narrow ranges of the
sorted `ts` column.

| format | layout |
|---|---|
| varlit | 128k-row column chunks as finite-keyed `(col, rg)` variable records, zstd `fast`; zone-map record per row group; dictionary codes for strings |
| parquet | zstd(1), 128k-row row groups, delta encoding for `ts`, byte-stream-split for floats, dictionary only for low-cardinality columns, row-group statistics pruning |
| hdf5 | one chunked dataset per column, Blosc-zstd(1) + shuffle, `ts` zone map |
| sqlite | `ts` as INTEGER PRIMARY KEY, normalized category table, covering index `(qty, category, price)` for Q1 |

### mixed (favors Varlit): heterogeneous typed streams with live followers

Three record types with exact field types: A `t:u64, a:[i8;10], f:[bool;3],
x:[u16;500]` at 100 kHz (~1 KB, 100 MB/s), B `t:u64, x:[f32;32], status:u16` at
10 kHz, C `t:u64, code:u32, msg:String` at 1 kHz. One producer thread per type
builds one block per 10 ms window and feeds a single writer through bounded
queues. Followers are separate processes: `FB_ALL_READERS` read every type and
check that each observation shows all types at the same boundary; one more
reads B only.

The application states requirements, not a sync schedule:

- **freshness** (`FB_FRESH_MS`): a follower must see every window within this
  time of its completion. 10 ms is a high-refresh consumer (display, control
  loop); 100 ms is a monitoring/logging consumer.
- **loss bound** (`FB_LOSS_MS`): how much of the most recent data a power loss
  may lose. 0 means everything a follower has seen is durable; 1000 means up
  to one second may be lost.

Each engine makes data visible every freshness interval and durable every
loss interval, with its cheapest mechanism for each:

| format | visible | durable |
|---|---|---|
| varlit (stream) | `sync()` (stream followers advance on the end `sync` publishes; `flush()` is not visible to them, so visibility and durability cannot be separated) | same `sync()` |
| varlit-native | `commit()` (transaction marker, no fsync) | `commit_durable()`, single-barrier commit (`transaction_marker(explicit, single_barrier)`, one `sync_all`) |
| sqlite | WAL `COMMIT` with `synchronous=NORMAL` | `synchronous=FULL` for that transaction; WAL checkpoints only at durable commits once ~4 MB accumulated (`wal_autocheckpoint=0`) |
| hdf5 | SWMR `H5Fflush` | `H5Fflush` + fsync |
| parquet | one file per type closed with its footer, then a marker renamed into place | the same, plus fsync of every file and marker since the last durable point, then the directory |

Metrics: `realtime_factor` with producers flat out (`max`, 2 s of data);
follower lag p50/p99 and the share of windows seen later than the freshness
bound (`all_late_frac`) with real-time emission (`paced`, 1 s); reader CPU
per MB decoded. A cross-type inconsistency is an observation in which the
types do not end at the same window.

### cells (favors the Varlit matrix): in-place cell updates with live followers

The situation the matrix is designed for: a bounded grid of fixed-size cells
that is overwritten in place, published atomically, and followed by readers
that must never see a half-applied update. 262,144 cells of 1 KiB (256 MiB).
Each batch overwrites 64 random cells (never cell 0) with a new version and
then cell 0 with the batch number and a timestamp; 2000 batches. Four
follower processes poll; when cell 0 shows a new batch B, the follower reads
all 64 cells of batch B (each must be at version B) and 64 random cells (each
must be at a version no newer than B and belong to that version's batch).
Each cell carries a full deterministic payload, so a cell whose bytes do not
match any whole version is counted as **corrupt**; an observation with a
wrong version or a corrupt cell is **torn**. Loss bound (`FB_LOSS_MS`) as in
`mixed`: 0 makes every batch durable, 1000 makes one durable per second.

| format | update | visible | durable |
|---|---|---|---|
| varlit-matrix | `matrix Cell { v: [u8; 1024] }`, 1024 x 256 keyspace, write the cell in place | `sync()` (the only publication; always durable) | same `sync()` |
| varlit-native | append `CellRec { id: u32, data: Vec<u8> }` per changed cell; followers keep an id -> record index updated by walking `block_chain` from the tail | `commit()` (transaction marker) | `commit_durable()` (single barrier) |
| sqlite | `INSERT OR REPLACE` of a BLOB row per cell in one transaction; readers wrap each poll in a read transaction | WAL `COMMIT`, `synchronous=NORMAL` | `synchronous=FULL`; checkpoint at durable commits past ~4 MB of WAL |
| hdf5 | (cells, 1024) u8 dataset chunked 16 x 1024, `write_slice` per cell, SWMR | `H5Fflush` | flush + fsync |
| parquet | no in-place update: **FAIL** | | |

### sim: a simulation checkpointed as it runs, with live followers

A grid of cells, each with a fixed 64-byte field and a particle list of 0 to
80 particles of 12 bytes (40 on average) whose length changes whenever the
cell changes: about 560 bytes a cell, 2,097,152 cells unless `--data-gb` sizes
it (`FB_SMALL=1`: 65,536). The whole grid is written first (timed
separately), then 1000 steps (`FB_STEPS`). A step changes 1024 random cells,
field and particle list, and then cell 0 with the step number and a
timestamp; every step is one atomic, durable publication. Two follower
processes (`FB_READERS`) poll; when cell 0 shows a new step S they read the
1024 cells of S (each at S) and 64 random cells (each at a step no newer than
S). An observation is **torn** when a cell's field and particle list come
from different steps or a cell is at the wrong step, and a read whose bytes
match no whole version is **corrupt**. A read the engine asks to repeat after
a refresh (a snapshot the writer's checkpoints moved past) is counted as a
**retry**, not an error.

| format | update | visible and durable |
|---|---|---|
| varlit | one format: `matrix Field { v: [u8; 64] }` and keyed storage `variable Particles(key = [cell]) { data: Vec<u8> }`, sharing the matrix's ring | `sync()`: both in one generation |
| sqlite | `INSERT OR REPLACE` of a row (field BLOB, particles BLOB; or two tables) per cell in one transaction, WAL, readers in a read transaction per poll | `COMMIT` at `synchronous=FULL` |
| hdf5 | (cells, 64) u8 dataset and a variable-length u8 dataset, `write_slice` per cell, SWMR | `H5Fflush` + fsync |
| parquet | no in-place update: **FAIL** | |

## Results

[docs/benchmarks.md](../../docs/benchmarks.md) summarizes the purpose, method and
latest results. The latest runs, both with sidecar-free streams, are macOS
(Apple M4, 1 GB per scenario):
[results-mac/20261127.md](results-mac/20261127.md), and Linux (4 vCPU cloud
VM, 10 GB per scenario):
[results-10gb-20261127.md](results-10gb-20261127.md). The previous Linux
10 GB pass is [results-10gb-20261118.md](results-10gb-20261118.md).
The tables below are older runs on other hosts and smaller data. They, and
the 2026-11-18 pass, were measured while stream files still had the former
`.vks` state sidecar; the varlit (stream) rows reflect it.

2026-11-11, Linux 7.0, 24 cores, NVMe ext4, rustc 1.98.1, release build, branch
`perf/bulk-primitive-codec` (Varlit 0.13.0 plus the bulk codec, single-barrier
commit and caller-buffer API). Disk-gated (disk probe 0.50 to 0.51 s). All
runs verified every record.

Single scenarios: medians of 3 gated repeats.

### Summary

| scenario | best | Varlit position |
|---|---|---|
| grid (HDF5) | Varlit and HDF5 level (all reads 2.18 vs 2.23 s); HDF5 writes fastest (16.9 s) | fastest on time series (70 vs 103 ms); only the first axis can grow (HDF5 can extend any axis); no mmap path at this size |
| oltp (SQLite), dense ids | Varlit's matrix for transactions (0.39 vs SQLite 0.70 s / 1000 txn, p99 0.79 vs 13.6 ms) and point reads; SQLite for branch aggregates (28.9 vs 49.3 ms) | aggregates 1.7x SQLite's; the file is 82 MB vs 56 (the 16 MiB ring is part of it) |
| oltp-sparse (SQLite), sparse keys | SQLite for transactions (0.73 s) and aggregates; Varlit's keyed storage for point reads (68 vs 77 ms) and p99 (7.1 vs 14.6 ms) | transactions 1.4x SQLite's |
| analytics (Parquet) | Varlit for Q1 group-by (47.6 ms); SQLite with its index for Q2 ranges (24.6 ms) | slowest on Q2 (38.5 ms vs Parquet 30.0); SQLite pays 4.7 s writes and 2.4x size |
| mixed (Varlit) | varlit-native for throughput in every cell, the only format with 0 % late windows at both freshness bounds | stream Varlit cannot use a loss bound and degrades with four followers |
| cells (Varlit matrix) | varlit-native (1522 / 6440 batches/s), then SQLite; no torn reads for either | the matrix is the slowest updater (483 batches/s at any loss bound) and grows 1.7 GB for 133 MB of updates; HDF5 readers saw torn and corrupt cells |

Late % is the share of windows a follower saw after the freshness bound in
real-time emission; 0 % means every window met it. Varlit loses clearly on
analytics range reads and, with sparse keys, on oltp throughput. The oltp
rows come from the later run below (another host).

### grid: 6-D f32 array larger than memory, growing time axis (HDF5-favored)

17.2 GB under a 4 GiB memory cap (page cache included); one pass from a cold
cache, medians of 3 gated repeats. Bold = best per row.

| selection | varlit | varlit+trusted | sqlite | hdf5 | parquet |
|---|---|---|---|---|---|
| write s | 18.8 | 17.6 | 37.4 | **16.9** | 30.1 |
| GB | 17.18 | 17.18 | 19.63 | 17.18 | 17.29 |
| peak RSS MB | 326 | 326 | **265** | 328 | 1418 |
| all reads ms | 2175.1 | **2152.2** | 3757.5 | 2233.9 | 3430.2 |
| 8 lines along time ms | 69.9 | **63.6** | 143.8 | 103.0 | 146.0 |
| 8 lines along ens ms | 4.6 | **4.1** | 8.4 | 5.2 | 7.7 |
| 8 lines along var ms | 4.3 | **4.0** | 8.8 | 4.3 | 7.6 |
| 8 lines along level ms | 3.9 | **3.8** | 8.6 | 4.2 | 7.9 |
| 8 lines along lat ms | **7.8** | 7.9 | 17.7 | 8.2 | 15.6 |
| 8 lines along lon ms | 6.1 | **6.1** | 7.7 | 6.3 | 7.2 |
| 4 planes time x ens ms | 133.6 | **123.8** | 274.8 | 141.2 | 257.7 |
| 4 planes time x var ms | 127.5 | **126.2** | 273.2 | 128.8 | 256.6 |
| 4 planes time x level ms | **125.1** | 126.2 | 261.8 | 130.4 | 242.9 |
| 4 planes time x lat ms | 245.5 | **245.4** | 544.1 | 258.4 | 505.1 |
| 4 planes time x lon ms | 193.9 | **187.5** | 251.3 | 203.4 | 238.6 |
| 4 planes ens x var ms | 7.5 | **7.4** | 16.6 | 8.4 | 15.9 |
| 4 planes ens x level ms | 8.0 | **7.6** | 16.2 | 8.4 | 15.2 |
| 4 planes ens x lat ms | 15.5 | **15.2** | 32.8 | 15.7 | 31.5 |
| 4 planes ens x lon ms | **11.2** | 11.4 | 15.2 | 12.2 | 13.0 |
| 4 planes var x level ms | **7.4** | 7.6 | 16.0 | 8.0 | 15.1 |
| 4 planes var x lat ms | 15.8 | **15.2** | 32.3 | 15.9 | 29.1 |
| 4 planes var x lon ms | 11.1 | 11.3 | 15.0 | **10.8** | 13.4 |
| 4 planes level x lat ms | 15.9 | 16.5 | 34.9 | **15.8** | 28.4 |
| 4 planes level x lon ms | 11.6 | **11.5** | 16.0 | 12.1 | 15.0 |
| 4 planes lat x lon ms | **8.1** | 8.2 | 9.7 | 8.6 | 10.4 |
| 16 cubes [8,4,2,4,64,64] ms | 1110.1 | 1104.1 | 1702.8 | **1092.2** | 1513.1 |
| 4 ensemble means ms | 34.8 | **33.2** | 38.0 | 37.4 | 43.9 |

- Varlit and HDF5 are level overall (2.18 vs 2.23 s); Varlit is faster on
  time series (70 vs 103 ms) and ensemble means, HDF5 on writes (16.9 vs
  18.8 s) and cubes (1092 vs 1110 ms). SQLite and Parquet take 1.5-1.7x as long.
- Each engine reads one 32 KiB chunk (or one run of adjacent chunks) per
  positional read. Before VMAT v6 and the coalesced generation read, Varlit
  split every cell into three reads; the fixed-extent layout measured 3.44 s
  then, 2.65 s with v6, and the growing layout (time steps after the first are
  append-log chunk records, read directly) 2.18 s.
- Whole-file `mmap_matrix()` cannot serve this size: it materializes the
  matrix's copy-on-write pages and is refused by the mmap-length limit
  (`LimitExceeded`, 8 GiB). `mmap_matrix_cell` does not cover growing chunks
  (`MatrixKeyOutOfBounds`), so no mmap row is listed.

### oltp: 1M accounts, dense ids, durable transactions (SQLite-favored)

Medians of 3 repeats (`FB_SMALL=1 run.py --only oltp`), measured after the
layout cleanup on a different host than the tables above (a cloud
container; run the gated harness on your own disk for comparable numbers).

| format | load s | 1000 txn s | txn p50 ms | txn p99 ms | 20k points ms | 200 branch aggregates ms | MB |
|---|---|---|---|---|---|---|---|
| varlit | 0.25 | 0.39 | 0.37 | 0.79 | 46.9 | 49.3 | 82 |
| varlit+trusted | 0.23 | 0.39 | 0.36 | 0.72 | 44.9 | 45.6 | 82 |
| sqlite | 0.94 | 0.70 | 0.39 | 13.63 | 61.9 | 28.9 | 56 |
| hdf5 | 0.19 | 1.38 | 1.36 | 2.35 | 1004.8 | 18.1 | 52 |
| parquet | 0.30 | 0.87 | 0.83 | 1.47 | 1125.2 | 102.9 | 65 |

### oltp-sparse: the same with sparse keys

Same host and method (`FB_SMALL=1 run.py --only oltp-sparse`).

| format | load s | 1000 txn s | txn p50 ms | txn p99 ms | 20k points ms | 200 branch aggregates ms | MB |
|---|---|---|---|---|---|---|---|
| varlit | 0.80 | 1.05 | 0.57 | 7.10 | 68.1 | 65.0 | 73 |
| varlit+trusted | 0.72 | 1.04 | 0.56 | 7.20 | 62.8 | 61.4 | 73 |
| sqlite | 1.06 | 0.73 | 0.42 | 14.56 | 76.9 | 36.7 | 64 |
| hdf5 | 0.24 | 5.22 | 4.73 | 7.96 | 4183.7 | 17.6 | 60 |


### analytics: 4M rows x 12 columns (Parquet-favored)

| format | write s | Q1 group-by ms | Q2 20 ranges ms | MB |
|---|---|---|---|---|
| varlit | 0.56 | 47.6 | 38.5 | 173 |
| varlit+trusted | 0.56 | 47.5 | 38.0 | 173 |
| sqlite | 4.72 | 234.3 | 24.6 | 421 |
| hdf5 | 0.37 | 53.1 | 30.8 | 175 |
| parquet | 0.60 | 54.5 | 30.0 | 172 |

### mixed: heterogeneous typed streams (`sweep_mixed.py`, medians of 2 gated repeats)

Columns are freshness / loss bound. Throughput = multiple of real time the
writer sustains with producers flat out (1.0x = 101 MB/s of input), while every
follower verifies every record. Lag = window completion to verification by
the slowest all-types follower, in real-time emission; late % = windows seen
after the freshness bound. Reader MB/CPU-s from the 10 ms / 1 s throughput run.
Inconsistent = observations in which the types did not end at the same window,
summed over all runs of that row.

One all-types follower (plus a B-only follower):

| format | 10 ms / 0 | 10 ms / 1 s | 100 ms / 0 | 100 ms / 1 s | lag p50/p99 ms, 10 ms / 0 | late %, 10 ms / 0 · 100 ms / 0 | reader MB/CPU-s | inconsistent |
|---|---|---|---|---|---|---|---|---|
| varlit | 5.9x | 6.0x | 13.3x | 13.3x | 2.0 / 4.4 | 0.0 · 4.5 | 1752 | 0 |
| varlit-native | 8.3x | 16.9x | 14.1x | 16.7x | 1.2 / 2.1 | 0.0 · 0.0 | 2496 | 0 |
| sqlite | 3.6x | 5.2x | 4.7x | 5.3x | 2.7 / 4.8 | 0.0 · 9.0 | 1251 | 0 |
| hdf5 | 7.4x | 14.8x | 12.2x | 14.7x | 1.8 / 3.0 | 0.0 · 6.3 | 1461 | 1 |
| parquet | 1.4x | 1.8x | 3.2x | 2.9x | 8.3 / 13.8 | 6.7 · 53.7 | 537 | 0 |

Four all-types followers (plus a B-only follower):

| format | 10 ms / 0 | 10 ms / 1 s | 100 ms / 0 | 100 ms / 1 s | lag p50/p99 ms, 10 ms / 0 | late %, 10 ms / 0 · 100 ms / 0 | reader MB/CPU-s | inconsistent |
|---|---|---|---|---|---|---|---|---|
| varlit | 3.7x | 5.9x | 12.2x | 9.5x | 2.2 / 6.1 | 0.0 · 5.9 | 1667 | 0 |
| varlit-native | 8.3x | 15.6x | 13.6x | 13.4x | 1.2 / 2.4 | 0.0 · 0.0 | 2335 | 0 |
| sqlite | 3.6x | 5.2x | 4.7x | 4.4x | 2.8 / 4.8 | 0.0 · 8.8 | 1446 | 0 |
| hdf5 | 6.6x | 13.1x | 10.8x | 10.6x | 1.9 / 3.5 | 0.0 · 6.8 | 1287 | 6 |
| parquet | 1.4x | 1.6x | 2.1x | 2.4x | 9.4 / 14.3 | 16.0 · 60.2 | 404 | 0 |

- varlit-native is the fastest writer in every cell and the only format with
  no late windows. Relaxing the loss bound to 1 s doubles it (8.3x -> 16.9x),
  because `commit()` publishes without a barrier.
- varlit (stream) cannot separate visibility from durability: it pays a
  `sync()` per freshness interval whatever the loss bound, and its throughput
  drops with four followers at 10 ms (5.9x -> 3.7x).
- HDF5 SWMR flushes are not atomic across datasets: followers occasionally
  saw types ending at different windows (up to 3 per run group), which the
  per-window t0 marker does not prevent.
- Parquet must close a file per type per publication; it misses the 10 ms
  bound in real time and is far behind at every setting.

### cells: in-place cell updates with four followers (`sweep_cells.py`, medians of 3 gated repeats)

2026-11-12, same host, disk-gated (disk probe 0.49 to 0.50 s, after
`fstrim`). 2000 batches of 64 + 1 cells. Lag = cell 0 publication to a
follower seeing it (worst follower). Torn and corrupt are summed over the
three repeats. Growth = file growth during the 2000 batches (logical updates:
2000 x 65 KiB = 133 MB).

| format | batches/s, loss 0 | batches/s, loss 1 s | publish p50/p99 ms, loss 0 | lag p50/p99 ms, loss 0 | lag p50/p99 ms, loss 1 s | torn (obs) | corrupt | growth |
|---|---|---|---|---|---|---|---|---|
| varlit-matrix | 483 | 481 | 1.56 / 3.46 | 1.25 / 2.03 | 1.25 / 2.08 | 0 | 0 | 1716 MB |
| varlit-native | 1522 | 6440 | 0.51 / 0.72 | 0.27 / 0.39 | 3.29 / 6.44 | 0 | 0 | 147 MB |
| sqlite | 1059 | 2509 | 0.64 / 12.15 | 0.73 / 1.21 | 0.22 / 0.40 | 0 | 0 | WAL truncated at checkpoint |
| hdf5 | 614 | 1672 | 1.07 / 6.42 | 0.11 / 0.64 | 0.29 / 0.63 | 27 (of 7991) · 407 (of 4241) | 4 | 0 (in place) |
| parquet | FAIL | FAIL | | | | | | |

- The matrix does not win its own scenario. It is the slowest updater, and
  relaxing the loss bound changes nothing, because `sync()` is its only
  publication and always durable.
- Each publication adds about 860 KB to the file for 65 KiB of changed cells:
  copy-on-write rewrites the whole 4 KiB page of every changed 1 KiB cell, plus
  page-directory pages. The file grew by the same amount every batch (1.7 GB
  after 2000 batches); this run did not call `compact_matrix()`.
- varlit-native appends only the changed cells (~74 KB per batch) and is the
  fastest at both loss bounds. Its followers pay for an id -> record index
  (lag p99 6.4 ms at a 1 s loss bound, when the writer runs far ahead).
- SQLite is atomic and compact; its p99 publish time comes from checkpoints.
- HDF5 SWMR has no multi-write atomicity: followers saw batches partly applied
  (torn) and, with a 0 loss bound, cells whose 1 KiB payload was itself
  half-written (corrupt, 4 cells). Before corrupt reads were counted, two
  sweep runs aborted on them.
- Parquet files cannot be updated in place.

## Contracts are not identical

- Integrity: Varlit stores CRC32 over header+payload (verified unless `+trusted`);
  the others store no data checksums here.
- Publication: SQLite WAL and Varlit transaction markers commit atomically.
  Varlit stream `sync()` makes its records durable with one fsync-class call
  and then publishes their end in the file header (recovery keeps every sync
  whose marker verifies). HDF5 flush + fsync is not transactional across
  datasets. Parquet relies on rename.
- Loss bound: with a non-zero bound, SQLite (`synchronous=NORMAL`), Varlit
  (`commit()`), HDF5 (flush without fsync) and Parquet (no fsync) may all lose
  the not-yet-durable publications on power loss; each still recovers to a
  consistent earlier state by its own mechanism (WAL frame checksums, marker
  checksum chain, none for HDF5, footer validation for Parquet).

## Appendix: configurations that were tried and replaced

Measured during development on the same host (separate runs; not part of the
gated final run). They document usage mistakes and their costs.

| what | observation | replaced by |
|---|---|---|
| live follower calling `block_entries_into` every poll | re-lists the whole directory each poll: 476 ms per follower, lag p50 2.6 ms | `block_chain` walk from the tail: lag p50 0.7 ms |
| oltp: one indexed record per account (1M generic B-tree keys) | load 4.2 s; `.vki` grows to 1.9 GB during load and +180 KB per transaction until `compact_index()` (2.3 GB -> 212 MB) | (index removed) |
| oltp: 256 accounts per record or matrix cell (append log, delta log, keyed storage, matrix) | a transaction rewrites 11 KiB per touched account; the append and delta logs grow with every update | one account per matrix cell (dense ids) or per keyed record (sparse keys) |
| oltp: one matrix cell per account written cell by cell | 38.5M accounts load in 92 s: write and commit each cell (four I/Os) | `write_matrix_run_bytes`, a row of cells per call: 8.6 s |
| grid: chunks as keyed records (keyed storage, keyed append log) | the array is dense, so a key per chunk only adds a lookup; time-deep chunks are rewritten 8 times (keyed storage: 293 s to write 8.6 GB) | matrix, one cell per chunk |
| grid (earlier 2-D version): `compact_matrix()` before reads | matrix reads are 4 KiB `pread`s of generation pages either way; cold columns 0.17 -> 0.15 s | indexed tiles or mmap for read-heavy grids |
| parquet default row selection | mask policy decoded every page: 16 columns 1.38 s | `Selectors`: 0.01 s |
| parquet default encodings | 216 MB, write 1.19 s | per-column encodings: 172 MB, 0.59 s |
| hdf5 shuffle + deflate(1) | write 3.1 s, Q1 0.14 s | Blosc-zstd(1): 0.37 s, 0.05 s |
| sqlite 32 KiB pages for 16 KiB tiles (earlier 2-D version) | one tile per page, 537 MB | default 4 KiB pages: 277 MB |
| grid sqlite page size for 32 KiB chunks (268 MB smoke shape) | 4 / 16 / 32 / 64 KiB pages: 272 / 285 / 306 / 537 MB; 32 cubes 12.8 / 12.9 / 10.9 / 13.9 ms | 32 KiB pages |

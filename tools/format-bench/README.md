# Cross-format benchmark: Varlit vs SQLite vs HDF5 vs Parquet

Standalone diagnostic crate (outside the workspace). Each engine contributes
the situation it was designed for: chunked n-d arrays (HDF5, `grid`),
transactional point updates (SQLite, `oltp`), column analytics (Parquet,
`analytics`), high-rate heterogeneous streams followed by several readers
(Varlit, `mixed`), in-place updates of a bounded cell grid with followers
(the Varlit matrix, `cells`) and a simulation whose cells change size as it
checkpoints (`sim`). A scenario is defined by its data and the application's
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

### Scaling study

`scale.py` runs scenarios of the `run.py` plan at several data sizes and
memory caps, `--repeats` times, the sizes in a shuffled order each repeat,
and appends one row per run to `DIR/results.jsonl`; `scale_report.py DIR`
turns them into tables, slopes and departure flags.

```sh
python3 tools/format-bench/scale.py --sizes 0.25,0.5,1,2,4,10 --memcaps none,1G \
    --repeats 3 --only oltp-sparse,cells,sim --formats varlit --out /abs/real-disk/scale --gate --resume
python3 tools/format-bench/scale_report.py /abs/real-disk/scale   # scale.md, scale.csv, PNGs
```

- `--memcaps none,1G,...`: each size runs uncapped and under each cap (the
  process and its page cache, as `run.py` caps `grid`). On Linux without root
  or a user systemd, point `FB_CGROUP` at a cgroup directory you may write
  (v2, or a v1 memory hierarchy); every run gets a child group of it, which
  also yields the run's peak memory (`cgroup_peak_mb`: `memory.peak`, or v1
  `memory.memsw.max_usage_in_bytes`) and is removed afterwards. A v1 group
  caps memory plus swap where the kernel accounts swap
  (`memory.memsw.limit_in_bytes`).
- Preflight: a run is skipped, with the reason in its row (`skipped`), when
  free disk is under 1.5 x its size + 2 GB, or for `grid` under 2.15 GB (its
  smallest shape). Above 10 GB `mixed-live`, which runs in real time, emits
  10 GB of windows (`FB_WINDOWS`, recorded as `windows_capped`).
- Every row adds `data_gb`, `memcap`, `rep`, `wall_s`, `disk_probe_s` (the
  disk probe before the size), `git_sha` and `machine` (OS, kernel, CPU,
  memory; not the host name). `--gate` waits for a healthy disk before each
  size and runs the size again when the disk slowed down during it;
  `--resume` skips runs already recorded (a run skipped for lack of disk is
  tried again).
- `scale_report.py` writes per scenario, engine and cap a table with a row
  per size (medians over repeats: file MB, bytes per logical byte, insert
  time per op, read calls, lookup time and device bytes per lookup, pages per
  lookup, tree height, peak RSS, cgroup peak), a log-log slope per column
  fitted over the sizes whose data is under half the memory the run had, and
  flags: a size whose median lies outside the fit by more than its repeat
  spread (at least 5 %), or whose local slope exceeds the fit by more than
  0.2; a step in lookup time is attributed to the hardware when device bytes
  per lookup jump with read calls flat, and to the structure when read calls
  or pages visited per lookup rise. With matplotlib installed it also draws
  a log-log PNG per table.

Each scenario records, besides its own metrics: `logical_bytes` (the data
it holds) and `bytes_per_logical` (`bytes` over it); per phase (`load`,
`write` or `txn`, and the queries: `cold_point`, `warm_point`,
`cold_branch`, `warm_branch`, `query`) the read and write system calls,
major faults and device bytes read per operation (`<phase>_reads`,
`_writes`, `_majflt`, `_disk_bytes`), the operations and microseconds per
operation (`<phase>_ops`, `_op_us`) and, on Linux, the resident set at the
end of the phase and its peak during it (`_vmrss_mb`, `_vmhwm_mb`: the
phase starts by writing `5` to `/proc/self/clear_refs`); `oltp` point
lookups add `<phase>_p50_us` and `_p99_us`. `cells` and `sim` followers add
their time and I/O calls per read (`follower_read_us`,
`follower_read_reads`, ...), and the `mixed` catch-up reader its own per
window (`query_*`). Varlit adapters record the engine counters after the
load and at the end (`load_stats`, `end_stats`, the `oltp` reader's
`reader_stats`), with the keyed tree height and pages visited per lookup
also flat (`end_height`, `reader_pages_per_lookup`, ...). The I/O counters
come from `/proc/self/io` and are zero off Linux.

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

## Settings

Everything a run varies is an environment variable, read by the benchmark
process and inherited by its follower processes. `run.py` and the sweep
scripts set them; set them by hand for a single `bench` run.

| variable | scenarios | default | meaning |
|---|---|---|---|
| `FB_SMALL` | all | unset | any value: the small smoke shapes (`grid` aside, which uses `FB_GRID`); takes precedence over `FB_DATA_GB` |
| `FB_DATA_GB` | all | each scenario's own size | logical data size in GB (10^9 bytes) the scenario is scaled to; `grid` grows its time axis to it, at least 8 time steps (2.15 GB) |
| `FB_GRID` | `grid` | full 17.2 GB shape | `small`: the 268 MB smoke shape |
| `FB_DEVICE_FLUSH` | all | `full` | `full` or `os`: one durability level for every engine (also `--device-flush`) |
| `FB_TRUSTED` | all | unset | set by the `<format>+trusted` engine name: Varlit readers skip data CRCs |
| `FB_DIST` | `oltp`, `oltp-sparse` | `uniform` | `zipf`: transfers pick accounts with a Zipf distribution (s about 1) |
| `FB_TXN_TRACE` | `oltp`, `oltp-sparse` | unset | prints the transactions slower than 5 ms |
| `FB_CAND` | all | the engine's first | the candidate layout to run (see below) |
| `FB_FRESH_MS` | `mixed` | 10 | freshness bound, a multiple of 10 ms |
| `FB_LOSS_MS` | `mixed`, `cells` | 0 | loss bound: 0 makes every publication durable; `mixed` needs a multiple of `FB_FRESH_MS` |
| `FB_PACE` | `mixed` | unset | emit windows in real time (latency run) instead of flat out |
| `FB_WINDOWS` | `mixed` | from the data size | 10 ms windows to emit |
| `FB_ALL_READERS` | `mixed` | 1 | followers that read every record type (one B-only follower is always added) |
| `FB_VERIFY` | `mixed` | on | `0`: followers checksum decoded fields instead of comparing them |
| `FB_TWO_BARRIER` | `mixed` | unset | varlit-native uses the two-barrier durable commit instead of the single-barrier one |
| `FB_PROFILE` | `mixed` | unset | varlit-native writers print a time breakdown |
| `FB_BATCHES` | `cells` | 2000 | atomic updates to run |
| `FB_READERS` | `cells`, `sim` | 4 (`cells`), 2 (`sim`) | follower processes |
| `FB_STEPS` | `sim` | 1000 | steps to run |
| `FB_CHECKPOINT_EVERY` | `sim` | unset | Varlit matrix candidates: `VarlitFile::checkpoint` after every K-th step's publish; the results add `checkpoint_sum_s` and `checkpoint_max_ms`, and `step_p50_ms`/`step_p99_ms` count it in the step |
| `FB_CHECKPOINT_BYTES` | `cells`, `sim` | unset | Varlit: the bound on one automatic checkpoint, `FormatSpec::with_checkpoint_bytes` |
| `FB_OBJECTS` | `sim` | unset | `seq` or `scatter`: objects also appear and disappear (see `sim`) |
| `FB_KEYED_STATS` | `sim` | unset | the Varlit `keyed` writer prints its `KeyedStorageStats` (keys, bytes, leaf and index page counts, height, lookups and pages visited) and its `StorageStats` (ring frames and checkpoints, splits, shifts, merges) after the load, every 250 steps and at the end; every Varlit result also records them (`load_stats`, `end_stats`) |
| `FB_PHASE_MARK` | all | unset | stats a nonexistent `/fb-phase-mark` at each phase boundary, so a syscall trace can be split by phase |

Each engine's layouts to try are its *candidates*
(`varlit-format-bench candidates <scenario> <engine>` lists them); a
`bench` run takes the one named by `FB_CAND` (the first when unset), and
the sweep scripts try each. Varlit candidates that end in `-ring<N>m` give the write-ahead
ring N MiB (16 MiB otherwise), and `-grow<N>` lets it grow to N percent of
the file (12 % otherwise; `grow0` keeps one segment).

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
| varlit-region | `sync()` (a log-only format whose log is a shared log region on the minimal ring; followers advance on the end the ring publishes) | same `sync()` |
| hdf5 | SWMR `H5Fflush` | `H5Fflush` + fsync |
| parquet | one file per type closed with its footer, then a marker renamed into place | the same, plus fsync of every file and marker since the last durable point, then the directory |

`FB_REGION_RING=<bytes>` sets varlit-region's ring (default
`FormatSpec::MIN_RING_BYTES`, 68 KiB).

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
| varlit-matrix | `matrix Cell { v: [u8; 1024] }`, 1024 x 256 keyspace; a changed cell is staged in the write-ahead ring and copied to its place by a later checkpoint. Candidates `matrix`, `matrix-ring32m`, `matrix-ring64m` (ring size) | `sync()` (the only publication; always durable) | same `sync()` |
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
**retry**, not an error. A follower also reports the first torn
observation it saw (`first_torn`), to tell which cell and which part was
wrong.

Where a candidate also appends log records (varlit `log...`: 64 a step,
`FB_SIM_LOG_EVENTS`; `log-region-own...` puts them in a log region of
their block's own), a follower counts them in every snapshot it takes,
including one at a step it has already seen, and compares the count with
the step cell 0 shows. A snapshot with more records than the step has
written is **log ahead** (`log_ahead`), one with fewer **log behind**
(`log_behind`), out of `log_checked` snapshots; the first such snapshot is
printed. Both must be 0 where the log and the ring are one publication.

With `FB_OBJECTS=seq` or `scatter`, objects also appear and disappear while
the grid changes, as particles or agents do: a quarter as many as cells
exist after the load; each step creates 512, updates 256 live ones and
removes those whose life ends (a third of all objects die 1 to 200 steps
after they appear), so their number keeps growing. An object is a record of
16 to 512 bytes under a 63-bit key: its number (`seq`, new keys at the end)
or a hash of it (`scatter`, new keys anywhere). Followers also check that
the step's new objects are there, its removed ones are gone, and 32 random
objects exist exactly while they live.

| format | update | visible and durable |
|---|---|---|
| varlit | `ring16m`/`ring32m`/`ring64m`: one format, `matrix Field { v: [u8; 64] }` and keyed storage `variable Particles(key = [cell]) { data: Vec<u8> }`, sharing the matrix's ring (format `SIMGRID1`); `batch...` hands a step's fields to `put_matrix_cells` and its particle lists to `put_keyed_many` at once. `keyed...`: keyed storage alone, field and particle list in one record per cell (format `SIMROWS1`); `keyed-batch...` hands a step's records to `put_keyed_many` at once; `-grow<N>` sets the ring's growth share | `sync()`: one generation |
| sqlite | `INSERT OR REPLACE` of a row (field BLOB, particles BLOB) per cell in one transaction, WAL, readers in a read transaction per poll. Candidates `p4096`, `p16384` (page size) and `p4096-split` (fields and particles in two tables) | `COMMIT` at `synchronous=FULL` |
| hdf5 | (cells, 64) u8 dataset and a variable-length u8 dataset, `write_slice` per cell, SWMR | `H5Fflush` + fsync |
| parquet | no in-place update: **FAIL** | |

## Results

[docs/benchmarks.md](../../docs/benchmarks.md) summarizes the purpose, method and
latest results. The latest full runs, both on 0.13.0, are Linux (4 vCPU
cloud VM, 10 GB per scenario): [results-10gb-0.13.0.md](results-10gb-0.13.0.md),
and macOS (Apple M4, 1 GB per scenario):
[results-mac/0.13.0.md](results-mac/0.13.0.md). The Linux report includes a
Varlit-only A/B of the dependency update; the macOS one is
[results-mac/0.13.0-deps.md](results-mac/0.13.0-deps.md). The macOS cold read
path (`F_RDADVISE` against no hint and `F_RDAHEAD`) is compared in
[results-mac/20261217-cold-read.md](results-mac/20261217-cold-read.md). A Varlit-only
A/B of 0.13.0 against the 0.14 integration branch (`133c85b`) is
[results-mac/20261217-ab-0.13.0.md](results-mac/20261217-ab-0.13.0.md). Earlier runs: macOS
[20261202-prefetch](results-mac/20261202-prefetch.md) (`3171f70`, with an
A/B against `d2b34df`),
[20261201](results-mac/20261201.md) (`d2b34df`) and
[20261127](results-mac/20261127.md); Linux 10 GB
[20261201-prefetch](results-10gb-20261201-prefetch.md) (`86a9d2f`, with an
A/B against `d2b34df`), [20261201](results-10gb-20261201.md) (`d2b34df`),
[20261127](results-10gb-20261127.md) and
[20261118](results-10gb-20261118.md); Linux desktop
[results-linux/20261129.md](results-linux/20261129.md). Older tables,
measured with the copy-on-write matrix and the stream `.vks` sidecar that the
current code no longer has, are in this file's git history.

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

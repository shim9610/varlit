# One publication over the ring and the log

Status: superseded (issue #85, with the checkpoint cost of #73; the #73 changes were reverted, see [Outcome](#outcome)).
Written 2026-12-10 against the 0.14 integration branch at `91f595b`. Neither
option below was built: #85 was answered in 0.14 by the shared log region
of [log blocks in regions of their own](log-as-matrix.md), which publishes
the log through the ring and is the default for new files (#108, #110,
#152). The rest of the note is the proposal as written.

How to read the evidence in this note:

- A `path:line` reference means the claim was checked by reading that code on
  this branch. No test, build or benchmark was run for this note.
- *Inferred* marks a conclusion drawn from the code or from other documents
  that was not checked directly.
- Every measurement is quoted from #73, from `docs/benchmarks.md`, or from the
  commit messages and documents of `wip/i73-checkpoint`. This note adds none.

## Problem

A format can declare matrix blocks, keyed storage and log blocks in one file.
Matrix and keyed changes publish together, as one generation of a shared
write-ahead ring. Log records publish another way: by a commit marker and the
`VPUB` published end, or simply by being written. A writer that changes a
keyed record and appends a log record cannot make both visible at once. A
follower, or a crash, can see one without the other.

### What "log" means here

There are two log writers in the code, and only one of them can be in a file
with a ring:

- The **native append log**: the unkeyed blocks of a native file, written with
  `push` and committed under the format's commit policy. This is the log a
  format with matrix or keyed storage has today, and the log this design
  covers.
- The **stream handles** (`create_stream_writer`, `open_stream_writer`,
  `open_stream_reader`): they refuse a format that declares matrix blocks or
  keyed storage with `StreamingUnsupported`
  (`crates/varlit-core/src/stream/roots.rs:9`), and they refuse
  transaction-marker policies (`stream/roots.rs:31`). They are described under
  "Today" because #85 names them, and whether they must join is
  [open question 1](#open-questions-for-the-maintainer).

## Today

### The ring: matrix tiles and keyed storage

One engine, `RingStore`, serves both
(`crates/varlit-core/src/matrix_tiles/ring_store.rs:1`). It knows byte ranges,
not their meaning. A format with both kinds has one ring, and one generation
carries both: keyed storage stages its pages, state and roots, then the ring is
published once (`file/append.rs:639`, `file/keyed_access.rs:943`,
`keyed_heap/heap.rs:364`).

Staging. Every staged byte goes from the caller's buffer to the file when it
is staged: into a record appended since the last publication, into the open
ring frame, or into overflow space under an on-disk index once the publication
passes half the ring (`ring_store.rs:7`, `ring_store/staging.rs:64`,
`ring_store/staging.rs:474`).

Publishing (`RingStore::publish`, `ring_store.rs:608`):

1. If the generation appended records, or its direct writes cannot be covered
   by a frame of checks, one barrier makes them durable first
   (`ring_store.rs:624` to `ring_store.rs:628`).
2. The commit frame is written: the last ring frame, or a 64-byte index frame
   for a publication that streamed past the ring (`ring_store.rs:632`).
3. One barrier (`ring_store.rs:653`). The barrier is `sync_data` on the
   primary file (`file/matrix_tiles_io.rs:123`), so it covers every byte of
   the file written before it, log records included.
4. The ring header is rewritten with the new `published` and `head`
   (`ring_store.rs:657`). It is not synced on its own.

What a reader sees. A reader adopts generations only up to the `published`
field of the ring header it read: both `rebuild` and `follow` pass
`header.published` as the scan's upper bound
(`matrix_tiles/view.rs:464`, `view.rs:521`). So step 4 is the moment of
visibility. A read re-checks the header and returns `SnapshotExpired` instead
of a mix of generations (`view.rs:539`).

What a crash leaves. On a writer open the frames decide, not the header:
recovery adopts every generation whose frames verify and whose commit frame is
present, drops the newest one if the header does not confirm it and its checks
fail, and then writes the header it found
(`ring_store/checkpoint.rs:294`). A frame whose `requires` lies past the
file's length is not adopted (`matrix_tiles/wal.rs:671`). The result is the
previous generation or the whole new one. A read-only open after a crash shows
the generation the surviving header names, which may be one behind what the
next writer adopts ([durability model](../durability-model.md#crash-and-reopen)).

Keyed rounds. Without a matrix, a put or remove that fills the change budget
or the ring publishes on its own, before `sync`
(`keyed_heap/heap.rs:414`). With a matrix on the same ring, only `sync`
publishes.

### The native append log

Records are appended to the end of the file. What commits them depends on the
commit policy (`format/commit.rs:104`):

- `none` and `record_footer`: a record is committed by being framed. There is
  no published end: a native writer that opens such a file withdraws it
  (`file/append/durability.rs:256`), and a follower frames whatever the file
  holds (`file/follow.rs:243`, `follow.rs:315`).
- `transaction_marker`: a record is committed when a commit marker follows it
  (`VCM4`, or `VCM2` under `single_barrier`). The file carries a `VPUB` block
  (`published_end.rs:47`), and a reader treats the file as ending at the
  published end (`file/lifecycle.rs:514`, `primary_file.rs:365`). The writer
  moves it with one 24-byte write and no barrier: after the barrier for
  `commit_durable` and `sync`, at once for `commit` and `flush`
  (`file/append/durability.rs:274`, `file/append.rs:497`, `append.rs:518`).

`commit_durable` (`file/append.rs:541`) writes the records, syncs them
(skipped under `single_barrier`), writes the marker, syncs again, publishes
the end, and only then publishes the ring generation with the ring's own
barriers (`append.rs:609`, `append.rs:610`).

`sync` (`file/append.rs:672`) writes no marker (since 0.14.0 it does under
`on_flush`, so row 2 below holds for `explicit` only). When the ring has staged
changes it publishes the generation, whose barrier also covers the appended
records, and then publishes the end (`append.rs:701` to `append.rs:710`).

What a crash leaves. A writer open recovers the log first and publishes what
it kept (`file/append/durability.rs:241`); under a marker policy records after
the last marker are discarded. I did not trace every open route; the
statement about discarded records is from
`matrix_only_sync_never_publishes_a_native_tail_that_recovery_will_truncate`
(`crates/varlit/tests/matrix_generations.rs:252`) and the
[durability model](../durability-model.md#what-a-publication-is).

### The stream handles

`sync()` appends a sync marker (`VSYN`) whose CRC-32 covers every byte since
the previous marker, issues one barrier, and writes the marker's end into the
next `VPUB` slot (`stream/writer.rs:437`, `stream/writer.rs:703`). `flush()`
publishes nothing. Readers open at the published end and adopt only syncs
whose markers verify. A writer open resumes from the newest of at most four
anchors before the published end, keeps every later sync that verifies, cuts
the rest, syncs and publishes ([spec](../spec.md#stream-records)). The anchor
and recovery code was not read for this note; that sentence is from the spec.

A stream file has no ring, so it cannot be half-published today. It matters
here only as a third publication mechanism that a composed format may one day
have to join.

### One follow, three independent reads

`VarlitFile::follow` (`file/follow.rs:219`) advances a reader in three steps
that share no snapshot:

1. the matrix reader follows the ring header (`follow.rs:233`);
2. the keyed reader adopts the ring's generation (`follow.rs:242`,
   `file/keyed_access.rs:976`);
3. the log is framed up to the file's visible length, read afterwards
   (`follow.rs:243` onwards).

Matrix and keyed are consistent with each other because step 2 uses the
generation step 1 adopted. The log is not tied to either: its bound is read
later, from another place.

### Where a writer of both kinds is seen half-done

Each row was derived by reading the code paths cited above. None was
reproduced by running a test, except row 2, which an existing test asserts.

| # | Policy and call | What a live follower can see | What a crash can leave |
| --- | --- | --- | --- |
| 1 | marker, `commit_durable` | The log commit without the ring change, from `publish_visible_end` (`append.rs:609`) until the ring header is written (`ring_store.rs:657`): at least one barrier, more with a checkpoint | The log commit durable and published, the ring change lost for good: the commit frame was not written |
| 2 | marker, `sync` | The ring change without the log records: `sync` writes no marker | The same, permanently: the next writer open discards the records (`matrix_generations.rs:252` asserts one log record beside matrix value 2) |
| 3 | marker, `commit` or `flush` (on-flush) | The log commit at once; the ring change not until a later `sync` | After a process kill, the log commit without the ring change |
| 4 | `none` or `record_footer`, any call | Log records as soon as their bytes are in the file, before the `sync` that publishes the ring | After a process kill, log records without the ring change. After power loss, any framed prefix of them |
| 5 | marker, staging that appends a tile, a page block or a ring segment | Nothing early: the published end has not moved | The store's sync writes a commit marker over the user's records appended so far (`file/matrix_tiles_io.rs:123`, `matrix_tiles_io.rs:270`); the next writer open keeps and publishes them, without the ring change they belong to |
| 6 | keyed storage without a matrix, a put that ends a round | The keyed change before the `sync` (`keyed_heap/heap.rs:414`) | The keyed change published without the log records that go with it |
| 7 | any, with a writer that publishes both correctly | The reader reads the ring header, then the log bound (`follow.rs:233`, `follow.rs:243`); a publication between the two reads gives a new log end with an old generation | Not applicable |

Row 7 means a fix on the writer alone is not enough: the reader must take the
generation and the log end from one read.

Not verified: whether appended records reach the file at once or wait in a
buffer until `flush` (`file/record_file.rs:237` flushes one). Row 4 holds
either way from the first flush on.

## Checkpoint cost (from #73)

### What a checkpoint does today

The ring fills with published frames. A checkpoint copies the newest bytes of
each published range to its place in the file and moves the ring's tail.

- **Synchronous** (`ring_store/checkpoint.rs:61`). Runs inside the call that
  found no room for a frame (`ring_store.rs:694`). It raises `mark` in the
  ring header, writes the ranges in place through the 64 KiB copy buffer
  (`checkpoint.rs:195`), pays a barrier, writes the header that moves the
  tail, and pays a second barrier (`checkpoint.rs:79`, `checkpoint.rs:89`).
- **Lazy** (`ring_store/checkpoint.rs:101`). Writes the same pages but pays no
  barrier of its own: the pages become durable with the next publication's
  barrier, the header is written after it, and the ring space is reused after
  the barrier after that (`ring_store.rs:450`). Only keyed storage starts one,
  after a publication, when published frames reach `checkpoint_after()`
  (`keyed_heap/heap.rs:395`, `ring_store.rs:732`). A frame that needs the
  space sooner finishes it at once (`ring_store.rs:677`).
- The ring grows by segments before it checkpoints, while it may
  (`ring_store.rs:693`, `ring_store.rs:749`).

Both kinds write the same scattered pages. They differ in who waits for the
device flush.

### Measured in #73

1 GB `sim` (a matrix and keyed storage on one ring, one `sync` per step, no
log records), Linux, 2026-12-08, 1,000 steps in about 42 s:

- About 730 steps take 13 to 17 ms. About 270 take about 100 ms, because the
  16 MiB ring is full and a checkpoint runs. Those steps are about 30 of the
  42 seconds.
- One checkpoint is about 85 ms: about 50 ms for one `fdatasync` over roughly
  7,200 scattered pages, about 10 ms for about 4,300 page writes of 4 KiB,
  about 6 ms for about 3,070 slot writes of 68 bytes, about 10 ms reading the
  ring back.
- Rings of 16, 32 and 64 MiB all ran at 22 to 24 steps a second. The cost
  follows the pages, not the number of checkpoints.

### Tried on `wip/i73-checkpoint`

Figures are from the commit messages and from `docs/benchmarks.md` on that
branch. The series were run on a shared machine under different load, so
figures from different commits do not compare with each other.

| Commit | Change | Measured there |
| --- | --- | --- |
| `cc7058c` | The lazy trigger counts from the ring the writer has when it cannot grow; a frame at the end of the last segment grows the ring instead of wrapping | Synchronous checkpoints 278 to 0 during the steps (64 lazy); barriers a step 1.56 to 1.02; staging max 446-1635 ms to 78-108 ms; publish p99 20-29 ms to 290-357 ms; steps/s 17.1-19.2 to 15.9-16.9 |
| `a1c665b` | A table of where each published generation's frames end (1,024 entries, 16 KiB, allocated at open) replaces a scan of the ring when choosing generations | No change in `sim` on its own; needed by the commits after it |
| `a0f1758` | After a lazy checkpoint's copy, a write-back hint (`sync_file_range` on Linux) | With spreading: follower lag p99 47 to 18 ms, steps/s unchanged, publish p99 40 to 64 ms. Alone: publish p99 about 330 to 470-790 ms |
| `56ac190` | Spreading: after every publication past a quarter ring, the oldest publications go in place lazily | Publish p99 189 to 65 ms, follower lag p99 195 to 19 ms, steps/s 30.1 to 27.8, against the whole-ring lazy checkpoint |
| `ab4c430` | Replaces spreading: one lazy checkpoint of the older half when publications reach half the ring | Steps/s 20.4 [18.5-21.6] (main), 13.3 [7.2-22.4] (spreading), 22.9 [15.6-26.0] (older half); stage max 257 ms (main) to 72 and 70 ms |
| `e7a6bf6` | Matrix tile unit cache 1 MiB instead of 256 KiB | Steps/s 24.2 to 26.2, staging p99 23.8 to 19.7 ms |
| `f03017c` | Documents the result | Synchronous checkpoints 278 to 1, lazy 2 to 115; barriers a step 1.63 to 1.08; stage p99 152 to 44 ms; worst stage 257 to 70 ms; publish p99 13.5 to 331 ms [237-449] |

Summary, as #85 and the plan comment on #73 state it: the worst stage fell
from 257 to 70 ms, publish p99 rose from 13.5 to 331 ms, the file grew by
18 %, and steps a second stayed within the run-to-run spread. I did not find
the 18 % figure in the branch's commits or documents; *inferred*: it comes
from the ring growing to its declared size before it wraps.

### Cost model

For one publication, with `P` the scattered pages waiting for a flush:

```text
publication  = staging writes (sequential, into the ring)
             + barriers x (base flush + per-page cost x P)
             + one header write
checkpoint   = ring read-back + in-place writes of its pages
             + 2 barriers (synchronous) or 0 (lazy; P moves to the next publication)
```

From the numbers above: one flush over about 7,200 pages is about 50 ms, so
the per-page cost is about 7 microseconds; the base cost of a flush is below
the 13 to 17 ms of an ordinary step (*inferred*: #73 does not give it
separately).

Three consequences:

1. Every changed page is written in place once per checkpoint. No ordering of
   barriers removes that work. The changes on `wip/i73-checkpoint` moved the
   50 ms from a stage to a publication; they did not remove it, which is why
   steps a second did not move.
2. Log records need no checkpoint. They are appended where they stay.
3. What a publication design can change is the number of barriers, and which
   barrier a lazy checkpoint's pages ride on.

### Outcome

The lazy checkpoint, early ring growth and the write-back hint of
`wip/i73-checkpoint` were merged into the 0.14 branch (#130) and then
reverted. Measured on Linux at 1 GB (cloud VM, `sim`, 1,000 steps), against
the branch before the merge:

| Measure | Before | With the #73 changes |
| --- | --- | --- |
| Publish p99 | 5.3 ms | 217.5 ms |
| Whole step (stage and publish) p99 | 113-134 ms | 245 ms |
| File growth during steps | 308 MB | 413 MB |
| `cells` file growth | 35 MB | 102 MB |

The pause moved from staging to publishing and grew: a lazy checkpoint ran
about every 8 steps, copied about 48 MB (72 ms median), and the write-back
hint then blocked for a median of 121 ms. Variants (no hint; copying a half,
a quarter or an eighth of the ring) traded step p99 against follower lag and
throughput, and none beat the branch before the merge on all three. Smaller
rings made it worse (step p99 130-134 ms at 16 MiB, 146-156 at 8 MiB,
202-206 at 4 MiB).

What did help is letting the caller choose the moment.
`VarlitFile::checkpoint` runs the synchronous checkpoint between steps. A
call after every step brought the whole step p99, the checkpoint included,
from 113-134 ms to 47-60 ms and follower lag p99 from 18-26 ms to 8-15 ms,
without lowering steps a second (27.6-28.4 against 24.9-27.1 for the same
build without the call, in separate runs): the step median rose from 15 to
35-38 ms, because every step now pays its share instead of one in four
paying all of it. A call every 2 steps gave 81-84 ms, every 4 steps
128-159 ms. The automatic checkpoint is unchanged; the call is the caller's
choice ([API reference](../api-reference.md#matrix-api)).

## Design options

All options keep these parts as they are: staging, ring frames, the
publication index and overflow regions, checkpoints, and the log's record
framing.

A **joint file** below is a file whose format declares ring storage (matrix
blocks or keyed storage) and at least one log block, and that was created with
joint publication. Its snapshot is a pair: a ring generation `G` and a log end
`B`. Log bytes below a published `B` never change, so the log side of a
snapshot is only a length. (Replacement, rewrite and defragmentation are
already refused for matrix files; *inferred* that nothing else rewrites log
bytes in a file with a ring.)

### Option A: the ring's commit names the log end

The ring's commit frame is the one commit point. It gains a companion frame
that names the log run the generation publishes.

**Format.**

- A *log frame*: a new frame flag (`16`), alone, placed before the
  generation's commit frame like the frame of checks. Fixed size. Body:
  `log start u64 | log end u64 | record count u64 | chain u64`, the count and
  chain as the `VCM2` marker defines them
  ([spec](../spec.md#commit-markers)). A generation that appended no user
  record carries none and keeps the previous log end.
- Ring header version 3: a `log end` field after `published`. The slot is 128
  bytes and 76 are used (`matrix_tiles/wal.rs:89`, `wal.rs:133`), so the
  header does not grow.
- A joint file has no active `VPUB` end. Under a marker policy the writer may
  still append a marker before the log frame so that the log's own open routes
  keep finding a commit point; the marker no longer decides anything.

**How 0.13 files open.** Their ring header is version 1 or 2 and their frames
never carry flag `16`: they are read as today and keep separate publication.
A 0.13 reader given a joint file rejects both header slots, because the
version is outside `1..=2` (`wal.rs:135`), and returns `InvalidMatrixLayout`.
A deliberate version in the metadata record would give a clearer error
([open question 6](#open-questions-for-the-maintainer)).

**Publication.**

1. Staging as today. Log records are appended as today.
2. `sync` (or `commit_durable`) closes the log's commit point, takes `B'` as
   the log's length, and writes the log frame, the checks frame if any, and
   the commit frame.
3. One barrier.
4. The ring header: `published = G + 1`, `log end = B'`.

**Crash.** Recovery reads the ring before it cuts the log. It adopts
generations as today. For the newest generation the header does not confirm,
it also reads the log run back through the scan buffer and compares count and
chain, as it already reads back checks (`ring_store/checkpoint.rs:360`). If
the run does not verify, the generation is not adopted. The log is then cut
to the log end of the newest adopted generation. Result: the generation and
its log run, or neither.

**Readers.** The reader's scan reports the log end with the commit of each
generation, so one scan yields `(G, B)`; with an empty ring the header gives
both from one checksummed slot. Open reads the ring first and bounds the log
at `B`, through the bound that `VPUB` uses today (`primary_file.rs:248`).
`follow` adopts `(G', B')` and then frames the log from `B` to `B'`. A
follower cannot see a log record whose generation it has not adopted, and the
reverse. `SnapshotExpired` still concerns the ring side only.

**Flushes per publication.** One. Two when the generation appended ring
records (tiles, page blocks, segments, overflow regions), as today. Two when
the log run cannot be verified by read-back: without
`integrity: crc32_with_header`, or above a size bound that keeps recovery
short ([open questions 8 and 9](#open-questions-for-the-maintainer)). Today a
publication of both kinds through `commit_durable` costs three or four (two
or three under `single_barrier`), counted from `append.rs:541` and
`ring_store.rs:608`.

**Checkpoints.** Unchanged in what they write. Log bytes never enter the
ring, so they add no checkpoint work. Every barrier of a joint file is a ring
barrier, so a lazy checkpoint settles on each of them; today the log's own
barriers in `commit_durable` do not advance a settling checkpoint, because
only `RingStore::barrier` does (`checkpoint.rs:164`). See
[what this changes for #73](#what-this-changes-for-73).

**Allocation rules.** The writer adds a fixed frame built on the stack and
two integers of chain state. The reader adds one integer. Recovery reads the
log run through the existing 64 KiB scan buffer. A log run of any size costs
one fixed frame in the ring, so a publication is never refused or limited by
the amount it appends, and memory does not grow with it. No new heap
container is needed. (The generation-end table of `a1c665b` is separate:
[open question 11](#open-questions-for-the-maintainer).)

**Risks.**

- Recovery order. Today the log is recovered first and the ring engine opens
  later, at open only when keyed storage shares a matrix's ring
  (`file/lifecycle.rs:430`). A joint file needs the ring's answer before the
  log is cut, on every writer open route (seven call sites of
  `open_published_end` in `file/lifecycle.rs`).
- Records the ring appended during a publication that never committed are
  cut with the log. Tile regions, page blocks and overflow regions are reached
  only through staged pointers, so losing them is safe (*inferred*). A ring
  segment's table entry is written directly and "never changed"
  (`ring_store.rs:757`, `wal.rs:282`); a later segment at another offset
  would have to replace an entry whose segment is gone
  ([open question 12](#open-questions-for-the-maintainer)).
- The marker that a store sync writes today (row 5 of the table above) must
  go in joint files; what it protected is covered by the previous point.
- `none` and `record_footer` formats lose "visible once written" in joint
  files ([open question 3](#open-questions-for-the-maintainer)).
- `commit()` and `flush()` promise visibility without a barrier; a ring
  publication has no such form
  ([open question 4](#open-questions-for-the-maintainer)).
- After a crash, open reads back the last unconfirmed log run.

### Option B: a joint published-end slot is the commit record

The `VPUB` block becomes the one commit point. Each slot names both parts.

**Format.** `VPUB` version 2: slots of 32 bytes,
`end u64 | seq u64 | generation u64 | flags u32 | checksum u32`; every joint
file carries the block, whatever its commit policy. Ring frames, the ring
header and the log markers do not change.

**How 0.13 files open.** An open compares the block's length with what the
format would write ([spec](../spec.md#published-end)); a 56-byte payload is
version 1 and means separate publication. *Inferred*: a 0.13 reader refuses
the longer block for the same reason; not checked.

**Publication.**

1. Log records (and a marker under a marker policy), frames and the commit
   frame are written.
2. Barrier one: everything is durable.
3. The slot `(B', G + 1)` is written.
4. Barrier two: the slot is durable. Then the call returns.
5. The ring header, as a hint.

**Crash.** The slot is the authority. Recovery cuts the log to the slot's end
and adopts the ring only up to the slot's generation, even when later frames
verify. A torn slot leaves the other slot, which names an earlier pair. The
second barrier cannot be dropped: if the call returned before the slot was
durable, a power loss would take back an acknowledged publication. Making the
frames and the marker the authority instead, each naming the other, removes
the second barrier but is Option A with an extra slot.

**Readers.** A reader takes `(G, B)` from one slot read and follows the ring
to exactly `G`. `RingReader` must accept the bound from outside instead of
using `header.published` (`view.rs:464`, `view.rs:521`).

**Flushes per publication.** Two, three when the generation appended ring
records. A publication that appended no log record could keep today's path
with one. The second flush covers one header page; its cost on the benchmark
machine is not known.

**Checkpoints.** Unchanged. A settling checkpoint advances on both barriers,
so it settles within one publication instead of two (*inferred*).

**Allocation rules.** No change: one fixed slot, written from the stack.
Log runs of any size never enter a fixed structure.

**Risks.**

- One more flush on every joint publication, against #73's criterion that
  steps a second rise and publish p99 gets no worse.
- The ring stops deciding its own recovery; its "frames are the authority"
  rule and tests change for joint files.
- The same open-order, `commit()`/`flush()` and visible-once-written questions
  as Option A.

### Considered and set aside

**C: log records go through ring frames.** A log append would be a ring entry
whose target is the end of the file, so one mechanism publishes everything.
Every log byte is then written twice, fills the ring, and is checkpointed: the
`mixed` workload, which appends about 1 GB as fast as it can, would pay the
checkpoint cost that #73 is about for data that is already where it belongs.
Large appends would take the index and overflow path. It meets the allocation
rules and needs no reader change, but it makes checkpoints more expensive,
not less.

**D: the log's marker names the ring generation.** The inverse of A: a `VCM3`
marker is the commit point and ring recovery asks the log for it. Formats
without markers (`none`, `record_footer`, ring-only) would need markers, and
the ring's single recovery route would depend on the log's several
(scan, segment chain, header tails, open digest).

### Comparison

| | A: ring commit names the log end | B: joint slot | C: log through the ring | D: marker names the generation |
| --- | --- | --- | --- | --- |
| Commit point | commit frame | `VPUB` v2 slot | commit frame | commit marker |
| Format change | one frame kind, ring header v3 | `VPUB` v2 | none in the ring; log records move | marker v3 |
| 0.13 files | open, separate publication | open, separate publication | open, separate publication | open, separate publication |
| Flushes, publication of both kinds | 1 (2 if ring records appended or run not verifiable) | 2 (3) | 1 (2) | 1 (2) |
| Reader snapshot | one ring scan gives `(G, B)` | one slot read gives `(G, B)` | the ring overlay | marker scan, then ring |
| Extra checkpoint work | none | none | all log bytes | none |
| Memory after open | fixed | fixed | fixed | fixed |
| Main risk | recovery order; cut of ring records | second flush | throughput of appends | every log open route |

### What this changes for #73

Honest answer first: none of the options reduces the pages a checkpoint
writes, so none of them settles #73 by itself. `sim` has no log records; on a
joint path its publications cost what they cost today.

| Idea from #73 | Under Option A |
| --- | --- |
| Moving the lazy trigger (`cc7058c`) | Still needed, unchanged. It decides which call waits, not how long |
| Generation-end table (`a1c665b`) | More useful: the natural place to keep each kept generation's log end beside its ring end, and what any spread or partial checkpoint chooses from |
| Early write-back (`a0f1758`) | Neither unnecessary nor cheaper. Stays on hold; measure again |
| Spreading (`56ac190`), older half (`ab4c430`) | Neither unnecessary nor cheaper in pages. A file that also commits log records settles lazy checkpoints sooner, because the log's barriers count (*inferred*) |
| 1 MiB tile cache (`e7a6bf6`) | Independent |
| Flushes per publication | Cheaper for publications of both kinds: 3 or 4 become 1 or 2. Unchanged for ring-only publications |

So the checkpoint stall stays with the 0.14 optimization pass, as the plan
comment on #73 allows. What this design must not do is make it worse: log
bytes stay out of the ring (against C), and a joint publication adds no flush
(against B).

## Recommendation

Option A.

1. One commit point that already recovers all-or-nothing. The ring's
   recovery, its frame of checks and its `requires` field are the same idea
   applied to bytes outside the ring; the log run is one more such range.
2. One flush for a publication of both kinds, against three or four today
   and two with Option B.
3. A reader gets the generation and the log end from one scan, which closes
   row 7 of the table as well as rows 1 to 6.
4. Log bytes never enter the ring: no added checkpoint work, and appends of
   any size keep the allocation rules without new buffers.
5. 0.13 files open unchanged; old readers refuse joint files instead of
   misreading them.

Its cost is the recovery order and the rule for ring records cut with the
log. Both are confined to writer open and can be tested with the crash stores
the ring tests already have.

### Implementation plan

Each step can be merged and tested alone. Steps 1 to 3 change no behaviour of
existing files.

1. **Pin today's behaviour and add the measurement.** Tests that record rows
   1, 2 and 5 of the table as known behaviour. A benchmark scenario that
   writes ring and log in one step with followers that count inconsistent
   views (no scenario does today: `sim` has no log, `mixed` has no ring).
   Base numbers on the unchanged code.
2. **One source for the reader's log bound.** The reader's bound comes from
   an internal source that is "none", "`VPUB`", or "ring". Only the first two
   exist yet. No format change.
3. **The format, read side.** Ring header version 3 and the log frame in
   `wal.rs`: encode, decode, scan event. No writer emits them. Fixture tests
   that 0.13 files still open.
4. **Joint publication with two barriers.** For newly created joint files:
   `sync` and `commit_durable` publish through the ring, with the log made
   durable before the commit frame (the existing `appended` path). Writer
   open reads the ring before it cuts the log. Rounds do not end on their own
   in a joint file. Correct but not yet cheaper.
5. **Joint snapshot for readers.** Open and `follow` take `(G, B)` from the
   ring.
6. **One barrier.** The log frame's count and chain, recovery read-back, and
   the bound above which the writer pays the first barrier instead.
7. **Checkpoints again.** Re-measure the `wip/i73-checkpoint` commits on the
   joint path, in the 0.14 optimization pass.

Step 4 is the first point at which a prototype can be measured against #73.

### Tests and proofs for each step

| Step | Tests | Proofs and gates |
| --- | --- | --- |
| 1 | The new known-behaviour tests; the bench scenario builds | None |
| 2 | Existing follower and published-end tests unchanged, among them `a_follower_does_not_adopt_a_commit_whose_barrier_did_not_return` | `published_end::proofs` unchanged; caller and state-transition inventories re-recorded if a caller moves |
| 3 | Header and frame round trips; a scan that meets flag `16`; 0.13 fixtures; the ring scan fuzz target, if one exists (not checked) | Harnesses in `verification/matrix_ring.rs` extended to the version 3 header and the new frame; `docs/verification` inventories re-recorded |
| 4 | Crash at every write on the in-memory stores for a step that changes matrix, keyed and log (as `a_crash_inside_a_publication_recovers_all_or_nothing`, `a_crash_after_any_write_keeps_a_publication_whole`); a killed-writer test with a log record per step (as `a_killed_writer_leaves_whole_steps`); a crash while the ring grows inside a joint publication; allocation test for the joint path (as `matrix_data_paths_allocate_nothing_after_open`) | `publication_protocol` proofs if the joint path uses its commit driver; the MIR caller and state-transition gates for `RingStore` and the writer open routes |
| 5 | A live follower that asserts, at every poll, log count equals the keyed counter of its generation; a reader that expires and follows; a reader across a writer reopen; `settled_*_reads_allocate_nothing` for a joint file | Reader-side ring harnesses for the bound taken from a scan |
| 6 | Crash tests on a store that keeps any subset of unsynced writes (as `a_crash_keeping_any_writes_while_checkpoints_settle_shows_a_whole_publication`): a commit frame without its log run must not be adopted; the size bound | A harness for the chain comparison; inventories re-recorded |
| 7 | The checkpoint crash tests on the joint path | The nine matrix-ring harnesses that commit `01888a3` on `wip/i73-checkpoint` re-recorded |

While developing, only the checks of the changed code run; a full suite run
needs the maintainer's approval, as `AGENTS.md` says.

### What to measure

On one machine, interleaved, at least three runs each, median with minimum
and maximum, and the machine's load stated:

- `sim` at 1 GB and 10 GB: steps a second, publish p99, stage p99 and the
  worst stage, follower lag p99, barriers a step, synchronous and lazy
  checkpoints, file size and file growth during the steps.
- `mixed` at 1 GB and 10 GB: throughput, publish p99, inconsistent views,
  file size. This guards the log-only path, which must not change.
- The new ring-and-log scenario: all of the above, and inconsistent views,
  which must be zero from step 5 on.
- Time to open after a kill, with a large unconfirmed log run (step 6).

Compared: the base, step 4 (two barriers), step 6 (one barrier), and step 6
with the `wip/i73-checkpoint` commits. The criteria are those of #73 and #85:
steps a second beyond the run-to-run spread, publish p99 no worse, worst
stage, file size, and the crash tests passing.

## Open questions for the maintainer

1. Does "stream log" in #85 mean the unkeyed log blocks of a native file (the
   assumption of this note), or must the stream handles also open formats
   with matrix or keyed storage?
2. Is joint publication the rule for every newly created file whose format
   has ring storage and log blocks, or an opt-in declaration?
3. In a joint file under `commit: none` or `record_footer`, may log records
   become visible only at publication instead of once written?
4. In a joint file, should `commit()` and on-flush `flush()` be refused,
   publish nothing, or keep publishing the log alone as today?
5. Do 0.13 files keep separate publication until they are rebuilt, or may a
   0.14 writer switch one to joint publication when it opens it?
6. Is it acceptable that a 0.13 reader refuses a joint file, and should the
   refusal come from a version in the metadata record instead of the ring
   header?
7. May the prototype start with two barriers per joint publication (step 4)
   and reach one in a later step?
8. May the one-barrier path require `integrity: crc32_with_header`, as
   `single_barrier` does, with other formats paying two barriers?
9. What is the largest log run recovery may read back after a crash before
   the writer must pay the first barrier instead (64 MiB proposed)?
10. May keyed rounds stop ending on their own in every joint file, as they
    already do with a matrix on the ring?
11. Is the generation-end table of `a1c665b` (1,024 entries, 16 KiB,
    allocated once at open) approved as a heap allocation under `AGENTS.md`?
12. May the rule that a ring segment's table entry never changes be relaxed
    to "an entry whose segment is no longer in the file may be replaced"?
13. Should the ring-and-log benchmark be a new scenario or a variant of
    `sim`, and which of its metrics decides "no worse"?

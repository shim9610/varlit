# Log blocks in regions of their own

Status: implemented for 0.14 (issues #85, #99, #101, #153, #154). The
study was written 2026-12-11 against the 0.14 integration branch at
`1df03ba`, when nothing of it was implemented.

Since the study: the maintainer decided seven of its questions
([Decisions](#decisions)), and every step of the [staged
plan](#staged-plan) is implemented: the measurement of step 1 (#151), the
read side (#107), the running check (#106), the shared region (#108, with
keyed storage without a matrix in #114, tombstones in #138, ops and
metadata entries in #141, and the region as the default in #152), one
barrier (#110), the checks around the library (#113), a region of a
block's own (#153, #155), log-only formats (#154, #156) and the hash chain
head in the tail entry (#99, #139). Each step's status is noted there.
The rest of the note is the study as written.

How to read the evidence in this note:

- A `path:line` reference means the claim was checked by reading that code on
  this branch. Paths without a crate are under `crates/varlit-core/src`; `mt/`
  abbreviates `matrix_tiles/`.
- *Inferred* marks a conclusion drawn from code that was read but not run.
  *Not checked* marks what was not read. *Estimate* marks a size that was not
  measured.
- Not read: the Kani harness bodies; `docs/spec.md`, the durability and
  recovery models and the other design notes (searched only); the macro's
  emit side; the mmap read paths; the 0.13.1 tag (what a 0.13 reader does is
  *inferred* from this branch).
- No test, build or benchmark was run. Measurements are quoted from
  [stream into native](stream-into-native.md) and
  [one publication](one-publication.md). Issue #101 is known here only from
  the summary given with the task.

## Decisions

Made by the maintainer on 2026-12-11. They settle open questions 1, 5 (its
first half), 7 and 13 below; the text of the study is left as written.

1. **One shared region first.** The log of a file that has a ring goes into
   a region published through the ring. The first version is one region
   shared by all log blocks of the file, in file order (option B of
   [Global order](#global-order-a-decision)). A region per block comes
   later, as an opt-in block setting.
2. **Visible at publication.** In such a file a record becomes visible when
   it is published, not once it is written.
3. **Fixed state per region is approved**, allocated once at open.
4. **The hash chain head lives in the tail entry.** A file with the chain
   enabled has a tail entry that carries a further 32-byte head, staged with
   the entry, so the published end and the head covering it can never
   disagree. A file without the chain keeps the 32-byte entry
   (`end u64 | records u64 | newest record start u64 | newest sequence u64`).

5. **Keyed storage without a matrix holds the area in its own metadata
   record.** The area is the end of the keyed storage metadata record,
   which is then longer by it and carries version 8; every other file
   keeps version 7 and its bytes
   ([Keyed storage without a matrix](#keyed-storage-without-a-matrix)).
   This settles open question 11 for such a file.

6. **The region is the rule (2026-12-14).** After the measurement of step 1
   (the append log ahead of the ring in 64 % to 93 % of reader snapshots,
   the region in none, at the same steps a second), a new file of a format
   that can hold a region gets one without declaring it:
   `LogStorage::Auto`, the default, resolves to a region at create when
   the format has a ring and log blocks, pins the computed schema hash, and
   declares no policy a region refuses; otherwise to the append log. At
   open it resolves to the form the schema hash in the file's header names,
   so files written before keep opening and stay files of the append log.
   `log_storage: linear` keeps the append log for every new file. This
   settles open question 2. The declaration is no longer experimental, and
   the points the format section marks *provisional* are fixed as written:
   a file of this layout is read by later releases.

7. **Log-only formats get a minimal ring (2026-12-15).** After the
   measurement of step 8 (a file of at least 137,138 bytes against 206;
   on `mixed` publish p99 shorter, throughput and reader lag about the
   same), a format
   with neither matrix blocks nor keyed storage holds a region too, by
   default and when it declares one: its file carries a write-ahead ring of
   its own, hosted by a keyed storage metadata record that holds no keyed
   block. This settles open question 4
   ([What step 8 adds](#what-step-8-adds-log-only-formats)).

What is implemented of them is listed under the
[staged plan](#staged-plan); the bytes are in
[The format of a shared log region](#the-format-of-a-shared-log-region).

## The idea

Log records never change once written. Today they are appended at the end of
the file, between ring segments, tile regions and keyed pages. The proposal:
give log data a region, as a matrix block has one, and keep appending inside
it, "in effect a special, log-only matrix". The
[matrix layout](matrix-computed-tile-positions.md) already has the parts:
chunks that double, 64 chunk offsets per block, chunks appended as holes, a
chunk's offset staged through the ring, and writes into space no publication
points at going straight into place.

Six hypotheses, each tested below:

| # | Hypothesis | Result |
| --- | --- | --- |
| 1 | The ring publication is the log publication | **Holds.** The log end is one more staged range, like a chunk offset. No new frame kind, no ring header change |
| 2 | Nothing at the file tail needs truncating; open question 12 of one-publication goes | **Holds, on two conditions**: tombstones, ops and metadata entries move into a region too, and a region file writes no commit markers. A torn last record is still cut, but nothing published refers to it |
| 3 | Per-block tails fall out | **Holds for new files**, and does not need a region per block: it comes from the publication carrying a fixed tail entry per block. It does nothing for existing stream files |
| 4 | Appends use the CRC-checked one-barrier path | **Holds partly.** The path exists in the engine, but matrix tiles written in place do not use it, a check cannot grow with a run today, and three cases still pay two barriers |
| 5 | Stream and native logs become one structure | **Holds partly.** One structure and one rule (visible at publication) for new files. "Visible once written" cannot be offered, a log-only file needs a ring, and existing stream files stay as they are |
| 6 | A hash chain per block is natural | **Holds**, as fields of the publication. It replaces the "one chain per file in log order" of the hash-chain proposal with per-block chains under one publication head |

## Today

### What the matrix machinery does

- **Regions and chunks.** A region is hole records appended back to back;
  `append_region` checks that they are adjacent and returns the base and the
  stride (`mt/writer.rs:301`). A growing block has 64 chunk offsets
  (`mt/geometry.rs:38`); chunk `k >= 1` holds twice what came before
  (`geometry.rs:468`); a tile's place is arithmetic over base, stride and
  index (`geometry.rs:75`, `:509`).
- **A chunk joins the file with its data.** The first write that reaches a
  missing chunk appends it and stages its 8-byte offset through the ring
  (`mt/writer.rs:228` to `:240`). An appended record sets `appended`, so the
  publication pays a barrier before its commit frame
  (`mt/ring_store/staging.rs:620`, `mt/ring_store.rs:627`).
- **Hole records.** `AppendPayload::Hole` writes the header, the anchors the
  range reaches and the footer, marks the file sparse on Windows and gives
  the blocks back on Apple systems (`file/record_file.rs:366` to `:397`).
  They are in-place records of block id `0xFFFF_FFF3`
  (`file/mutation_permit.rs:135`, `file.rs:75`), whose record checksum leaves
  the payload out (`file/record_checksum.rs:32`).
- **Direct writes.** `write_fresh` writes outside the ring and sets
  `appended` (`staging.rs:594`). `write_unreferenced` and a stage into a
  record appended since the last publication also write directly, and record
  a *check* `(target, len u32, crc32)` when the space was in the file at the
  last publication (`staging.rs:145`, `:166`). Up to 256 checks go into a
  frame before the commit frame (`ring_store.rs:34`, `staging.rs:215`); a
  recovery that finds the publication unconfirmed reads the bytes back
  (`mt/ring_store/checkpoint.rs:301`, `:360`). The check's CRC does not
  depend on the format's integrity policy (`mt/wal.rs:50`).
- **Visibility.** A tile written in place names its generation and session in
  its header; a reader ignores a tile newer than its snapshot
  (`mt/fresh.rs:140`). A writer records the session in the fresh-tile area
  and syncs before the first such write of a generation
  (`mt/writer.rs:137`).
- **Readers.** `RingReader` holds a snapshot generation, an overlay, a page
  cache and a scan buffer, all allocated at open (`mt/view.rs:380`, `:398`).
  `follow` reads the ring header and scans the new frames (`view.rs:489`).
  A reader caches chunk offsets in a box of `blocks x 64` words allocated at
  open (`view.rs:670`).
- **Larger than the ring.** Past half the ring a publication streams into
  overflow space under an on-disk index (`staging.rs:474`, `:498`).
- **Proofs.** Kani: seven ring harnesses (`verification/matrix_ring.rs:24`
  to `:237`), seven geometry harnesses (`verification/matrix_geometry.rs:21`
  to `:163`), two index harnesses (`verification/matrix_index.rs:11`,
  `:32`). Verus: `tile_offset` and `lemma_tiles_never_overlap`
  (`geometry.rs:75`, `:728`). The harness bodies were *not checked*, only
  their names.

### What the native log does

- A push frames one record at the end of the file: header (32 bytes), payload,
  optional footer (32) (`file/mutation_permit.rs:292` to `:349`,
  `file.rs:95`). The header holds block id, version, flags, sequence, payload
  length, checksum and a length hint (`native_layout.rs:132`); none of them
  is a position. The footer holds the offsets of the previous record of the
  block and of the key (`mutation_permit.rs:272` to `:288`).
- Sequences are one gapless series for the whole file
  (`mutation_permit.rs:395`).
- The writer keeps a tail per block id, a sorted vector that grows once per
  distinct id (`file/tails.rs:149`, `:346`). A block is walked newest first
  through the footer chain (`file/directory.rs:276`).
- Open resumes at the newest anchor that carries a summary (record count,
  sequence high-water, tails) and frames from there to the end
  (`file/scan/anchored.rs:31`, `anchor.rs:396`); anchors are every 4 MiB
  (`anchor.rs:58`). A stream summary is another encoding that a native open
  ignores (`anchor.rs:509`).
- `follow` compares the file's length with the handle's and frames the new
  bytes (`file/follow.rs:243` to `:291`).
- A marker format bounds readers by `VPUB` (`published_end.rs:47`,
  `file/lifecycle.rs:514`); a writer open cuts an uncommitted tail
  (`lifecycle.rs:378`); a native writer of another policy withdraws the
  published end (`file/append/durability.rs:255`).
- A variable record over 64 KiB is stored chunked, table inside the payload
  (`file/record_chunks.rs:1` to `:24`).
- Replacement, rewrite and defragment are refused for matrix files, and
  replace, rewrite, defragment, merge and compaction for keyed storage
  (`file/mutation.rs:21`, `:26`, `:267`, `file/mutation/defragment.rs:52`,
  `:59`, `file/mutation/rewrite.rs:38`, `:43`, `file/merge.rs:223`).

## What is reused as it is

| Part | Code | For a log region |
| --- | --- | --- |
| Chunk allocation, 64 offsets, doubling | `mt/geometry.rs:38`, `:422`, `:468`; `mt/writer.rs:228` | Unchanged in mechanism. `locate_tile` assumes tile rows and columns (`geometry.rs:444`); a log needs the same arithmetic over bytes |
| Hole records | `mt/writer.rs:301`, `file/record_file.rs:366`, `file/mutation_permit.rs:135` | Unchanged. A new record kind next to `Tile` (`mt/mod.rs:66`) |
| Offset through the ring | `mt/writer.rs:240`, `staging.rs:13` | Unchanged |
| Position arithmetic | `tile_offset` (`geometry.rs:75`) | Unchanged, with a byte as the tile: `tile_offset(base, stride, 1, p / per_record, p % per_record)`. The Verus lemma has no lower bound on `tile_bytes` (`geometry.rs:738`) |
| Staging, frames, publish, barrier | `mt/ring_store.rs:608`, `staging.rs:22` | Unchanged |
| Checks and their recovery | `staging.rs:166`, `:215`; `checkpoint.rs:360` | Reused; one addition, see [hypothesis 4](#hypothesis-4-one-barrier) |
| Recovery | `checkpoint.rs:294` | Unchanged. It decides the log end because the end is a staged range |
| Reader snapshot, follow, expiry | `mt/view.rs:447`, `:489`, `:539` | Unchanged |
| Checkpoints | `checkpoint.rs:61`, `:101` | Unchanged. Log bytes never enter the ring; the metadata page that holds ends and offsets is one more page a checkpoint writes |
| Publications larger than the ring | `staging.rs:474` | Not involved for log data: a run of any size costs one staged entry |
| File store | `file/matrix_tiles_io.rs:84`, `:99`, `:123` | Unchanged. In-place writes step around anchors (`primary_file.rs:707`) |
| Kani and Verus | above | The ring and index harnesses and the offset lemma cover a log region as they are (*inferred* from what they are about). The slot and tile-shape harnesses do not apply. The running check and the log position arithmetic need new ones |

## Where the matrix code assumes fixed cells

| Assumption | Code | A log needs |
| --- | --- | --- |
| A tile is a header, a commit bitmap and equal slots | `geometry.rs:13`, `:150` to `:219` | No tile at all: a region is a byte stream of records |
| A cell is found by row and column | `geometry.rs:250`, `:444` | A record is found by a stream position or by framing forward |
| A write knows its length (`stride`) | `mt/api/write.rs:22`, `:62` | Any length |
| Commit state is a bit per cell, read with the tile header | `api/write.rs:454`, `:572` | One published end per region |
| A tile's header says which generation wrote it | `mt/fresh.rs:129`, `mt/writer.rs:147` | Nothing per record: a record below the published end is published |
| Walks read every tile header of a chunk | `mt/view.rs:321` | Forward framing up to the end |
| One growing dimension for all blocks of a format | `geometry.rs:366` to `:373`, `:408` | Each log region grows on its own |
| The metadata record exists only with a matrix block, and its shape starts from the first one | `mt/api.rs:312`, `file/matrix_tiles_io.rs:231` | A metadata record for a format with no matrix |
| Scratch sized by tile shape | `mt/api.rs:116` | A read window and a tail entry per region |

None of `mt/api.rs`, `api/read.rs`, `api/write.rs`, `api/flags.rs`,
`fresh.rs` or `unit_cache.rs` (about 2,900 lines) applies to a log.

### The log tile kind

**Records keep their framing.** A region holds records back to back, each
with today's header and footer. The header has no position in it, so
decoding, the record checksum, chunked records and compression apply as they
are; the chunk table sits inside the payload (`record_chunks.rs:16`).

**A region is addressed as a stream.** Position `p` of a region maps to the
file through the chunk and the stride, as a tile index does. A record may
cross from one region record to the next and from one chunk to the next: it
has to, because a region record's payload is at most the record payload
limit (`geometry.rs:496`) and a user record of that payload length is 64
bytes longer. Reads and writes go through one helper that splits at those
boundaries, as the anchor layer splits at anchors (`anchor.rs:3`). A record
larger than a chunk runs into the next chunks, which are appended as needed;
64 doubling chunks cover any `u64` position, so no size is refused.

The price: code that reads a record as contiguous logical bytes at an offset
(`file/record_read.rs`, `file/record_io.rs`, `file/mmap_views.rs`) must read
through the helper. A mapped view of a record that crosses a boundary is not
one slice; how the mmap paths would cope was *not checked*.

**What replaces the commit bitmap.** One *tail entry* per region, in the
metadata record, staged whole through the ring by every publication that
appended to the region:

```text
end u64 | records u64 | newest record start u64 | newest sequence u64
```

32 bytes, plus the 12-byte entry header (`mt/wal.rs:44`): 44 bytes in the
commit frame per region that advanced. The file also stages one
`next sequence u64`. Always the same range at the same place, which is the
rule ranges in the ring follow (`mt/view.rs:144`). A reader reads the entry
through its snapshot like a chunk offset (`view.rs:738`).

**Unpublished bytes.** Bytes at or past the published end are not there for
anyone. After a crash the next writer continues at the end the recovered
generation names and writes over whatever is there. No fresh-tile area, no
session and no clearing are needed, and the barrier `begin_fresh` pays
(`mt/writer.rs:137`) is not paid.

## The six hypotheses

### Hypothesis 1: one publication

Holds. The tail entry is staged like a chunk offset
(`mt/writer.rs:240`), so the commit frame that publishes matrix and keyed
changes publishes the log ends, and recovery adopts both or neither
(`checkpoint.rs:294`). A reader gets the generation and every end from one
snapshot. Rows 1 to 7 of one-publication's table have no equivalent in a
region file.

It needs no frame flag `16` and no ring header version 3. Log bytes still do
not pass through the ring, which was the objection to that note's option C.

### Hypothesis 2: no truncation

Holds on two conditions.

1. Every record a publication commits lives in a region. Tombstones, ops and
   application metadata entries are appended to the linear log today
   (`file/append.rs:471`, `:494`). If they stay there, a marker format still
   cuts them at open (`lifecycle.rs:378`).
2. A region file writes no commit markers and has no `VPUB` end. Then the
   marker a store sync writes (`file/matrix_tiles_io.rs:127`, row 5) has no
   reason to exist.

What remains at the tail is in-place storage records and the manifest. A
crash can still tear the last appended record, and framing cuts it. That is
safe: a ring segment is synced before its table entry is written
(`ring_store.rs:752` to `:757`), and a chunk is reached only through an
offset in a commit frame that the barrier precedes (`ring_store.rs:627`).
So one-publication's open question 12 has no case left.

New cost: a chunk appended by a publication that never committed stays in
the file with no offset pointing at it. On a sparse file system it costs
what was written into it; elsewhere its whole size. The next writer could
adopt a trailing hole record of the right size instead of appending another
(open question 9).

### Hypothesis 3: tails

Holds for region files. The tail entry is what a native open takes from an
anchor summary today: count, newest record, sequence. It is published
atomically and cannot be stale, so the three problems of #101 step 1 (no
tails in a stream summary, a different count, a stale next sequence after an
in-place replace) do not arise.

Two limits. It comes from the publication carrying a fixed entry per block,
not from blocks being apart: one shared region with a table of per-block
tails gives the same. And it changes nothing for files stream writers have
already written.

### Hypothesis 4: one barrier

Holds partly.

- `write_fresh`, the call matrix tiles use, always costs the first barrier
  (`staging.rs:601`). The check path is `written_direct`, used for keyed
  pages and fresh records.
- A check is one write of one range. A second write of the same range
  replaces it; an overlapping one gives the checks up (`staging.rs:179` to
  `:188`). A log run is many adjacent writes. It needs a **running check**:
  per region, the start of the open run and a CRC hasher, emitted as one
  entry at publication. This is the one change to `RingStore`, about 100
  lines (*estimate*).
- Still two barriers: a publication that appended a chunk
  (`staging.rs:631`); a run piece over 4 GiB (`staging.rs:170`); more than
  256 pieces (`staging.rs:189`), a piece being a run within one region
  record.
- Recovery reads an unconfirmed run back 4 KiB at a time
  (`checkpoint.rs:387`). One-publication's open question 9 (a size above
  which the writer pays the barrier instead) stays.
- Its open question 8 goes: the check does not use the record checksum.

### Hypothesis 5: one structure

Holds partly. See [formats without a ring](#formats-without-a-ring). A
region log publishes at `sync`, which is the stream rule. It cannot make a
record visible once written, which is what a native handle gives a `none` or
`record_footer` format today (`durability.rs:255`).

### Hypothesis 6: hash chain

Holds. See [log hash chain](#log-hash-chain-99).

## Global order: a decision

Today file order is write order across blocks. Stream `events()` walks the
file (`stream/reader.rs:198`); native scans, `follow` and `seek_sequence`
(`file/reader.rs:329`, through anchors, `anchor.rs:14`) rely on it. With
regions, order across regions exists only as sequence numbers. The
maintainer has not said which form is meant.

| | A: a region per block | B: one shared region | C: shared by default, own region per block on request |
| --- | --- | --- | --- |
| Global scan, `events()` | `k`-way merge by sequence over `k` regions; one 32-byte header held per region; `k` read streams | Forward framing, as today | Merge over the shared region and the few own regions |
| Read one block | Sequential, oldest first, no footer chain | Footer chain, newest first, or a scan, as today | Either, per block |
| `follow` | New range per region, merged if order is wanted | One new range | Both |
| Tails | Tail entry | A tail table of the same entries | Both |
| Tombstones, ops, metadata entries | Need a home: the block's region or a region for internal ids | In the shared region | In the shared region |
| Hash chain | Per block; cross-block order bound by the sequence in each leaf | One chain in log order, as proposed in #99 | Shared chain plus per-block chains |
| Audit reading | "All records of block X" is one read; "what happened in order" is a merge | The reverse | Both |
| Space | A chunk 0 and a wasted tail per block | One | One, plus one per own region |
| Fixed state | Per declared log block | One region, tails per block | Per declared block |

**Recommended: C, built as B first.** The shared region keeps every
order-dependent reader meaning and test, costs one chunk, gives tombstones
and ops a place, and already delivers hypotheses 1 to 4. A region of its own
is then a block setting for blocks that are read alone or chained alone,
which is the maintainer's picture. Building A first would put the merge, the
per-block space cost and the question of internal records on the critical
path of #85 for a benefit (sequential per-block reads) that #85 does not
need.

`seek_sequence` has no answer in any option: anchors inside a region are
written with the hole and describe the region record
(`record_file.rs:374`). It would need sequence marks in the region
(open question 8).

## Formats without a ring

A log-only format has no ring today. Where is its publication point?

| | Minimal ring | `VPUB`-style table of ends | A publication record in the region |
| --- | --- | --- | --- |
| Authority | commit frame | header slot | newest record that verifies past the slot |
| Barriers per publication | 1 (2 in the cases above) | 2: a slot is not synced today (`durability.rs:274`), so an acknowledged sync could be lost | 1 |
| New machinery | none | slot codec | the stream root and recovery walk, rebuilt for regions |
| One rule for all files | yes | no | no |

**Recommended: a minimal ring.** The smallest is 68 KiB
(`mt/wal.rs:63`). Publications cost about `40 + 44 x regions` bytes of ring,
so it holds some hundreds of them between checkpoints. Only keyed storage
starts lazy checkpoints today (one-publication, "Checkpoint cost"); a
log-only writer should too, or it pays two barriers each time the ring
fills.

Against the measured figures (stream-into-native, section 2), all
*inferred*, none measured:

| | Stream today | Native today | Region log, minimal ring |
| --- | --- | --- | --- |
| Reader open | 9 reads, 142 B, 7 to 11 µs | 135 to 144 reads, 2.1 MB, 0.2 to 5 ms | Metadata, ring header and table, the frames since the last checkpoint (at most the ring): a few reads, under 70 KiB. Nothing is framed |
| Reader heap | 176 B | 148 KB | 64 KiB scan buffer, the overlay, and a 1 MiB page cache as opened today (`view.rs:405`, `mt/index.rs:46`). A log-only reader needs the 8-page minimum (`index.rs:239`); that is a parameter to add |
| Writer open | 6.2 ms (100 B records) | 3.2 ms | Ring recovery only; no log bytes read unless the last publication is unconfirmed |
| Writer heap | 6.8 MB | 148 KB + 131 KB | Ring engine (overlay, 1 MiB cache, two 64 KiB buffers, `ring_store.rs:530`) plus the record buffer |
| Barriers per sync | 1 | 1 | 1; 2 when a chunk is appended |
| Idle follow | 1 read, 48 B | no read | 1 read of the ring header slots |
| Smallest file | header and records | header and records | plus metadata record, 68 KiB ring and chunk 0 |

So a region log frames nothing at open, like a stream reader, but costs
memory and a floor on file size.

## Readers and writers

- **Open** reads the metadata record, the ring, and the tail entries. No
  record is framed. Count, newest record and next sequence are known.
- **`follow`** follows the ring (`view.rs:489`), re-reads the tail entries,
  and frames `[old end, new end)` of each region that moved. It does not
  look at the file's length.
- **Expiry.** A log reader holds ends, and bytes below an end never change,
  so log reads cannot return `SnapshotExpired`.
- **Random access.** A record's file offset is stable, because regions never
  move; `AppendInfo` offsets and the keyed offset chain keep their meaning.
  Reading at an offset needs the region's geometry to step over region
  record framing.
- **Reading one block** in a region of its own is a forward sequential read.
- **Writer resume.** Recovery of the ring gives every end. The writer reads
  back only the checked run of an unconfirmed last publication.
- **Memory.** Fixed state: per region, the geometry (three words), a tail
  entry, the open run's start and hasher, a held header for the merge; for
  readers, 64 cached chunk offsets per region. Sized by the declared log
  blocks, allocated once at open. Each of these is a new or widened heap
  container in library code (the reader's chunk-offset box, `view.rs:670`,
  would grow to cover log regions) and **needs the maintainer's approval**,
  or a fixed inline bound such as the 64 keyed block types keyed storage
  allows (`format/spec_validation.rs:270`). After open nothing allocates:
  appends go from the caller's buffer to the file, scans stream through the
  handle's read window, and a record or run of any size is never held whole.

## Compatibility

- **0.13.x files** keep their linear form and open as today. Nothing in this
  proposal reads them differently.
- **Both forms are read for as long as the linear log exists.** This note
  does not propose removing it; for formats without a ring it stays the
  default.
- **What makes 0.13 refuse a region file.** For a format with a matrix:
  metadata layout version 4, answered with `StorageVersionMismatch`
  (`geometry.rs:588`). A region record kind of version 8 is refused when
  framed, as "unsupported internal record version"
  (`file/header_codec/payloads.rs:476`), but an anchored open frames only
  from the newest anchor (`anchored.rs:31`), so a 0.13 reader of a format
  without a matrix could open the file and show an empty log (*inferred*).
  A region file therefore needs the container-level refusal the hash-chain
  note proposes (a new marker with a required-features block; its open
  question 4). One mechanism should serve #85, #87 and #99.
- **Conversion.** A linear file's records are interleaved, so moving them
  into regions is a rewrite into a new file. A hybrid (the linear prefix
  stays, new appends go to regions) is possible without copying, but that
  file then needs both readers for good. Not proposed for 0.14.
- **`keyed_storage = log` blocks** are log blocks and go into a region.
  `keyed_offset_chain` keeps its meaning, since offsets are stable. The
  keyed tail map is built today by walking the block chain
  (`file/append.rs:146`); in a region it is a forward read.
- **Tombstones and `delete`, `push_op`**: appended like any record; they need
  the shared region, or the region of the block they concern.
- **`replace_*`, `defragment`, `mark_record_dead`, keyed merge and
  compaction**: refused for a region file at first, as for matrix and keyed
  storage today. Records in a region are immutable, and nothing ever drops
  one. Merge and compaction could later read region files as inputs.
- **`segment_on_flush`, `open_digest_on_flush`, `header_tails`,
  `checkpoint_on_flush`, transaction-marker policies**: refused with a
  region log, or accepted and ignored for the log
  (open question 6). The tail entries carry what they exist to carry.

## Code that walks the file linearly

| Walker | Code | With log data in region records |
| --- | --- | --- |
| Record scan | `file/scan.rs`, `native_scan.rs` | Frames a region record as one in-place record and steps over its payload. It sees no user record. Its duplicate-sequence check (`native_scan.rs:341`) no longer sees them either; the region reader checks that sequences rise |
| Anchored open | `file/scan/anchored.rs:31` | Works and is cheap: the linear tail is a few storage records. Its summary no longer describes the log |
| Recovery scan and tail cut | `anchored.rs:53`, `file/lifecycle.rs:378` | Touch only linear records. Whether a scan charges a hole's length to the scan-bytes limit was *not checked* |
| `verify_all` | `file/directory/scan.rs:94` | Checks a region record's header and footer only (`record_checksum.rs:32`). Needs a pass per region: frame to the published end, check each record |
| `diagnose_file`, conformance | `diagnostics/diagnose.rs:245`, `conformance.rs:430` | Need a log region check beside the matrix one. The conformance report already says bytes beyond the inspected publication are unverified for matrix files |
| Sync marker links | `sync_marker.rs:24`, `:139` | Leave in-place payloads out, so a link says nothing about region content |
| Segments, open digests, header tails | `file.rs:46`, `:148`, `:409` | Describe linear records only |
| `seek_sequence` | `file/reader.rs:329` | Finds nothing in a region |
| `block_chain` | `file/directory.rs:276` | Still works if footers keep the previous-record offset; a forward read is cheaper |

## What this changes in the three proposals

### One publication (#85)

For a region file the ring commit is the only commit point, as in that
note's option A, but without its format change and without its two risks.

- **Not needed:** the log frame, ring header version 3, option B's joint
  slot, option D. Option C stays rejected.
- **Risks that go:** the recovery order (seven call sites of
  `open_published_end`), since no log cut waits on the ring; ring records
  cut with the log; the marker a store sync writes.
- **Open questions that go:** 8 (integrity policy for one barrier) and 12
  (segment table entry).
- **That change:** 1 (the stream handles: now "does a log-only format get a
  ring"); 5 (switching a 0.13 file on open: not without the hybrid form);
  6 (the refusal: metadata version for matrix formats, a container
  mechanism otherwise).
- **That remain:** 2 (rule or opt-in), 3 (`none` and `record_footer` lose
  visible-once-written; sharper here, because a region cannot offer it at
  all), 4 (`commit()` and on-flush `flush()`), 7, 9, 10, 11, 13.
- Its plan steps 1 and 2 (pin today's behaviour, the benchmark, one source
  for the reader's log bound) are needed either way.

### Log hash chain (#99)

- Option B's link record becomes fields of the publication: a 32-byte head
  in each chained region's tail entry, staged with it. No record id
  `0xFFFF_FFF2`, no header-tail entry, and a head is durable exactly with
  its publication.
- The leaf does not change: it is built from header fields and the stored
  payload, none of which depends on position.
- "A commit boundary is required" is met by every region file, whatever its
  policy, so that note's open question 5 has no case here.
- Per block or per file: per-block chains become natural, and each leaf
  already holds the sequence, so a verifier that merges by sequence and
  checks that sequences are gapless sees cross-block reordering and removal.
  A publication head over the region heads and the next sequence gives the
  one value to export. With option B above (shared region) the chain is the
  per-file chain as proposed.
- Unchanged: the external head, the dependency and feature questions, the
  refusals, and that in-place storage is not covered.

### Stream into native

| Step | Under this proposal |
| --- | --- |
| 1. Native reads stream summaries | Unchanged, and still needed if existing stream files are to open natively in bounded time. Nothing here fixes what #101 found; that state exists only in files of the new form |
| 2. Native batch push | **Survives, confirmed.** A staged chunk of prepared records is one positional write into the region (split only at a region record boundary) and one update of the running check. Per-record duties shrink to count, newest start and sequence; no anchor summary is written per crossed anchor, because anchors in a region were written with the hole. The keyed tail map still needs an update per keyed record. The branch that implements it was *not checked*; it is not in this tree (`push_iter` exists only in `stream/writer.rs:303`) |
| 3. Sync-marker mode on native handles | For new files, replaced by ring publication. Still needed to keep writing existing stream files, unless they become read-only or are converted |
| 4. Reader API equivalents | Remain. `events` is the forward read of the shared region, or the merge |
| 5. Remove the stream handles | Remains, and still depends on what happens to existing files |
| Gap 4, reader open in microseconds | Mostly closed: nothing is framed at open |

## Costs and risks

- **Space for small files.** A region file has a metadata record, a ring and
  a chunk 0 per region before its first record. With a region per block and
  many declared blocks this multiplies. Holes help only on file systems with
  sparse files; FAT, and any copy that does not keep holes, pay the
  apparent size ([known limitations](../known-limitations.md#matrix-io-and-storage)).
- **Doubling.** The last chunk is on average half empty, so apparent size is
  up to twice the data. Tools that count apparent size (quotas, plain
  copies, some backups) see that. Capping chunk size would need more than 64
  offsets.
- **Leaked chunks** after a crash (hypothesis 2).
- **Fragmentation.** Regions that fill at the same time take disk blocks in
  write order, so their extents interleave on disk even though each is
  contiguous in the file (*inferred*; depends on the file system).
- **Read-ahead.** A merged scan is `k` sequential streams instead of one.
- **Reader and writer memory** for log-only files rises from the stream and
  native figures unless the ring's caches are sized down.
- **Lost functions:** `seek_sequence`, visible-once-written, replace and
  defragment, the linear derived records.
- **Size of the change.** About 5,600 lines of engine are used unchanged
  (`ring_store.rs` and its two parts, `wal.rs`, `view.rs`, `index.rs`,
  `arena.rs`, the file store). About 2,900 matrix lines do not apply. New
  (*estimate*): 2,500 to 4,000 lines of library code and 2,000 to 3,000 of
  tests: region geometry and metadata (150), the running check (100),
  writer (400 to 600), reader and follow (400 to 600), merge (200 to 300),
  declaration and refusals (250), and the largest part, routing the native
  record API (push, typed reads, verify, diagnose, keyed log blocks) to
  regions (800 to 1,500).
- **Verification.** New Kani harnesses for stream position arithmetic and
  the running check; the crash tests of the ring on stores that keep any
  subset of writes, with log runs; allocation tests for the new paths;
  inventories re-recorded; fuzz targets for a damaged tail entry and a
  damaged region.
- **Where it is worse than the linear log:** small files, many blocks,
  non-sparse file systems, log-only workloads, and two forms of log to
  maintain for as long as both exist.

### What to measure before committing

On one machine, interleaved, three runs each, with a device that has real
barriers (the stream-into-native machine was mounted `nobarrier`):

- `tools/format-bench` `mixed` (the log-only path; `vl_native`, `vl_stream`
  and a new region candidate): throughput, publish p99, file size, apparent
  size, extents of the file.
- `tools/format-bench` `sim` with a log record per step (the scenario
  one-publication's step 1 asks for): steps a second, publish p99, barriers
  a step, inconsistent views, checkpoint counts.
- `crates/varlit/examples/stream_native_gap.rs` `open` and `append` with a
  region handle beside `stream` and `native`: reader and writer open (reads,
  bytes, time), heap held, single and batch append, follow.
- Small files: size of a file with 1, 10 and 100 records, for 1, 8 and 64
  log blocks, on ext4, NTFS, APFS and a FAT volume.
- Time to open after a kill with a large unconfirmed run.

## Verdict

**Is it "mostly existing function"?** For storage, publication, recovery and
reader snapshots, yes: that machinery is used as it is, with one small
addition. For the log itself, no: nothing of the cell and tile code carries
over, and the native log's own code (append, scan, tails, anchors, follow)
does not apply inside a region. Of the code a region log would run through,
about three fifths exists (*estimate*).

**Is it right for 0.14?** As the form of the log in files that already have
a ring, it is a better answer to #85 than option A: the same single commit
point, no ring format change, no recovery-order change, and two of that
note's open questions gone. As a replacement for the linear log everywhere,
not in 0.14: the costs for small and log-only files are not measured, and
0.13 files keep the linear form in any case.

### Staged plan

Each step can be merged alone. Steps 1 to 3 change no behaviour of any file.

1. **Pin and measure.** One-publication's step 1, and the measurements above
   on the unchanged code.
   *Status (2026-12-13): the ring-and-log scenario is measured, after steps 2
   to 6 rather than before them. `sim` followers now count the log records
   of every snapshot against the step its ring generation shows
   (`log_ahead`, `log_behind`). `FB_SMALL=1`, 1000 steps, 64 log records of
   256 bytes a step, two followers, three runs each, interleaved, median
   [min-max], on a 4-CPU container whose `fsync` takes about 0.1 ms:*

   | Candidate | Steps/s | Publish p99 ms | Barriers a step | Snapshots with the log ahead of the ring |
   | --- | --- | --- | --- | --- |
   | `ring16m` (no log) | 46.5 [45.8-47.8] | 21.0 [20.3-21.9] | 1.506 | - |
   | `log` | 46.1 [46.0-46.3] | 23.5 [22.0-26.3] | 1.506 | 64 % (10,700 to 11,007 of 16,473 to 16,867) |
   | `log-region` | 45.0 [44.3-46.4] | 23.2 [21.4-26.7] | 1.514 | 0 of 18,286 to 19,099 |
   | `batch` (no log) | 52.9 [51.8-53.6] | 25.1 [24.5-26.3] | 1.504 | - |
   | `log-batch` | 52.3 [51.8-53.3] | 26.6 [25.2-27.1] | 1.504 | 93 % (13,302 to 14,312 of 14,320 to 15,437) |
   | `log-region-batch` | 53.6 [52.1-54.8] | 25.9 [24.7-25.9] | 1.512 | 0 of 14,537 to 15,472 |

   *No snapshot showed the log behind the ring, and none was torn or
   corrupt. 500 checkpoints in every run; file growth during the steps 42.6
   MB with a log of either form, 21.1 MB without. The linear log is ahead
   because its records are visible as soon as they are framed, before the
   `sync` that publishes the step (row 4 of one-publication's table). Not
   measured: a device with slow barriers, and 1 GB and 10 GB grids.*
2. **Format, read side.** Metadata layout with log region entries and tail
   entries, the region record kind, decoding, fixtures that 0.13 files still
   open. The refusal mechanism, decided with #85 and #99.
   *Status (2026-12-11): done, read side only, see
   [The format of a shared log region](#the-format-of-a-shared-log-region).
   The area, the tail entry in both forms, the record kind, the position
   arithmetic and their validation exist in `matrix_tiles/log_region.rs`,
   with Kani harnesses in the `matrix-tile-geometry` contract; nothing
   writes or reads a region in a file. `log_storage: region` is declared,
   hashed and refused at create and open. The refusal by 0.13 readers is
   the schema hash, with the limit described there; no fixture changed.*
3. **Running check in `RingStore`.** With its crash tests and a harness.
   *Status: implemented as `RingStore::append_run`, which nothing but tests
   calls yet. A run is kept as an entry of the existing checks whose CRC is
   still open, so the frame of checks and recovery are unchanged. Four runs
   grow at a time; a further one takes the place of the run extended least
   recently, which stays a check of the bytes it had. An overlap, a run past
   4 GiB, more than 256 checks, a record appended in the same publication
   and a staged range covering the bytes pay the barrier as before.*
4. **A shared log region for formats with a ring**, behind an opt-in
   declaration and marked experimental. Two barriers per publication at
   first. Everything listed under Compatibility refused.
   *Status: implemented, and since 2026-12-14 the default for a format
   that can hold a region (decision 6); see
   [What step 4 writes and reads](#what-step-4-writes-and-reads) for
   formats with matrix blocks and
   [Keyed storage without a matrix](#keyed-storage-without-a-matrix) for
   formats with keyed storage alone, which were refused until the keyed
   storage metadata record could hold the area. Reader follow, which the
   plan lists under step 6, is included: the region's end is part of the
   matrix generation a reader already follows.*
5. **One barrier**, through the running check, with the read-back bound.
   *Status: implemented; see [What step 5 changes: one
   barrier](#what-step-5-changes-one-barrier). The region's appends are
   runs of the ring (`RingStore::append_run`), so a publication whose log
   records went into chunks the file already held pays one barrier. No
   byte of the file format changed: a run is an ordinary check entry.*
6. **Readers:** follow from the ring, `verify_all`, `diagnose_file`,
   conformance.
   *Status: done; see [What step 6 adds: the checks around the
   library](#what-step-6-adds-the-checks-around-the-library).
   `diagnose_file` reports the region and names damage by its part,
   `check_file` and the self-test handle a region file, a fuzz target
   damages region files, and the tests of `verify_all`, `follow`, the
   remaining refusals and a publication cut short at file level exist.
   Nothing in the file format changed.*
7. **A region of its own per block**, as a block setting; the merge.
   *Status: implemented; see [What step 7 adds: a log region of a block's
   own](#what-step-7-adds-a-log-region-of-a-blocks-own). As many regions
   as blocks declare one, at most 7; one hash chain over the whole file in
   sequence order (both decided by the maintainer, 2026-12-14). A file
   without such a block keeps every byte it had.*
8. **Log-only formats:** the minimal ring, reader memory, lazy checkpoints;
   then the decision on the stream handles.
   *Status: implemented (decision 7); see [What step 8 adds: log-only
   formats](#what-step-8-adds-log-only-formats). The stream handles stay
   deprecated (#101) and refuse a region.*
9. **Hash chain fields**, when #99 proceeds.
   *Status: implemented with the hash chain (#99, #139); the tail entry of
   a chained region carries the head (decision 4), see
   [the hash chain note](log-hash-chain.md#where-the-head-lives).*

Step 4 is the first point at which #85's criteria can be measured.

## The format of a shared log region

Defined by step 2 and decoded by `matrix_tiles/log_region.rs`; written and
read since step 4 (`matrix_tiles/log_io.rs`, `file/log_region_io.rs`) for
formats with matrix blocks, and for formats with keyed storage alone since.
All integers are little-endian. What this section marks *provisional* was a
choice of the step that made it; decision 6 fixes it as written.

### Declaration

```text
                          // undeclared: LogStorage::Auto, a region where the
                          // format can hold one (decision 6)
log_storage: region;      // a region always
log_storage: linear;      // the append log always
```

A format-level key of `varlit_format!`, `FormatSpec::with_log_storage` and
`FormatSpec::log_storage()` in code (`LogStorage::Linear | Region`). The
macro and `FormatSpec::validate` require a ring (matrix blocks or
`keyed_storage`) and a pinned schema hash (`schema_hash: computed` in the
macro). `validate` refuses, by name, every declaration a region
does not hold (see [What step 4 writes and
reads](#what-step-4-writes-and-reads)). Every create and open validates its
spec, so a refused format has no file.

### Refusal by earlier readers

A format that declares a log region folds the marker `log-region-v1` into
its computed schema hash, after the keyed storage marker. A format that
does not declare one hashes exactly as before: the hashes of four formats
taken on the tree before the declaration existed are pinned in
`crates/varlit/tests/log_region_declaration.rs`, and the 0.12.1 and 0.13.1
fixture tests are unchanged.

A 0.13 build cannot declare a log region, so for the same blocks it computes
the undeclared hash and refuses a region file with `SchemaHashMismatch`.
**This holds only for a reader that pins its schema hash.** The comparison
is opt-in (`schema_hash: computed` or a literal); a format that leaves
`schema_hash` at 0 compares nothing and would open a region file, find the
linear log empty and, as a writer, append to it. The hash alone is therefore
not a sufficient refusal:

- for a format with a matrix, the writer of a region file stores metadata
  layout version 4 (`LOG_LAYOUT_VERSION`; `LAYOUT_VERSION` stays 3 and is
  what a file without a region carries, bit for bit as before). Every 0.13
  reader answers version 4 with `StorageVersionMismatch` whatever it pins.
  This build reads both and requires the version to match the declaration;
- for keyed storage without a matrix, the writer of a region file stores
  keyed metadata version 8 (`LOG_META_VERSION`; `META_VERSION` stays 7 and
  is what every other file carries, bit for bit as before) in a record
  that is longer by the area. A 0.13 reader checks that version before it
  reads anything else of keyed storage, and refuses; its answer is worded
  as an unfinished create (see
  [Keyed storage without a matrix](#keyed-storage-without-a-matrix)). This
  build reads both and requires the version to match the declaration;
- record kind version 8 is refused by 0.13 when framed, but an open does
  not frame every record, so it is not a refusal to rely on.

Checked against the published 0.13.1 crate with three region files
(`crates/varlit/tests/fixtures/log-region/README.md` has the program and
the files): a reader or writer that pins its hash answers
`SchemaHashMismatch`; one that does not answers `StorageVersionMismatch {
storage: "matrix", expected: 3, actual: 4 }` for the two files whose open
resumes at an anchor, and `InvalidCanonicalEncoding("unsupported internal
record version")` for the small file, whose open frames every record and
meets the region's chunk before the metadata. No open changed a file. The
repository cannot run 0.13.1; its test pins the bytes those answers rest
on.

### The log region area

One per file, in the metadata record. Offsets are from the start of the
area.

| At | Bytes | Field | Changes |
| ---: | ---: | --- | --- |
| 0 | 4 | magic `VLGR` | never |
| 4 | 2 | area version: `1`, or `2` in a file whose blocks have regions of their own (step 7) | never |
| 6 | 2 | flags: bit 0, the tail entry carries a hash chain head; other bits zero | never |
| 8 | 8 | stream bytes chunk 0 holds, at least 4096 | never |
| 16 | 8 | stream bytes per region record, 1 to 2^30 | never |
| 24 | 8 | stride: bytes from one region record's payload to the next, at least the bytes per record plus 32 | never |
| 32 | 4 | CRC32 of bytes 0 to 32, and of bytes 36 to 40 in version 2 | never |
| 36 | 1 | version 2: the number of regions of a block's own in the file, 1 to 7; zero in version 1 | never |
| 37 | 1 | version 2: this area's region, 0 for the shared one; zero in version 1 | never |
| 38 | 2 | zero | never |
| 40 | 8 | next sequence: the sequence the file's next record gets | through the ring |
| 48 | 32 or 64 | tail entry | through the ring, whole |
| 80 or 112 | 512 | 64 chunk offsets, 8 bytes each; 0 where the chunk is not in the file | through the ring, one at a time, once each |

592 bytes without the chain, 624 with it. The fixed part (bytes 0 to 40) is
written once when the file is created. The next sequence, the tail entry and
each chunk offset are each always the same range at the same place, the rule
ranges in the ring follow.

An area of another version is answered with `StorageVersionMismatch`
(`storage: "log region"`); a wrong magic, checksum, padding, flag or shape
with `InvalidCanonicalEncoding` naming what is wrong.

Where the area sits: in a matrix file, in the metadata record's extra area,
last, on a 256-byte page boundary after the keyed storage pointer (`plan`
in `matrix_tiles/api.rs`). 624 bytes are reserved, so a chained tail entry
fits without moving anything. In a file with keyed storage and no matrix,
it is at offset 1224 of the payload of the keyed storage metadata record
of version 8, with the same 624 bytes reserved
([Keyed storage without a matrix](#keyed-storage-without-a-matrix)). The
decoder takes the area's offset from its caller.

### The tail entry

| At | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | end: the stream position just past the newest published record |
| 8 | 8 | records: published records of the region |
| 16 | 8 | newest record start: the stream position of the newest record's header |
| 24 | 8 | newest sequence |
| 32 | 32 | hash chain head covering the records below the end; only in a file whose area sets flag bit 0 |

A reader refuses an entry unless:

- `end <= i64::MAX`;
- with `records = 0`: `end`, `newest record start` and `newest sequence`
  are 0 (the head is not constrained);
- otherwise `newest record start < end` and
  `end - newest record start >= 32` (a record is at least its header);
  `records - 1 <= newest record start / 32`, and `records = 1` exactly when
  `newest record start = 0`; `records - 1 <= newest sequence`; and
  `newest sequence < next sequence`.

Whether the head is the head of the chain is for the chain's verifier; the
decoder hashes nothing.

### Region records and positions

A chunk of the region is region records appended back to back: in-place
internal records of block id `0xFFFF_FFF3` and **block version 8**, appended
as holes (`RecordKind::LogRegion`). The record validator still accepts
versions 1 to 7 only; it starts accepting 8 with the first writer.

Chunk 0 holds stream positions `[0, C)`, where `C` is the area's chunk 0
size; chunk `k >= 1` holds `[C * 2^(k-1), C * 2^k)`, as the chunks of a
growing matrix dimension hold tile rows. With `C >= 2`, 64 chunks hold every
`u64` position. A chunk whose size is not a `u64` holds no byte of any file.

Position `p` in chunk `k` with first payload offset `base`, at `o` bytes
into the chunk, `P` bytes per region record and stride `S`:

```text
file offset = base + (o / P) * S + o % P
```

The last region record of a chunk holds what is left of the chunk. From
`p`, the stream is contiguous in the file up to the end of the region
record's payload or of the chunk, whichever comes first; a read or write
splits there. An offset whose run would end past `i64::MAX` is refused.

A reader refuses the chunk offsets unless:

- the chunks present (offset not 0) are the first ones of the region, with
  none missing between them;
- each chunk present lies whole inside the file, and its size is a `u64`;
- each starts at least a record framing (`S - P`) after the one before it
  ends, since a chunk is appended after every chunk before it; so no two
  share a byte;
- none shares a byte, its first record header included, with storage the
  caller names: the metadata record, the ring's first record and every
  segment of it the handle has loaded, the first chunk of the tile regions
  of the first eight matrix blocks, and the keyed metadata record and the
  keyed block pages are being carved from when keyed storage is open;
- the chunks present hold every published byte (`end` is at most their
  total size).

*Provisional:* a region with no chunk and `end = 0` is accepted, and so is a
chunk appended ahead of the published end. Whether chunk 0 is appended at
create is the writer's decision.

*Provisional (open question 10):* chunk 0's size. The matrix takes chunk 0
from the extent declared at create; a log has none. The size is stored in
the area, so a reader does not depend on how a writer chooses it; the
minimum of 4096 bytes is this step's choice. Declared per format, or a
constant, is not decided.

### Verification

- Kani, in the `matrix-tile-geometry` contract (seven harnesses,
  `verification/log_region.rs`): every `u64` position lies in exactly one
  of the 64 chunks for every chunk 0 of two bytes or more, found with
  shifts only; a position's run is never empty, stays inside its region
  record's payload and its chunk, and stops only at the end of one of them;
  a place maps to `base + record * stride + within` with its run ending
  within `i64::MAX`, or is refused. `tile_offset` is reused with a one-byte
  tile, so the Verus lemma that tiles of a region never overlap covers two
  bytes of a chunk.
- Native tests (`matrix_tiles/log_region_tests.rs`): round trips of both
  forms, the position arithmetic against a walk of a laid-out file, every
  refusal by name, every byte of an area changed four ways and every staged
  word set to edge values, and staged parts of arbitrary bytes: refused, or
  accepted with every published byte inside the file and clear of other
  storage.
- A fuzz target, `log_region_damage`, since step 6: region files with a
  damaged area, tail entry, chunk offsets, records and ring, through both
  opens and every read (see [What step 6 adds](#what-step-6-adds-the-checks-around-the-library)).
  It works on files, not on the decoder alone: the decoder is not public,
  and its own soundness under arbitrary bytes is what the native test
  above checks.

### What step 4 writes and reads

For a format with matrix blocks that declares `log_storage: region`.
The points marked *provisional* were choices of this step; decision 6
fixes them as written.

**Layout.** Create lays the area out and appends chunk 0 before the first
sync. Chunk 0 holds 64 KiB of stream (*provisional*; the size is in the
file, so a reader does not depend on it). A region record holds as many
stream bytes as the format's record payload limit allows, at most 1 GiB.
Chunk `k >= 1` is appended, as hole records, when a record first reaches
it; its offset is staged through the ring and published with the records.

**Append.** `push`, `push_info`, `push_keyed` of a keyed block placed in
the log, and the batch pushes write whole framed records (the header, the
payload and the footer the append log would write) at the region's written
end, split at region record and chunk boundaries from the caller's buffer.
No record is refused for its length beyond what the format's limits refuse
in any file. A record's offset, in `AppendInfo` and in a
`RecordIndexEntry`, is its **stream position** in the region, and the
checksum of a record that covers its offset covers that position
(*provisional*; the alternative is the file offset of its first byte,
which would make a record's identity depend on where its chunk was
appended).

**Sequences.** One counter for the file, as before. A chunk of the region
is a storage record and takes a sequence, so the room a record needs is
reserved before its sequence is taken; a batch reserves room for as much
as its buffer can stage. Sequences of log records rise in file order and
have gaps where storage records took one.

**Publication.** `sync` stages the tail entry and the next sequence into
the generation that carries the matrix and keyed changes made since the
last one: a reader sees all of them or none. A record is visible to
readers from that publication on, not once written; the writer's own
handle also reads what it has written and not yet published. Records
written and never published are not in the file for anyone after a
reopen: the next writer continues at the published end and writes over
them. A chunk appended by a publication that never committed stays in the
file as a record nothing names; the next writer appends its own. A
publication with new log records paid two barriers in step 4; since step 5
it pays one when the records went into chunks the file already held (see
[What step 5 changes: one barrier](#what-step-5-changes-one-barrier)).
`flush` writes nothing more and publishes nothing; a publication made
outside `sync` does not carry the tail.

**Reads.** The record reads of a handle (`blocks`, `blocks_from`,
`decode_blocks_into`, `index_entries`, `record_map`, `scan`,
`read_payload_into`, `read_record_into`, `record_count`, `verify_all`,
`keyed_blocks` of a log-placed keyed block) walk the region's stream in
place of the append log, up to the end the handle's generation shows,
through the caller's buffers and the handle's read window. A reader's
`follow` adopts the new end with the matrix's generation and returns the
stream bytes it grew by.

**Memory.** One allocation per handle at open: the map a handle reads the
stream through (the region's shape and the 64 chunk offsets, 536 bytes).
The writer's state of the region is held inline. Nothing is allocated
after open.

**Refused.**

| What | Where | Answer |
| --- | --- | --- |
| a region without a ring (neither matrix blocks nor keyed storage) | `validate` | `InvalidFormatSpec`: a log region needs a write-ahead ring |
| transaction-marker commit policies | `validate` | `InvalidFormatSpec` |
| `checkpoint_on_flush`, `segment_on_flush`, `open_digest_on_flush`, `header_tails` | `validate` | `InvalidFormatSpec` |
| `block_offset_chain`, `keyed_offset_chain` | `validate` | `InvalidFormatSpec` |
| an embedded manifest, `liveness: footer_flags`, a block left out of the record list | `validate` | `InvalidFormatSpec` |
| `commit`, `commit_durable` | the call | `InvalidFormatSpec`, as without a marker policy |
| `replace_block`, `replace_rewrite`, `defragment`, `mark_record_dead` | the call | `InvalidFormatSpec`, as for any matrix file |
| `seek_sequence` | the call | `InvalidFormatSpec` |
| `mmap_payloads`, `mmap_payload_window`, `mmap_payload_range` | the call | `InvalidFormatSpec`: a record of the region is not one run of the file's bytes |
| stream handles | open | `StreamingUnsupported`, as for any matrix format |
| a file whose area declares a hash chain | open | `InvalidFormatSpec` |

`anchor(k)` answers `None`: the file's anchors mark storage records, and no
walk of the region starts at one. `mmap_matrix` is not a record view and
works.

**Not done in this step:** `diagnose_file` and the conformance checks for
regions (done in step 6); a region per block (step 7); keyed storage
without a matrix (done since, below); the hash chain.

### What step 5 changes: one barrier

Nothing in the file format: the bytes of a region, of the area and of the
ring's frames are what step 4 wrote. A run is recorded as an ordinary check
entry, which the ring has carried for keyed pages since keyed storage, and
recovery reads it back as it reads any check.

**The write path.** `LogWriter::write` hands each piece of a record (the
part of it inside one region record) to `RingStore::append_run` in place of
`write_fresh`. The bytes still go from the caller's buffer straight to the
file. The ring keeps, for the run that ends where the piece begins, its
start, its length and a CRC32 state; at publication each run is one entry
of the frame of checks written before the commit frame. Nothing is held
and nothing is allocated.

**Barriers per publication**, counted by `StorageStats::barriers` across a
`sync` (`crates/varlit/tests/log_region.rs`,
`a_publication_of_log_records_into_held_chunks_pays_one_barrier`; the format
has a matrix, keyed storage and a region, with the default limits). The row
for more than 32 MiB is counted on the ring itself
(`crates/varlit-core/src/matrix_tiles/tests.rs`,
`runs_past_the_read_back_bound_pay_the_barrier`):

| Publication | Step 4 | Step 5 |
| --- | ---: | ---: |
| matrix cell alone, keyed value alone, both (no log record) | 1 | 1 |
| log records into chunks the file held | 2 | 1 |
| the same with a matrix cell, with a keyed value, with both | 2 | 1 |
| a record across two chunks, both held (two runs) | 2 | 1 |
| a batch push into chunks the file held | 2 | 1 |
| records for which a chunk is appended | 2 | 2 |
| a batch push whose reserved room reaches a chunk not yet in the file | 2 | 2 |
| more than 32 MiB of log records into held chunks | 2 | 2 |
| the first publication after a writer reopens, into held chunks | 2 | 1 |

A batch push reserves room for as much as its buffer can stage before it
takes sequences (step 4), so it appends the next chunk as soon as the
region's end is within a buffer length of it. That moves the two-barrier
publication of a chunk earlier; it does not add one, since a chunk is
appended once.

**When the second barrier is still paid.** Each case only costs the
barrier before the commit frame, as in step 4. Nothing is refused, cut
short or held.

- A chunk of the region, or any other record, was appended since the last
  publication. Chunk `k` holds as much as all chunks before it together, so
  a region that grows to `n` bytes has appended about `log2(n / 64 KiB)`
  chunks.
- The publication would record more than 256 checks, runs and keyed pages
  together (`MAX_CHECKS`).
- The publication put more than 32 MiB under running checks (the read-back
  bound, below).
- A piece was written over bytes this publication already wrote. An append
  never does that; a record written again after a write that failed does.
- A range staged through the ring covers bytes of a run. No caller stages
  into a region's payload, so this is a guard, not a case that occurs.

**Check entries a publication uses.** A run ends where a region record's
payload ends, because the framing between two payloads (32 bytes: one
record's footer and the next one's header) is not written by the append.
So a publication uses one check for each region record its log records
touch, plus one for each keyed page written in place. A region record
holds as many stream bytes as the format's record payload limit, at most
1 GiB:

| Record payload limit | Region record | Checks for 1 MiB of log records | Log bytes at 256 checks |
| ---: | ---: | ---: | ---: |
| 64 MiB (the default) | 64 MiB | 1 or 2 | 32 MiB (the read-back bound comes first) |
| 1 MiB | 1 MiB | 1 or 2 | 32 MiB (the read-back bound comes first) |
| 128 KiB | 128 KiB | 8 or 9 | about 32 MiB |
| 4 KiB | 4 KiB | 256 or 257 | about 1 MiB |
| 1 KiB | 1 KiB | 1024 or 1025 | about 256 KiB |

With the default limits a publication uses one check for its log records,
two when they cross into the next held chunk. A format that declares a
record payload limit below about 128 KiB reaches 256 checks before the
read-back bound, and one with a limit of a few KiB pays two barriers for
every publication of more than a few hundred KiB of records. At most four
runs grow at a time (`MAX_OPEN_RUNS`); the log appends to one, so that
bound is not reached by one region.

*Proposal, not implemented (open question 16):* let a run go on across the
framing between two region records of the same chunk, by feeding the 32
framing bytes to the run's CRC without writing them. This would be sound:
the framing is written once, when the chunk is appended, by the same
writer; the chunk counts as held only after a publication whose barrier
followed that append, so the framing is durable before any run covers it;
nothing rewrites it (a region file refuses liveness flags, offset chains
and replacement); and recovery would read it back with the run and adopt
the publication only if it is intact, which a reader of the region needs
anyway. The costs are one 32-byte read per boundary on the write path, or
the same bytes built again from the record's fields, and a second entry
point beside `append_run`. A chunk boundary still ends a run: other
records may lie between two chunks. Then a publication uses one check for
each chunk it touches, whatever the record payload limit.

**The read-back bound.** A recovery that finds the newest publication
unconfirmed by the ring header reads every checked byte back, 4 KiB at a
time, before the writer opens. `RUN_READ_BACK_LIMIT`
(`matrix_tiles/ring_store.rs`, `pub(crate)`) bounds what that is for runs:
**32 MiB** for one publication. Past it the publication pays the barrier
before its commit frame and records no checks, so recovery reads nothing
back. 32 MiB is 0.32 s at 100 MiB/s, the sequential read speed of a slow
disk, in about 8,000 reads; a publication that writes more than 32 MiB
spends longer writing than the second barrier takes. The bound counts the
bytes of runs only; the single direct writes of keyed pages are bounded by
their number (256). It is a constant, not a declaration (open question
15). This answers one-publication's open question 9 for a region file.

**Crash behaviour.** With one barrier the log bytes, the frame of checks
and the commit frame are pending at the same time, and a crash keeps any
subset of them. Recovery adopts the publication only when its commit frame
is whole and every run reads back with its CRC32; otherwise it adopts the
generation before, whose tail entry names the previous end, and the next
writer writes over what lies past it. Tested on a store that keeps any
subset of the pending writes (`matrix_tiles/log_io_tests.rs`): a
publication of three runs, every subset of its 11 pending writes and
single damaged bytes; and a publication of log records, a range staged
through the ring and a page written in place, every subset of its 10; the
next writer continues after each kind of outcome.

One case found while testing, which was not new with step 5 (keyed pages
had it too) but was more likely for a log, is closed (open question 17).
When recovery rejects a publication because a run does not match, the
frames of that publication are whole and would stay in the ring until the
next publication writes over them. If the next writer wrote the same bytes
at the same place (the same records replayed) and stopped before its own
publication, a later recovery found the old frames, found that the bytes
now matched, and adopted the old publication, with the ranges it staged
through the ring: a publication a writer saw rejected became visible
without a `sync` of the writer that completed its bytes.

A writer's recovery that rejects a publication now retires it before the
writer opens (`RingStore::retire_rejected`): it writes the bitwise
complement of each frame's four-byte check over it, for every frame of the
publication, and pays one barrier. A scan that reaches such a frame finds
its bytes do not match its check and ends there, as at a torn frame, so the
format is unchanged and a reader of any version sees the ring end after the
publication before. A frame's own bytes never match the complement of
their check, whatever a later writer writes around them. The first version
of this fix zeroed the frame magic instead; a later writer that wrote a
frame of the same shape at the same place, and whose write a crash cut after
its 32-byte header, restored the magic over the rejected frame's bytes, and
the next recovery adopted the rejected publication again (issue #121,
`a_rejected_publication_is_not_revived_by_frames_cut_short_over_it`).

- **A crash during it** keeps any subset of those writes. With none, the
  file is as the recovery found it and nothing was written in place since
  (the open had not returned), so the next recovery rejects the publication
  again by the same mismatch. With any one, whole or cut short, a frame of
  the publication no longer matches its check (every byte of the
  complement differs from the byte it replaces), and no scan of a chained
  ring reaches its commit frame: the frames after it follow only its check.
  In a ring of version 1 or 2, whose frames are not chained, a later
  writer's frame in its place can be followed by the publication's later
  frames (issue #111, `docs/known-limitations.md`).
- **Order.** The engine is handed to the writer after the barrier, and
  bytes are written in place only through it: none can reach the disk
  before the rejection is durable. A failed barrier fails the open.
- **Readers.** A read-only open writes nothing. It shows no generation past
  the one the ring header names, and a header names a generation only after
  that generation's barrier or after a writer's recovery adopted it, so a
  reader never shows a rejected publication.
- **Cost.** One barrier and a 4-byte write for each frame, on an open that
  rejected a publication. A clean open, and an open after a crash whose
  publication is adopted, write no frame and pay no barrier.

Tested on the store that keeps any subset of the pending writes
(`matrix_tiles/tests.rs`, `matrix_tiles/log_io_tests.rs`): records replayed
after a rejection, a page written again, a range the rejected publication
staged; every subset and every cut of the writes of a retirement that
crashed; rejected publications at the ring's start, across its end and in
the later segments of a ring that grew; and the barriers of each kind of
open. On a file (`crates/varlit/tests/rejected_publication.rs`): the same
through `open_writer` and `open_recover_writer`.

**The guard on each append.** `append_run` asks, for each piece, whether
a range staged since the last checkpoint covers it (`covers`), unless the
publication already pays the barrier. Measured on this tree, release
build: 24 ns a probe with an empty overlay, 31 ns with 16 ranges in it,
68 ns after 1000 ranges were staged over 20 publications. A single push
is two or three pieces (header, payload, and a footer where the format
has one), so 50 to 200 ns of about 2.3 µs for a 100-byte record, 2 to
9 %; a batch push is one piece per staged chunk. In whole-append runs (200,000
records of 100 bytes and 50,000 of 4000 bytes, three runs each, with the
probe, without it and on step 4's path) the difference stayed inside the
run-to-run spread of about 15 %. The machine's file system is mounted
`nobarrier`, so these figures show CPU and write cost only and say nothing
about what a saved barrier is worth. Not measured: the probe while a
publication streams into an index, where it also walks index pages.

**Not measured:** the time a barrier takes on a device that has one, and
so the gain of this step; the time to open after a kill with an
unconfirmed run of 32 MiB on a real disk.

### What step 6 adds: the checks around the library

Nothing in the file format and nothing on a data path: a report, tests and
a fuzz target.

**`diagnose_file`.** On a file it opened with a format that declares a
region, the report carries the info diagnostic `file.log_region.area`: the
area version, the stream bytes chunk 0 holds, the chunks present, the
published end, the record count, the newest sequence and whether the area
declares a hash chain. The record walk that follows is a walk of the
region's stream up to its published end (`file.records.scanned` says "log
region records"; a record that fails its checksum is
`file.record.payload_invalid` at its stream position). The walk is then
held to the tail entry. All but the second carry the `FileData` domain:

| Code | When |
| --- | --- |
| `file.log_region.area_invalid` | the open refused the area's fixed part: magic, checksum, padding, flags or shape |
| `file.log_region.version_unsupported` | the area is intact and of another version (not damage; classified as the version mismatch it is) |
| `file.log_region.tail_invalid` | the open refused the tail entry or the next sequence |
| `file.log_region.chunks_invalid` | the open refused a chunk offset, or the published end is past the chunks in the file |
| `file.log_region.tail_mismatch` | the file opened, and the tail entry does not describe the records below its end: another count, another newest record, or an end that is not where the newest record ends |
| `file.log_region.record_invalid` | the stream does not frame as a record below the published end |

Three more say what a refusal has to do with a region, so that a region
file is never reported as an append log, nor as damaged for being a region
file. They are not errors of the file's data:

| Code | When |
| --- | --- |
| `file.log_region.undeclared` | the format does not declare a region and the file has one: the file carries layout version 4, or the schema hash this format computes once it declares a region |
| `file.log_region.absent` | the format declares a region and the file has none: layout version 3, or the hash of the format without the declaration |
| `file.log_region.chain_disagrees` | the area declares a hash chain and the supplied format does not, or the other way round |

The part a refusal names comes from `log_region::damage_of`, which maps
each refusal of the decoder to a part; the decoder's tests hold the two
together, so a refusal added later without a part fails them. The report
reads the area again through the handle (two reads into buffers on the
stack) and allocates what a diagnostic allocates, its message; nothing
else was added. Its loops are the handle's record walk, bounded by the
region's published end and record count, and a count of at most 64 chunks.

**Why the tail entry is held to the records.** The area's fixed part has a
checksum; the next sequence, the tail entry and the chunk offsets do not.
They are changed through the ring, whose frames are checksummed, but once a
checkpoint has put them in place they are guarded by their own rules only
(see [The tail entry](#the-tail-entry)). A changed entry that still obeys
the rules opens. Tested on a file whose ring was checkpointed: a record
count one higher or lower, a moved newest record start and a moved end all
open; `record_count` then answers what the entry says, `verify_all` walks
by the end and does not compare its count with the entry, and
`diagnose_file` reports `tail_mismatch` or `record_invalid`. Open question
18 asks whether the library should refuse such a file itself.

**`check_file`.** Works on a region file: the structure, integrity
(`verify_all`) and typed payload checks run over the region's records. Its
`file.published_extent` check stays `Unverified`, as for any matrix file,
and no longer carries an offset: a record's end in a region is a stream
position, not a file offset. `FormatSelfTest` creates, writes and reads a
region file like any other.

**Tools under `tools/`.** None opens a file it did not write: the two
benchmark crates create their own files from their own formats, none of
which declares a region; `rename-fixture` and `public-api-fixture` are
compile fixtures; `verification`, `verus` and `varlit-test-runner` do not
read varlit files. There is no dump, convert or inspect tool, so nothing
there needed a refusal.

**Tests** (`crates/varlit/tests/log_region_tools.rs`,
`log_region_crash.rs`):

- `verify_all`, from a reader and from a writer that reopened the file: a
  flipped payload byte of each record answers `ChecksumMismatch` at the
  record's stream position, also in a record that crosses into a chunk
  appended later; a header zeroed or with one bit changed answers the same
  at the torn record; a header of set bits names a record longer than any
  file and answers `ResourceArithmeticOverflow`. No open repairs or changes
  the file.
- `follow`: several publications inside chunk 0, publications that append
  chunks 1 to 3, a writer that leaves unpublished records (one in a chunk
  of its own) and is replaced by a second and a third; after each
  publication the reader shows what a reader opened then shows, and it
  grew by every stream byte published since it opened.
- A reader opened while the writer holds 41 unpublished records, a matrix
  cell and a keyed value for the same `sync` sees none of them through
  `record_count`, `verify_all`, the index, `scan`, typed reads, keyed log
  blocks, keyed storage and the matrix.
- The refusals step 4 left untested: `push_op`, `replace_block`, and a file
  whose area sets the chained flag (made by setting the flag, sealing the
  fixed part again and moving chunk 0's offset to where a chained area
  keeps it), refused by both opens with the file unchanged. A writer open
  replays the ring before it reads the area, so after a crash that kept a
  publication's frames and lost the ring header update, a writer open the
  area refuses has already written the header that adopts that
  publication, the write any writer open of such a file makes; nothing
  else changes (`log_region_bounds.rs`,
  `a_refused_writer_open_changes_only_the_ring_header_its_recovery_writes`).
- At file level, with the harnesses that exist for a matrix with keyed
  storage: a writer process killed 16 times while it publishes steps of 64
  cells, 64 keyed values and two log records leaves a step that is whole in
  all three; and a step whose `n`th in-place write fails
  (`inject_in_place_write_failure`, for every `n` until the step goes
  through, 42 failures over two steps, one of which appends a chunk) leaves
  the step before or the whole step. Neither harness keeps an arbitrary
  subset of the pending writes; that is tested on the ring (step 5).

One thing these tests show that is the ring's and not new: a reader goes by
the ring header's published generation, a recovering writer by the frames.
When every frame of a publication reached the file and the header did not
(2 of the 42 failed writes), a reader opened then shows the step before,
and the next writer's open adopts the publication after checking its runs.
Both are whole steps; the `sync` that wrote them returned an error.

**Fuzz target** `log_region_damage` (`fuzz/src/log_region.rs`). The valid
file is the fixture format grown to three chunks, with the ring
checkpointed after the last record, so the tail entry and the chunk
offsets a reader goes by are in place, where only their rules guard them.
An input damages a copy: bytes over the file, bit flips, a cut, bytes over
the area, words of the area set to values near the ones the file means
something by, flips in the region's chunks, flips at the start of the ring;
optionally with the fixed part's checksum put right. An input can also be
a whole file: the committed fixture, where the tail entry is in the ring,
and mutations of it are seeds. Each file goes through a reader (count,
`verify_all`, index, typed reads, scan, cells, a follow, all of it again),
`diagnose_file`, `check_file` and a writer (recovery, the same reads, a
record and a cell, a publication). Every call must end, every walk within
a bound, and an event a read returns must be one that was written.

### What step 7 adds: a log region of a block's own

A plain log block declared with `log_region = own` keeps its records in a
region of its own; every other log record (other log blocks, keyed blocks,
tombstones, ops, metadata entries) stays in the shared region. The
maintainer decided two points on 2026-12-14: as many regions as blocks
declare one, and one hash chain over the whole file. The rest below was
the implementer's choice, made so that nothing observable changes for a
file without such a block.

**Declaration.** `log_region = own | shared` on an inline block or a derive
sets `VarlitBlock::OWN_LOG_REGION`, which `BlockIdentity::with_own_log_region`
carries into the format. `FormatSpec::validate` refuses an eighth such block,
a keyed block (its history belongs with its keyed storage), a matrix block
(no log records) and a format whose log is not a region. Regions are
numbered 1 to 7 by declaration order (`FormatSpec::log_region_of`), and the
computed schema hash folds `own-log-regions-v1` and those block ids in that
order, under a region only; a format without such a block hashes as before.

**Areas.** One area per region, 624 bytes apart: the shared region's first,
where it was, then own region `i` at `area + i * 624`. In a matrix file the
metadata record's area room grows to `(1 + own) * 624` bytes, rounded to
whole pages; in keyed storage without a matrix the `VKMT` record grows by
`own * 624` bytes and keeps its version. Every area of such a file carries
area version 2, with the number of own regions at byte 36 and its own
index at byte 37, both under its CRC32, so an area moved, copied or read
at the wrong index is refused, and an earlier build answers the version
with `StorageVersionMismatch` (besides the schema hash). Only the shared
area may carry a hash chain head; an own area flagged chained is damage.
Each area has its tail entry, next sequence and 64 chunk offsets, staged
through the ring as in step 4; chunk 0 of every region is appended at
create.

**Record offsets.** A record of own region `i` has offset
`i << 56 | position` (`region_offset`; a Kani harness proves the encoding
round-trips and leaves shared offsets unchanged). In a file with own
regions every tail end must stay below `2^56`, which the area decoder
checks. Reads dispatch on the top byte: `SnapshotFile::end_for(offset)`
is the bound a read at an offset is checked against, the region's
published end, so a read that crosses into another region fails as a read
past the end does.

**Writes.** `push` and a batch push send records to their block's region
(a batch is of one block type, and `batch_start` places it at the end of
that block's region). `sync` stages the tail entry of every
region that changed into the one ring generation it publishes, so a reader
sees every region up to the same publication. A chunk appended to any
region pays the second barrier, as in step 5. A writer that reopens
resumes each region from its area; the file's next sequence is the largest
any area names.

**Walks.** A walk of the whole file merges the regions by sequence
(`RegionMerge`, `file/region_walk.rs`): each region's next record is framed,
and the one with the smallest sequence is taken. Sequences are strictly
increasing across the merge; two regions holding the same one is refused as
damage, and so is an own region holding a record of another block. A
per-block read of an own block (`blocks`, `decode_blocks_into`,
`block_entries_into`) walks that region alone (`only`); a test counts the
records it frames (`reading_an_own_block_frames_its_region_alone`). Paged
reads keep a `PageCursor` with the position reached in every region, so a
page and a follow resume each region where it stopped. `record_map_from`
from an offset other than the start is refused for such a file: one offset
cannot say where every region stands.

**Hash chain.** One chain, folded in sequence order over the merged walk;
its head is in the shared tail entry. `verify_chain` from a stored head is
refused for such a file for the reason `record_map_from` is; from genesis
it walks every region.

**Checks.** `verify_all` covers every region and counts progress over all
of them together; `diagnose_file` reports each area
(`file.log_region.area`, naming "own log region `i` of block `id`") and holds
each region's walk to its own tail entry; `check_file` runs over the merged
walk.

**Tests** (`crates/varlit/tests/log_region_own.rs`,
`log_region_own_crash.rs`): records go to their regions and read back in
write order; a reopened writer continues every region; a reader follows
every region and pages through them, resuming after a follow; the
refusals; per-block framing; the checks; and, with `hash-chain`, one chain
over every region and a changed own-region record breaking it. The crash
tests of step 6 run again over a format whose two log blocks each have a
region of their own: a writer killed 16 times and a publication cut short
at every in-place write leave whole steps. That run found one fault, fixed
with it: a streamed read of an own-region record stopped at the shared
region's end, so a record longer than that failed to verify.

**Measured** on `sim` (`FB_SMALL=1`, the step 1 set-up, 64 log records of
256 bytes a step, all of the one log block `Event`, which the
`log-region-own...` candidates give a region of its own; 1000 steps, two
followers, three runs each, interleaved, median [min-max], on the 4-CPU
container of step 1:

| Candidate | Steps/s | Publish p99 ms | Barriers | Follower read us | Snapshots with the log ahead or behind |
| --- | --- | --- | ---: | --- | --- |
| `log-region` | 47.6 [43.7-50.4] | 22.6 [21.4-24.5] | 1516 | 7.39 [6.44-7.41] | 0 of 13,693 to 16,919 |
| `log-region-own` | 46.5 [41.3-47.0] | 23.7 [21.2-27.2] | 1516 | 6.55 [6.00-6.89] | 0 of 13,908 to 16,228 |
| `log-region-batch` | 53.1 [51.0-53.9] | 28.3 [27.4-30.8] | 1514 | 6.41 [6.23-6.77] | 0 of 13,592 to 14,599 |
| `log-region-own-batch` | 52.9 [52.2-55.2] | 27.2 [27.1-28.3] | 1514 | 6.53 [6.01-6.57] | 0 of 11,198 to 12,698 |

The ranges overlap in every column: moving the log into a region of its
own costs nothing measurable here, with the same barriers and the same
file growth (42.6 MB). No snapshot was torn or corrupt. Not measured: what
a region of its own is for, a per-block read in a file where several log
blocks interleave, since `sim` has one log block; the framing it saves is
counted by the test above instead.

**Fuzz.** `log_region_damage` damages, with bit 6 of its first input byte,
a file of the same fixture whose `Event` has a region of its own; the
damage aimed at the area aims at that region's area, and a seed sets its
region index to the shared one with the checksum put right.

**Not done.** Moving a block between the shared region and its own in an
existing file; a region per keyed block.

### Keyed storage without a matrix

For a format that declares `keyed_storage` and `log_storage: region` and
has no matrix block. The region's bytes, its
area, its rules and its decoder are the ones above; what differs is where
the area is and whose ring publishes it.

**Layout.** The keyed storage metadata record (`VKMT`, the first record of
the file) is 1848 bytes in place of 1224:

| Payload bytes | Content |
| ---: | --- |
| 0 to 64 | the fixed part, as in version 7 but for the version field: `VKMT`, version **8**, ratio, creation identity, ring, budget, CRC32 of bytes 0 to 56 |
| 64 to 72 | the ring's overflow list head |
| 72 to 200 | the state, through the ring |
| 200 to 1224 | the type roots, through the ring |
| 1224 to 1848 | room for the log region area (`VLGR`; 592 bytes used, 624 reserved): its fixed part of 40 bytes under its own CRC32, then the next sequence, the tail entry and 64 chunk offsets, through the ring |

624 bytes are reserved, as in the matrix's record, so a chained tail entry
fits without another version of the record.
Create appends the record, then the ring, publishes the empty keyed
storage, then appends chunk 0 of the region and writes the area's fixed
part and chunk 0's offset in place, and syncs before the handle is handed
out. A create that stops before that leaves a record whose area has no
magic, which every open refuses.

**The version rule.** Version 8 is written exactly when the format has
keyed storage, no matrix block and a region (`Tuning::log_region`,
`Fixed::log`). A file without a region carries version 7 and 1224 bytes;
so does a file with a matrix, whose area stays in the matrix's metadata
record with layout version 4. This build accepts both versions when it
decodes the fixed part and then requires the one the format declares
(`Fixed::require_log`): a region file opened without the declaration
answers `StorageVersionMismatch { storage: "keyed storage", expected: 7,
actual: 8 }`, the reverse `expected: 8, actual: 7`, at the open, before
any ring is read and with the file unchanged. `diagnose_file` names them
`file.log_region.undeclared` and `file.log_region.absent`.

A build that knows only version 7 refuses a version 8 record at every
open, reader and writer: its check that the create finished
(`check_keyed_storage_created`) decodes the fixed part first and fails on
the version. *Read in the code, not run against 0.13.1:* that check
reports any record it cannot decode as `InvalidCanonicalEncoding("keyed
storage metadata is missing: the file's creation did not finish; create it
again")`, so the refusal is certain and its wording is wrong for this
case. A format that pins its schema hash is refused before that with
`SchemaHashMismatch`, since the declaration changes the hash. This build
now answers a record of a version it does not read with
`StorageVersionMismatch` there.

**The ring.** `file/log_region_io.rs` works from three things: where the
area is, the ring, and a read of the file as the handle's generation shows
it (`log_region_place`, `with_log_ring`, `read_log_generation`). In a file
with a matrix they come from the matrix handle, as before; here from keyed
storage: the area is at the metadata record's payload offset plus 1224,
the ring is the keyed writer's own, and a reader's view is read through
the keyed reader's ring reader, so the region's end and the keyed state
are of one generation. A handle of such a file opens keyed storage with
the file (the writer replays the ring then; without a region keyed storage
opens at its first use), and reads the area after that. `LogWriter` takes
the region it resumes at from that read (`LogWriter::resume`) and needs
nothing else of the engine that owns the ring.

**One publication, and no rounds.** `sync` stages the tail entry and the
next sequence into the ring's open generation and then publishes keyed
storage, which publishes the ring: one generation carries both. Keyed
storage with its own ring otherwise also publishes by itself, when a round
of changes fills the change budget or the ring. In a region file it does
not (`KeyedHeap::after_change`): such a publication would carry keyed
changes and not the log records written with them, since the tail is
staged by `sync` only. A change larger than the ring streams into overflow
space at `sync`, as it does on a matrix's ring. This follows what a file
with a matrix does and is **a decision to review**: the alternative keeps
rounds and gives up "all of a step or none" for readers between two
syncs. The declared change budget has no effect in such a file.

**The storage a chunk may not overlap** (`taken`) is the metadata record
with its header, as in a file with a matrix. The ring is not in the list
in either case.

**Recovery order.** Nothing new: the open frames the file's storage
records as for any keyed storage file, the keyed writer's open replays the
ring (and retires a rejected publication), and the region is read through
the ring after that. The file's next sequence is the larger of what the
storage records reached and what the area published.

**Barriers per publication**, counted by `StorageStats::barriers` across a
`sync` (`crates/varlit/tests/log_region_keyed.rs`,
`a_publication_of_log_records_into_held_chunks_pays_one_barrier`; default
limits):

| Publication | Barriers |
| --- | ---: |
| the first after create, which appends keyed pages | 2 |
| a keyed value alone | 1 |
| nothing written (`sync` syncs the file; the ring pays none) | 0 |
| log records into chunks the file held | 1 |
| the same with keyed values | 1 |
| a batch push whose reserved room reaches a chunk not yet in the file | 2 |
| a batch push into chunks the file held | 1 |
| a record across two chunks, both held | 1 |
| a record for which a chunk is appended | 2 |
| log records after it | 1 |
| log records and a keyed value, the first publication after a reopen | 1 |

These are the counts of a file with a matrix for the same cases.

**A refused writer's open.** A writer's open of a file whose area is
damaged has replayed the ring before it reads the area, as every writer's
open does, and may have written the ring's header by then (it raises the
ring's mark). The area, the chunks and the diagnosis are unchanged; a
reader's open and `diagnose_file` write nothing. A declaration that does
not match the file is refused before the ring is opened.

**Tests.** `log_region_keyed.rs`: the round trip through reader and
writer, one `sync` for both and nothing before it, no round before `sync`
where the same writes end rounds in a file of the append log, a reopened
writer across chunk boundaries with a following reader, the bytes of the
metadata record in the three kinds of file, the refusals of a declaration
that does not match, the barrier counts, `diagnose_file` on a healthy file
and on thirteen kinds of damage, `check_file` and the self-test.
`log_region_keyed_crash.rs`: a writer process killed 16 times, and a step
whose `n`th in-place write fails for every `n`. `log_region_keyed_allocations.rs`:
no allocator call in settled pushes, syncs, a follow and reads.
`keyed_heap/tests.rs`: the record's version and length, the region laid
out at create, no round, one publication, and the version refusals, on the
memory store. The crash tests on a store that keeps any subset of the
pending writes are those of the ring (`matrix_tiles/log_io_tests.rs`),
which is the same engine whichever storage owns it; they were not repeated
with keyed storage as the owner. The fuzz target `log_region_damage` still
damages files with a matrix only.

### What step 8 adds: log-only formats

For a format with neither matrix blocks nor keyed storage (issue #154,
decision 7). The region, its area, its rules and its decoder are those of
[keyed storage without a matrix](#keyed-storage-without-a-matrix); what is
added is where its ring comes from.

**The ring host.** A create or open that resolves such a format to a
region (`LogStorage::Auto` where `log_region_by_default()` holds, or a
declared `log_storage: region`) gives the spec keyed storage
(`KeyedStorage::IN_PLACE`) that holds no keyed block, marked
`FormatSpec::ring_host`, with a ring of `FormatSpec::MIN_RING_BYTES` (68
KiB, `wal::MIN_RING`) unless the format declares `ring_bytes`. The file is
then laid out as a keyed-storage region file: the `VKMT` record, version 10
(8 before page identities), 1848 bytes, first; the ring; chunk 0 of the
region. Nothing new is in the file format. The host is not part of the
format:

- the schema hash does not fold `keyed-storage-v1` for it; the region's
  `log-region-v1` names the file, as for every region file;
- `FormatSpec::keyed_storage()` answers `None`, and a block with a key
  stays a log block (`keyed_block_in_place` is false for every block);
- validation of the keyed storage declaration and the hash folding of
  keyed placement skip it.

**What `Auto` gives a log-only format.** A region where the format has
log blocks, pins the computed schema hash, declares no policy a region
refuses, and has a record limit the ring fits in (the ring is one record).
Otherwise the append log, as before.

**Memory.** A reader of a ring host keeps no keyed page cache (2 MiB in a
keyed reader) and a ring page cache of 8 pages (`index::MIN_CACHE_PAGES`,
32 KiB, in place of 1 MiB); a writer's ring keeps the same 8 pages and no
batch order buffer (256 KiB). Measured with a counting allocator, a file of
100 records of 100 bytes: a reader holds 261,838 bytes after open (148,986
for the append log), a writer 674,370 (217,498). Before the cuts they were
over 3 MiB and 1,960,250 bytes. Lazy checkpoints are keyed storage's, which
the host is.

**Refusals.** The functions the study listed as lost refuse a region file
by name before they look at keyed storage: `replace_block`, native
rewrite, `defragment`; and layout inspection (`inspect_layout_file`),
which lays out the append log. A spec that does not pin its hash resolves
`Auto` to the append log, and would read a region file as an append log
with no records: the open refuses a log-only file whose first record is a
storage record of the ring (`MATRIX_TILE_BLOCK_ID`). `check_file` reports
the bytes past the published end and the ring as unverified, as for other
region files. The stream handles (#101) stay deprecated and refuse
`log_storage: region`; a stream reader does not open a region file.

**Measured** (`tools/format-bench`, 1 machine, ext4, interleaved, 3 runs
each, median [min-max]). `mixed`, `FB_SMALL=1 FB_WINDOWS=2000`, freshness
10 ms, loss bound 0; `region` is the log-only format with the 68 KiB ring:

| Candidate | MB/s | publish p99 ms | reader lag p99 ms | file bytes |
| --- | --- | --- | --- | --- |
| native (append log) | 995 [913-1018] | 45.4 [12.4-50.0] | 64.5 [39.9-68.3] | 2,074,206,208 |
| region | 971 [941-980] | 11.0 [9.7-12.8] | 68.3 [68.0-75.0] | 2,074,062,848 |

A first run with keyed storage's 2 MiB ring, before decision 7, gave 881
against 711 MB/s and publish p99 37.8 against 211 ms. The two sets differ
between runs of the same candidate by more than the candidates differ
within a set; the rows above are the ones taken with the ring that ships. The `native`
followers count 372 to 374 cross-type inconsistent observations in every
run, the region's none; the base commit shows the same for `native`, and
library probes of the same reads found none, so it is taken as an
artifact of the benchmark's native follower, not investigated further.

Small files on ext4, records of 100 bytes, 1, 8 or 64 log blocks (the
block count changed nothing):

| Form | 1 record | 10 records | 100 records |
| --- | --- | --- | --- |
| append log | 206 B (4 KiB on disk) | 1,826 B (4 KiB) | 18,026 B (20 KiB) |
| region, 68 KiB ring | 137,138 B (73,728 B on disk) | 137,138 B (73,728 B) | 137,138 B (90,112 B) |
| region, 2 MiB ring | 2,164,658 B | 2,164,658 B | 2,164,658 B |

NTFS, APFS and FAT were not available to measure.

**Tests.** `log_region_log_only.rs`: the default and its hash, a file on
the minimal ring (size, reopen, writer, `diagnose_file`), a follower
across ring wraps, the append log kept by `linear`, by a policy a region
refuses, by an unpinned hash and by a record limit below the ring, a
declared ring size, a keyed block that stays a log block, the refusal of
an unpinned reader, `check_file` and the refused calls, the stream
handles. `log_region_log_only_crash.rs`: a writer killed 16 times, and a
step whose `n`th in-place write fails for every `n`. Tests that exercised
a function of the append log on a log-only format (replace, layout bytes,
visibility at `flush`, a record kept without `sync`) declare
`log_storage: linear`.

## Open questions for the maintainer

1. Global order: a region per block (A), one shared region (B), or shared by
   default with own regions on request (C, recommended, built as B first)?
2. Is the region log the rule for new files whose format has ring storage
   and log blocks, or an opt-in declaration? (One-publication's question 2.)
   *Settled (2026-12-14):* the rule, through `LogStorage::Auto`; see
   decision 6.
3. Do tombstones, ops and application metadata entries move into a region,
   so that nothing committed is in the linear log? *Settled for tombstones
   (2026-12-13):* `delete` of a log-placed keyed block appends its tombstone
   to the region, where it is published with the rest of its `sync` and kept
   as history; the read side already interpreted it. *Settled for ops and
   metadata entries (2026-12-13):* `push_op` and `write_metadata` append to
   the region the same way; `metadata` reads the newest entry per key from
   the region's records.
4. Does a log-only format get a minimal ring, or does it keep the linear log
   and the stream rule? *Settled (2026-12-15): a minimal ring, decision 7.*
5. May a region file drop visible-once-written for `none` and
   `record_footer` formats, and what do `commit()` and on-flush `flush()`
   do in it? (One-publication's questions 3 and 4.)
6. Are transaction markers, segments, digests, header tails and index
   checkpoints refused with a region log, or accepted and ignored?
7. Are these allocations at open approved under `AGENTS.md`: per-region
   writer state (tail entry, run start, hasher), per-region reader state
   (64 chunk offsets, a held header), each sized by the declared log
   blocks? Or should the number of log regions have a fixed bound so the
   state is inline?
8. Is `seek_sequence` needed on a region log? If so, sequence marks in the
   region are a further format element.
9. May a writer adopt a trailing chunk left by a publication that never
   committed, or is the leaked space accepted?
10. Chunk 0 size: declared per format, per block, or a constant; and is
    doubling without a cap acceptable for apparent file size?
11. The refusal by 0.13 readers: one container-level mechanism for #85, #87
    and #99? (For a region file each case now has a record version of its
    own: matrix layout version 4, keyed metadata version 8. The question
    stays for #87 and #99, and for the wording of what a 0.13 reader
    answers a version 8 record with.)
12. Existing files: rebuilt only, or is the hybrid form (linear prefix, new
    appends in regions) wanted later?
13. Hash chain: with regions, per-block chains under one publication head,
    or still one chain per file?
14. May step 4 ship in 0.14 as experimental with two barriers, before the
    measurements of step 5?
15. The read-back bound: is 32 MiB for one publication right as a constant,
    or should a format declare it (as it declares the ring's size)? Should
    it also count the keyed pages a publication writes in place?
16. May a run cover the framing between two region records of a chunk
    (described under step 5), so that a format with a small record payload
    limit does not run out of checks? The alternative is to leave such
    formats at two barriers for large publications.
17. Resolved: recovery makes the frames of a publication it rejected
    unreadable. A writer's open that rejects one writes the complement of
    each of its frames' checks over it and pays one barrier before it
    returns (described under step 5, crash behaviour); the format is
    unchanged, and no other open pays for it.
18. A tail entry in place that obeys its rules and does not describe the
    records (a changed count, start or end) opens, and only `diagnose_file`
    says so (step 6). Should the staged part of the area carry a checksum,
    or should `verify_all` on a region file compare its walk with the tail
    entry? Related: a typed read or a paged `index_entries` over a region
    whose published record header is damaged can end early without an
    error, where `verify_all` and `record_entries` report it; the walks
    are those of any file without a kept record list.

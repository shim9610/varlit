# Known limitations

This describes Varlit 0.14.0-beta.1, not on crates.io. Choose the storage path and budgets for the actual
workload; [API reference](api-reference.md) gives the supported options.

<a id="1-matrix-opening-a-matrix-is-not-o1-because-opening-it-verifies-it"></a>
<a id="11-open-cost-is-proportional-to-candidate-pages-not-to-the-working-set"></a>
<a id="12-bitmap-directories-read-original-metadata"></a>
<a id="13-bitmap-limits-control-the-working-set"></a>
<a id="14-lazy-is-the-default-verification-is-what-still-happens-at-open"></a>
<a id="15-default-matrix-admission-is-separate-from-memory-budgets"></a>
<a id="16-the-matrix-residency-and-verification-policies-have-no-varlit_format-dsl-key"></a>
<a id="17-clearing-a-category-costs-thetacells--8-unless-the-platform-can-punch-holes"></a>
<a id="18-matrix-dimensions-are-fixed-at-create-unless-one-is-declared-growing"></a>

## Matrix I/O and storage

A matrix is stored as tiles inside the primary file. A tile is placed the
first time any of its cells is written — carved from free overflow-region space
when there is room, otherwise appended as an internal record; cells are
then overwritten in place. Each publication goes through a write-ahead ring in
the same file and syncs the file once (twice when it appended tiles) before it
is visible; a publication that needs ring space also runs a checkpoint, which
syncs twice more, unless the writer ran one with `checkpoint()` at a moment it
chose. A reader that falls further behind than the ring holds gets
`SnapshotExpired` and must `follow()`; the ring is sized once per format
(`ring_bytes`, `FormatSpec::with_ring_bytes`), at most 64 MiB. The automatic
checkpoint's pause grows with the file: in the `sim` scaling study, step p99
was 66 ms at 0.25 GB and 540 ms at 10 GB with the median flat, and calling
`checkpoint()` every step cut it from 245 to 94 ms at 4 GB
([benchmarks](benchmarks.md#scaling-study)). `checkpoint_bytes` bounds it, at
some cost in throughput ([API reference](api-reference.md#checkpoint-pauses)). `verify_matrix_metadata()` visits the tiles that exist; its cost is
proportional to written tiles, not to the cells a reader intends to access.

`ReadLimits` has no matrix residency, verification or cache-size settings; they
were removed in 0.13.0. Budget accounting covers nominal page/cache payload, not allocator
overhead or total process memory. Some caller output operations still require
materialization.

Overwrites do not grow a tiled matrix, and tiles, once appended, are never
removed; there is no matrix compaction. A single publication larger than half
the write-ahead ring streams through overflow records and an on-disk index:
the file grows by about the largest such publication: its staged bytes,
each restage of a unit (a tile's commit bitmap after every cell write)
included, and about 24 to 48 bytes of index per staged unit. Those records are reused by later large publications, a
reopened writer included, and their free space takes new tiles and directory
pages; nothing returns them to the filesystem (`compact_matrix()` was
removed in 0.13.0). Starting such a publication first puts every published
generation in place, so a reader behind the newest published generation gets
`SnapshotExpired` and must `follow()`. Staging alone can start one:
overwriting one cell many times without a `sync` restages it each time, so a
reader one publication behind can expire before the writer publishes again. A tiled matrix does not rely on
sparse files, allocation maps or hole punching for what it reads: they only
decide how much disk the unwritten part of a region takes. On a file system
without holes a region takes its whole size.

Dimensions are fixed at creation unless explicitly declared growing. Generic
channel-selective reads of interleaved payloads are not provided; use planar
blocks or read the containing block. A tile whose commit bitmap fails its
checksum makes reads and writes of that tile's cells fail with
`InvalidMatrixLayout` until `clear_matrix_category` resets the category; the
same writer can then call `rebuild_matrix_commit_from_crc` without reopening.
That rebuild commits every written cell whose slot checksum holds, including
cells that were never committed or were cleared, because a slot checksum shows
that a cell was written, not that it was committed. Directory pages, commit
flags and aux bytes carry no checksum. See [recovery](recovery-model.md).

A cold single-cell read waits for two pages of a tile, its header (which holds
the commit bitmap) and the cell's slot; the reader hints the slot to the
kernel first so the two are fetched together. On macOS the hint
(`F_RDADVISE`) is a system call on every hinted read, warm ones included. It
was kept after the alternatives were measured (issue #75): in the `oltp`
benchmark (1 GB), 20,000 cold point reads took 2.86 s with it and 3.42 s
without, turning the kernel's read-ahead off did not help, and 20,000 reads
from the page cache took 0.046 s with it and 0.037 s without
([measurement](../tools/format-bench/results-mac/20261217-cold-read.md)).

A cell update reads the cell first (`read_matrix_cell`, then
`put_matrix_cell`), so updates to cells outside the page cache wait for one
disk read each, as cold reads do. In the `oltp` benchmark on Linux (1000
transactions of 20 cell reads and writes and one `sync`), the transactions
took 0.16 to 0.19 s at every size from 0.5 GB to 10 GB with the file in the
page cache, and under a 1 GiB memory cap 0.30 s at 1 GB, 1.1 s at 4 GB and
1.2 s at 10 GB: about one 50 µs disk read per cell read, bounded once the
file no longer fits, not growing with the size (issue #74,
[measurement](../tools/format-bench/results-linux/20261213-oltp-scaling.md)).

The checksum of the matrix metadata record covers its fixed fields (layout
version, extents, the ring's place, the creation nonce). A block's region entry
(tiles per record, record stride, extents, chunk offsets) changes through the
write-ahead ring and is outside that checksum. An entry that cannot describe a
region is refused at open, and every tile header and cell slot it leads to has
its own checksum, so damage to an entry shows as `InvalidMatrixLayout` or as a
checksum error on the cells read through it, not as a metadata checksum error.
An entry changed to point at other well-formed tiles is not detected.

<a id="2-native-apis-bounded-memory-does-not-remove-scan-and-scratch-io"></a>
<a id="21-native-open-can-still-scan-the-input"></a>
<a id="22-a-keyed-writers-construction-cost-scales-with-block-types-times-index-size"></a>
<a id="23-external-merge-needs-scratch-disk-and-per-record-workspace"></a>
<a id="24-under-a-transaction-marker-commit-policy-reopening-for-write-discards-the-uncommitted-tail"></a>
<a id="12-what-residency-still-costs-the-page-index-mirror-and-a-per-bitmap-cache-bound"></a>
<a id="13-max_matrix_bitmap_bytes-bounds-a-cache-and-the-residual-admission-limit-is-the-index-mirror"></a>
<a id="15-the-default-limits-cap-a-matrix-at-16000000-cells--create-fails-above-it"></a>
<a id="21-varlitfile-scans-the-whole-file-at-open-and-holds-a-record-index"></a>
<a id="23-keyed-merge-and-compact-are-resident-only-and-explicitly-not-petabyte-scale"></a>
<a id="3-streamindexed-api-status"></a>
<a id="3-stream-api-status"></a>

Nothing records which tiles of a matrix were written: a tile is there when
its header carries the tile magic and a creation generation the handle admits.
Damage to those bytes (4 and 8 of a tile's header; the generation is outside
the header's CRC32) makes the tile read as never written. Its cells return
`MatrixNotCommitted`, no open or read fails, and `verify_matrix_metadata`
reports nothing, because it visits only tiles that are there. The same holds
for a chunk offset in the metadata record changed to a place in the file that
holds no tiles. Damage to any other byte of a tile's header or to its bitmap
is reported. Releases up to 0.13.7 behave the same way.

## Shared log region

- **A log-only format's region file carries a ring of its own.** A format
  with neither matrix blocks nor keyed storage gets a write-ahead ring for
  its region: 68 KiB (`FormatSpec::MIN_RING_BYTES`) unless it declares
  `ring_bytes`, held in a keyed storage metadata record that holds no keyed
  block. Such a file is at least about 134 KiB where the append log's is a
  few hundred bytes (137,138 bytes for 1 to 100 records of 100 bytes,
  73,728 to 90,112 bytes on disk on ext4); a reader holds about 260 KB
  after open and a writer about 670 KB, against about 150 KB and 220 KB
  with the append log. A format whose record limit is below the ring keeps
  the append log
  ([design](design/log-as-matrix.md#what-step-8-adds-log-only-formats)).
- **It is the default for a new file of a format that can hold one**
  (`LogStorage::Auto`), log-only formats included. Such a file is not read
  by a release before 0.14, a record in it is visible from the `sync` that
  publishes it (not once written, nor after a `flush`; a writer dropped
  without `sync` leaves none of its records since the last one), and the
  calls a region refuses (`seek_sequence`, `replace_block`, native
  rewrite, `defragment`, mmap record views, layout inspection, manifests
  and markers) fail on it. A format that needs either declares
  `log_storage: linear`. An existing file of the append log opens and is
  continued as one.
- **With keyed storage and no matrix, a region file publishes keyed changes
  at `sync` only.** Without a region, keyed storage also publishes by
  itself when a round of changes fills the change budget or the ring; in a
  region file that would show readers keyed values without the log records
  written with them, so a change larger than the ring streams past it at
  `sync`, as it does in a file with a matrix. The declared change budget
  has no effect in such a file
  ([design](design/log-as-matrix.md#keyed-storage-without-a-matrix)).
- **An earlier build refuses a region file of keyed storage without a
  matrix with a misleading message** when its format does not pin the
  schema hash: "keyed storage metadata is missing: the file's creation did
  not finish; create it again". The file is intact; that build does not
  read the metadata record's version 8. A format that pins its hash gets
  `SchemaHashMismatch`.
- **A record is visible to readers from the next `sync`.** `flush` does not
  publish it. Records pushed and not synced before the writer closes or
  crashes are not in the file for anyone afterwards.
- **A region file holds user records, tombstones, ops and metadata entries
  only.** `delete` of a keyed block placed in the log appends a tombstone to
  the region, and `push_op` and `write_metadata` append their records there:
  each stays in the file as history, published with the rest of its `sync`.
  Keyed merge and compaction still refuse a file with keyed storage. Commit markers, segments,
  digests, header tails, index checkpoints, offset chains, an embedded
  manifest and liveness flags are refused, at validation or by the call.
  `seek_sequence` and the mmap record views are refused; `anchor` answers
  `None`. `replace_block`, `replace_rewrite`, `replace_fixed`,
  `defragment` and stream handles refuse a region file, log-only formats' included.
- **Record offsets are positions in the region**, not file offsets, in
  `AppendInfo`, `RecordIndexEntry` and the cursors of paged reads.
- **One barrier for a publication whose log records went into chunks the
  file already held, two otherwise.** The second barrier is paid when a
  chunk of the region is appended (a region that has grown to `n` bytes
  has appended about `log2(n / 64 KiB)` chunks), when the records of one
  publication take more than 32 MiB, and when they touch more than 256
  region records together with the keyed pages written in place. A region
  record holds as much as the format's record payload limit, so a format
  with a limit of a few KiB pays two barriers for a publication of more
  than a few hundred KiB of records
  ([design](design/log-as-matrix.md#what-step-5-changes-one-barrier)).
- **After a crash inside a publication, opening the writer reads back the
  log records that publication wrote**, at most 32 MiB.
- **The tail entry in place is not checksummed.** The region's published
  end, record count and chunk offsets are changed through the ring, whose
  frames are checksummed; once a checkpoint has put them in the metadata
  record, they are guarded by consistency rules and by one read at open:
  the open frames the newest record the entry names and refuses an end,
  newest start or newest sequence that does not match it, so a writer never
  appends over a published record. A changed record count that still obeys
  the rules opens and `record_count` answers what it says; `verify_all`
  refuses it, and `diagnose_file` walks the records and reports the
  difference (`file.log_region.tail_mismatch`,
  `file.log_region.record_invalid`)
  ([design](design/log-as-matrix.md#what-step-6-adds-the-checks-around-the-library)).
- **A log region of a block's own** (`log_region = own`) is for plain log
  blocks, at most 7 per format; keyed and matrix blocks, tombstones, ops
  and metadata entries stay in the shared region. Its record offsets are
  `region << 56 | position`, so a region of such a file holds at most
  2^56 bytes. `record_map_from` resumes only from the start of the log and
  `verify_chain` verifies only from genesis in such a file: one offset or
  one stored head cannot say where each region stood
  ([design](design/log-as-matrix.md#what-step-7-adds-a-log-region-of-a-blocks-own)).
- **A typed read can end early on a damaged record header.** `blocks` and
  the paged `index_entries` over a region whose published record has a
  damaged header may return the records before it and no error.
  `verify_all`, `check_file` and `diagnose_file` report the record.
- **`check_file` does not verify the physical extent of a region file.**
  Its `file.published_extent` check stays `Unverified`, as for any matrix
  file; the bytes of the region's chunks past the published end are not
  inspected.
- **After a crash, a reader may show the publication before the last one
  until a writer opens.** A reader goes by the ring header; when a
  publication's frames reached the file and the header did not, the next
  writer's open adopts it. Either is a whole publication. This is how the
  ring works for any matrix file.
- **No tool under `tools/` reads a region file.** None of them opens a file
  it did not write; there is no dump or convert tool.

## Hash chain (experimental)

- **`hash_chain` is experimental.** Its link record and construction may
  still change, and a file written before such a change would not verify
  after it ([design](design/log-hash-chain.md#implementation)).
- **The file alone proves consistency, not authenticity.** Without a head
  kept outside the file, an unkeyed chain (`sha256`, or an unkeyed custom
  function) catches damage and dropped, duplicated or reordered records,
  but not a rewrite that recomputed every head. Keep a head outside the
  file, or use `hmac_sha256` with a key the writer of the rewrite does not
  have.
- **A mismatch is located to a commit point, not to a record.**
- **Two files with the same records have the same heads.** The genesis binds
  the format (magic, version, schema hash, function) but no per-file random
  value.
- **Only `transaction_marker` and log-region formats can declare one.**
  `none`, `record_footer`, stream handles and header tails are refused, as
  are the calls that rewrite history: `defragment`, `replace_block`, the
  rewrite helpers, in-place replacement (also of blocks the chain does not
  cover), `mark_record_dead`, keyed merge and compaction.
- **A build that pins a schema hash by hand can skip the check.** An older
  build refuses a chained file because its computed schema hash differs; a
  format pinned to the chained file's hash without declaring the chain opens
  it and writes records no link covers, which `verify_chain` then reports as
  `Unlinked`.
- **Not yet covered by proofs**: the Kani harnesses the design lists are still
  to come. Damaged chained files and a chained log under disk errors and power
  loss are fuzzed (`feature_damage`, `append_log_faults`).

## Keyed storage

- **Opt-in for now.** Formats keep appending keyed blocks to the log unless
  they declare `keyed_storage: in_place`. Keeping a keyed block in the log,
  every version kept, stays a supported choice (`keyed_storage = log` on the
  block) for data whose history is the information, such as an audit trail;
  it is no longer planned for removal
  ([design](design/bounded-keyed-storage.md#implementation-order)).
- **A kept history is not tamper-evident by default.** Log records carry
  CRC-32, which detects accidental damage. Nothing in the file shows that a
  record was changed or removed on purpose, or that the log was cut at a
  commit boundary, unless the format declares the experimental
  `hash_chain` ([hash chain](#hash-chain-experimental)).
- **A block in the log of a keyed-storage format only grows.** Keyed merge
  and compaction, `defragment`, `replace_block` and `replace_rewrite` refuse
  a format with keyed storage, also for its blocks placed in the log, so
  nothing removes their old versions.
- **Placement is per block type; tuning is per format.** A keyed block type
  is in the format's one keyed storage or, with `keyed_storage = log`, in
  the append log. There is one keyed storage per format: `free_space`,
  `change_budget` and the ring cannot differ between block types
  ([proposal](design/keyed-heaps-per-block.md) on what per-type tuning could
  be). A format
  with keyed storage still refuses `keyed_offset_chain`, stream handles,
  keyed merge and compaction, `defragment`, `replace_block` and
  `replace_rewrite` when some of its keyed blocks are in the log, and moving
  a block type between the two placements needs a new file (the schema hash
  changes; copy the records).
- **Range reads follow byte order.** `range_keyed` visits keys in the order
  of their big-endian bytes: numeric for unsigned integer key fields, not
  for signed ones (negatives come after positives) or strings (shorter
  first). There are no secondary indexes: an application keeps its own.
- **Pages can run down to a quarter full.** A full leaf moves cells to a
  neighbour when one has room and otherwise splits in half, and a leaf under a quarter full merges with a neighbour when both
  fit one page, so a leaf may hold as little as a quarter of a page; values
  over 1 KiB fill overflow pages but the last.
- **Readers expire at rounds and checkpoints.** The writer raises the
  ring's mark to its last publication at the end of every round and at each
  checkpoint, its own or one the caller asks for with `checkpoint()`: a
  reader older than that gets `SnapshotExpired` on its next read that needs
  the file and must `follow`.
- **Deletes leave pages in the file.** Freed pages wait in a free list that
  new keys take from before the file grows; the file itself does not
  shrink. To reclaim it, copy the keys into a new file with `range_*` and
  `put_*`: `defragment` and the rewrite paths refuse keyed storage.
- **Append-log maintenance refuses the format.** Stream handles
  (`StreamingUnsupported`), keyed merge and compaction, `defragment`,
  `replace_block` and `replace_rewrite` (`InvalidFormatSpec`) read or copy
  only the append log, so they refuse a keyed-storage format rather than
  lose or corrupt its keyed pages. An equal-size `replace_fixed` of an
  ordinary block still works.
- **Two barriers for a publication that grows the file.** Values written
  straight into space the file already held are checked by CRC, so most
  publications pay one barrier; one that appended a record (a new block of
  pages, a new tile region), wrote more than 256 such ranges, or restaged one
  of them pays two. Keyed checkpoints ride on the next publications'
  barriers, but one whose ring space is needed sooner adds one or two.
- **0.13.0 files with values past the record limit.** The 0.13.0 writer
  stored keyed values up to the logical payload limit, longer than the
  record payload limit readers hold them to. A file written by 0.13.0 that
  holds such a value keeps it: a reader refuses that key (and a range over
  it) with `LimitExceeded`, while the writer still reads it. Raise the
  readers' `max_record_payload_len` to read it, or rewrite the value
  smaller with 0.13.1, which refuses such values.
- **Records larger than the change budget** are written in one round for
  now; the streamed replacement and the `Refuse` policy are not implemented
  yet ([design](design/bounded-keyed-storage.md#bounds-at-the-extremes)).
- **Page identities catch a stale page only when it names a page freed
  since.** Storage this build creates (keyed metadata version 9 or 10)
  stamps every tree page with the generations it was taken and last
  written in, and a reader refuses a page taken after the page that named
  it was written, and, with data checksums verified, a page read at
  another offset than it was written for
  ([spec](spec.md#page-identity)). A lost write of a page that names
  nothing freed since (a leaf, an interior page whose children are all
  still its own, or whose children were rewritten but not freed, an
  overflow page's first write over an older overflow page) shows older
  data, or misses keys, with no error: telling that apart needs a hash of
  every page on the path to the root, which is not kept. Roots are not
  checked (no generation names them), nor is a page handed out twice within
  one generation, nor, in a trusted file (`data_crc` off), a page written
  at another offset.
- **Files created before page identities stay unchecked.** A file whose
  keyed storage carries metadata version 7 or 8 (0.12.x, 0.13.x and earlier
  0.14 builds) keeps that version and its pages' layout when this build
  writes to it, so those builds can still read it, and none of its pages is
  checked for identity. Copy its keys into a new file to give them
  identities. A build before identities refuses a file of version 9 or 10
  (`StorageVersionMismatch` from earlier 0.14 builds; see the
  [spec](spec.md#metadata-record-vkmt) for 0.13.x).
- **No check finds a page named twice.** A tree that names one page from
  two parents is read without an error unless the stamps above tell the
  parents apart; `check_file` and `diagnose_file` do not walk keyed trees.
  A whole-tree walk that finds it needs memory for the pages seen (a bitmap
  of the file's pages: 32 MiB per TiB of keyed storage) or a pass over the
  tree per slice of the file, and is not implemented.

## Native scans and temporary storage

Native reader/writer open may scan every record. An ordinary private directory
row uses 13 bytes; finite buffers spill excess metadata. Compact rewrite rows,
open digests and incremental follow reduce particular costs but do not make
every native open or mark constant time.

Native generated keyed writers may prime one tail map per keyed block, costing
`Theta(block types * records)` at construction. Tail maps spill at their nominal
budget, with a 2 MiB in-memory batch per block. `max_keyed_tail_bytes` is per
block, not a global sum. Stream handles avoid those construction scans.
Explicit requests for an owned full key map can still exceed admission limits.

Without `keyed_storage: in_place`, there is no disk-backed lookup by key. The
indexed primary (`.vki` sidecar, `key_index`) was removed; keyed lookup is
resident only, and every keyed update or delete appends a record, so the file
grows with updates until an explicit keyed compaction. Declare
[keyed storage](#keyed-storage) for an in-file index updated in place. Stream
readers have no lookup by key either way.

External merge and rewrites require scratch disk, a complete rewrite generation
and per-record/key workspace. `VARLIT_SPILL_DIR` selects disposable spill storage;
`VARLIT_SPILL_MAX_BYTES` limits each spill file, not aggregate storage; unset,
each file is capped at 4 GiB. Atomic replacements stay beside their destination. Filesystem-full
and short-write errors propagate. Scratch on tmpfs consumes memory beyond process
RSS accounting. See [spill policy](scalable-io.md#private-spill-policy).

Under transaction-marker commit, reopening a writer discards its uncommitted
tail. Save required pending work before closing or recovering that writer.
The writer commits a transaction on its own once it holds the format's
`TransactionLimit` (4 MiB unless declared), so that tail is at most about the
limit; a format that declares `max_transaction_bytes: inf;` keeps
transactions whole and its tail unbounded
([transaction limit](durability-model.md#transaction-limit)).

<a id="4-concurrency-what-is-self-and-what-a-reader-sees-of-a-writer"></a>
<a id="41-what-takes-self-today"></a>
<a id="42-where-a-reader-gets-a-snapshot-rather-than-live-state"></a>
<a id="42b-nothing-tells-a-reader-that-its-generation-was-replaced"></a>
<a id="43-writer-lock-edge-cases"></a>

## Concurrency and publication

- **Files created before 0.14 keep a ring without chained frames.** A ring
  keeps the header version it was created with, so that 0.13 still opens
  the file. In such a ring (version 1 or 2) every frame is checked alone, and
  the frames two crashed writers left can pass for one publication: the
  first writer's crash keeps its commit frame and loses an earlier frame of
  the same publication, the second writer writes a frame of the same
  generation and length in that place and crashes before its own commit
  frame is durable. The next open then shows a publication holding ranges
  of both, which no `sync` published. Nothing a `sync` acknowledged is lost
  by it. A writer of this build clears the ring's free space when it opens,
  so the second writer's frames never meet the first one's when the second
  writer is this build or later; a second writer of an earlier build stays
  exposed. Files this build creates have ring version 4, where the frames of
  a publication are chained and that sequence is not adopted; every 0.13
  release refuses those files (see
  [New files with a ring are refused by 0.13](api-changes.md#new-files-with-a-ring-are-refused-by-013)). No call upgrades
  the ring of an existing file; copy its contents into a new file.
- **Rings of version 1, 2 and 3 can adopt a frame mixed from pieces of two
  frames (issue #121).** A frame larger than the 64 KiB buffer is written in
  pieces, its header last. When every range it holds ends in its own CRC32
  (keyed pages, checksummed matrix cells), a CRC32 over the frame is the same
  whatever the ranges hold, so a crash that keeps the header and the last
  piece and loses a piece between them leaves a frame that checks out over
  whatever lay under the lost piece, if that was a piece of a frame of the
  same layout: of another writer that crashed in the same generation (when
  the writer after it is of a build that does not clear the ring's free
  space when it opens), or of an earlier generation of the same writer that
  the ring came round to. The
  next open shows ranges no `sync` published; nothing acknowledged is lost.
  Rings of version 3 were created only by builds of the 0.14 line before this
  was fixed, and keep their rule. Rings this build creates (version 4) check
  each frame over an XXH3-64 digest of its body, which such ranges do not
  cancel out of.
- **The ring's checks are 32 bits.** A torn or stale frame passes when its
  check collides: about one chance in 2^32 per frame read, whatever the
  bytes in a ring of version 4. In a ring of version 3, two writer handles
  that draw the same 32-bit session number (one chance in 2^32 for a given
  pair) and whose frames have the same CRC32s (same lengths and places,
  ranges that carry their own CRC32) are not told apart. The checks guard
  against crashes, not against someone who writes the file on purpose.
- **A writer's open writes zeros over the ring's free space.** Every open
  for writing overwrites the part of the write-ahead ring no frame it needs
  occupies, then syncs the file, so that frames a torn or rejected
  publication left cannot be completed by bytes a later writer writes at
  the same place (issue #121). It writes up to the ring's size once per
  open: 2 MiB of keyed storage and 16 MiB of a matrix by default, more once
  the ring has grown. On the cloud disk the benchmarks use, zeroing and
  syncing 2 MiB took 3 ms, 16 MiB 8 ms and 64 MiB 32 ms. Readers write
  nothing.
- **Ring bytes differ between runs.** The session number makes the frames
  of two runs that write the same data differ in the first frame of each
  publication and in the check of every later frame. Published contents
  are the same.

One writer owns file mutations. Readers are `Send + !Sync`; each thread owns a
reader and creates its cursors there. Readers hold a confirmed generation until
explicit `follow()`. Failed adoption preserves the old view; unstable publication
can return `WouldBlock` for a retry. The writer does not wait for reader retries.
Large missed changes may exceed staging limits and require reopening or a caller
budget decision. A matrix reader keeps its snapshot only while the write-ahead
ring holds the publications after it; once a checkpoint writes a newer
generation in place, its reads return `SnapshotExpired` until it
follows.

A primary replaced at its pathname leaves existing readers on the old file
object. Poll `is_current()` and reopen when that replacement matters; `follow()`
on an old object cannot discover a different object at the path. Matrix-only
follow can return zero appended bytes; compare `matrix_generation()` when needed.
`follow()` stops before a record the writer has only half written and reads it
on a later call. Opening a file is different: under a format without a commit
marker, `open_readonly` that races a writer mid-record reports `CorruptTail`:
the open scan treats an incomplete last record as damage and does not check
whether a writer is still active. Open readers before heavy writing, retry the
open, or use a commit-marker policy.
Creating a file at a path that already holds one empties and rewrites the
same file object. A reader of a matrix or of keyed storage compares the
creation identity in the metadata record with the one it read at open:
`is_current()` answers `false` and `follow()` returns `FileRecreated`, and the
reader is reopened. The comparison happens only in those two calls. A read
made between the re-creation and the next `follow()` is not told and can
return an error or cells of the new file read through the old geometry, and a
format with neither a matrix nor keyed storage has no such identity: its
readers see a shorter file as an error on `follow()` and are otherwise not
told. Close or reopen readers before re-creating a file in place, or write
the new file elsewhere and rename it over the old one, which `is_current()`
reports for every format.
`flush()` alone does not publish a matrix generation; `sync()` or explicit
Immediate does. See [durability](durability-model.md) for each storage policy.

On Windows, replacing a file (rewrite, compaction) requires filesystem support for the native POSIX rename semantics
used by the implementation. Failure returns an OS error and
poisons the writer; reconcile and reopen. Lock files coordinate cooperating
writers. Unsupported native locking returns an error; advisory locks do not
prevent arbitrary external file changes.

## Files and I/O progress

Path-based opens accept only regular files. A FIFO, socket, device or
directory is refused with an `Io` error of kind `InvalidInput`, and on Unix the
refusal does not wait: the data file, its lock marker and its sidecars are
opened with `O_NONBLOCK`, which returns at once for a FIFO with no peer and is
ignored for regular files, and the file type is checked on the open handle,
not on the path. Opening a FIFO for writing with no reader can instead fail
with `ENXIO`. A symbolic link to a regular file is followed for the data file,
as before.

That applies to the path the caller names. The temporary files Varlit creates
beside it are handled by file object, not by name. Keyed merge and compaction
write their output through the handle that created the temporary file and
compare its name with that file before renaming it over the output. A writer
that publishes a replacement (`replace`, `replace_block`, `replace_rewrite`,
`replace_fixed`, `defragment`) compares the file it reopens at its path with
the one it published, and refuses to continue on any other: the call returns
`PublishedButRebindFailed` and the writer is poisoned. The rename itself takes
names, so these checks do not make a directory safe to share with a party that
can rename entries in it: that party can still replace the output or the
writer's file with one of its own. What the checks prevent is Varlit writing
to, or locking, a file it did not create or open under the caller's path.
On Windows the comparison after a replacement uses the volume serial number
and file index without holding the file open across the replacement.
The tests that swap a path are Unix-only, so on Windows that comparison has
not been executed against a swapped file.

Once a regular file is open, every read, write, `fsync` and lock is an ordinary
blocking system call. Varlit assumes each call eventually returns, and does not
time it out. A hung network mount, a stalled FUSE server or a failing disk can
block a call indefinitely; nothing in the library ends that wait. `Interrupted`
is retried without limit, so a signal storm that interrupts every call keeps
the operation retrying.

After an `fsync` that failed, a repeated one stores the data or fails
([after a failed sync](durability-model.md#after-a-failed-sync)), with two
exceptions. A file system that drops the pages it could not write leaves a
loss only checksums can show, so a format with `integrity: none` and a layout
file do not notice it. And the entry of a new or replaced file in its
directory cannot be written again: its repeated sync says what the operating
system says.

Cancellation is cooperative. `ScanCancellationToken` is checked between
records and at progress callbacks during verification scans; it is
not observed inside a system call, and other operations have no cancellation
point. A caller that needs a deadline runs the operation on a thread or in a
process it can abandon or terminate, and treats the file as it would after a
crash: a writer's next open recovers to the last publication.

<a id="7-resource-limits-what-they-do-and-do-not-bound"></a>
<a id="71-limit-accounting-is-nominal-not-peak-rss"></a>
<a id="72-some-allocations-abort-instead-of-returning-an-error"></a>
<a id="73-max_keyed_tail_bytes-is-per-block-id"></a>

## Resource and allocation limits

Limits account for named payloads, cache entries and traversal work. They do not
reserve physical memory or bound total peak RSS, OS page cache, caller-retained
results or arbitrary user codecs/callbacks. Directory/page bookkeeping and one
encoded record/key can add workspace beyond a nominal cache payload allowance.
Header slots have fixed reserved capacity; overflow needs a different file layout
or a generation rewrite, not an automatic header extension.

After open, appends, syncs and follows reuse buffers the handle made when it
opened, with one exception: the list of record positions a native handle
keeps in memory starts small and doubles as records are added, up to a 2 MiB
working set (less when `max_index_bytes` is lower), after which further rows
go to a temporary file. A handle therefore makes up to about eighteen
allocations over its life as its file grows past sizes it has not held
before; once the list spills, appends and follows allocate nothing more for
it. The list is not reserved at open so that a handle on a small file does not
hold 2 MiB.

A native handle holds fixed read buffers from open (about 144 KiB for a format
with variable blocks and no compression). `MmapMatrix` copies a cell whose slot an anchor splits on
its first read and keeps the copy for the mapping's lifetime: at most one slot
per anchor, and only for split cells that are read.

A variable record longer than 64 KiB in a format that keeps data checksums is
stored in 64 KiB chunks, each with its own checksum (and, when compressed, its
own frame). A reader verifies and decodes it a chunk at a time, so it never
holds more than one chunk of the stored record; the decoded value it fills is
still the whole value.

`max_file_len` is measured on the append log: the anchors of an anchored file
are not counted, so the file on disk can be longer than the limit by its
anchors. A writer leaves room for the commit marker (or, on a stream writer,
the sync marker) that confirms a record before it admits the record, so a
flush right after an admitted append is not refused. It leaves no room for
what else a flush may append (an index checkpoint, a segment, an open digest),
for a matrix's later chunks or for keyed storage's next block of pages: when
one of those does not fit, that call returns `LimitExceeded` and the file
stays within the limit. A writer or a recovery open refuses a file longer than
the limit as it finds it, before truncating an unconfirmed tail that may be
what makes it too long; open it with a wider limit to recover it. A create
refused because the header alone is past the limit has already emptied the
file at that path.

`max_records` on an open that starts from an anchor is the anchor's count of
the records before it plus the records framed after it. For a format with
non-resident blocks the anchor counts resident records only, so such an open
can admit a file that a walk from the header, which counts every record,
would refuse. Lazy opens that read a digest and no anchor count no records.

The `max_matrix_*` limits are checked at open against the extents the file
stores, which are those of its create. Rows a growing dimension gained later
are not held to `max_matrix_dimension` or `max_matrix_cells`, at write or at
open.

An open checks that a shared log region's chunks do not overlap the records
it knows the place of without reading further: the matrix or keyed metadata
record, the write-ahead ring's records, the first chunk of the tile regions of
the first eight matrix blocks, and the keyed block that pages are currently
carved from. Later tile chunks, overflow regions, older keyed blocks and ring
segments a reader has not loaded yet are not compared.

Keyed storage checks at open that its root pages, free-list ends and current
block start on a 4096-byte boundary inside the file, that no two block types
share a root page, and that its page counts add up. It does not check that
every page belongs to exactly one tree or list; a file altered to share a page
below a root is not detected at open.

Fallible buffer/owner APIs report supported allocation refusals and clean partial
output. Existing public `Clone`, infallible constructors and convenience builders
retain their contracts. `BTreeMap`, formatting/report construction, some extent
collection and dependency/application internals remain outside the audited
fallible paths. OS OOM kills and allocators that terminate instead of returning
null are outside that contract. A `Result` cannot guarantee termination or
non-panicking behavior of arbitrary callbacks.

An allocation error after a write can describe completed or uncertain
publication. Inspect `AllocationFailureContext`, poison state and the operation's
result contract before retrying. See [error interpretation](api-reference.md#common-error-interpretation).

<a id="5-features-that-are-designed-but-not-implemented"></a>
<a id="51-channel-selective-access"></a>
<a id="52-there-is-no-way-to-discard-unverifiable-matrix-visibility"></a>
<a id="53-a-cleared-category-cannot-be-rebuilt-until-reopen"></a>
<a id="8-unsafe-api-contracts-that-cannot-be-checked"></a>
<a id="9-contributor-facing-notes-not-reachable-by-users"></a>

## Unsafe operations and experimental features

Mapped backing bytes must remain stable for the lifetime of views and borrowed
references. External truncation can cause an OS fault instead of a Rust error.
CRC verification cannot prevent later external writes. Unsafe typed views also
require valid layout, alignment and values. In-place exclusive replacement
requires unchanged key identity; prefer generation replacement when exclusivity
or key preservation cannot be established. See [SECURITY.md](../SECURITY.md).

`experimental-matrix-reuse` requires explicit feature and runtime opt-in and uses
its own format/compatibility rules. It does not make every matrix operation
interchangeable with the native tiled matrix format.

<a id="6-not-verified"></a>
<a id="61-the-unix-code-paths-and-what-the-first-linux-run-found"></a>
<a id="62-sparse-offset-evidence-is-filesystem-specific"></a>
<a id="63-performance-and-scale-probes-do-not-run-in-any-job"></a>
<a id="64-the-fuzz-miri-and-asan-runs-are-a-bounded-smoke-not-a-campaign"></a>
<a id="65-tests-that-can-pass-without-proving-anything"></a>
<a id="66-what-was-verified-and-what-green-does-not-cover"></a>
<a id="67-the-backward-compatibility-table-what-is-now-executed-and-what-still-is-not"></a>
<a id="68-platform-support-stated-once"></a>
<a id="69-ci-reproducibility-is-bounded"></a>
<a id="610-the-editable-header-region-what-its-fixed-size-actually-forbids"></a>

## Verification scope

Native CI runs on Linux, Windows, Intel macOS and Apple Silicon macOS. Other
targets and every mounted filesystem are not covered by those jobs.

32-bit and big-endian targets are checked in CI but not on hardware, and
support for them is unstable:

- **32-bit.** CI builds the workspace for `i686-unknown-linux-gnu` and
  `i686-pc-windows-msvc` and runs the library and integration tests as 32-bit
  binaries on x86_64 Linux and Windows runners; the Windows API declarations
  carry layout checks for both pointer widths.
  `varlit-core` converts a file-sized `u64` to `usize` only through checked
  helpers, so a length that does not fit a 32-bit address space is refused
  with `LengthOverflow` instead of being cut short. Offsets stay `u64`, so
  files beyond 4 GiB can be read record by record; a single value, buffer or
  mapping cannot exceed the address space, and nothing here was run on a
  32-bit device or on a 32-bit architecture other than x86.
- **Big-endian.** Big-endian code runs under emulation, not on hardware: CI
  cross-builds the workspace for `s390x-unknown-linux-gnu` and runs its
  library and integration tests under QEMU's user mode, one test at a time
  (the emulator crashes, rarely, when several threads unwind at once), and
  Miri interprets the unsafe modules and the byte-order-sensitive unit tests
  there. File formats use explicit byte orders, which `enforcement_gates`
  holds in the source; the one place that depends on the host's is the bulk
  numeric vector decode, which swaps bytes when the two differ. The compile
  snapshot tests are left out there, as on every job but MSRV.
- **Raw views on another byte order.** A zero-copy raw view checks the
  implementer's `RAW_ENDIAN` against the file's byte order, not against the
  host's. A struct of plain integer fields declared `RAW_ENDIAN = Little`
  passes that check on a big-endian host and reads swapped values; declare
  `Endian::NATIVE` for such a type, so the view is refused there instead, and
  use `raw_fixed_or_decode` / `raw_cell_or_decode` to get the value in its
  place. Plain fields also need aligned payloads, which records and matrix
  slots generally are not; the same calls copy such values out. Types built
  from `zerocopy::byteorder` numbers (alignment 1, stated order) are viewed in
  place on every host. Single-feature,
pairwise and all-feature runs do not enumerate every higher-order configuration.
Runner images and some compiler jobs roll over time.

Kani establishes registered contracts under their stated bounds and assumptions,
not whole-library OOM freedom or every crash schedule. Loom covers selected
cancellation/progress behavior and the tile reader lock, not the shared-owner implementation. Miri
interprets only the modules containing `unsafe` code it can execute; the rest
of that code has native/ASan coverage and explicit gaps. Fuzz smoke runs are
finite campaigns. Process kills do not simulate loss of the OS page cache.
See the [verification guide](verification.md), live CI artifacts and manifests.

Performance qualification is pending a controlled local rerun. The measured
results, the scaling study included, are on the [benchmarks](benchmarks.md)
page; they come from cloud VMs and one Mac and are comparisons, not
qualification. The older [storage harness](../tools/storage-bench/README.md)
is retained. Historical material remains in Git history.

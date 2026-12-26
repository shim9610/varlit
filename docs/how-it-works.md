# How Varlit Works

Varlit is a format generator plus runtime. You declare a static file contract in
Rust, and Varlit writes/reads bytes according to that contract. The format itself
is not dynamic: the static `FormatSpec` in your program remains the authority.

## One Declaration, One File Format

Varlit is not a single file format. Each `varlit_format!` declaration is its
own format, with its own magic, version, block types and storage choices, and
a file is read by the reader generated from the declaration that wrote it. A
reader generated from another declaration refuses the file: a different magic
is `InvalidMagic`, and a format that pins its schema hash (`schema_hash: computed`) refuses any declaration whose wire layout
differs with `SchemaHashMismatch`. Nothing reads an arbitrary Varlit file's
values without its declaration; `inspect_layout_file` reports a native file's
physical record ranges, not its values.

## The Big Picture

```mermaid
flowchart LR
    A["varlit_format! declaration"] --> B["Generated block types"]
    A --> C["Generated FormatSpec"]
    A --> D["Generated reader/writer wrappers"]
    D --> E["Varlit runtime"]
    E --> F["Binary file"]
    F --> G["Snapshot reader"]
```

The macro handles repetitive code:

- explicit block ids and versions
- fixed/variable/matrix block structs
- typed writer methods, including `put_*` / `remove_*` for keyed storage
- typed reader methods
- native, stream (deprecated since 0.14.0) and keyed handle families for the
  same declaration
- static registry entries
- schema hash computation when requested

The runtime handles storage mechanics:

- file headers, header extension blocks and anchors
- record headers and optional footers
- canonical encoding/decoding
- checkpoint/index scan
- compression/decompression
- integrity checks
- the published end (`VPUB`) that bounds what readers see
- log regions: log records published through the write-ahead ring
- stream sync-marker chains and anchor-based resume
- matrix tiles at computed positions, commit bitmaps, and the write-ahead ring
- the keyed-storage B-tree, published through the same ring
- writer locks and explicit durability calls

One declaration selects the storage paths it uses. They share the file header,
the record framing and the ring machinery:

```mermaid
flowchart TD
    D["varlit_format! declaration"] --> N["native append log<br/>fixed, variable and keyed blocks"]
    D --> G["log region<br/>the same blocks, published by sync"]
    D --> S["stream file (deprecated)<br/>append log with a sync-marker chain"]
    D --> M["matrix blocks<br/>tiles overwritten in place"]
    D --> K["keyed storage<br/>B-tree of pages, one record per key"]
    D --> L["custom physical layout<br/>preset: none"]
    N --> P["published end (VPUB)<br/>for transaction-marker formats"]
    S --> P
    S --> A["anchors with stream summaries"]
    M --> R["write-ahead ring<br/>publication index, overflow regions"]
    K --> R
    G --> R
```

| Path | Declared with | Writes | Readers see | Read about it in |
| --- | --- | --- | --- | --- |
| Native append log | fixed / variable / keyed blocks; `log_storage: linear`, or a format that cannot hold a region | appends records | committed records ([commit policies](#commit-policies)) | [Append-Log Records](#append-log-records) |
| Log region | the same blocks; the default for a new file of a format that can hold one, or `log_storage: region` | appends records into the region | records up to the last `sync()` | [Log Regions](#log-regions) |
| Stream file (deprecated) | the same blocks, opened with the stream handles | appends records in bounded batches | records up to the last verified `sync()` | [Stream Files](#stream-files) |
| Matrix blocks | `matrix` blocks | overwrites cells in tiles | one published generation | [Matrix Storage](#matrix-storage) |
| Keyed storage | `keyed_storage: in_place` | puts and removes records by key | one published generation | [Keyed Storage](#keyed-storage) |
| Custom layout | `preset: none` | the declared segments | the validated segments | [Custom Physical Layouts](#custom-physical-layouts) |

A format may declare keyed storage and matrix blocks together: they then
share the matrix's ring and every `sync` publishes both as one generation
(see [Keyed Storage](#keyed-storage)). The stream handles refuse a format that
declares matrix blocks, keyed storage, a hash chain or `log_storage: region`.

## File Header

Every file starts with:

- user magic, such as `b"APP"`
- Varlit container marker: `VARVE1`, `VARVE2`, or `VARVE3`, or `VARVF1/2/3`
  when a declared block holds a variable block in a positional slot (see
  [the spec](spec.md#variable-blocks-in-positional-slots))
- format version
- endian byte
- flags
- schema hash
- optional file-header extension bytes

The user magic and version prevent opening the wrong file type. The schema hash
can pin the exact declared shape when you choose `schema_hash: computed;`.

The extension bytes carry the header blocks a format uses, each framed
`magic | length`. Two matter for what follows:

- `VPUB`, the **published end**: two 24-byte checksummed slots, written
  alternately, each naming the logical end readers may see. Every
  transaction-marker format and every stream file carries it. A reader treats
  the file as ending there, so bytes a writer has appended but not yet
  published (or not yet made durable) are invisible to it. A torn slot fails its
  checksum and the other slot holds.
- the **header tail table** (`index: header_tails`): each block's newest record
  offset, the next sequence and the committed end, rewritten in place at every
  commit point, so a lazy open frames a handful of records instead of the file.

The flags byte can declare **anchors**: a fixed-size block reserved every
`spacing` bytes of the file (4 MiB by default for streams), written once when
the log first reaches it. An anchor names the record that spans it and can
carry a summary of the state before that record, so an open can start from the
newest anchor instead of from the header. The byte layout is in the
[wire contract](spec.md#file-header-flags-and-anchors).

## Custom Physical Layouts

The Varlit-native header is the default preset. A format can instead choose
`preset: none;` and declare its own byte-level layout. In that mode Varlit does
not write `VARVE1/2/3` or `VARVF1/2/3`; the declared `file_header`, segment `lead_in`,
`metadata`, `raw_region`, and optional `footer` own the physical bytes.

```mermaid
flowchart LR
    A["file_header"] --> B["segment lead_in"]
    B --> C["metadata bytes"]
    C --> D["raw-region bytes"]
    D --> E["optional footer"]
    E --> F["next segment"]
```

Lead-in and footer fields can be literals, caller-supplied values, or finalized
offsets such as `next_segment_offset` and `raw_data_offset`. The layout writer
writes placeholders for finalized fields, writes metadata/raw/footer bytes, then
backpatches the computed values. The layout reader validates the header,
literals, finalized offsets, forward progress, and region bounds before exposing
metadata and raw byte ranges. Declared file-header fields are also retained as
validated `LayoutFieldValue`s. Reopening a layout writer first runs that same
validation pass, then seeks to EOF so new segments are appended after the last
validated segment. Validated header/lead-in/footer values remain available on
`LayoutReader` and `LayoutSegmentInfo`, so callers can inspect fields such as
ToC masks without manual byte parsing.

When multiple segment descriptors are declared, the reader dispatches each
physical segment from the leading literal lead-in prefix. A leading byte tag is
the common case; literal numeric fields immediately after that tag can further
separate segment kinds. Once a descriptor is selected, failed footer, offset, or
bounds validation is treated as corrupt file data rather than a reason to try a
different descriptor.

When the layout is declared in `varlit_format!`, the macro generates a typed
physical-layout facade over that same engine. Segment caller fields become a
typed `FormatSegmentLayoutFields` struct, `write_segment_name` lowers them into
`LayoutFieldValue`s, and generated segment info getters read validated values
back from `LayoutSegmentInfo`. A declared file header similarly gains a typed
`file_header()` info object on the generated reader. Raw and metadata regions
intentionally remain byte slices so external adapters can own their metadata
and channel encoding. For large metadata or raw regions, generated
`write_*_streamed` methods and low-level `write_segment_streamed` let the
adapter stream bytes while Varlit still counts lengths and backpatches offsets.

`inspect_layout_file` is the strict inspection path. For custom physical files
it delegates to the layout reader; for Varlit-native files it performs the normal
strict native scan and projects each record into the same segment range model.
Use `inspect_layout_file_report` when an adapter needs a diagnostic view of the
complete prefix plus the terminal tail status before its own metadata semantics
run. That split is what lets an external adapter decide whether a failure is a
Varlit physical-layout limitation or caller-owned parsing/model logic. The
Varlit-native file header, record lead-in, and optional footer are also emitted
and parsed through an internal native layout codec that feeds the same effective
`VarlitFileHeader` and `VarlitRecord` plan, while the higher-level append-log,
recovery, compression, and index semantics stay in the native reader/writer.

## Append-Log Records

Fixed and variable blocks are stored as append-log records. In a file whose
log is a region, the same records go into the region instead; see
[Log Regions](#log-regions).

```mermaid
flowchart TD
    A["push_user(&User)"] --> B["encode canonical payload"]
    B --> C["optional variable-block compression"]
    C --> D["write record header"]
    D --> E["write stored payload"]
    E --> F["optional VARVE3 footer"]
    F --> G["update in-memory index"]
```

Each record header stores:

- block id
- block version
- flags
- sequence
- physical payload length
- checksum field
- uncompressed length hint for compressed records

Typed reads reverse the process:

```mermaid
flowchart TD
    A["open_reader(path)"] --> B["read header and validate spec"]
    B --> C["build the record directory"]
    C --> D["reader.users_by_key()?"]
    D --> E["select records by block id"]
    E --> F["read payload bytes on demand"]
    F --> G["decompress if needed"]
    G --> H["decode into the caller's User"]
```

Typed reads decode into values the caller owns and reuses: `User::empty()`
once, then `users.get(&key, &mut user)`, a cursor's `next_into(&mut user)`, or
a paged `points(&mut payload, &mut out)` that fills a caller slice and returns
a cursor for the next page. Decoding grows only the caller's buffers, so a
reused value stops allocating once it has seen its largest record.

Physical APIs such as `scan()`, `read_payload_into(&entry, &mut buf)` on an open handle, and mmap
payload windows expose stored bytes. Typed APIs expose logical decoded values.

### How Open Builds The Directory

Step C above is the one with a policy behind it. A **record directory** is one
16-byte slot per record — the record's offset and its committed bit, the only
two facts about a record that are not in the record. Everything else an index
entry carries is rebuilt from the record's own header and footer when a read
asks.

By default open builds that directory by framing every record in the file. Three
opt-in policies change it, and they change different things:

```mermaid
flowchart TD
    A["open"] --> B{"index policy"}
    B -->|default| C["frame every record"]
    B -->|segment_on_flush| D["walk the segment chain<br/>one record per commit point"]
    B -->|open_digest_on_flush<br/>+ open_readonly_lazy| E["read the digest<br/>one record, no directory"]
    B -->|header_tails<br/>+ open_readonly_lazy| H["read the header table<br/>a handful of records, no directory"]
    C --> F["16 B per record resident"]
    D --> F
    E --> G["nothing resident;<br/>record_map builds what you ask for"]
    H --> G
```

- A **segment** record carries the index entries for the records one commit
  point added, chained backwards through the record footer. Open follows the
  chain and reads no data record, so it still builds the whole directory but
  frames one record per commit point instead of one per record. It costs an
  index entry per record *on disk*.
- An **open digest** record carries the three facts an open needs that are in no
  single record: where the committed file ends, the next append's sequence, and
  each block's newest record offset. `open_readonly_lazy` reads it, frames one
  record, and builds **no directory at all** — the caller builds whatever part of
  the index its question needs with `record_map`. It costs twelve bytes per
  distinct block id on disk, whatever the record count.
- A **header tail table** (`index: header_tails`) holds the same three facts in
  a fixed region of the *file header*, rewritten in place at the end of every
  commit point. It is not a record, so nothing appended can move it or bury it —
  the one limit the digest has that is not a cost. An open that takes it frames
  the commit marker the table names, whatever closes the same commit point, and
  one record per block tail, and builds no directory either. It costs a fixed
  region in every file — 360 bytes for a two-block format — whatever the record
  count, and it is refused alongside `open_digest_on_flush`: declare one.

The segment chain and the digest are both found by probing the end of the file,
so both are appended last at a commit point; the header table sits at a fixed
offset instead. All three need the writing session to end with `flush` or
`commit`, because each corroborates itself against the end of the file. For a
file it cannot account for, an ordinary open falls back from the segment chain
to the full scan and produces the identical answer. A lazy open
(`open_readonly_lazy`, which uses the digest or the header table) is strict and
returns `LazyOpenMetadataUnavailable` instead; `open_readonly_lazy_or_scan`
scans in that case.

A **checkpoint** record (`checkpoint_on_flush`) is a third internal record and is
*not* one of these: open validates one it meets during the scan and discards the
entries. It bounds writer-side checkpoint bytes, not open cost.

## Fixed Blocks

Fixed blocks use canonical field encoding. They are fixed in the sense that the
encoded payload shape is expected to stay stable, not because Varlit copies Rust
memory layout.

Use fixed blocks for:

- small records
- stable positional fields
- snapshot-preserving, copy-on-write same-size replacement

Changing a fixed block field layout should bump the block version.

## Variable Blocks

Variable blocks encode each field as:

```text
field_id + wire_type + length + payload
```

This lets readers skip unknown fields when the wire type is known. Fields can
also use `= default`, allowing old files that lack the field to decode into a
new struct.

Use variable blocks for:

- records expected to evolve
- optional/default fields
- larger payloads that may benefit from compression

## Keyed Blocks

A block declared with `key = [id]` or `key = [a, b]` gets keyed collection
helpers.

```rust
let users = reader.users_by_key()?;
let mut user = User::empty();
let found = users.get(&7, &mut user)?;
```

For repeated keys, keyed lookup returns the newest record by sequence. For
stateful updates, use `push_op`, tombstones, merge, and compact APIs.

That model appends every update, so the file grows with the number of updates
and lookup needs a resident index. A format that declares
`keyed_storage: in_place` instead keeps one record per key in a B-tree inside
the file; see [Keyed Storage](#keyed-storage).

## Commit Policies

Varlit supports these append-log commit modes:

| Policy | Meaning |
| --- | --- |
| `commit: none` | records are visible after their complete header/payload is readable |
| `record_footer` | each visible record must have a valid footer |
| `transaction_marker(on_flush)` | `flush()` appends a marker; readers see marker-covered records |
| `transaction_marker(explicit)` | only `commit()` or `commit_durable()` appends a marker |
| `transaction_marker(<mode>, linked)` | `commit_durable()` uses one barrier and records carry no footer; each marker holds the CRC of the bytes since the previous one; `commit()` publishes nothing; opens check at most 4 MiB past the published end ([linked commit](durability-model.md#linked-commit)) |
| `transaction_marker(<mode>, single_barrier)` | as above, but `commit_durable()` uses one storage barrier instead of two; open verifies the newest transaction before trusting it ([single-barrier commit](durability-model.md#single-barrier-commit)) |

A transaction-marker writer bounds a transaction at the format's
`max_transaction_bytes` (4 MiB, `TransactionLimit::DEFAULT`, unless declared;
`inf` for no bound): before a record that would append to a transaction
already holding the limit, it commits that transaction on its own, durably
under `linked`. `commit`, `commit_durable`, `flush` and `sync` return a
`CommitOutcome`, which is `Split` when the writer committed pieces on its
own ([transaction limit](durability-model.md#transaction-limit)).

Offset chains use `VARVE3` footers to link previous records with the same block
id and, for keyed generated writers, previous records with the same key.

A transaction-marker format publishes its end in the `VPUB` header block after
the marker is written: at once for `commit()` and `flush()`, and only after the
barrier returns for `commit_durable()`. A reader that follows therefore never
adopts a durable transaction before its sync has completed.

## Flush, Sync, And Durability

`push_*` writes through the current file handle but does not imply per-record
`fsync`.

- `flush()` pushes buffered Varlit records and writes configured checkpoint,
  manifest, or transaction marker records. In a file whose log is a region
  it publishes nothing: readers see a record from the `sync()` that
  publishes it.
- `sync()` asks the operating system to durably persist the file, and
  publishes the staged ring changes (matrix, keyed storage, log region) as
  one generation.
- `commit()` writes a logical explicit marker but does not imply fsync.
- `commit_durable()` flushes/syncs covered data before writing and syncing the
  explicit marker.
- matrix durable helpers provide stronger ordered sync semantics only when you
  call them explicitly.

This is deliberate: applications choose their own durability/performance trade.
`DeviceFlush` sets how far each of those syncs goes on Apple platforms (drive
cache or OS); see the [durability model](durability-model.md#drive-cache-flush-deviceflush).

## Stream Files

The stream handles are deprecated since 0.14.0: native handles with a
`transaction_marker(..., linked)` format cover what they did, and
`VarlitFile::convert_from_stream` converts an existing stream file (see the
[upgrade notes](api-changes.md#the-stream-handles-are-deprecated)).

The stream handles (`create_stream_writer`, `open_stream_writer`,
`open_stream_reader`) write the same declared blocks to an append log whose
open and append cost does not depend on the file's size or record count. A
stream file has no companion file: the file itself says how far it is durable.

```mermaid
flowchart TD
    A["push_*(records, BatchOptions)"] --> B["append records in bounded writes"]
    B --> C["sync()"]
    C --> D["append a sync marker: CRC-32 of every byte since the previous marker"]
    D --> E["one barrier"]
    E --> F["write the marker's end into the next VPUB slot"]
    F --> G["readers that follow() see the records up to that end"]
```

- **Sync markers chain the file.** Each marker covers every byte from where
  the previous marker ended, headers included. Readers and recovery accept a
  prefix only up to the last marker whose bytes verify.
- **The published end is the durable boundary.** `sync()` appends its marker,
  issues one barrier, then writes the end into the slot after the newest one
  (one 24-byte positional write, made durable by the next barrier). `flush()`
  writes bytes but publishes nothing, so readers do not see it.
- **Readers open at the published end.** They read it before measuring the
  file, then walk only the syncs after it whose markers verify; on a clean file
  they frame nothing. `follow()` frames only the newly confirmed records and is
  all-or-nothing.
- **Writers resume from an anchor.** `open_stream_writer` takes the newest of
  at most four anchors before the published end whose stream summary is intact
  (next sequence, record count, block tails), frames from there, keeps every
  later sync whose marker verifies, cuts the unsynced suffix, syncs and
  publishes the kept end. Open costs at most one anchor spacing of framing.
- **Older files still open.** A file without a `VPUB` block, or with both slots
  unreadable, is framed from its header and verified from its first marker's
  link start; a file with no marker keeps every record that frames.

```mermaid
flowchart LR
    H["file header<br/>VPUB: end"] --> R1["records"]
    R1 --> M1["sync marker 1"]
    M1 --> AN["anchor<br/>stream summary"]
    AN --> R2["records"]
    R2 --> M2["sync marker 2<br/>= published end"]
    M2 --> T["unsynced tail<br/>(cut on writer open)"]
```

Stream readers have no lookup by key; they scan (`events()`, typed plural
methods, `follow_blocks`) and report lag with `snapshot_status()`. The byte
layout is in [stream records](spec.md#stream-records).

## Matrix Storage

A matrix lives in internal records of the append log, the first records after
the file header: a metadata record, a write-ahead ring, and each
block's region of tiles. The byte layout is in the
[matrix wire contract](spec.md#tiled-matrix-wire-contract).

```mermaid
flowchart TD
    A["create_writer_with_dims"] --> B["write normal Varlit header"]
    B --> C["append VMTA metadata record: extents, creation nonce, region entries, commit flags, aux"]
    C --> D["append write-ahead ring record"]
    D --> R["append each block's region as hole records"]
    R --> E["sync"]
    E --> F["first write into a tile writes it in place; later writes go through the ring"]
```

Each matrix block stores its cells in tiles of `[rows, cols]` cells: the
declared shape, or by default the largest power of two of cells whose slots
fit 64 KiB. A cell maps to a tile and a slot:

```text
tile = (scan / rows, ch / cols)
slot = (scan % rows) * cols + ch % cols
slot_offset = tile_offset + slots_start + slot * (slot_stride + 4)
```

A block's tiles lie back to back, row-major, in its region, so a tile's
offset is computed from its coordinates: no lookup. The region is laid out as
holes when the matrix is created, so a tile never written takes no disk
space. A growing dimension (`with_growing_matrix_dimension`) adds the region in
chunks that double, appended by the first write that reaches them, so it can
be written far past its create-time extent
(`a_growing_matrix_writes_far_past_its_extent`). See
[the design](design/matrix-computed-tile-positions.md).

Writing a matrix cell:

```mermaid
flowchart TD
    A["write_matrix_cell"] --> B["encode payload"]
    B --> C["verify encoded length == slot_stride"]
    C --> D["find or append the tile"]
    D --> E["stage payload + CRC32 for the slot"]
    E --> F["stage the tile bitmap with the cell's commit bit cleared"]
    F --> G["commit_matrix_cell checks the slot CRC32 and sets the bit"]
    G --> H["sync() writes the staged ranges to the ring as one generation"]
```

Cells are overwritten in place, but not directly: a publication writes its
byte ranges to the ring and syncs, and a checkpoint copies them into place only
when the ring needs room. A reader keeps an overlay of the ranges published
after the last checkpoint it saw, so it reads one generation until it calls
`follow()`. A reader that falls further behind than the ring holds gets
`SnapshotExpired` instead of a mix of generations. Overwrites do not grow
the file (`overwrites_keep_the_file_size_and_new_tiles_add_one_tile`).

Readers trust commit bits. If the commit bit is clear, Varlit returns
`MatrixNotCommitted` even if slot bytes exist.

A publication's staged bytes and its index live in **overflow space**: records
appended once and reused, each holding one generation's bytes and a B+tree of
4 KiB index pages keyed by target offset. The ring frames name them, so a
publication larger than the ring still commits atomically, and readers look up
ranges through a cache of 256 index pages allocated when they open. See
[publications larger than the ring](durability-model.md#publications-larger-than-the-ring).

```mermaid
flowchart LR
    W["writer stages ranges"] --> O["overflow region<br/>staged bytes + B+tree index"]
    W --> RG["ring frame<br/>names the generation"]
    RG --> SY["sync: generation published"]
    SY --> RD["reader overlay:<br/>file bytes + newer ranges"]
    SY --> CK["checkpoint when the ring needs room:<br/>copy into place, raise checkpointed"]
```

## Keyed Storage

A format that declares `keyed_storage: in_place` keeps its keyed blocks once
per key, in a B-tree of 4 KiB pages inside the file, instead of appending a
record per update. The file follows the live data, not the number of updates.

```mermaid
flowchart TD
    A["put_user(&user) / remove_user(&key)"] --> B["encode key big-endian, value without key fields"]
    B --> C["find the leaf through the type's root"]
    C --> D["change the leaf; split or merge pages as needed"]
    D --> E["stage changed pages through the write-ahead ring"]
    E --> F{"round full?<br/>change budget or ring"}
    F -->|yes| G["publish the round as one generation"]
    F -->|no| H["sync() publishes what is staged"]
    G --> H
```

- **Pages.** Leaf (`VKLF`) and interior (`VKIN`) pages hold sorted cells;
  records over 1 KiB continue in overflow pages (`VKOV`). Pages are carved from
  blocks appended as needed, as holes (16 pages first, then twice the last, up
  to the larger of 1 MiB and an eighth of the file's pages, or what a batch
  asks for, up to 16 MiB). Each keyed
  block type has its own tree, found through a slot in the metadata record.
- **Publication.** Changed pages are staged whole through the same ring,
  publication index and overflow regions as matrix storage. `sync()`
  publishes them as one generation; a load larger than the change budget
  (64 MiB by default) or the ring publishes in round-sized atomic steps.
- **Reading.** `get_user(&key, &mut out)` reads only the pages on
  the path; `range_user(..)` walks leaves in key order. A reader keeps up to
  512 pages of its generation in memory. The writer raises the ring's mark
  at the end of every round and at each checkpoint; a reader whose
  snapshot is older gets `SnapshotExpired` and calls `follow()`.
- **Space.** Freed pages are reused by the next change, through the ring
  until a checkpoint, so no reader still sees their new bytes. The file
  is never shrunk; rebuild it to reclaim space.
- **With a matrix.** In a format that also declares matrix blocks, keyed
  storage publishes through the matrix's ring and only `sync` publishes:
  rounds do not end on their own, so a step that changes the matrix and keyed
  records together is seen whole or not at all, by readers and after a crash.
  The same holds in a file whose log is a region (see
  [Log Regions](#log-regions)): `sync` publishes log records and keyed
  values together.

The byte layout is in the
[keyed storage wire contract](spec.md#keyed-storage-wire-contract).

## Log Regions

A new file of a format that declares no `log_storage` keeps its log records
in a **shared log region** when the format can hold one
(`LogStorage::Auto`, the default; `FormatSpec::log_region_by_default`): it
has log blocks, pins its schema hash (`schema_hash: computed`) and declares
none of the policies a region refuses (commit markers, index checkpoints,
segments, digests, header tails, offset chains, an embedded manifest,
liveness flags). `log_storage: region;` asks for a region always,
`log_storage: linear;` keeps the append log always.

```mermaid
flowchart TD
    A["push_*(&record)"] --> B["append the record into the region<br/>(chunks of hole records)"]
    B --> C["sync()"]
    C --> D["ring frame: region tail entry with the matrix and keyed changes"]
    D --> E["readers that follow() see the records, cells and keys of that sync together"]
```

- **Publication.** A record pushed into a region is visible to readers from
  the next `sync()`, not from the push or a `flush()`, and its offset is its
  position in the region. The region's tail entry is published through the
  write-ahead ring by the same `sync` that publishes the file's matrix and
  keyed changes, so a reader never sees the log ahead of them or behind
  them. A writer dropped without `sync` leaves none of the records it pushed
  since the last one.
- **Which ring.** A format with matrix blocks keeps the region's area in the
  matrix metadata record; one with keyed storage and no matrix in keyed
  storage's metadata record, whose rounds then end only at `sync`. A
  log-only format (no matrix blocks, no keyed storage) gets a ring of its
  own, 68 KiB (`FormatSpec::MIN_RING_BYTES`) unless it declares `ring_bytes`,
  hosted by keyed storage that holds no keyed block; such a file is at least
  about 134 KiB.
- **Regions of a block's own.** `log_region = own` on a log block keeps its
  records in a region of their own (at most 7 per format). A read of that
  block frames its region alone; a walk of the whole file still returns
  every record in write order, one `sync` publishes every region, and one
  hash chain covers them all. A record offset of own region `i` is
  `i << 56 | position`.
- **Compatibility.** The region folds `log-region-v1` into the schema hash
  and gives the metadata record a version of its own, so a release before
  0.14 refuses the file. An existing file opens in the form its schema hash
  names: a file written by 0.13, or with the append log, stays an append-log
  file. Calls a region does not serve (`seek_sequence`, mmap record views,
  `replace_block`, native rewrite, in-place replacement (`replace_fixed`),
  `defragment`, layout inspection, the
  stream handles) are refused on a region file; a format that needs them, or files an earlier release must read,
  declares `log_storage: linear;`.

The byte layout is in the
[matrix wire contract](spec.md#records) and the
[design note](design/log-as-matrix.md#the-format-of-a-shared-log-region).

## Aux Regions

`aux { thumbnail: 1024 }` reserves a byte region in the matrix metadata record.
Aux bytes are not commit-controlled and do not append records. Writes to them
are published through the write-ahead ring like cell writes. They are useful
for caller-owned caches, previews, or side data that should live in the file but
not participate in cell validity.

## Compression

Compression happens after canonical variable-block encoding and before record
write. Fixed blocks, matrix slots, and internal records are not compressed by
the append-log compression policy.

Modes:

- `record_explicit`: each compressed record carries a `VCMP` envelope.
- `file_explicit`: one file-header extension describes compression.
- `format_contract`: the static schema is the compression contract.

`ChunkedBytes` is a value-level helper for caller-managed blobs. It is not
part of matrix storage. Matrix tiles are rewritten in place, so matrix
storage has no compression option.

## Integrity And Recovery

With `integrity: crc32`, Varlit validates record payload CRCs. In `VARVE3`, the
CRC covers payload plus footer. With `integrity: crc32_with_header`, the native
record header is included too, with the checksum field normalized to zero.
Matrix storage records are rewritten in place, so their record checksum
covers the record header and footer only. Their payloads carry their own
CRC32s: each slot stores the CRC32 of its payload, each tile's commit bitmap
and each tile header carry a CRC32, as do the matrix metadata record's fixed
fields, each ring header and each ring frame. Slot CRC32s are checked on read
when the read-validation policy's `data_crc` is on; bitmap CRC32s are checked
on every read.

CRC is corruption detection, not authentication. It does not protect against a
malicious writer that can recompute checksums.

Recovery is explicit. Strict open rejects corrupt tails. Recovery open may
truncate incomplete tails according to policy. Matrix recovery APIs expose
findings and safe actions; the application chooses which action to apply.

## Self-Check Flow

```mermaid
flowchart TD
    A["Format::self_test(temp_path)"] --> B["diagnose static spec"]
    B --> C["create disposable file"]
    C --> D["write sample blocks/cells/aux"]
    D --> E["flush, sync and close writer"]
    E --> F["open readonly"]
    F --> G["read back typed values"]
    G --> H["classify failures by domain"]
```

Self-check answers a practical question: do this format declaration, these
sample values, the enabled Cargo features, and Varlit's generated APIs agree?

If self-check passes but application logic fails, inspect caller-owned policy:
runtime dimensions, key construction, commit timing, sidecar meaning, migration
functions, and custom codecs.

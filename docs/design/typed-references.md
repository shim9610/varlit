# Typed references between storage kinds

Status: implemented for 0.14 (#86). Written 2026-12-17 against the 0.14
integration branch at `9d5def9`; [As built](#as-built) lists where the
implementation differs from the proposal below, which is left as written.

How to read the evidence in this note:

- A `path:line` reference means the claim was checked by reading that code on
  this branch. Paths without a crate are under `crates/varlit-core/src`.
- *Inferred* marks a conclusion drawn from the code that was not checked
  directly.
- No test, build or benchmark was run for this note.

## As built

- **No separate region check.** Step 1 of the `RecordRef` checks is not
  implemented. A record of `T` lies only in the region `T`'s records go to,
  so the block id check of step 3 refuses an offset in another region
  already, with `ReferenceTypeMismatch` naming the block found there, or
  `DanglingReference` when no record starts there (a region the file does
  not have included).
- **A third error.** `Error::InvalidReference(&'static str)` refuses a
  `RecordRange` that cannot name anything, from `RecordRange::new`: ends out
  of order, in two log regions, or one of them null. Decoding such a range
  from a record fails with `InvalidCanonicalEncoding`, as a codec refuses
  bytes it does not accept.
- **A null `MatrixRef`** (the empty region) is refused with
  `MatrixKeyOutOfBounds`, which is what a read of an empty region gives.
- **Fewer accessors.** `RecordRef::null`, `is_null`, `offset`, `sequence`,
  `from_append`, `from_parts`; `RecordRange::new`, `single`, `first`,
  `last`; `KeyRef::new`, `key`; `MatrixRef::new`, `region`. The null range
  is `VarlitEmpty::empty()`.
- **The range walk is its own function.** `read_record_range` walks one log
  region from the range's first record with a new `RecordMap::new_range`,
  and stops at the last; `blocks_from` is unchanged except that its record
  decode moved into a helper both share. Measured against `9d5def9`, paging
  through a million records cost 239.2 against 235.0 ns per record in a
  region file and 231.9 against 235.0 in an append-log file (median of
  three, noise of a few percent either way).
- **Tests**: `crates/varlit/tests/typed_references.rs` (resolving and every
  refusal), `typed_references_crash.rs` (16 killed writers each, a region
  file and an append-log file: every reference resolved in both, none was
  refused), `typed_references_allocations.rs` (no allocation once warm).
  The append-log file commits its log with a transaction marker before each
  `sync`. With no commit policy, a writer killed partway through a record
  leaves a torn tail that a strict open refuses as `CorruptTail`, before any
  reference is read. The child writer also continues from the newest event in
  the log, not only from the index, since in an append-log file an event can
  outlive the keyed record that named it.

## Problem

A record cannot point at data in another storage kind of the same file in a
typed, checked way. A keyed record that names "these records of the event
log", or "this region of that matrix", stores raw numbers today:

- Nothing says which block type the numbers are meant for.
- Nothing checks, when they are used, that they still point at that block
  type, or at anything.
- A wrong or stale number is read as whatever happens to be there.
  `record_entry_at` says so: the worst a wrong offset buys is an error *or some
  other record of the same file* (`file/directory.rs:403`).

Issue #86 asks for references that a block field can hold and the library can
resolve. Each reference:

- names its block type;
- is checked when it is resolved: refused, not misread, when it points at the
  wrong type or past the end;
- is read through the caller's buffers.

It depends on #85: a reference written together with the data it points at
needs one publication over both, or a crash can leave it dangling.

## Today

### Field types

A field type is any type with the codec traits:

- `VarlitEncode` and `VarlitDecode` (`codec.rs:120`, `codec.rs:389`);
- `VarlitEmpty` (`codec.rs:168`), because the derive's `empty()` calls it on
  every field (`varlit-macros/src/modules/block_derive.rs:353`);
- `Clone`, `Debug` and `PartialEq`, because `varlit_format!` inline blocks
  derive them (`varlit-macros/src/modules/format_emit/matrix_types.rs:360`).

The derive refuses a field whose `SCHEMA_ID` is 0
(`block_derive.rs:922`). The block's schema fingerprint folds three things
for each field: the type as spelled, its `SCHEMA_ID` and its `WIRE_TYPE`
(`block_derive.rs:839` to `block_derive.rs:908`).

`varlit_format!` passes any `syn::Type` through to the derive
(`varlit-macros/src/modules/format_parse/blocks.rs:222`). A generic field type
such as `RecordRef<Event>` therefore needs no parser change.

Matrix fields must have a width fixed by their wire type. Only booleans,
integers and floats have one (`format_parse/validation.rs:201` to
`validation.rs:238`).

The pattern for a library field type with structure is `PackedBitmap`
(`matrix.rs:150`):

- its wire type is `WireType::Bytes`;
- its identity is `container_schema_id_with_arity` over a tag and the codecs
  it emits;
- its bytes are its parts' own encodings, one after another.

No field type today holds an offset, a sequence or a key reference.

### What each storage kind addresses by

| Kind | Address | Read into caller buffers | What the read checks |
| --- | --- | --- | --- |
| Log record | Record offset. The append log uses a file offset. A region file uses the stream position, with own region `i` encoded as `i << 56 \| position` (`matrix_tiles/log_region.rs:38`, `log_region.rs:57`) | `read_block_at::<T>(offset, scratch, out)` (`file/directory.rs:352`) | The extent lies inside the handle's snapshot, the bytes frame a record, and its block id and version are `T`'s (`directory.rs:358` to `directory.rs:369`). A wrong id is reported as `UnregisteredBlock(id)` |
| Log records of a block, paged | `PageCursor`: an offset, plus a position per own region (`file/record_maps.rs:874`) | `blocks_from::<T>(cursor, payload, out)` (`file/reader.rs:198`) | Each page frames records and keeps those of `T` |
| Keyed record | `T::Key`, typed per block (`traits.rs:114`). On disk it is the block id and the key encoded big-endian (`file/key_payloads.rs:163`) | `get_keyed::<T>(&key, out) -> Result<bool>` (`file/keyed_access.rs:1149`) | `Ok(false)` when the key is absent. Only in-place keyed storage has this lookup. A block placed in the log needs a map that `keyed_blocks` builds (`file/directory/blocks.rs:337`) |
| Matrix cells | `MatrixRegion { row_start, row_end, col_start, col_end }` (`matrix.rs:251`). The block is the type parameter | `read_matrix_region_into::<T>(region, out)` (`file/reader.rs:457`) | Empty or out-of-extent regions give `MatrixKeyOutOfBounds`; unwritten cells give `MatrixNotCommitted` or `MatrixCellNotWritten` (`matrix_tiles/api/read.rs:345`) |

How long a record offset stays valid:

- **Region file** (the default for new formats with a ring;
  `format/spec_log_storage.rs:15`): an offset is valid as long as the file
  exists. Regions never move, and every rewrite is refused (`file/mutation.rs:32`,
  `defragment.rs:62`, `file/mutation/rewrite.rs:46`).
- **Append-log file**: an offset is valid until a rewrite.
  - `replace_rewrite` moves every later record.
  - `defragment` moves offsets but keeps sequences (`defragment.rs:161`).
  - `compact_keyed_file` writes a new file, with new offsets and new sequences.
- **Sequence numbers**: each record header carries a sequence unique within
  the file (`file/record_index_entry.rs:36`). `push_info` returns both the
  offset and the sequence (`AppendInfo`, `file/reports.rs:17`).

### What one snapshot covers

A handle is a snapshot. In a region file, `follow` adopts one ring generation.
It then reads each region's published end through that same generation
(`file/log_region_io.rs:194`, `log_region_io.rs:514`). So the log end, the
keyed state and the matrix state a handle reads all come from one publication
([log as matrix](log-as-matrix.md#decisions), decision 2).

In an append-log file the log end is framed after the ring is read. The
[one publication](one-publication.md) note lists where a writer of both is
seen half done (its table, rows 1 to 7).

## Decisions

These are mine, made to keep the behaviour of the calls that exist. The
maintainer reviews them with this note.

| Question | Answer | Why |
| --- | --- | --- |
| How is a record named? | By its record offset and its sequence | The offset is what every positional read takes. The sequence lets the resolve tell *the* record from *a* record that happens to frame there (see [Checks](#checks)) |
| A matrix reference? | Yes, `MatrixRef<T>`: a block-typed `MatrixRegion` | The issue names "this region of that matrix". The read and its bounds checks already exist. The type adds the block |
| Where is a reference's target type checked? | When it is resolved, not when the format is built | A field descriptor carries only a wire type (`format/descriptors.rs:12`). Checking at build would change the descriptor and the embedded manifest for one check. The resolve has to check anyway, because the bytes are untrusted |
| Missing target: error or `Ok(false)`? | An error, `Error::DanglingReference`, for every kind | The issue asks for a refusal. A caller who wants an optional lookup already has `get_keyed(r.key(), out)` |
| Wrong type: which error? | A new `Error::ReferenceTypeMismatch` | `UnregisteredBlock(id)`, what `read_block_at` returns, says the block is not in the format. That is false here: it is a registered block of the wrong type |
| Append-log files? | References work there and keep every check, but [crash consistency](#crash-consistency) holds only in region files | A refusal there would also refuse keyed-to-keyed and matrix references, which are consistent on any ring |
| A file format change? | None | References are field bytes. A format that uses one has a different schema hash, as any new field type gives |

## The types

Four types, exported from `varlit-core` and through the facade:

```rust
pub struct RecordRef<T: VarlitBlock>      { offset: u64, sequence: u64 }
pub struct RecordRange<T: VarlitBlock>    { first: RecordRef<T>, last: RecordRef<T> }
pub struct KeyRef<T: VarlitKeyedBlock>    { key: T::Key }
pub struct MatrixRef<T: VarlitMatrixBlock> { region: MatrixRegion }
```

How they are built:

- `T` is carried as `PhantomData<fn() -> T>`. A reference is `Send`, `Sync`,
  `Copy` (except `KeyRef`) and `Eq`, whatever `T` is.
- `Clone`, `Debug`, `PartialEq` and `Eq` are written by hand, so that they do
  not require them of `T`.

Constructors:

- `RecordRef::from_append(&AppendInfo)`.
- `RecordRange::new(first, last) -> Result<Self>`. It refuses two references
  in different log regions, and a `last` before `first`.
- `KeyRef::new(key)`.
- `MatrixRef::new(region)`.

Accessors return the parts: `offset()`, `sequence()`, `first()`, `last()`,
`key()`, `region()`.

### Encoding

Every reference uses `WireType::Bytes`, as `PackedBitmap` does. A field walk
that does not know the type then sees opaque bytes, which is what it sees for
`PackedBitmap` today (`file/record_fields.rs:232`).

| Type | Bytes | `SCHEMA_ID` |
| --- | --- | --- |
| `RecordRef<T>` | `offset u64 \| sequence u64`, each in `u64`'s own encoding | `container_schema_id_with_arity(b"record_ref", 1, [u64, u64, T::ID, T::VERSION])` |
| `RecordRange<T>` | `first` then `last`, 32 bytes | the same over `b"record_range"` |
| `KeyRef<T>` | `T::Key`'s own encoding | the same over `b"key_ref"`, `T::Key`'s `SCHEMA_ID`, `T::ID`, `T::VERSION` |
| `MatrixRef<T>` | `row_start \| row_end \| col_start \| col_end`, `u64` each | the same over `b"matrix_ref"` |

The identity folds the target's `ID` and `VERSION`, not its schema
fingerprint. A block that refers to its own type would otherwise make the
fingerprint a constant that depends on itself (*inferred*: the derive computes
`SCHEMA_FINGERPRINT` from the field `SCHEMA_ID`s, `block_derive.rs:839`).

No reference can be a matrix field, since none has a width fixed by its wire
type. The existing check refuses it at compile time
(`format_parse/validation.rs:201`). A matrix cell that needs to point
somewhere still stores numbers. See [Not done](#not-done).

`VarlitEmpty` gives the *null* reference:

- `RecordRef`: offset `u64::MAX`.
- `RecordRange`: both ends null.
- `MatrixRef`: an empty region.
- `KeyRef`: `T::Key`'s empty value.

A null reference resolves to `DanglingReference`, except that a `KeyRef` whose
empty key happens to be stored resolves to that record. An optional reference
should be declared `Option<RecordRef<T>>`, which the container codecs already
encode (`codec/containers.rs:133`).

## Resolving

These methods go on `VarlitFile` and on `VarlitReader`, which delegates to it:

```rust
fn read_record_ref<T: VarlitBlock>(&self, r: &RecordRef<T>, scratch: &mut Vec<u8>, out: &mut T) -> Result<()>;
fn read_record_range<T: VarlitBlock>(&self, r: &RecordRange<T>, from: Option<PageCursor>,
                                     payload: &mut Vec<u8>, out: &mut [T]) -> Result<Page>;
fn read_key_ref<T: VarlitKeyedBlock>(&self, r: &KeyRef<T>, out: &mut T) -> Result<()>;
fn read_matrix_ref<T: VarlitMatrixBlock>(&self, r: &MatrixRef<T>, from: Option<MatrixCursor>,
                                         out: &mut [T]) -> Result<MatrixPage>;
```

The buffer conventions are those of the reads they build on:

- `scratch` and `payload` are as in `read_block_at` and `blocks_from`.
- `out` is reused.
- A range is paged, so a span larger than `out` streams through it. It is
  never refused because of its length.

The stream handles get none of these. They have no positional read
(`stream/reader.rs:31`), and a log-only format now opens as a region file
through the native handles.

### Checks

Every resolve first runs `ensure_registered_block::<T>`
(`collections.rs:320`). A target block that is not in the file's format is
refused with `UnregisteredBlock`, as for every typed read.

**`RecordRef<T>`**, in order:

1. In a file with own regions, the offset's region must be the region `T`'s
   records go to (`FormatSpec::log_region_of`, `format/spec_getters.rs:178`),
   or `ReferenceTypeMismatch`. This costs no read.
2. Frame the record at the offset through the snapshot
   (`read_record_entry_positional`, as `record_entry_at` does). An extent past
   the published end, or bytes that do not frame a record, give
   `DanglingReference`.
3. Its block id must be `T::ID`, or `ReferenceTypeMismatch { expected,
   found }`. Its version must be `T::VERSION`, or `BlockVersionMismatch`, as
   in `read_block_at`.
4. Its sequence must equal the reference's, or `DanglingReference`.
5. Decode into `out`, as `read_block_at` does.

Step 4 is what makes the guarantee. In an append-log file a reference to a
record that a rewrite moved, or that recovery discarded, can land on a record
boundary of the same block type. The sequence tells the two apart: sequences
are unique in a file, and a rewrite gives the records it moves new offsets.
`replace_rewrite` also gives the replaced record a new sequence
(`file/mutation/rewrite.rs:59`). After `defragment`, a record keeps its
sequence and moves, so the old offset fails at step 2, 3 or 4.

**`RecordRange<T>`**:

1. Check `first` with steps 1 to 4 above, and `last` with steps 1 to 4 when
   the walk reaches its offset.
2. Walk the records from `first`'s offset to `last`'s, through the same
   framing as `blocks_from`, keeping records of `T`.
3. In a shared region the range holds the records of `T` between the two ends
   in log order, with other blocks' records skipped. In an own region it holds
   every record between them.
4. A walk that passes `last`'s offset without framing a record there gives
   `DanglingReference`.

The `Page` returned carries a cursor for the next call. A cursor that does not
lie between the range's ends is refused with `InvalidFollowCursor`.

**`KeyRef<T>`**:

1. `T` must be placed in keyed storage (`require_keyed_placement`,
   `file/keyed_access.rs:473`). The lookup that reads into caller buffers
   exists only there. A block placed in the log is refused as that call
   refuses it today, with `InvalidFormatSpec("the block is placed in the
   append log, not in keyed storage")`.
2. `get_keyed`. `Ok(false)` becomes `DanglingReference`.

**`MatrixRef<T>`**: `read_matrix_region_into` or `read_matrix_region_from`,
unchanged. A matrix reference names a place, not a value. Its errors stay the
matrix errors (`MatrixKeyOutOfBounds`, `MatrixNotCommitted`,
`MatrixCellNotWritten`), which say more than "dangling" would.

What the checks do not cover: a reference is checked, not authenticated. A
crafted payload can embed bytes that frame as a record header of `T` with a
chosen sequence, and a crafted reference into it passes steps 2 to 4. The
guarantee is against stale and wrong references, the case the issue names,
not against a hostile file. A file with the hash chain is checked by
`verify_all` as before.

### New errors

- `Error::ReferenceTypeMismatch { expected: u32, found: u32 }`.
- `Error::DanglingReference { block_id: u32 }`.
- As built, also `Error::InvalidReference(&'static str)`; see
  [As built](#as-built).

`Error` is `#[non_exhaustive]` (`error.rs:8`). Both variants go into the
exhaustive `classify_error` (`diagnostics/diagnose.rs:584`) under
`DiagnosticDomain::CallerUsage`, not as file damage: a reference is the
caller's data.

### Allocation

- `read_record_ref` is `read_block_at` plus a region check and a compare. It
  allocates what `read_block_at` allocates: nothing beyond `scratch`'s growth
  to the record size, which a finite `max_record_payload_len` bounds.
- `read_record_range` allocates what `blocks_from` allocates.
- `read_key_ref` uses `get_keyed`'s scratch, which is reserved at open.
- `read_matrix_ref` adds nothing to the matrix region read.
- No new `Vec`, `String`, `Box` or map in library code.

## Crash consistency

Writing a reference takes the target's address first:

- `push_info` returns the `AppendInfo` a `RecordRef` is made from.
- A key or a region is known to the caller.

Writer and target are then made visible by publications.

**In a region file**, a reference and its target staged before the same
`sync` are in one ring generation, and so is everything older. That holds for
every combination:

- a keyed record referring to a log record;
- a log record referring to a key or to matrix cells;
- a keyed record referring to another key.

After a crash the next open adopts the whole generation or none of it. A
reader sees one generation. So no publication, and no state after a crash,
has a reference whose target is missing because of the crash.

A target that the writer itself removes later (a key, a cell rewritten) is
not a crash case. The reference then resolves to `DanglingReference` or to
the new cell value, by design.

**In an append-log file** the log and the ring publish separately (the table
in [one publication](one-publication.md), rows 1 to 7). A keyed record can be
published and survive a crash while the log record it names is discarded. The
reference then resolves to `DanglingReference`, at step 2 or 4. It is refused,
not misread. References between keyed storage and the matrix share one ring
generation in any file.

The author guide will say this in one sentence: references are crash
consistent in files whose log is a region, which is every new file of a
format with a ring unless it declares `log_storage: linear`.

## Compatibility

- No file format change.
- A format whose blocks have no reference field keeps its schema hash.
- A format with one has a new hash, since a reference is a new field type.
  Earlier releases cannot name the type, so they cannot declare the format.
- A tool that walks fields generically sees `Bytes`.

## Not done

| What | Why |
| --- | --- |
| References that survive `compact_keyed_file`, `merge_keyed_files` or `replace_rewrite` of an append-log file | Those write new offsets and sequences. Refs would need a remap table per rewrite. They resolve to `DanglingReference` afterwards. A region file refuses those rewrites |
| A matrix cell holding a reference | A matrix field needs a width fixed by its wire type. That needs a new `WireType` and a width for it, a wider change than this issue |
| Checking a reference's target when the format is built | See [Decisions](#decisions) |
| References to another file | The issue is about one file |
| Following references by the library (joins, cascading deletes) | Out of scope. The library resolves one reference when asked |

## Implementation plan

1. **Types and codecs.** Add `codec/references.rs` with the four types, their
   codecs, `VarlitEmpty`, and the constructors and accessors. Export them.
   Add the two error variants and their `classify_error` arms.
2. **Resolve.** Add the four `read_*` methods on `VarlitFile` and
   `VarlitReader`. Add the region check from `log_region_of`, and a range
   walk bounded by `last` that reuses the `blocks_from` paging.
3. **Generated wrappers.** `varlit_format!` already accepts the types as
   fields. No generated method is needed: the typed `read_*` take the block
   as a parameter.
4. **Docs.**
   - spec "Codec Contract" and "Macro Contract";
   - the custom codec guide's type list;
   - the API reference field types and a new "References" section;
   - the author guide's crash sentence;
   - `api-changes.md` and `CHANGELOG.md`;
   - an example, `crates/varlit/examples/typed_references.rs`: a keyed index
     whose records name ranges of an event log and a matrix region.
5. **Bookkeeping.**
   - `validation_coverage` contracts for every new type, method and variant;
   - the public API fixture;
   - a compile-fail test for a reference as a matrix field;
   - schema hash pins for a format with each reference;
   - re-recorded caller contracts (the resolves call `read_record_entry_positional`
     and the decoder) and the production inventory.

## Tests

- **Round trip.** Each reference as a field of a fixed, variable and keyed
  block, through both `#[derive(VarlitBlock)]` and `varlit_format!`. The same
  as `Option<…>`.
- **Resolve.**
  - Each kind, in a shared-region file, an own-region file and an append-log
    file.
  - A range across other blocks' records.
  - A range larger than `out`, paged to the end.
- **Refusals.** Each must be the exact error:
  - a `RecordRef` whose offset holds another block's record;
  - a `RecordRef` into another own region;
  - an offset past the published end;
  - an offset inside a payload;
  - a matching offset with a wrong sequence, after `replace_rewrite` in an
    append-log file;
  - a null reference;
  - a removed key;
  - a `KeyRef` to a block placed in the log;
  - a `RecordRange` with `last` before `first`, or across regions;
  - a `MatrixRef` outside the extents;
  - a target block missing from the format.
- **Crash consistency.** A crash test in the existing kill harness:
  - each cycle pushes a log record and a keyed record holding its
    `RecordRef`, then syncs;
  - after each kill, every keyed record's reference resolves.
  - The append-log variant asserts the opposite contract: every reference
    resolves or is refused with `DanglingReference`, and none decodes another
    record.
- **Allocation.** The counting allocator pattern of
  `crates/varlit/tests/metadata_lookup_allocations.rs`, over `read_record_ref`, `read_key_ref` and a paged
  `read_record_range`, after open and with a finite record limit.
- **Fuzz.** The existing record fuzz targets decode the reference codecs as
  fields. The resolve takes arbitrary references against a fixed file and
  must return a value or a refusal, never panic.

# Varlit API Reference

This is a practical public API map for application authors. It is not a
rustdoc replacement; it explains which API to reach for and what it means.

This page describes the Varlit 0.14.0-beta.1 API (not on crates.io), including read
validation selection, range streaming and fallible ownership. See [API
changes](api-changes.md#0140) for what changed since 0.13.

## Read validation

`ReadLimits::with_read_validation` selects optional read-side checks independently
of the checksum policy stored in the format. Data checksums use cyclic redundancy
checks (CRCs).

| Selection | Data CRC | Additional structure checks |
| --- | --- | --- |
| Unset (`None`) | Existing format behavior | Existing backend behavior |
| `ReadValidation::FULL` | On | On |
| `ReadValidation::CRC_ONLY` | On | Off |
| `ReadValidation::STRUCTURE_ONLY` | Off | On |
| `ReadValidation::TRUSTED` | Off | Off |
| `ReadValidation::new(data_crc, structure)` | `data_crc` | `structure` |

For a runtime override that preserves the format's other resource settings:

```rust,no_run
# fn open(spec: varlit::FormatSpec, path: &std::path::Path) -> varlit::Result<varlit::VarlitReader> {
use varlit::{ReadLimits, ReadValidation};
let limits = ReadLimits::MISSING.with_read_validation(ReadValidation::TRUSTED);
spec.open_reader_with_resource_limits(path, limits)
# }
```

The selection is the public field `ReadLimits::read_validation`
(`Option<ReadValidation>`); `with_read_validation` sets it, and `None` keeps
the checks the stored integrity policy implies. For the stream handles
(deprecated since 0.14.0), pass the same `limits` value as `StreamOptions::default().with_limits(limits)` (it sets
the field `StreamOptions::limits`). `overlay` replaces an existing selection
only when the new one is explicit; `tighten` keeps an existing declaration. `effective_read_validation(integrity)`
resolves record-payload checks; backend admission also distinguishes the unset
compatibility case. An explicit CRC-on selection rejects a checksum-free format
with `InvalidFormatSpec`; reading stored CRCs requires no Cargo feature.

Every mode retains extent/overflow checks, resource and decoder limits, finite
traversal and committed-publication guards. Protocol/generation checksums remain.
`TRUSTED` neither authorizes `TrustedUnbounded` nor expands a resource budget.
Skipped checks may allow wrong but well-formed data to be returned. Explicit
`verify_all`, recovery and index reconstruction retain their strict admission
contracts; standalone `ChunkedBytes` checks remain independent. See the
[read-policy contract](design/read-validation-policy-review.md) for framing I/O
and the [mmap contract](#mmap-and-zero-copy) for backing-file requirements.

## Fallible ownership

`TryClone::try_clone(&self) -> Result<Self>` creates an owned copy using fallible
allocations. Refusal releases partial output and leaves the source unchanged.
There is no blanket implementation for `T: Clone`: user implementations and any
hash/equality callbacks must uphold the same contract. Existing public `Clone`
implementations keep their original behavior.
`TryClone::try_clone_slice(&[T]) -> Result<Vec<T>>` clones a slice under the
same contract: it reserves the output once, clones each element with
`try_clone`, and releases the partial output on the first failure. It has a
default; the implementations for copy types copy the slice in bulk.

Supported values include `Vec`, `String`, `PathBuf`, `HashMap`, `VecDeque`, `Box`,
`Option`, scalar/copy arrays, and Varlit's `BlockVec`, `KeyedBlockVec`,
`ChunkedBytes`, `PackedBitmap`, `MatrixDimensions` and
`LayoutValue`. Shared owners clone their reference count without allocating.
`BTreeMap` has no `TryClone` implementation in this change.

`ScanCancellationToken::try_new() -> Result<ScanCancellationToken>` reports
shared-owner allocation refusal. Token `TryClone` shares the existing flag;
it does not reset cancellation. `new` and `default` remain infallible APIs.

`try_box(value) -> Result<Box<T>>` (in the hidden `varlit::__private` module since 0.13.0: an implementation helper, not covered by semantic versioning) reports storage refusal. It consumes the input
and drops it normally on failure; clone the source fallibly first if the source
must remain available. `try_box_with(|| -> Result<T> { ... })` reserves the Box
before invoking the initializer. If reservation fails, the initializer is not
called; if initialization returns an error, the storage is released and that
error is returned. `Box<T>::try_clone` follows this reservation-first order.
The initializer is consumed even when it is not called, so its owned captures
are dropped normally; borrow the source if it must remain available for retry.

`try_box_uninit::<T>() -> Result<Box<MaybeUninit<T>>>` reserves storage without
constructing `T`. Use `Box::write` to initialize it safely, or write in place and
uphold `assume_init`'s safety requirements. This is useful for large values that
should not first be constructed on the stack. The `with` callback still returns
its value by value and does not remove arbitrary stack temporaries. Dropping an
uninitialized Box releases its storage without dropping a `T`.
If caller-controlled initialization writes owned fields in stages, the caller
must also clean up those initialized fields when abandoning that initialization.

The caller can release other storage and retry after refusal; the helpers impose
no retry policy. Initializers, user `TryClone` implementations and destructors
must themselves return normally. A `Result` signature cannot convert their
panics, aborts or nontermination into an allocation error.

Internal shared file/page owners use fallible allocation without changing public
`std::sync::Arc` types or persisted file formats.

Direct buffer/box refusal uses `Error::AllocationFailed`; internal shared-owner
refusal can surface as `Error::Io` with `std::io::ErrorKind::OutOfMemory`.
After publication, also inspect `Error::ErrorContextAllocationFailed` before
retrying, because its inline context can indicate an already completed or
uncertain operation. The context is an `AllocationFailureContext`
(`#[non_exhaustive]`), which holds only the facts below; the source error and
path text are lost:

| Variant | What already happened |
| --- | --- |
| `Appended { sequence }` | the record was appended; the Immediate boundary it asked for failed. Do not append it again |
| `Committed { sequence }` | the commit marker was written; its durability is unconfirmed |
| `PublishedRebind { sequence, parent_sync_pending }` | the replacement was published and this handle could not rebind to it; `parent_sync_pending` says whether the parent-directory sync is also unconfirmed |
| `ParentSyncPending` | the replacement was published; the parent-directory sync is unconfirmed |
| `ReusePublished { generation }` | the experimental matrix-reuse generation is durable; its cleanup failed |
| `ReusePublicationUncertain { generation }` | the experimental matrix-reuse generation may have been published; inspect the file before retrying |

These are scoped allocation-refusal contracts, not a global OOM guarantee. See
[allocation limitations](known-limitations.md#72-some-allocations-abort-instead-of-returning-an-error).

## Generated Format API

For a format declared as:

```rust
varlit_format! {
    pub format AppFormat {
        magic: b"APP";
        version: 1;
        blocks {
            fixed Point(id = 1) { x: u32, y: u32 }
            variable User(id = 2, key = [id]) { id: u64, name: String }
        }
    }
}
```

the macro generates:

| Item | Purpose |
| --- | --- |
| `AppFormat` | zero-sized namespace for the format |
| `AppFormat::spec()` | returns the static `FormatSpec` |
| `AppFormat::create(path)` | create/truncate and return raw `VarlitFile` |
| `AppFormat::create_writer(path)` | create/truncate and return typed writer |
| `AppFormat::open(path)` | open read-write raw `VarlitFile` |
| `AppFormat::open_writer(path)` | open read-write typed writer |
| `AppFormat::open_readonly(path)` | open raw read-only `VarlitFile` |
| `AppFormat::open_reader(path)` | open typed snapshot reader |
| `AppFormat::open_reader_with_limits(path, limits)` | open with limits tightened below the declaration |
| `AppFormat::open_reader_with_resource_limits(path, limits)` | open with runtime policy that may raise or lower optional defaults |
| `AppFormat::open_reader_trusted_unbounded(path)` | explicit trusted-input open; never called by ordinary open |
| `AppFormat::open_writer_with_limits(path, limits)` | writer open with field-wise tighter limits |
| `AppFormat::open_writer_with_resource_limits(path, limits)` | writer open with runtime resource-policy override |
| `AppFormat::open_writer_trusted_unbounded(path)` | explicit trusted-input writer open |
| `AppFormat::open_recover(path)` | explicit recovery open |
| `AppFormat::open_recover_with_report(path)` | recovery open plus report |
| `AppFormat::diagnostics()` | static format diagnostics |
| `AppFormat::diagnose_file(path)` | read-only file diagnostics |
| `AppFormat::self_test(path)` | build an end-to-end self-test |
| `AppFormat::check_file(path)` | explicit typed inspection with automatic block registration |
| `AppFormat::check_file_with_resource_limits(path, limits)` | inspect with finite caller-selected resource limits |

`AppFormat::create` and `create_writer` create-or-truncate the path. For callers
that must prove they created and own the file (diagnostic scaffolding, self-test
scaffolding) and must never destroy caller data, `VarlitFile::create_new(spec, path)`
and `VarlitWriter::create_new(spec, path)` open with `create_new`: they never
truncate or reuse an existing path and fail with an `AlreadyExists` I/O error if
one exists. Matrix formats have the same pair —
`VarlitFile::create_new_with_dims(spec, path, dims)` and
`VarlitWriter::create_new_with_dims` — which keep the one exclusively created,
lock-bound handle from claim through matrix initialization, with no pathname
re-open window in between.

Generated typed methods depend on block names:

| Declaration | Writer method | Reader method |
| --- | --- | --- |
| `fixed Point` | `push_point(&Point)`, `replace_point(index, &Point)` | `points_page(&mut payload, &mut out) -> Page`, `points_page_from(cursor, ..)` (see [paged reads](#reading-a-block-type-page-by-page)) |
| `variable User(key=[id])` | `push_user(&User)`, `replace_user(index, &User)`, `delete_user(&key)` | `users_by_key() -> KeyedBlockVec<K, User>` |
| `variable User(key=[id], keyed_storage = log)` in a `keyed_storage: in_place` format | as `variable User(key=[id])` without keyed storage: `push_user`, `delete_user` | `users_by_key()` |
| `variable User(key=[id])` in a `keyed_storage: in_place` format | `put_user(&User)`, `put_user_many(&[User])`, `put_user_batch(&mut KeyedBatch<User>)`, `replace_user_range(range, &mut KeyedBatch<User>)`, `remove_user(&key)`, `remove_user_many(&[key])`, `get_user`, `range_user`, `read_user_value_parts` | `get_user(&key, &mut out)`, `range_user(..)`, `read_user_value_parts(&key, offset, &mut buf, visit)` (see [keyed storage](#keyed-storage)) |
| `matrix Cell` | `put_cell(key, &Cell)`, `write_cell(key, &Cell)`, `commit_cell(key)`, `clear_cell(key)`, `rebuild_cell_commit_from_crc()` | `cell(key, &mut out)`, `cell_status(key)`, and bulk reads such as `cell_run_into` and `cell_row_into` |
| `aux { thumbnail: 16 }` | `write_thumbnail_aux(offset, bytes)` | `read_thumbnail_aux_into(offset, len, &mut out)`, `thumbnail_aux_len()` |

A stream reader names its walk `<plural>_cursor()`. The plural accessors
carry the shape they return in their name: `_page` fills a page you own,
`_by_key` returns the newest record per key, `_cursor` walks one record at a
time.

The generated `AppReader` and `AppWriter` wrap a `VarlitReader` and a
`VarlitWriter`. `inner()` borrows the wrapped handle and `into_inner()` returns
it (the writer also has `inner_mut()`). `AppReader::from_inner(reader)` and
`AppWriter::from_inner(writer)` wrap a handle opened elsewhere and return
`Result`: a handle whose spec has another magic (`Error::InvalidMagic`) or
another computed schema hash (`Error::SchemaHashMismatch`) than
`AppFormat::spec()` is refused; read limits may differ. The generated layout
and stream handles (`AppLayoutReader`, `AppLayoutWriter`, `AppStreamReader`,
`AppStreamWriter`) check their `from_inner` handle the same way;
`VarlitStreamReader::spec()` and `VarlitStreamWriter::spec()` return the spec a
stream handle was opened with.

Generated code names the facade `::varlit` (since 0.14.0 the macros no longer
read the calling crate's `Cargo.toml`). A crate that renames the dependency, or
reaches it through a re-export, says where it is with `crate: vv;` in
`varlit_format!` (which also covers the blocks the format declares inline) and
`#[varlit(crate = vv)]` on a block derived on its own, or with
`extern crate vv as varlit;` at its root. See the
[upgrade notes](api-changes.md#facade-path-for-the-macros).

The verbs that take a record away differ on purpose, because the storage
does:

| Verb | Storage | What it does | What a reader of an older generation sees |
| --- | --- | --- | --- |
| `delete_<block>(&key)` | the append log (keyed blocks without `keyed_storage`, or placed there with `keyed_storage = log`) | appends a tombstone; the old records stay in the file | the history up to its generation, tombstone included once it reaches it |
| `remove_<block>(&key)` | `keyed_storage: in_place` | frees the record's space for reuse; no tombstone is written | its own snapshot, until it follows past the change |
| `clear_<cell>(key)` | matrix | resets the cell to unwritten in the next generation | the cell as its generation holds it |

`replace_<block>(index, &value)` rewrites one record of the log, and
`put_<block>` / `put_<cell>` store the one current value of a key or cell.

## FormatSpec

`FormatSpec` is the runtime registry and file contract.

| API | Use |
| --- | --- |
| `FormatSpec::new(...)` | manual/derive-first spec construction |
| `FormatSpec::builder()` | builder-style construction; a `with_*` setting has a builder method of the setting's name (`keyed_storage`, `ring_bytes`, `ring_growth_percent`, `anchors`, `device_flush`, `read_limits`, `transaction_limit`, ...), except `log_storage` and `hash_chain`, which are set on the built spec with `with_log_storage` and `with_hash_chain` |
| `with_extension(ext)` | recommended file extension metadata |
| `with_commit_policy(policy)` | append-log commit policy |
| `with_compression_policy(policy)` | global variable-block compression |
| `with_block_compression(descriptors)` | per-variable-block record-explicit compression |
| `with_computed_schema_hash()` | pin computed schema hash into the header contract |
| `with_read_limits(limits)` | set declaration-level resource policy without changing schema identity |
| `with_resource_limits(limits)` | resolve standard/default policy and overlay runtime values |
| `tighten_read_limits(limits)` | component-wise meet; a finite ceiling can never be widened |
| `with_index_policy`, `with_liveness_policy`, `with_integrity_policy`, `with_recovery_policy`, `with_manifest_policy` | the policies a `varlit_format!` declaration sets with `index:`, `liveness:`, `integrity:`, `recovery:` and `manifest:` |
| `with_anchors(AnchorPolicy)` | whether created files carry anchors: `AnchorPolicy::DEFAULT` (a 4 KiB anchor every 4 MiB), `AnchorPolicy::NONE`, or `AnchorPolicy::every(block_log2, small_hole)` (an anchor every `2^block_log2` bytes, 4 KiB long or 256 bytes with `small_hole`); `is_anchored()` and `spacing()` read a policy back, and `validate()` refuses a spacing past 2^40 bytes or one that leaves less log than anchor between anchors (`InvalidFormatSpec`). See [anchors](#anchors-and-seeking-by-sequence) |
| `with_header_slots(slots)` | reserve an [editable header region](#an-editable-region-in-the-header); changes the computed schema hash |
| `with_block_residency(descriptors)` | keep the listed blocks out of the resident index |
| `with_keyed_storage(KeyedStorage)` | store keyed blocks in place ([keyed storage](#keyed-storage)). A block's identity may keep it in the log: `BlockIdentity::with_keyed_placement(KeyedPlacement::Log)` |
| `with_log_storage(LogStorage)`, `log_storage()` | `LogStorage::Auto`, the default, gives a new file a shared log region where the format can hold one (`log_region_by_default()`: log blocks, a computed schema hash, no policy a region refuses, and for a log-only format a record limit the ring fits in) and the append log otherwise; an existing file opens in the form its schema hash names, and a handle's `spec().log_storage()` says which (`Linear` or `Region`, never `Auto`). `LogStorage::Region` declares that the log goes into a shared region published through the ring (`log_storage: region;`). It changes the computed schema hash. The format's log records are written to and read from the region, published through its write-ahead ring by `sync` together with matrix and keyed changes, and their offsets are positions in the region: the ring of its matrix blocks, of its keyed storage without a matrix, or, in a log-only format, a ring of `FormatSpec::MIN_RING_BYTES` (or the declared `ring_bytes`) the region brings, which `keyed_storage()` does not report and the schema hash does not include. With the policies a region does not hold `validate()` refuses it. In a format with keyed storage and no matrix, keyed changes are then published by `sync` alone, never by a round that filled the change budget or the ring ([design](design/log-as-matrix.md#what-step-4-writes-and-reads)). A file whose log is a region is not read by releases before 0.14, publishes its records at `sync` only, and refuses `seek_sequence`, mmap record views, manifests and commit markers, `replace_block`, `replace_rewrite`, in-place replacement (`replace_fixed`, `replace_fixed_in_place_exclusive`), `defragment` and layout inspection ([upgrade notes](api-changes.md#a-new-file-keeps-its-log-in-a-shared-region-by-default)). `LogStorage::Linear` (`log_storage: linear;`) keeps the append log in every new file |
| `own_log_regions()`, `log_region_of(block_id)`, `MAX_OWN_LOG_REGIONS` | how many blocks have a [log region of their own](#a-log-region-of-a-blocks-own) (at most `MAX_OWN_LOG_REGIONS`, 7), and the region a block's records go into: 0 for the shared one, otherwise the block's place among those blocks in declaration order, from 1 |
| `with_ring_bytes(bytes)`, `ring_bytes()` | the one write-ahead ring size of new files: the matrix's, keyed storage's, the ring they share, or the one a log-only format's log region brings (`ring_bytes: N;`). Unset: with matrix blocks, two rewrites of the declared cells within 256 KiB to 16 MiB (at least 2 MiB when keyed storage shares it); keyed storage alone, 2 MiB; a log-only format's region, `MIN_RING_BYTES` (68 KiB). Past `MAX_RING_BYTES` the create fails; past the declared record payload limit `validate()` refuses it; under `MIN_RING_BYTES` it is rounded up. Not part of the schema hash |
| `with_transaction_limit(TransactionLimit)`, `transaction_limit()` | how many bytes one transaction of a `transaction_marker` format may hold before the writer commits it on its own (`max_transaction_bytes: N;` or `inf;`): `TransactionLimit::DEFAULT` (`Bytes(4 MiB)`, `LINKED_COMMIT_BOUND`) unless set, `TransactionLimit::Unbounded` to keep every transaction whole, and at least `TransactionLimit::MIN_BYTES` (4096). `bytes()` reads it back (`None` when unbounded). See [the commit outcome](#transaction-limit-and-commitoutcome). Not part of the schema hash |
| `with_hash_chain(HashChain)`, `hash_chain()`, `block_in_hash_chain(id)` | a [hash chain](#a-hash-chain-over-the-log-records) over the log records (`hash_chain: sha256 \| hmac_sha256 \| custom(N);`), and whether it covers a block's records. Changes the computed schema hash |
| `with_ring_growth_percent(percent)`, `ring_growth_percent()` | the share of the file (0 to 100, default 12) the ring may grow to (`ring_growth: P;`); `validate()` refuses a value above 100 |
| `with_checkpoint_bytes(bytes)`, `checkpoint_bytes()` | about how many ring bytes one automatic checkpoint puts in place (`checkpoint_bytes: N;`), whole publications at a time; unset (`None`), at least half the ring. `validate()` refuses 0. The writer's own setting: not in the file nor the schema hash. See [checkpoints](#checkpoint-pauses) |
| `with_growing_matrix_dimension(..)` | the matrix dimension that grows past its declared extent |
| `with_layout(layout)` | custom physical layout ([physical layout API](#physical-layout-api)) |
| `with_resource_defaults(defaults)` | operational defaults (not wire-format ceilings) |
| `with_matrix_spec(dims, commits, blocks)` | manual matrix registry |
| `with_matrix_aux(aux)` | manual matrix aux registry |
| `with_block_identities(identities)` | attach the per-block `BlockIdentity` table (block id, endian override, keyedness, generated codec fingerprint, keyed placement) hashed by `computed_schema_hash()`; generated `spec()` does this automatically. `block_identity(id)` returns one entry |
| `with_schema_hash(hash)` | pin the schema hash to a literal; `0` disables the open-time comparison |
| `validate()` | check static spec consistency, including duplicate/unregistered block identities |
| `computed_schema_hash()` | deterministic schema fingerprint (algorithm version `FormatSpec::SCHEMA_HASH_ALGORITHM_VERSION`, currently 3) |
| `effective_layout()` | physical layout plan using header/segment/lead-in/raw/footer vocabulary; hidden and unstable since 0.13.0 (the `LayoutPlan*` types follow the implementation) |
| `inspect_layout_file(path)` | validate a native or custom file and return physical layout ranges |
| `schema_debug_dump()` | human-readable schema dump |
| `diagnostics()` | structured static diagnostics |
| `diagnose_file(path)` | structured file diagnostics |
| `self_test(path)` | self-test builder |

Use the generated `Format::spec()` path unless you need derive-first or manual
registry construction.

**Reading a spec.** `FormatSpec`'s fields are private (since 0.13.0),
so its layout can change without a breaking change. Every setting is read
through a getter named after it, and set through the `with_*` methods above
(`with_version(version)` and `with_endian(endian)` set the two that had none):

| Getter | Returns |
| --- | --- |
| `magic()`, `version()`, `endian()`, `schema_hash()`, `extension()` | the identity a file of the format carries |
| `index_policy()`, `commit_policy()`, `integrity_policy()`, `liveness_policy()`, `recovery_policy()`, `manifest_policy()`, `compression_policy()` | the declared policies |
| `blocks()`, `block_identities()`, `block_compression()`, `block_residency()` | the declared blocks and their per-block settings |
| `matrix_dimensions()`, `matrix_commits()`, `matrix_blocks()`, `matrix_aux()`, `growing_matrix()` | the matrix registry |
| `header_slots()`, `keyed_storage()`, `log_storage()`, `hash_chain()`, `transaction_limit()`, `layout()`, `read_limits()`, `device_flush()` | the remaining settings |
| `keyed_block_in_place(id)` | whether keyed block `id` lives in keyed storage: the format declares it and the block's identity does not place the block in the log |

Four settings keep the method they already had instead of a getter of the
field's name: `ring_bytes()` (the declared ring, `None` for the default),
`ring_growth_percent()` (the *effective* share: the declared value, or
`DEFAULT_RING_GROWTH_PERCENT`), `checkpoint_bytes()` (`None` when unset) and
`effective_anchors()`.

`IndexPolicy` is `#[non_exhaustive]` with private fields: build it from its
constants (`ScanOnOpen`, `CheckpointOnFlush`, `BlockOffsetChain`,
`KeyedOffsetChain`, `SegmentOnFlush`) or `IndexPolicy::new(..)` and the
`with_*` setters, and read it with `scan_on_open()`, `checkpoint_on_flush()`,
`block_offset_chain()`, `keyed_offset_chain()`, `segment_on_flush()`,
`open_digest_on_flush()` and `header_tails()`. `KeyedStorage` likewise: build
from `KeyedStorage::IN_PLACE` with `with_free_space_percent`,
`with_change_budget` and `with_batch_order`, read with
`free_space_percent()`, `change_budget()` (the effective budget, 64 MiB when
unset) and `batch_order()` (`KeyedStorage::DEFAULT_BATCH_ORDER`, 16,384,
unless set; at most `KeyedStorage::MAX_BATCH_ORDER`).

The computed schema hash covers wire layout, not just field membership: fields
are hashed in declaration order with their encoding ordinal and a field-count
frame, and each block's endian override, keyedness, and generated codec
fingerprint are folded in through `block_identities`. Reordering same-typed
field declarations, changing a per-block endian, or changing a codec identity
therefore changes the hash, and so does moving a keyed block of a
keyed-storage format to the log (`keyed_storage = log`). Omitting `schema_hash` in a declaration stores 0
and disables the open-time comparison; use `schema_hash: computed` (or pin a
literal derived from `computed_schema_hash()`) whenever schema locking is
wanted.

### A log region of a block's own

In a file whose log is a region, a plain log block can keep its records in a
region of its own instead of the one every other log block shares, so a
read of that block's records frames those records alone:

```rust,ignore
varlit_format! {
    pub format Run {
        magic: b"RUNLOG01"; version: 1; schema_hash: computed;
        keyed_storage: in_place;
        blocks {
            variable Balance(id = 1, key = [account]) { account: u64, note: Vec<u8>, }
            variable Event(id = 2, log_region = own) { step: u64, body: Vec<u8>, }
            variable Audit(id = 3) { step: u64, }
        }
    }
}
```

`log_region = own` (or `"own"`; `shared`, the default, says the opposite)
is a block setting of an inline block and of `#[derive(VarlitBlock)]`
(`#[varlit(log_region = "own")]`). It sets `VarlitBlock::OWN_LOG_REGION`,
which reaches the format through `BlockIdentity::with_own_log_region`; a
manual format sets the identity itself. `FormatSpec::validate` refuses it:

- on more than `FormatSpec::MAX_OWN_LOG_REGIONS` (7) blocks;
- on a keyed block, whose history stays in the shared region, and on a
  matrix block, which has no log records;
- in a format whose log is not a region: `log_storage: linear`, or the
  default where the format cannot hold one (a write-ahead ring,
  `schema_hash: computed` and no policy a region refuses).

Regions are numbered by the order the blocks are declared in:
`FormatSpec::log_region_of(id)` answers 0 for the shared region and 1 to 7
for a block with its own, and `own_log_regions()` how many there are. The
computed schema hash folds the blocks with their own region in that order;
a format without one hashes as before.

What changes for such a file:

- **One `sync` publishes every region.** A reader sees the records of all
  regions up to the same publication, and follows every region.
- **A walk of the whole file returns records in the order they were
  written**, by sequence, whichever region holds them: `index_entries_into`,
  `scan`, `verify_all`, the paged reads and a follow. A per-block read of a
  block with its own region (`blocks`, `decode_blocks_into`,
  `block_entries_into`) reads that region alone.
- **A record offset names its region**: in `AppendInfo`,
  `RecordIndexEntry::record_offset` and the paged cursors, a record of
  region `i` has offset `i << 56 | position`; one of the shared region has
  its position alone, as in a file without own regions. Pass an offset
  back as it was given; it is not a file offset.
- **A hash chain is one chain over every region**, in sequence order; its
  head stays in the shared region's tail entry.
- Refused for such a file: `record_map_from` from an offset other than the
  start (a page cursor resumes a walk of several regions), and
  `verify_chain` from a stored head (it verifies from the start).

`diagnose_file` reports each region (`file.log_region.area`, "own log
region `i` of block `id`") and holds each region's walk to its own tail
entry. See [known limitations](known-limitations.md#shared-log-region) and
the [design](design/log-as-matrix.md#what-step-7-adds-a-log-region-of-a-blocks-own).

### ReadLimit And ReadLimits

`ReadLimit` is `Missing`, `Finite(u64)`, or `TrustedUnbounded`. `ReadLimits`
contains operational policy fields documented in the format declaration guide.
Missing fields are resolved when a handle opens. Ordinary
APIs return `Error::MissingResourceLimit` only for an explicitly unresolved policy and
`Error::TrustedUnboundedRequiresExplicitApi` when a trusted policy is presented
to an ordinary entrypoint. Values above a finite ceiling return
`Error::LimitExceeded` before a claim-sized allocation or read begins.

`ReadLimits::missing()` is a partial-overlay builder base,
`ReadLimits::finite_all(n)` sets every ceiling to `n`, and the const
`with_max_*` builders set individual finite values. `ReadLimits::STANDARD`
places no total ceiling on append-log file length, scan length, record count or
segment count (a format or a caller that declares one has it enforced; see
below); it caps held index memory (`max_index_bytes`) at 1 GiB and limits
one-shot payload decoding and materialization. Compatibility `*_with_limits` methods perform a meet, so
`Finite(64 MiB)` tightened by `Finite(16 MiB)` is `Finite(16 MiB)`.
`*_with_resource_limits` overlays fields and may raise or lower defaults.

### Walking a chain

Two chains are walkable, both `&self`, both lazy — each holds one offset, so a
chain longer than memory is still walkable and the cost is the hops rather than
the file.

| method | follows | refuses without |
| --- | --- | --- |
| `block_chain(block_id)` -> `BlockChain<'_>` | `prev_same_block_offset` | `index: [block_offset_chain]` |
| `keyed_chain(from)` -> `KeyedChain<'_>` | `prev_same_key_offset` | `index: [keyed_offset_chain]` |

Both yield `Result<RecordIndexEntry>`. An entry is read through getters — its
fields are private and the type is `#[non_exhaustive]`, so only the file makes
entries:

| Getter | Returns |
| --- | --- |
| `block_id()`, `block_version()`, `sequence()` | which block the record holds, its encoding version, its append sequence |
| `record_offset()`, `payload_offset()`, `payload_len()`, `footer_offset()` | where the record, its stored payload and its footer (if any) sit; `physical_end()` / `checked_physical_end()` is where it ends |
| `prev_same_block_offset()`, `prev_same_key_offset()` | the block and keyed chain links |
| `is_committed()`, `is_dead()`, `is_compressed()`, `is_chunked()` | state |

`RecordIndexEntry::EMPTY` is the one entry a caller can make: a slot to fill a
page buffer with (`vec![RecordIndexEntry::EMPTY; 256]`) before
`index_entries(&mut page)`. It names no record.

`record_entry_at(record_offset)` frames
one record into its entry without a walk — it is what `read_block_at` builds and
discards, and it is what a caller steering their own walk needs, since the entry
is where the next offset lives.

```rust
let newest = file.key_tail_offsets::<Reading>()?[&sensor];
let (mut scratch, mut reading) = (Vec::new(), Reading::empty());
for step in file.keyed_chain(newest)? {
    let entry = step?;
    if entry.block_id() == Reading::ID {
        file.read_block_at::<Reading>(entry.record_offset(), &mut scratch, &mut reading)?;
        history.push(reading.clone());
    }
}
```

**`keyed_chain` crosses block ids; `block_chain` does not.** That is the one
behavioural difference and the reason they are separate types. A delete writes
its tombstone under `TOMBSTONE_BLOCK_ID`, and that tombstone carries a live keyed
predecessor and becomes the key's new tail, so a keyed walk that refused it would
stop at the first deleted generation and look like an answer. Filter on
`entry.block_id()` yourself.

Merge ops are **not** on this chain. `push_op` appends under `OP_BLOCK_ID` with
`prev_same_key_offset` set to `None` and does not move the key's tail, so
`keyed_chain` never surfaces one — a history reconstructed from the walk alone
omits every op-applied mutation.

If you build the walk by hand from a materialised index instead, take it with
`index_entries_into` — **not** `block_entries_into::<T>`, and not the `entries`
half of `keyed_blocks_into`. Both filter to `T::ID`, which drops exactly the
tombstone and op hops the chain runs through.

Each step is charged against `max_records`, and both chains must strictly
decrease, so a crafted or damaged file cannot make a walk loop.

`ReadLimits::UNTRUSTED` (`ReadLimits::untrusted()`) is the finite companion to
`STANDARD` for input from untrusted sources. Every aggregate dimension that
`STANDARD` leaves effectively unbounded is finite: `max_file_len` 16 GiB,
`max_records` 16,000,000, `max_scan_bytes` 16 GiB and `max_segments` 65,536;
`max_index_bytes` (1 GiB) and `max_keyed_tail_bytes` (256 MiB) match `STANDARD`,
inheriting the
`STANDARD` per-item caps for everything else — including
`max_file_header_extension_len`, which is 64 KiB in both. Use it when a resident open must not let a hostile file choose the reader's
CPU, I/O, or memory; large trusted files should use the scalable APIs or explicit
wider limits instead.

### Matrix metadata

`MatrixMetadataResidency`, `MatrixMetadataVerification` and the `ReadLimits`
fields, setters and accessors for them
(`matrix_metadata_residency`, `matrix_metadata_verification`,
`matrix_generation_cache_bytes`, `matrix_directory_cache_bytes`, their `with_*`
setters, `effective_matrix_metadata_residency()`,
`effective_matrix_metadata_verification()` and
`default_matrix_metadata_cache_bytes()`) were removed in 0.13.0. Tiled matrix
storage never read them. The `max_matrix_*` limits remain. They are checked
when a matrix is created and again whenever one is opened, against what the
file stores: the extents of each dimension and block at create
(`max_matrix_dimension`, `max_matrix_cells`), the slot region and checksum
bytes of a tile record derived from them, and the length of the metadata
record. `max_matrix_bitmap_bytes` is checked against a tile's commit bitmap at
create only; an open accepts a smaller value. A matrix whose growing dimension has grown since is checked by
its extent at create, as its create was; rows added by growth are not counted.
An open also refuses, with `InvalidMatrixLayout`, a file whose stored extents
do not describe a metadata record of the length the file holds.

A tiled reader keeps no commit-bitmap cache. It reads a tile's commit bitmap
with the cells it is reading and checks the bitmap's CRC32 on every read. A
single-cell read asks the kernel for the cell's slot (`posix_fadvise(WILLNEED)`
on Linux and FreeBSD, `F_RDADVISE` on macOS) before it reads the tile header,
so on a cold cache the two pages are fetched together. What a reader keeps is
the offset of each chunk of a growing block once it has read it (64 per block,
allocated at open; an offset never changes once published) and, for its
snapshot, an overlay of the ranges published since the last checkpoint (see
[durability](durability-model.md#what-readers-see)).

No open runs a matrix verification pass.
`verify_matrix_metadata()` on a reader, writer or `VarlitFile` is the
verification pass. It visits every tile that exists in the handle's view,
checks the header of each tile that is there (against its CRC32 and the
place it was read from) and its commit bitmap against its CRC32, and returns
a `MatrixRecoveryReport` with a `Recoverable` `CommitMap` finding per damaged
tile and a `ClearCategory` recommendation per affected category. It reports and
changes nothing. `matrix_recovery_report()` was removed in 0.13.0. See
[recovery](recovery-model.md).

`max_keyed_tail_bytes` (`limits { keyed_tail: ... }`) now bounds the nominal
in-memory batch of each writer's keyed-tail cache. At the boundary the writer
spills entries to its own temporary paged index and continues. Spilling does
not sync or publish the data file and adds no shared cache or writer lock.
Both generated and generic keyed writers use this path. One encoded key plus
fixed tree-page scratch is the minimum work unit; map allocator overhead and
temporary serialization are additional to the nominal charge. The default
working batch is capped at 2 MiB per block even when the declared ceiling is
larger. Scratch I/O failures are returned before append. Temporary files are
removed when their owning handle is dropped.

`key_tail_offsets` explicitly returns an owned `HashMap`; that operation still
refuses a result exceeding its materialization budget. Writer construction
builds the spillable directory directly instead of calling this owned-map API.
Priming each keyed block still walks the input directory (or its block chains
for a directoryless handle). The stream writers (deprecated since 0.14.0)
ingest without the resident input directory or the per-block priming scans.

## Reader And Writer Handles

| Type | Role |
| --- | --- |
| `VarlitReader` | read-only snapshot wrapper |
| `VarlitWriter` | write-capable wrapper |
| `VarlitFile` | lower-level read/write type used by both wrappers |

Native handles may scan records at open; each directory and scan buffer holds
at most 2 MiB, less when `max_index_bytes` leaves less. Excess rows use private
temporary files. An ordinary private directory row is 13 bytes: an offset,
block ID and committed-state byte. Eligible rewritten directories use compressed
private rows within the existing allowance; full entries are reconstructed from
record headers/footers on demand. Fixed row/page workspace
is additional. Open I/O still scales with records when no usable fast metadata
route applies. Reordered sequences use a temporary uniqueness index.

Two other ways to pay for that directory, both of which cost the handle
nothing: hold it yourself (`open_readonly_without_directory`, below), or build
only the part your question needs (`record_map`, below).

**Three policies avoid the open-time scan; two that look as though they might
do not.**

- `IndexPolicy::segment_on_flush` **does** avoid it. Each commit point appends an
  internal *segment* record covering the records that commit point added, chained
  to the previous one through the record footer's `prev_same_block_offset`. Open
  confirms a record footer at the end of the file and walks that chain backwards,
  reading one record per commit point instead of scanning data-record headers.
  The resulting directory uses the same bounded-buffer/spill policy as a scan.
  A chain whose decoded staging exceeds the current buffer falls back to bounded
  record framing. Segment payloads add disk storage proportional to their covered
  record count. **A writing session must end with `flush` or `commit`** — a data record at the end of the file leaves open
  no chain to start from, and it silently scans instead. See [Known Limitations
  §2.1](known-limitations.md#21-varlitfile-scans-the-whole-file-at-open-and-holds-a-record-index)
  for the full table, the other costs, and every fallback.
- `IndexPolicy::open_digest_on_flush` avoids it **completely**, by not building
  an index at all. See [An open that reads no
  record](#an-open-that-reads-no-record) below: `open_readonly_lazy` frames one
  record, the digest, and the caller builds whatever index it needs with
  `record_map`. Its on-disk cost does not grow with the record count;
  `segment_on_flush` is the only one of the three whose does.
- `IndexPolicy::header_tails` avoids it too, from the file header rather than
  from a record: the same three facts, in a fixed region of the header that is
  rewritten in place at the end of every commit point, so nothing appended can
  move it or bury it. On a format declaring it, `open_readonly_lazy` opens
  from it (no fallback to the digest) and reports `LazyOpenSource::HeaderTails`; the handle keeps no directory either,
  and the open frames the commit marker the table names, whatever closes the
  same commit point, and one record per block tail. The region is sized by the
  block count alone — 360 bytes for a two-block format. It requires
  `block_offset_chain` (which it turns on for you), `integrity: crc32` and a
  `transaction_marker` commit policy, and is refused alongside
  `open_digest_on_flush`; it combines with matrix blocks. See [Format
  Author Guide](format-author-guide.md#when-a-later-append-must-not-be-able-to-hide-the-answer).
- `IndexPolicy::CheckpointOnFlush` does **not** seed an open from a checkpoint.
  Every scanning open without the segment chain walks from the header to the
  file length; a checkpoint met on the way is
  validated and its decoded entries are discarded. What the policy bounds is
  writer-side checkpoint bytes (it spaces full checkpoints geometrically), not
  open cost. `docs/spec.md` describes a checkpoint-seeded open as a design
  target; it is not implemented.
- The `scan_on_open` flag is **not** a behaviour switch — it is folded into the
  schema manifest and hash bytes and is consulted nowhere else in `varlit-core`, so
  clearing it does not produce a non-scanning open.

`ReadLimits::STANDARD` leaves `max_records` and `max_scan_bytes` at
`u64::MAX` and caps `max_index_bytes` at 1 GiB, so the default profile bounds
held index memory but not the work of a scan; use `ReadLimits::UNTRUSTED` for
input you did not produce.
`max_file_len` is the longest file a handle opens or writes, counted in bytes
of the append log (the anchors of an anchored file are not counted, so the
file on disk can be slightly longer). Every open, of any handle type, refuses
a longer file with `LimitExceeded { resource: "file length" }`. A writer
refuses the append that would make the file longer, before it writes anything,
so it never leaves a file its own limits refuse to open; the refused call
changes nothing and the writer stays usable. A `follow` that finds the file
grown past the limit returns the same error and leaves the reader on the
snapshot it had. `STANDARD` sets it to `u64::MAX`, which is no limit, and a
format need not declare it; `UNTRUSTED` sets 16 GiB. See
[Known Limitations](known-limitations.md#resource-and-allocation-limits).

`max_records` counts every record of the file, whichever way a handle is
opened: an open that starts from an anchor adds the records the anchor's
summary counts to the ones it frames, and refuses the file as an open that
walked it from the header would.

For bounded-directory workloads, the [stream handles](#scalable-stream-handles)
below are deprecated since 0.14.0; a native handle avoids the directory with
`open_readonly_without_directory`, `record_map` or a lazy open (below), and a
`transaction_marker(..., linked)` format bounds the open. `VarlitReader` is a snapshot as of its own open: records
another handle appends afterwards are not visible until it advances with
`follow()` or is reopened. See
[Known Limitations §2.1](known-limitations.md#21-varlitfile-scans-the-whole-file-at-open-and-holds-a-record-index).

### Following a writer with a native reader

A read-only `VarlitFile` or `VarlitReader` answers, besides `follow()`:

| API | Meaning |
| --- | --- |
| `committed_len() -> u64` | the end of the prefix the handle holds |
| `snapshot_status(&mut self) -> Result<SnapshotStatus>` | `committed_len`, and the records and bytes `follow()` would adopt now |
| `verify_all_with_progress(ScanOptions, observer) -> Result<usize>` | `verify_all` with progress reports and cooperative cancellation (`Error::ScanCancelled`); the [scan control](#scalable-stream-handles) types are shared with the stream readers |
| `Page::resume` | where a paged read continues after a `follow()` (see [Reading a block type page by page](#reading-a-block-type-page-by-page)) |

`snapshot_status` frames the records past the handle's end into the
reader's follow cache and keeps them there, so the `follow()` that comes next
does not read them again; it does not adopt them, and asking twice gives the
same answer. Under a transaction-marker policy it counts only records whose
commit marker is published; under other policies it counts every record whose
frame and checksum verify. On a writer it reports nothing behind. A file that
was emptied and created again at the same path is `Error::FileRecreated`.
`verify_all_with_progress` reports offsets in the append log and, like
`verify_all`, allocates nothing per record.

### Files a handle accepts and how commits reach storage

- **Regular files only.** Every native and stream open and create checks the
  opened handle (not the path) and refuses anything but a regular file — a
  FIFO, socket, device or directory — with an `InvalidInput` I/O error. On Unix
  the open is non-blocking, so a FIFO cannot stall it.
- **Published end.** Under a transaction-marker commit policy a reader adopts
  a commit only once the writer has published it (a `VPUB` header block
  rewritten in place). `commit_durable` and `sync` publish after their barrier
  returns, so a follower never adopts from them a transaction a power loss
  could take away; `commit` and `flush` (with `OnFlush` markers) promise
  visibility without durability and publish at once. In a file whose log is a
  region, records are published by `sync` alone. See [what readers see before the barrier returns](durability-model.md#what-readers-see-before-the-barrier-returns).
- **Single-barrier commit.** `transaction_marker(<mode>, single_barrier)`
  (`TransactionMarkerMode::{OnFlushSingleBarrier, ExplicitSingleBarrier}`,
  `CommitPolicy::single_barrier`) makes `commit_durable` issue one storage
  barrier instead of two; open then verifies the newest transaction before it
  is trusted. It requires `crc32_with_header`. See
  [single-barrier commit](durability-model.md#single-barrier-commit).
- **Linked commit.** `transaction_marker(<mode>, linked)`
  (`TransactionMarkerMode::{OnFlushLinked, ExplicitLinked}`,
  `CommitPolicy::linked`, `LINKED_COMMIT_BOUND`) is the stream format's
  commit for native files: one barrier per durable commit, no record footer,
  and opens bounded by the anchor spacing and 4 MiB whatever the size of
  the file or of a transaction. `commit` and `flush` publish nothing under
  it; readers see durable commits. See
  [linked commit](durability-model.md#linked-commit).
- **Drive cache flush.** `DeviceFlush::Full` (the default) makes every durable
  sync flush the drive's write cache, `F_FULLFSYNC` on Apple platforms;
  `DeviceFlush::Os` stops at the plain `fsync(2)`. Declare `device_flush: os;`
  or call `FormatSpec::with_device_flush`; it is runtime policy, not part of
  the schema hash. `DeviceFlush::differs_on_this_platform()` is `true` only
  in a build for macOS or iOS, the platforms where the two settings behave
  differently. See
  [drive cache flush](durability-model.md#drive-cache-flush-deviceflush).
- **Stream durable boundary** (deprecated stream handles). A stream file carries a `VPUB` block as well,
  although stream formats use no transaction markers: each stream `sync()`
  appends a sync marker, issues one storage barrier and then publishes its
  end. Readers adopt that end plus every later sync whose marker verifies.
  There is no companion file. See
  [scalable I/O](scalable-io.md#durability-and-recovery).

### Appending many records with one write

`push_<block>` makes one positional write per record. A native writer also
appends a batch, staging the records in a buffer the caller owns and writing
each full buffer once:

| Method | Meaning |
| --- | --- |
| `VarlitWriter::push_batch::<T, _>(values, &mut [u8])`, generated `push_<blocks>_in(values, &mut [u8])` | append every value, staging in the given buffer |
| `VarlitWriter::lend_batch_buffer(Vec<u8>) -> Option<Vec<u8>>` | lend the writer a buffer for `push_iter`; returns the one lent before |
| `VarlitWriter::take_batch_buffer() -> Option<Vec<u8>>` | take the lent buffer back: the same allocation |
| `VarlitWriter::push_iter::<T, _>(values, BatchOptions)`, generated `push_<blocks>(values, BatchOptions)` | append every value, staging in the lent buffer |

```rust
let mut buffer = vec![0u8; 4 << 20];
let info = writer.push_frames_in(&frames, &mut buffer).map_err(|e| e.source)?;

writer.lend_batch_buffer(buffer);
writer.push_frames(&frames, BatchOptions::default()).map_err(|e| e.source)?;
let buffer = writer.take_batch_buffer();
```

- **Same file, same writer.** The bytes, sequences, block offset chain,
  anchors and their open summaries, and the writer's state (directory rows,
  block tails, commit accounting, immediate policy) are those the same values
  leave when pushed one by one. Only the number of writes differs.
  `BatchAppendInfo::write_calls` counts them.
- **The buffer is the caller's.** The writer allocates no staging buffer and a
  batch push allocates nothing. A lent buffer is stored as it is: never
  allocated, grown or shrunk by the writer, and returned as the same
  allocation with its length raised to its capacity. A writer that was lent
  nothing holds nothing extra.
- **No size is refused.** A batch longer than the buffer goes through it a
  buffer at a time. A record that does not fit the buffer is written on its
  own, as `push_<block>` writes it. An empty buffer still appends everything,
  one write per record.
- **`BatchOptions`.** `push_<blocks>_in` takes none: the buffer's length is the
  byte bound, and nothing is kept per record that a count would have to bound.
  `push_<blocks>` takes it for the shape it shares with the stream writer:
  one write carries at most `max_bytes` bytes (and never more than the lent
  buffer holds) and at most `max_records` records. Both only split the batch
  into more writes. `BatchOptions::default()` is 16,384 records and 4 MiB;
  `BatchOptions::new(max_records, max_bytes)`, `with_max_records(n)` and
  `with_max_bytes(n)` set them. A zero bound is refused before anything is
  appended: a `BatchAppendError` with `written` empty and `source`
  `Error::InvalidBatchOptions { field }`, on this writer and the stream
  writer alike.
- **No buffer lent.** `push_iter` / `push_<blocks>` appends nothing and
  returns `Error::BatchBufferNotLent`; it does not allocate one. The lent
  buffer is back in the writer after every call, failed or not, and after a
  panic of the iterator unwinds through the call.
- **Immediate.** A record marked immediate, or one the writer's
  `ImmediatePolicy` selects, ends its chunk and is synced before the next
  value is taken, at the same records as with single pushes.
- **Errors.** `BatchAppendError::written` says how many records were appended
  before the error; they are in the file as after that many single pushes. A
  failed write appends none of the records staged with it and leaves the
  writer usable, as a failed single push does; the writer is poisoned only
  if cutting the file back fails or an immediate sync fails. When a value
  fails to encode, the records staged before it are written first. Unlike
  the stream writer, a partly appended batch does not poison the writer.
- **Keyed blocks.** Refused as `push_<block>` refuses them:
  `KeyedChainRequiresKeyedApi` in a `keyed_offset_chain` format (the batch
  keeps no previous-key chain) and `KeyedStorageRequiresPut` in keyed
  storage. The generated wrapper has no batch method for a keyed block of a
  `keyed_offset_chain` format.
- **Generated names.** `push_<blocks>` and `push_<blocks>_in` use the block's
  plural name. A block whose plural equals another block's `push_<block>`
  name, or another block's plural, gets no generated batch method; use
  `push_batch::<T, _>` / `push_iter::<T, _>` on the handle.

### Reads that fill a buffer you own

Every typed read decodes into a value you own. `get`, `cursor().next_into`,
`StreamingBlocks::next_into`, `read_block_at`, `decode_block_into`,
`read_header_block`, `read_matrix_cell` and their generated
wrappers take `out: &mut T` and decode into it, reusing the `Vec`s and `String`s
it already owns. Start from `T::empty()` (`VarlitEmpty`) or any existing value
and keep it across a loop:

```rust
// A stream reader's plural accessor returns a cursor.
let mut cursor = stream_reader.frames_cursor()?;
let mut frame = Frame::empty();
while cursor.next_into(&mut frame)? {
    consume(&frame); // borrow it; the next step decodes over it
}
```

On a native reader, the same loop goes through a `BlockVec`
(`reader.with_directory(&index)?.blocks::<Frame>()?.cursor()`), or page by page
with [`blocks`](#reading-a-block-type-page-by-page).

A `bool` result means present (`true`) or absent / end of walk (`false`, `out`
untouched). After an error `out` is valid but its contents are unspecified. The
in-place decode is charged the same materialization budget as a fresh decode and
refused at the same limit.

The collection reads listed below accept reusable caller-owned buffers.
`out` is cleared and then filled. Reusing sufficient capacity can avoid growing
the outer buffer, but larger results may reserve more space, and decoded values,
metadata entries and internal scratch may allocate separately. These `Vec` and
`HashMap` APIs do not impose a fixed-capacity, no-growth contract.

| allocating | caller-supplied |
| --- | --- |
| `index_entries(&mut [RecordIndexEntry]) -> Page`, `index_entries_from(cursor, ..)` (paged, like [`blocks`](#reading-a-block-type-page-by-page)) | `index_entries_into(&mut Vec<RecordIndexEntry>)` |
| `all_metadata()` | `all_metadata_into(&mut Vec<(String, Vec<u8>)>)` |
| `metadata(key)` | `metadata_into(key, &mut Vec<u8>) -> bool` |
| `with_directory(&dir)?.blocks::<T>()` | `block_entries_into::<T>(&mut Vec<RecordIndexEntry>)` |
| — | `decode_blocks_into::<T>(&mut Vec<T>)` — decodes **every** matching record into a growable output, decoding into the elements it already holds; not a bounded-memory iterator |
| `blocks_migrated::<F, T, M>()` | `blocks_migrated_into::<F, T, M>(&mut Vec<T>)` |
| `keyed_blocks::<T>()` | `keyed_blocks_into::<T>(&mut Vec<RecordIndexEntry>, &mut HashMap<..>)` |
| `materialized_keyed_blocks::<T>()` | `materialized_keyed_blocks_into::<T>(&mut HashMap<..>)` |
| `key_tail_offsets::<T>()` | `key_tail_offsets_into::<T>(&mut HashMap<..>)` |
| `open_readonly(spec, path)` | `open_readonly_with_scratch(spec, path, &mut Vec<RecordIndexEntry>)` |
| `open(spec, path)` | `open_with_scratch(spec, path, &mut Vec<RecordIndexEntry>)` |

`decode_blocks_into` is deliberately **not** named as the twin of
`with_directory(..)?.blocks()`: that returns a lazy collection whose peak is one
payload however many records it covers, and this one materialises all of them.
On the handle itself, `blocks` is the paged read below.

The generated per-block accessors carry the same pair — `<plural>_entries_into`,
`<plural>_decoded_into`, and `<plural>_into` for a keyed block — on both the
inherent and the trait route.

### Reading a block type page by page

`VarlitFile::blocks` and `VarlitReader::blocks` fill one page of a caller-owned
buffer and say where the next page starts:

```rust
pub fn blocks<T: VarlitBlock>(&self, payload: &mut Vec<u8>, out: &mut [T]) -> Result<Page>;
pub fn blocks_from<T: VarlitBlock>(&self, from: PageCursor, payload: &mut Vec<u8>, out: &mut [T]) -> Result<Page>;

pub struct Page { pub filled: usize, pub next: Option<PageCursor>, pub resume: PageCursor }
```

- `out.len()` is the page size. The first `page.filled` elements hold this page,
  decoded in place (keeping what they own); the rest are untouched.
- `payload` is the one read buffer the whole page shares.
- `page.next` is `None` when the walk reached the end of the file. A full page
  can report `Some` and be followed by an empty, final page: the walk does not
  read ahead to find out.
- A `PageCursor` names a record boundary in the append log, so it stays valid
  across appends: a later page simply sees more records.
- `page.resume` is where a read of records published later starts: the end of
  the records this walk saw. To read in pages and then follow, read until
  `next` is `None`, keep that page's `resume`, call `follow()`, and read from
  `resume`; only the records the follow adopted come back.
- Each record's materialization is charged on its own. A record of `T` written
  under another block version is refused, not skipped.
- Every handle answers it, including one opened without a directory.

```rust
let mut payload = Vec::new();
let mut page: Vec<Point> = (0..256).map(|_| Point::empty()).collect();
let mut at = None;
loop {
    let read = match at {
        None => file.blocks::<Point>(&mut payload, &mut page)?,
        Some(cursor) => file.blocks_from::<Point>(cursor, &mut payload, &mut page)?,
    };
    for point in &page[..read.filled] {
        consume(point);
    }
    match read.next {
        Some(cursor) => at = Some(cursor),
        None => break,
    }
}
```

The generated per-block accessors follow the block kind:

| block | generated accessor |
| --- | --- |
| not keyed, resident handle | `<plural>_page(&mut payload, &mut out) -> Result<Page>` and `<plural>_page_from(cursor, &mut payload, &mut out)` |
| keyed, resident handle | `<plural>_by_key() -> Result<KeyedBlockVec<K, T>>` |
| stream reader | `<plural>_cursor() -> Result<StreamingBlocks<T>>` |

A `BlockVec<T>` (`get`, `cursor`) is still available through
`with_directory(&dir)?.blocks::<T>()`; `decode_blocks_into` collects every
record of `T` into a `Vec`.

Reading one record you already hold an entry for, into a buffer you own:

| API | Meaning |
| --- | --- |
| `read_payload_into(&entry, &mut Vec<u8>)` | stored bytes, checked under the selected read policy |
| `read_logical_payload_into(&entry, &mut Vec<u8>)` | decompressed if the record is compressed |
| `decode_block_into::<T>(&entry, &mut scratch, &mut out)` | decode into `out` (reusing what it owns), reading the bytes through `scratch` |

All three are bound to this open handle's snapshot, not to a path. The entry is
yours and is therefore not trusted: an extent past the snapshot is refused.
Checksum mismatches are refused when the selected read policy verifies data CRCs.

### Reading a record or one field a buffer at a time

These read into a `&mut [u8]` of any size and never grow it; a record or field
longer than the buffer is read in pages. They exist on `VarlitFile`,
`VarlitReader` and `VarlitWriter`, take `&self`, and read the handle's snapshot.

| API | Meaning |
| --- | --- |
| `read_record_into(&entry, &mut [u8]) -> RecordPage` | the record's logical payload (decompressed if it is compressed), as much as `out` holds |
| `read_record_from(cursor, &mut [u8]) -> RecordPage` | continue where the page's `RecordCursor` stopped |
| `view_block::<T>(&entry) -> T::View` | where each field of a variable record of `T` sits, read from the field headers alone |
| `read_span_into(&entry, span, &mut [u8]) -> RecordPage` | one field's encoded value; continue with `read_record_from` |
| `decode_field::<F>(&entry, span) -> F` | decode one small field (at most 64 KiB encoded) |

`RecordPage { filled, end, next }` (`#[non_exhaustive]`): `filled` checked
bytes were written to the front of the buffer, `end` is the logical offset the
read stops at (the record's length, or the end of the field), and `next` is the
`RecordCursor` to continue from, `None` once the read reached `end`. A cursor
reports `record_offset()`, `offset()` (the next byte) and `end()`. Only checked
bytes count as filled: a long record is checked 64 KiB at a time, a short one
whole first, and the handle holds at most one chunk of it. The read limits do
not bound these calls; `out` does. On an error the buffer holds nothing to
trust.

`#[derive(VarlitBlock)]` and `varlit_format!` give every variable block `T` a
`VarlitView` implementation whose `View` is a generated `<T>View` struct: one
public `FieldSpan` per field (`Option<FieldSpan>` for a field with a default).
`view_block` refuses a block that is not variable (`InvalidFormatSpec`), an
entry of another block (`UnregisteredBlock`) or another version
(`BlockVersionMismatch`), a duplicated field, and a required field that is
missing (`MissingField`). A field whose wire type is not its type's is
refused with `WireTypeMismatch`.

A `FieldSpan` reports `offset()` and `len()` (the encoded value's place in the
logical payload), `is_empty()` and `wire_type()`. A value of at most 16 bytes
is carried in the span: `inline_bytes()` returns it, and `None` for a longer
one. `data()` narrows a byte, string or sequence field to its raw data past
the 8-byte length prefix (the bytes of a `Vec<u8>`, the UTF-8 of a `String`,
the packed elements of a sequence in the record's byte order), refusing other
wire types and a prefix that disagrees with the span. `decode_field` refuses a
span whose wire type is not `F`'s (`WireTypeMismatch`) and one over 64 KiB
(`LimitExceeded`; read it with `read_span_into`), and charges
`MaterializedBytes`.

```rust,ignore
let view = reader.view_block::<Frame>(&entry)?;
let seq: u64 = reader.decode_field(&entry, view.seq)?;
let pixels = view.pixels.data()?;
let mut buf = [0u8; 64 * 1024];
let mut page = reader.read_span_into(&entry, pixels, &mut buf)?;
loop {
    sink.write_all(&buf[..page.filled])?;
    match page.next {
        Some(cursor) => page = reader.read_record_from(cursor, &mut buf)?,
        None => break,
    }
}
```

### Reads resolved through a directory you supply

`with_directory(&directory)` returns the same reads answered against a directory
of your own instead of the handle's. A directory is anything implementing
`RecordDirectory` — in practice the `Vec<RecordIndexEntry>` that
`index_entries_into` or `open_readonly_with_scratch` filled, or a subslice of
it.

```rust
let mut index = Vec::new();
let file = VarlitFile::open_readonly_with_scratch(spec, path, &mut index)?;
let points = file.with_directory(&index)?.blocks::<Point>()?;
```

The directory read has `metadata(key)` and `metadata_into(key, &mut out)` too,
answered from the metadata records in that directory.

`open_readonly_without_directory(spec, path, &mut index)` opens a handle that
keeps **no** directory — nothing that scales with the file — and hands you the
one the scan produced. The `index` parameter is output, not scratch, and is not
optional: a handle that keeps no directory cannot produce one afterwards.

The reads are not withdrawn in that mode. They are answered through
`with_directory`; calling one on the handle itself returns
`Error::NoResidentDirectory { operation }`, which names the read and the way to
answer it, rather than answering as an empty file would.

### An index you build only as far as the question

`record_map(&mut buffer)` returns a `RecordMap<'_>` over a
`Vec<RecordIndexEntry>` you own. It **reads nothing** when it is created and
walks the record chain forward one record at a time, only when asked.

| Method | Meaning |
| --- | --- |
| `find(predicate)` | walk until a record matches, and stop there |
| `fill_to(k)` | walk until the map holds `k` entries, or the file ends |
| `fill()` | walk to the end — this is `index_entries_into`, spelled as the case it is |
| `advance()` | walk exactly one record |
| `entries()` / `len()` / `is_complete()` / `resume_offset()` | what has been walked |
| `clear()` | empty the buffer and rewind to the start of the file |
| `release()` | empty the buffer and keep the position |

`record_map_from(&mut buffer, offset)` starts the walk at a record offset you
already hold: the start of the append log or a `resume_offset()` from an
earlier map of the same file, so a later question continues where an earlier
one stopped. An offset outside the handle's snapshot is refused, and one that
is not a record boundary fails when the walk frames it.

```rust
let mut buffer = Vec::new();
let mut map = file.record_map(&mut buffer)?;          // no read yet
let hit = map.find(|entry| entry.block_id() == Note::ID)?;
if let Some(entry) = hit {
    let mut note = Note::empty();
    file.decode_block_into(&entry, &mut payload, &mut note)?;
}
let points = file.with_directory(&map)?.blocks::<Point>()?;  // the prefix walked
map.clear();
```

It implements `RecordDirectory`, so a map **is** a directory and every read
`with_directory` serves is answered against the prefix walked so far. It borrows
the *buffer*, not the handle, so reads through the handle stay available while
the map is alive.

A second question resumes where the first stopped, and `find` searches what is
already framed before it reads anything, so asking twice costs the records
between the two answers. For an incremental directory pass, use `fill_to(k)`,
process the entries, then `release()` and repeat. This bounds retained directory
entries by the chosen batch; buffer capacity and fixed scratch add to that
storage. The framing cursor advances without rescanning the released prefix.
Payload reads are separate work.

**What a partial index does not check.** A full open validates sequence
uniqueness across every record in the file; a map validates nothing beyond the
prefix it has read. A duplicate sequence past the stopping point is not detected
until a walk reaches it. A map walked to completion (`fill()`) is the open
scan's index, entry for entry.

### Anchors and seeking by sequence

An anchored file (`FormatSpec::with_anchors`, on by default) reserves a fixed
range every anchor spacing past the start of the append log; records flow
around these ranges, and every record offset the API names is a *logical*
offset that does not count them. Each range holds one `Anchor`, written once
when the log first reaches it. `VarlitFile`, `VarlitReader` and `VarlitWriter`
read them with `&self`:

| API | Meaning |
| --- | --- |
| `anchor_layout() -> Option<AnchorLayout>` | where this file's anchors are; `None` for a file without anchors (its own header decides, not the spec's policy) |
| `anchor(k) -> Result<Option<Anchor>>` | anchor `k` (`k >= 1`): one read at an offset computed from `k`, no index. `None` when the snapshot does not reach it, the file has no anchors or a log region, or the anchor is not intact |
| `seek_sequence(sequence) -> Result<u64>` | a record boundary from which a forward walk (`record_map_from`) reaches the first record whose sequence is at least `sequence`: a binary search over the anchors, `O(log(file / spacing))` reads, no index and no scan. Without anchors, or before the first one, the start of the append log. A damaged anchor inside the snapshot is `InvalidCanonicalEncoding`; a file with a log region is refused with `InvalidFormatSpec` |

An `Anchor` (`#[non_exhaustive]`) describes the record that contains its
logical offset or starts at it, as known when the log reached it: `k`,
`logical` (its logical offset), `record_start` (where that record starts: a
record boundary a `record_map_from` walk can start at), `record_end` (where
the first record wholly after the anchor begins) and `sequence` (that record's
sequence number).

`AnchorLayout` translates between the two kinds of offset. `new(start, block,
hole)` refuses an anchor under 64 bytes or a spacing that leaves less log
than anchor between anchors (`InvalidFormatSpec`); `start()`, `block()` and
`hole()` read it back. `anchor_physical(k)` and `anchor_logical(k)` are the
physical offset of anchor `k` and the logical offset it sits at (`None` for
`k = 0` or on overflow); `anchors_before(end)` counts the anchors at logical
offsets below `end`; `physical(logical)` and `physical_end(logical_end)` map a
log byte and a log end to the file; `logical_len(physical_len)` is the log
length of a file of `physical_len` bytes, a partly written anchor ending the
log where the anchor starts.

### Marking a record dead

Available on `VarlitFile` and `VarlitWriter` when the format declares
`liveness: footer_flags`. See the format-author guide for what the option costs.

| Call | Takes | What it does |
| --- | --- | --- |
| `mark_record_dead(record_offset)` | `&mut self` | Sets the dead flag in the record's footer — four bytes, in place. Not synced here; it rides the next `flush`/`commit`/`sync` |
| `record_is_dead(record_offset)` | `&self` | Frames that record and reads the flag |
| `RecordIndexEntry::is_dead()` | `&self` | The same answer from an entry you already hold, at no extra read |
| `opened_after_crash()` | `&self` | Whether the writer that held this file before this handle died without releasing it. `false` on a read-only handle by construction — answering needs the object lock a reader does not hold |

The mark is **advisory**: the record is still framed, still returned by every
collection, and still on every chain that pointed at it. A defragmenting rewrite
is what acts on it. Refused for an internal record (`ReservedBlockId`) and for a
format without the option or with a hash chain (`InvalidFormatSpec`).

### Reclaiming the space a dead record holds

| Call | Takes | What it does |
| --- | --- | --- |
| `defragment()` | `&mut self` | Rewrites the file without the records marked dead and publishes it by atomic rename. Returns `DefragmentReport { records_dropped, bytes_before, bytes_after }` |

A reader open across it keeps its own generation whole — the old object is
unlinked but alive while a handle holds it — and moves with `is_current()` plus
`reopen_readonly()` (`VarlitFile`) or `reopen()` (`VarlitReader`). The cost of publishing that way is peak disk: both
generations exist at once.

Refused (`InvalidFormatSpec`) without `liveness: footer_flags`, for custom
physical layouts, for matrix storage, for keyed storage, for a file whose log
is a region and for a format with a hash chain; refused
(`NoResidentDirectory`) on a handle that keeps no directory.

<a id="an-open-that-reads-no-record"></a>

### Metadata-only open and explicit scans

`open_readonly_lazy(spec, path)` opens from the **open digest** at the end of
the file: the three facts an open needs that live in no single record — where
the committed file ends, what sequence the next append takes, and where each
block's newest record sits. `IndexPolicy::with_open_digest_on_flush(true)`
writes them at each commit point.

The handle keeps no directory. `scan` and `keyed_blocks` return
`Error::NoResidentDirectory` and are answered through `with_directory(&map)`;
the paged `blocks`/`blocks_from` work on it directly;
`block_chain`, `block_tail_offset`, `read_block_at` and every entry-taking
`_into` read need no directory and work directly — which is what the block tails
are in the digest for.

Lazy open never starts a full scan after a metadata error. It uses the header
tail table when declared, otherwise the trailing digest. The selected source
must be usable; it does not silently switch sources after failure.

| API | On unusable summary metadata |
| --- | --- |
| `VarlitFile::open_readonly_lazy[_with_report]` | Return an error; no scan |
| `VarlitFile::open_lazy[_with_report]`, `VarlitWriter::open_lazy[_with_report]` | Return an error and release the writer lock; no scan or native-tail truncation |
| `VarlitFile::open_readonly_scan` | Explicitly reconstruct read-only state without retaining a directory |
| `VarlitFile::open_scan`, `VarlitWriter::open_scan` | Explicitly use normal scanning-writer recovery, including uncommitted-tail truncation |
| `VarlitFile::open_readonly_lazy_or_scan[_with_report]` | Fall back to a read-only scanning open; preserves the former automatic summary-to-scan behavior |
| `VarlitFile::open_lazy_or_scan[_with_report]`, `VarlitWriter::open_lazy_or_scan[_with_report]` | Fall back to a scanning writer open, including its recovery of the uncommitted tail; refuses `checkpoint_on_flush` and `segment_on_flush` formats with `LazyWriterIndexPolicy` before trying either |

The `_with_report` forms (`open_readonly_lazy_or_scan_with_report`,
`open_lazy_or_scan_with_report` and the strict ones) also return the
`LazyOpenSource` the open used.

`Error::LazyOpenMetadataUnavailable { metadata }` identifies a missing, stale or
structurally invalid selected summary. This intentionally does not claim to
distinguish missing metadata from all possible corruption without scanning.
Specific I/O, allocation, checksum, schema and resource errors are propagated.
`LazyOpenVerificationRequiresScan` means the configured AtOpen payload
verification requires a scanning API. A strict successful report is
`LazyOpenSource::HeaderTails` or `Digest`; only the explicit automatic mode can
report `FullScan`. Scanning can also fail and returns its own error.

The `*_lazy_or_scan` APIs preserve legacy recovery: they try header tails, then
the trailing digest, then a scanning open. Except for the existing missing-limit
and trusted-unbounded authorization refusals, metadata errors can be replaced by
the scan result. Select strict lazy open when the original error must be retained.

```rust,no_run
# fn open(spec: varlit::FormatSpec, path: &std::path::Path) -> varlit::Result<varlit::VarlitFile> {
use varlit::{Error, VarlitFile};
match VarlitFile::open_readonly_lazy(spec, path) {
    Ok(reader) => Ok(reader),
    Err(Error::LazyOpenMetadataUnavailable { .. }) => {
        // Application policy explicitly permits reconstruction here.
        VarlitFile::open_readonly_scan(spec, path)
    }
    Err(error) => Err(error),
}
# }
```

The option requires `block_offset_chain` and composes with both
`segment_on_flush` and `checkpoint_on_flush` for read-only opens — the three
answer different questions. A lazy *writer* open (`open_lazy`,
`VarlitWriter::open_lazy`, and their `_or_scan` forms) refuses a format with
either of those two policies with `Error::LazyWriterIndexPolicy { policy }`. It is off by default and a file written without it is byte-identical
to one written before it existed.

Common `VarlitWriter` APIs:

| API | Meaning |
| --- | --- |
| `push(&block)` | append fixed/variable user block; refuses a keyed block on a `keyed_offset_chain` format |
| `push_keyed(&block)` | append a keyed user block and maintain the keyed offset chain |
| `delete::<T>(&key)` | append keyed tombstone; maintains the keyed offset chain |
| `push_op::<T>(&key, &op)` | append user-defined merge op |
| `write_metadata(key, bytes)` | append internal metadata record |
| `replace(index, &block)` | **the door**: picks one of the three safe routes below from the format spec, and returns the published sequence |
| `replace_block(index, &block)` | sequence-preserving copy-on-write replacement; encoded size may grow or shrink |
| `replace_fixed(index, &block)` | same-size copy-on-write replacement; already-open readers keep their snapshot; refused on `segment_on_flush`, on `open_digest_on_flush` and with `single_barrier` commits |
| `unsafe replace_fixed_in_place_exclusive(index, &block)` | expert-only in-place replacement; same two refusals; caller must exclude readers and writers **and must not change a keyed record's key** |
| `replace_rewrite(index, &block)` | rewrite whole file through temp file |
| `commit()` | write explicit transaction marker without an implied fsync; returns a `CommitOutcome` |
| `commit_durable()` | write an explicit transaction marker with ordered flush/sync barriers; returns a `CommitOutcome` |
| `flush()` | write buffered records/checkpoints/manifests/marker (an `OnFlush` marker); returns a `CommitOutcome`. In a file whose log is a region, and for matrix and keyed changes, it publishes nothing |
| `sync()` | request durable persistence and publish; under `transaction_marker(on_flush)` first commit what was appended since the last commit, as `flush()` does; returns a `CommitOutcome` |
| `close()` | consume the writer: `sync`, mark the file cleanly closed, release the writer lock, and return the first of those steps that fails (also on `VarlitFile`, where a read-only handle does nothing) |

<a id="transaction-limit-and-commitoutcome"></a>

A `CommitOutcome` (`#[non_exhaustive]`, since 0.14.0) says what the call
committed: `Committed(info)` names the
marker of a transaction committed whole, `Split { last, auto_commits }` one
the writer committed in pieces on its own because it reached the format's
`TransactionLimit` (see [transaction limit](durability-model.md#transaction-limit)),
and `NotCommitted` a call that wrote no marker (a `sync` or `flush` under an
explicit commit policy, or a policy without markers). `info()` and
`auto_commits()` read it without a match; `writer.sync()?;` alone ignores it,
and a function that returned the call as its `Result<()>` needs
`.map(|_| ())`.

The limit is the format's `TransactionLimit`: 4 MiB (`TransactionLimit::DEFAULT`)
in every `transaction_marker` format unless it declares `max_transaction_bytes:
N;` (at least `TransactionLimit::MIN_BYTES`, 4096) or `max_transaction_bytes:
inf;` (`TransactionLimit::Unbounded`); the DSL refuses the key without
`commit: transaction_marker(...)`. Before a record that would append to a
transaction already holding the limit, the writer commits the transaction on
its own, durably under `linked`, so a crash leaves at most about the limit for
the next open to cut. A transaction larger than the limit is therefore not all
or nothing; declare `inf` or a larger limit where it must be.

Dropping a writer also releases it, but promises no durability and cannot
report an error; `close` is the way to learn that the last writes reached
storage. A `sync` that failed can be [asked for
again](durability-model.md#after-a-failed-sync). After a failed `close` the
handle is left to its drop, which keeps the file marked for recovery when the
failure poisoned the writer. A generated writer is closed through `into_inner().close()`.

`replace` takes no strategy argument, because which route is legal follows from
the declaration rather than from the caller:

| the format declares | `replace` calls |
| --- | --- |
| a record footer (an offset chain, or a commit marker) | `replace_block` |
| no footer, and `T` is a fixed block | `replace_fixed` |
| no footer, and `T` is variable | `replace_rewrite` |

It never picks the `unsafe` path. Call a named method instead when you want a
particular mechanism and would rather be refused than rerouted — each still
refuses where its format cannot serve it, and those refusals are the reason the
choice is not the caller's to make.

Both in-place routes are refused with `Error::InvalidFormatSpec` on a format
declaring `segment_on_flush` or `open_digest_on_flush`. They restamp a record
that an already written derived record describes, and they rewrite no derived
record — while taking a *fresh* sequence, which leaves a digest's stored
high-water mark below the file's true maximum. A lazy open seeds its writer from
that mark rather than recounting, so the next append would reuse a sequence and
the file would stop opening with
`InvalidCanonicalEncoding("duplicate native record sequence")`.

Neither refusal costs the capability. `open_digest_on_flush` forces
`block_offset_chain` on, so such a format is a record-footer format and `replace`
routes it to `replace_block`, which republishes and rebuilds every derived
record. Only a caller naming an in-place method directly meets the refusal.

`index: header_tails` is the one lazy route that is *not* refused, because its
region has a cold state that claims nothing and a digest record has no
equivalent. An in-place replacement resets the region instead: until the next
commit warms it again, a strict lazy open returns
`LazyOpenMetadataUnavailable`, and `*_lazy_or_scan` scans and reports
`LazyOpenSource::FullScan`.

All four safe replacement entry points select their target by block id and refuse a
stored `block_version` that differs from `T::VERSION` with
`Error::BlockVersionMismatch` (F-01). `replace_rewrite` and
`unsafe replace_fixed_in_place_exclusive` previously did not: they copied the
stored version while substituting the new payload, which is a persistent
type/version disagreement on disk whenever `schema_hash = 0` opts out of
header-level schema locking. The check is no longer a step a path performs — it
is a precondition of resolving the target at all, so a replacement path added
later inherits it. The refusal now also precedes the size, limit, and
generation checks, so a call that is wrong in two ways reports
`BlockVersionMismatch` where `replace_fixed` previously reported
`ReplaceSizeMismatch`.

`unsafe replace_fixed_in_place_exclusive` additionally requires, for a keyed
block on a `keyed_offset_chain` format, that the replacement keep the record's
key. Nothing can check that at a `T: VarlitBlock` signature and there is no new
generation in which the physical chain could be rebuilt, so it is part of the
unsafe contract. What the method does guarantee unconditionally is that the
affected block's resident keyed-tail map is dropped *before* the first byte is
written (F-02), so no stale predecessor can be read afterwards even if the
write fails half-way or the contract is violated.

Keyed appends on a `keyed_offset_chain` format must go through a maintaining
path. The generic `push` / `push_info` (on both `VarlitWriter` and `VarlitFile`)
cannot see `T::Key`, so it would write `prev_same_key_offset = None` and
truncate the chain; it therefore refuses a keyed block on such a format with
`Error::KeyedChainRequiresKeyedApi { block_id }`. The refusal is unconditional —
it fires on the first push, not only where a predecessor exists — so the
contract never depends on call order, and nothing is written. Use `push_keyed` /
`push_keyed_info` instead, which resolve the predecessor from the persisted
keyed tail offsets and rebuild that cache after reopen. `delete` maintains the
chain on its own. Unkeyed blocks and formats without `keyed_offset_chain` are
unaffected, and the generated typed keyed writers already take the maintaining
path. The reverse mistake is refused too: `push_with_prev_key_info` and
`delete_with_prev_key_info` given a previous same-key offset on a format
without `keyed_offset_chain`, which has no footer field to store it in, fail
with `Error::KeyedChainNotDeclared { block_id }` and write nothing.

Writer encoding is limit-bounded end to end: push, metadata, replacement, and
keyed-op entry points encode through a budgeted encoder, so an oversized value
fails with `Error::LimitExceeded { resource: "logical payload length" }` and
buffering stops at the limit instead of materializing the full encoding first.
Generated nested variable fields inherit the parent encoder's remaining budget
(`Encoder::encode_nested_to_vec`), and matrix cell writes bound the encode by
the slot stride while preserving the exact-size `MatrixSizeMismatch` error.
With `checkpoint_on_flush`, the flush-time checkpoint decision is O(1) writer
state, not an index scan, so flush-per-record workloads stay linear.

Common `VarlitReader` APIs:

| API | Meaning |
| --- | --- |
| `blocks::<T>(&mut payload, &mut out) -> Page`, `blocks_from` | one page of typed records by block type ([paged reads](#reading-a-block-type-page-by-page)); `with_directory(&dir)?.blocks::<T>()` for a `BlockVec` |
| `keyed_blocks::<T>()` | latest put by key after tombstones are applied |
| `materialized_keyed_blocks::<T>()` | applies puts, ops, tombstones |
| `metadata(key)`, `metadata_into(key, &mut out)` | latest metadata value; `metadata_into` copies it into `out` and returns `false` when there is none |
| `schema_manifest()` | latest embedded manifest if present |
| `scan()` | physical record event iterator |

### An editable region in the header

Every other way varlit records a fact is append-only, which is exactly wrong for
a fact that changes: a watermark, a processing state, a pointer into an external
system. `HeaderSlots` reserves a **fixed** run of bytes in the file header that
a caller rewrites in place for the life of the file.

```rust
varlit_format! {
    pub struct AppFormat {
        magic: b"MYFORMAT";
        version: 1;
        endian: little;
        schema_hash: computed;
        header_slots {
            capacity: 256;
            integrity: rolling;
            blocks: [Watermark];
        }
        blocks: [Sample, Watermark];
    }
}

let mut file = AppFormat::create("f.varlit")?;
let watermark = Watermark { label: "ingested".into(), at: 42 };
file.write_header_block(&watermark)?;
let mut mark = Watermark::empty();
assert!(file.read_header_block::<Watermark>(&mut mark)?);
assert_eq!(mark, watermark);
```

| method | takes | does |
| --- | --- | --- |
| `read_header_block::<T>(&mut out)` | `&self` | decodes `T` from the cached header into `out`; no I/O, `false` if never written |
| `write_header_block(&block)` | `&mut self` | writes it in place, replacing any earlier value for the same id |
| `remove_header_block::<T>()` | `&mut self` | removes it, freeing its bytes |
| `seal_header_slots()` | `&mut self` | fixes the checksum and refuses every later write |
| `header_slots_capacity()` | `&self` | the declared size; `0` when undeclared |
| `header_slots_used()` / `header_slots_free_bytes()` | `&self` | how much of it the current blocks occupy |
| `header_slots_sealed()` | `&self` | whether the seal is down |

**The size is fixed, and that is the point.** The append log starts after the
region, so a region that could grow would move every record in the file. Writing
into it changes no file length and invalidates no record offset — which is why
this is a reservation rather than an append.

**How large it may be: 64 KiB unless you declare otherwise.** The region shares
the file-header extension budget with every other header block, and that budget
is `ReadLimits::max_file_header_extension_len`, declared as `header_extension`
in a `limits { ... }` block:

```rust
limits {
    // ... the rest of the block ...
    header_extension: 524_288;
}
header_slots {
    capacity: 262_144;
    integrity: rolling;
    blocks: [Watermark];
}
```

A capacity over the budget is refused at create with
`Error::InvalidFormatSpec("header_slots capacity exceeds the file-header
extension limit")`, not silently clamped. The same ceiling bounds the **read**
path, which is what it exists for: the region's on-disk length field is a `u32`,
so without a ceiling a hostile header could name a 4 GiB region and have open
allocate it before a single block is parsed.

Because it is a `ReadLimits` field it is a property of one open and not of the
file — it changes no byte and is not folded into the schema hash. The practical
consequence: **a reader that does not declare the same ceiling refuses a file
whose region is over 64 KiB**, and it refuses it at open. That is the intended
behaviour for a reader hardening itself against untrusted input, and it is a
mistake waiting to happen if two crates declare the same format twice with
different `limits { }` blocks.

**A rewrite replaces rather than appends.** Writing the same block a thousand
times costs what writing it once costs, so a fixed region absorbs an unbounded
number of edits. Two *different* blocks must both fit; a write that would not is
refused with `Error::LimitExceeded` before any byte is written, and the region
is left exactly as it was.

**Choosing the integrity policy** — this is the "exempt from the CRC, or compute
it and freeze it" decision, and all three are declarations, not runtime calls:

| want | declare | costs |
| --- | --- | --- |
| the region editable forever, never verified | `integrity: none` | nothing; a changed byte is a changed value |
| every read verified against a checksum kept current | `integrity: rolling` | one pass over the region per write and per read |
| the value fixed at a point you choose, then immutable | `integrity: sealed` | the same, plus one `seal_header_slots()` call |

Under `sealed`, the checksum is advisory until the seal — the region is still
being edited, so a mismatch says nothing a caller could act on. After the seal,
reads verify with `Error::ChecksumMismatch` and writes fail. Nothing unseals a
region; a caller who could unseal would have gained nothing over `rolling`.
`seal_header_slots()` on any other policy is refused rather than ignored,
because `none` has no checksum to freeze and `rolling` recomputes on every
write.

The checksum is FNV-1a 32, not a crc32, and does not depend on the format's
`integrity` policy.

Undeclared, the region costs nothing: the header bytes and
`computed_schema_hash()` are the ones the format produced before it existed. It
combines with matrix blocks: a matrix's records start after the file header,
wherever it ends (`header_tails_and_header_slots_combine_with_a_matrix`).

### A hash chain over the log records

Experimental, since 0.14.0 (#99). A format that declares `hash_chain` folds
every log record into a running hash whose head the file keeps, so a holder
of an earlier head can show that the log was not changed, cut or reordered
since ([design note](design/log-hash-chain.md)):

```rust,ignore
varlit_format! {
    pub format Audit {
        magic: b"AUDIT001"; version: 1; schema_hash: computed;
        commit: transaction_marker(explicit);
        hash_chain: sha256;              // or hmac_sha256, or custom(200)
        blocks {
            variable Entry(id = 1) { at: u64, text: String, }
            fixed Noise(id = 2, hash_chain = off) { at: u64, }
        }
    }
}

let mut writer = Audit::create_writer(&path)?;
writer.push_entry(&entry)?;
writer.commit_durable()?;
let head = writer.inner().file().chain_head()?;       // keep head.to_bytes() elsewhere

let reader = Audit::open_reader(&path)?;
let report = reader.inner().file().verify_chain(None, head)?;
```

| Declaration | Function | Needs |
| --- | --- | --- |
| `hash_chain: sha256;` (`HashChain::SHA256`) | SHA-256, computed by the handle itself | the `hash-chain` cargo feature |
| `hash_chain: hmac_sha256;` (`HashChain::HMAC_SHA256`) | HMAC-SHA-256 under a 32-byte key the application lends (`HmacSha256Chain::new(&key)`); a rewrite without the key cannot produce verifying heads | the `hash-chain` feature |
| `hash_chain: custom(N);` (`HashChain::custom(N)`, `N` from 128, `CHAIN_FUNCTION_CUSTOM_FIRST`, to 255; ids below are varlit's: `CHAIN_FUNCTION_SHA256` is 1, `CHAIN_FUNCTION_HMAC_SHA256` is 2) | the application's own `ChainHash` (`function_id`, `keyed`, `reset`, `update`, `finish` returning 32 bytes) | no feature |

A build without the `hash-chain` feature refuses a handle of a format that
declares SHA-256 or HMAC-SHA-256 with `Error::HashChainFeatureDisabled`.
Every log block is covered, and so are tombstones, ops and metadata entries;
a block opts out with `hash_chain = off` (`#[varlit(hash_chain = "off")]`,
`VarlitBlock::HASH_CHAIN`, `BlockIdentity::without_hash_chain` /
`in_hash_chain()`). `FormatSpec::validate` refuses a chain without a pinned
schema hash, without a commit point (a `transaction_marker` policy or a log
region), with `header_tails`, and with an unknown function id
(`InvalidFormatSpec`). The declaration, its function and the blocks that opt
out change the computed schema hash, so a build that does not declare the
chain refuses the file.

The calls, all on `VarlitFile` (reach it from a `VarlitReader` with `file()`,
from a `VarlitWriter` with `file()` / `file_mut()`):

| API | Meaning |
| --- | --- |
| `set_chain_hash(Box<dyn ChainHash>)` | lend the hasher for an HMAC or custom chain (for SHA-256 the handle has its own, which this replaces). A writer of such a format refuses to append, and `verify_chain` to run, until it has one (`Error::ChainHashRequired { function }`, also for a hasher of another function id) |
| `chain_head() -> Result<Option<ChainHead>>` | the newest head the file stores as the handle sees it; `None` before the first. Export it after a `sync` or `commit_durable` |
| `verify_chain(from, expect) -> Result<ChainReport>` | recompute the chain with the handle's hasher and check every stored head; `from = None` starts at the beginning of the log, `Some(head)` after a head checked earlier; `expect` is a head held outside the file that the file must hold |
| `verify_chain_with(&mut dyn ChainHash, from, expect)` | the same with a hasher the caller passes, on a `&self` handle |

- **Where the head lives.** In an append-log file, in a link record
  appended just before each commit marker that follows new covered records,
  so `chain_head()` after a `commit()` is as durable as that commit. In a
  file whose log is a region, in the region's tail entry, staged with the
  publication at `sync`, so the published end and the head never disagree.
  With [log regions of a block's own](#a-log-region-of-a-blocks-own) one chain
  covers every region in sequence order and verifies from the start only.
- **`ChainHead`** encodes to 48 bytes (`to_bytes`, `from_bytes`,
  `ChainHead::ENCODED_LEN`) to keep or sign outside the file; `function_id()`,
  `position()` (where the head covers the records below) and `digest()` read
  it.
- **`ChainReport`** (`#[non_exhaustive]`): `links` (stored heads checked),
  `records` (covered records folded), `head` (the newest stored head
  reached), `compared_external_head`, and `pending_records` (on a writer,
  covered records not yet linked; a reader refuses such a record).
- **What a pass shows.** Without `expect` and with an unkeyed function, that
  the records agree with the heads stored beside them: damage and dropped,
  duplicated or reordered records are found, a rewrite that recomputed every
  head is not. With `expect`, also that the file still holds that head.
- **Failures** are `Error::ChainMismatch { kind, link_index, offset }` with a
  `ChainMismatchKind` (`#[non_exhaustive]`): `Head` (a stored head is not the
  one its records give), `Expected` (the held head is not in the file),
  `Truncated` (the file ends before it), `Unlinked` (a published covered
  record with no link after it), `Structure`, `Function`.
- **Refused on a chained format** (`InvalidFormatSpec`): `replace_block`,
  `replace_rewrite`, `replace_fixed`, `replace_fixed_in_place_exclusive`,
  `mark_record_dead`, `defragment`,
  and keyed merge and compaction; the stream constructors refuse it with
  `StreamingUnsupported`.
- **Cost.** The writer folds at the commit point by reading back what it
  appended; settled commits and syncs, and verification, allocate nothing.
  Verification from the start reads every covered record once.

## Scalable Stream Handles

> **Deprecated since 0.14.0.** The stream entry points
> (`VarlitStreamWriter::create`/`open`, `VarlitStreamReader::open` and the
> generated `create_stream_writer`, `open_stream_writer`,
> `open_stream_reader`) warn and are planned for removal in the next release.
> Write with the native handles and a `transaction_marker(..., linked)`
> format, follow with
> [a native reader](#following-a-writer-with-a-native-reader), and convert
> existing files with
> [`convert_from_stream`](#converting-a-stream-file-into-a-native-file).

The default `varlit_format!` expansion generates a stream handle family for
files whose open and append cost must not depend on total file bytes or record
count. It needs no Cargo feature.

| Generated API | Meaning |
| --- | --- |
| `create_stream_writer(path, options)` | create the native file, publish the start of its sync-marker chain, sync it and its parent directory |
| `open_stream_writer(path, options)` | recover and resume: state from the newest anchor's stream summary before the published end, keep every later sync whose marker verifies, cut the rest, sync and publish |
| `open_stream_reader(path, options)` | open at the published end plus every later sync whose marker verifies |
| `clear_stale_writer_lock(path, policy)` | O(1) explicit lock recovery without opening/scanning native data |

Generated `push_<blocks>(iterator, BatchOptions)` methods coalesce native
records into bounded writes and return one compact `BatchAppendInfo` rather
than a per-record vector. The stream writer also exposes `flush()`, `sync()`,
`immediate()` and `set_immediate_policy(policy)`. `VarlitStreamWriter::close()`
(on a generated stream writer, `into_inner().close()`) consumes the writer,
makes everything appended durable and visible with `sync()`, then releases
the writer lock, and returns the first of those steps that fails; dropping
the writer releases it without reporting an error or promising durability.
In a
`keyed_offset_chain` format the stream writer generates no push or delete
method for a keyed block, because it keeps no previous-key chain. Stream
readers expose `events()`, `verify_all()`, lazy typed plural methods for
explicit sequential scans, `follow()`, `follow_events`, `follow_blocks`,
and `snapshot_status()`. They have no lookup by key, and
every stream constructor refuses a format that declares keyed storage, matrix
blocks, `log_storage: region` or a hash chain (`StreamingUnsupported`); use the native handles' [keyed storage](#keyed-storage)
for lookup by key.

Stream readers also expose
`verify_all_with_progress(ScanOptions, observer)`. Scan control uses:

| Type | Meaning |
| --- | --- |
| `ScanCancellationToken` | cloneable cooperative cancellation flag |
| `ScanProgressOptions` | callback cadence by records and/or bytes: `with_every_records(Option<NonZeroU64>)` and `with_every_bytes(Option<NonZeroU64>)` set them, `None` turning that cadence off |
| `ScanOptions` | cadence plus an optional borrowed cancellation token: `ScanOptions::default().with_progress(cadence).with_cancellation(&token)` |
| `ScanProgress` | phase, completed records, scanned bytes, absolute current offset, snapshot length |
| `ScanProgressPhase` | `Started`, `Running`, or final pre-publication `Complete` |

Defaults notify every 16,384 records or 16 MiB. Cancellation returns
`Error::ScanCancelled { progress }`; a verification scan writes nothing.
Progress bookkeeping does not allocate per record.

`snapshot_status()` returns `SnapshotStatus { committed_len, records_behind,
bytes_behind }`: the end of the prefix the reader holds and the confirmed
records and bytes past it, that is, what `follow()` would adopt now. It frames
only the records past the reader's end and changes nothing.

Normal stream open never verifies or scans the native prefix. A reader opens
at the published end and walks only the syncs after it whose end was not yet
published; on a clean file it frames nothing. `open_stream_writer` always
recovers: it frames from the newest anchor before the published end (at most
one anchor spacing, 4 MiB by default), keeps every later sync whose marker
verifies, cuts the unsynced suffix, syncs and publishes the kept end. A
published end beyond the file is `Error::CorruptTail`; a marker that does not
verify followed by a later one is `Error::ChecksumMismatch`. A file with no
published end (written before the `VPUB` block existed) is framed from its
header; a `.vks` file left beside it by an earlier release is ignored.
`sync()`, not `flush()`, makes records durable and visible to readers.

### One Poison Flag Per Writer

A stream writer poisons itself when an append fails and the truncate-or-seek
rollback that should undo it fails too: the file's tail is then in an unknown
state and no further mutation is safe. Every later mutation is refused with
`Error::WriterPoisoned`.

The writer has a single poison flag, and its mutating entry points require a
witness value that only the poison check produces — a caller that skips the
check does not compile. Each published chunk of a batch takes its own fresh
check, so a chunk that poisons the writer stops the chunks after it in the
same call.

Stream create reports durability honestly: `create_stream_writer` returns
`Error::PublishedButParentSyncPending`, naming the stream file, when the file
is complete and synced but the parent-directory sync failed. The file is
usable and a plain `open_stream_writer` resumes it; treat the error as a
durability warning, not as "nothing was created". `verify_all()` is the
whole-file integrity scan.

Typed access requires an immutable identity for the block in `FormatSpec`.
An absent identity returns `Error::InvalidFormatSpec` before codec invocation.

Stream primaries carry a per-create 128-bit nonce as their first record
(reserved block id `CREATION_NONCE_BLOCK_ID`, one record at create and nothing
per append).

Manual `VarlitBlock` implementations must state
`IS_KEYED` explicitly. This is a compile-time chain-safety requirement; macro
generated blocks already provide the exact value.

See [Scalable Stream I/O](scalable-io.md) for declarations, durability
ordering and checked extent types.

`scan()` yields entries whose payload is read through an open handle:
`reader.read_payload_into(&entry, &mut buf)` for the stored bytes and
`reader.read_logical_payload_into(&entry, &mut buf)` for the decompressed
logical bytes. Both read the object the handle opened, within its captured
logical EOF, and check the handle's `record_payload` and `logical_payload`
read limits before allocating; open with `open_readonly_with_limits` or
`open_reader_with_limits` to set stricter ceilings. The path-taking generated
functions `AppFormat::read_payload`, `read_payload_limited`,
`read_logical_payload`, `read_logical_payload_limited` and
`read_logical_payload_with_resource_limits` were removed in 0.13.0.
`checked_physical_end()` is the overflow-reporting extent API; `physical_end()`
remains a saturating compatibility helper.

Append sequence numbers start at `0`, including after reopening an empty file.
After `u64::MAX` is published once, further append operations return
`SequenceExhausted` before mutating the file. A returned append or streamed
layout write error is rolled back to the prior EOF when possible. If rollback
fails, the handle returns `WriteRollbackFailed`, becomes poisoned, and rejects
later mutation, `flush`, and `sync` with `WriterPoisoned`.

Copy-on-write replacement has distinct post-publication failure states.
`PublishedButRebindFailed { sequence, source, parent_sync }` means the new
generation was already atomically published, but the current writer could not
reopen and bind to it. Discard the poisoned writer and reopen the path to
inspect the published state. Do not blindly retry the same logical update:
publication may already have applied it. `parent_sync: Some(_)` adds the second
durability fact for a double fault (F-07): the parent-directory sync for the
published pathname failed too, so the rename is not yet proved durable against
power loss. `None` means only the first two facts. Downstream code that
destructured this variant with `{ sequence, source }` must add `parent_sync` or
`..`. On Windows, `ReplacePublicationIndeterminate` means
`ReplaceFileW` failed with error 1176/1177 and reconciliation could not prove
the outcome: the pathname state is unknown, the replacement temp file is
preserved, and the writer is poisoned. Inspect the pathname and the preserved
temp separately; `classify_replace_publication_error(raw_os_error)` exposes
the underlying classification (1175 = replaced file intact, 1176/1177 =
indeterminate, everything else = pre-publication).

`varlit::Error` is `#[non_exhaustive]`. Downstream exhaustive matches must keep a
wildcard arm so new diagnostics can be added without another enum-shape break.
The same holds for `Endian`, the layout enums (`LayoutPreset`, `SegmentRepeat`,
`LayoutPartKind`, `LayoutBytesSource`, `LayoutFieldType`, `LayoutFieldSource`,
`LayoutAnchor`, `LayoutValue`) and the adapter enums `TaggedValue` and
`ChunkLayout`, as well as `LogStorage`, `TransactionLimit`, `CommitOutcome` and
`ChainMismatchKind`. Output and descriptor structs such as `Page`, `RecordPage`,
`MatrixPage`, `BlockEvent`, `ImmediateEvent`, `MatrixCommitEvent`, `Anchor`,
`Diagnostic` and `LayoutSegmentInfo` are `#[non_exhaustive]` too: read their
fields, and build the ones a caller supplies with `new(..)`
(`BlockResidencyDescriptor::new`, `BlockCompressionDescriptor::new`,
`ReadValidation::new`, `LayoutTailInfo::new`, `LayoutSegmentInfo::new`,
`MatrixCommitEvent::new`, `BlockIdentity::new`).

## Keyed Storage

A format that declares keyed storage keeps one record per key, updated in
place, so the file follows its live data rather than the number of updates.
See [`design/bounded-keyed-storage.md`](design/bounded-keyed-storage.md) and,
for the layout, [`spec.md`](spec.md#keyed-storage-wire-contract).

```rust,ignore
varlit_format! {
    pub format Profiles {
        magic: b"PROFILES";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        keyed_storage: in_place(free_space = 3%); // 1% to 5%; `in_place` alone is 5%
        // optional: in_place(free_space = 3%, change_budget = 16_777_216)
        // optional: ring_bytes: 4_194_304; ring_growth: 25; checkpoint_bytes: 4_194_304;
        blocks {
            variable Profile(id = 1, key = [user]) { user: String, bio: String, }
            fixed Visit(id = 2) { at: u64, }
        }
    }
}

let mut writer = Profiles::create_writer(&path)?;
writer.put_profile(&profile)?;                 // insert or replace, in place
writer.remove_profile(&"ada".to_string())?;    // true when it was there
writer.push_visit(&Visit { at: 1 })?;          // unkeyed blocks still append
writer.sync()?;                                // publishes one generation

let reader = Profiles::open_reader(&path)?;
let mut out = Profile::empty();
if reader.get_profile(&"bob".to_string(), &mut out)? { /* ... */ }
```

- **Generated methods.** For each keyed block of such a format the writer has
  `put_<block>`, `put_<block>_many`, `put_<block>_batch`,
  `replace_<block>_range`, `remove_<block>`, `remove_<block>_many`,
  `get_<block>`, `range_<block>` and `read_<block>_value_parts`, the reader
  `get_<block>`, `range_<block>` and `read_<block>_value_parts`. No
  `push_`, `delete_` or log-record `replace_<block>` methods are generated
  for those blocks. The untyped equivalents are `VarlitFile::put_keyed`,
  `put_keyed_many`, `put_keyed_batch`, `replace_keyed_range`,
  `remove_keyed`, `remove_keyed_many`, `get_keyed`, `range_keyed` and
  `read_keyed_value_parts` (also on `VarlitWriter` and `VarlitReader`).
- **Batches.** There are three ways to hand over many keys, all with the
  result of the single calls made in the batch's order:

  1. `put_keyed_many(&[T])` and `remove_keyed_many(&[T::Key])`, the
     convenience: the batch is the caller's slice, ordered internally a
     chunk of `KeyedStorage::batch_order()` items at a time.
  2. `KeyedStorage::with_batch_order(entries)`, the knob for the first: a
     larger chunk orders more of a large batch, at 16 bytes per entry the
     writer reserves when it opens; 0 keeps the order given.
  3. `KeyedBatch<T>` and `put_keyed_batch`, for large batches: the caller
     owns the batch's memory and the batch is sorted whole, once.

  `put_keyed_many(&[T])` and `remove_keyed_many(&[T::Key])`
  have the result of `put_keyed` or `remove_keyed` on each item in turn: a
  key given twice keeps its later value, and a remove batch returns how
  many records it found. They encode and check every item against the
  format's limits before changing anything, so an item that cannot be
  stored leaves the file as it was. The batch's size sets the next heap
  block, so a large batch takes one block instead of several.

  A batch is applied in key order a chunk at a time: each chunk of
  `KeyedStorage::batch_order()` items (16,384 by default) is sorted by the
  first 12 bytes of its encoded keys (equal prefixes keep the batch's
  order), and the chunks go in the batch's order. The writer keeps 64 tree
  pages; keys handed over in order walk the tree once instead of evicting
  those pages, so a batch in no order costs fewer reads and writes than a
  loop of single calls, and a batch the caller sorts whole costs fewer
  still. The order is sorted in a buffer of 16 bytes per entry the writer
  reserves when it opens (256 KiB by default), and items pass through the
  handle's own buffer: a batch allocates nothing, at any size. Measured
  2026-12-09 on Linux with 1,000,000 keys of 48-byte values and two batches
  of 100,000 puts of random existing keys, three runs:

  | batch | read calls | write calls | time |
  | --- | --- | --- | --- |
  | in the order given (`batch_order` 0, as before) | 380,746 | 203,311 | 3.6 to 10.0 s |
  | ordered by chunks of 16,384 (default) | 153,173 | 75,483 | 2.0 to 2.2 s |
  | sorted whole by the caller | 46,061 | 6,325 | 0.8 s |

  `KeyedStorage::with_batch_order(entries)` sets the chunk (0 to
  1,048,576; 0 applies a batch in the order given and reserves nothing).
  It is not stored in the file. A failure while storing (an I/O error) may
  leave some items of the batch stored and others not, in no particular
  order: each key holds its old record or its new one.

  `KeyedBatch::<T>::new(spec, bytes, entries)` makes a batch from two
  buffers the caller allocates (`Vec::with_capacity`): `bytes` for the
  encoded keys and values, `entries` for one entry per operation
  (`KeyedBatchEntry`, 40 bytes on 64-bit targets). `push(&block)` adds a
  put and `remove(&key)` a remove; each encodes and checks the operation
  against the format's limits at once, and an operation that does not fit
  in the room left is refused with `Error::LimitExceeded` (resource
  `"keyed batch bytes"` or `"keyed batch entries"`), leaving the batch as
  it was: the batch never grows its buffers. `clear()` empties it for
  reuse, `len()`, `is_empty()`, `capacity()` and `bytes_used()` report it, and
  `into_parts()` returns the buffers. `put_keyed_batch(&mut batch)` (and
  the generated `put_<block>_batch`) checks that the batch was made for a
  format with this file's byte order and payload limit, sorts it in its
  entry buffer by the whole encoded key (operations on one key by their
  place in the batch; `sort()` does it ahead of time), and applies the
  last operation on each key in key order. A put after a remove of a key
  puts it; a remove after a put removes it. The tree is searched from its
  root for a leaf once, and every following key that lies between two keys
  of that leaf is stored there without another search, until a key falls
  past the leaf or the tree changes shape (a split, a shift between
  leaves, a merge, a new root). Neither filling nor storing a batch
  allocates. Measured 2026-12-09 on Linux, the same files and batches as
  above, three runs, read and write calls while staging and the time of
  both batches with their syncs (the `KeyedBatch` time includes encoding
  and sorting; the caller-sorted time excludes the caller's sort):

  | keys in the file | batch | read calls | write calls | time |
  | --- | --- | --- | --- | --- |
  | 1,000,000 | `KeyedBatch` | 46,061 | 6,325 | 0.62 to 0.79 s |
  | 1,000,000 | `put_keyed_many`, chunks of 16,384 | 153,173 | 75,483 | 1.93 to 2.12 s |
  | 1,000,000 | `put_keyed_many`, sorted whole by the caller | 46,061 | 6,325 | 0.71 to 0.84 s |
  | 200,000 | `KeyedBatch` | 9,207 | 1,144 | 0.21 to 0.30 s |
  | 200,000 | `put_keyed_many`, chunks of 16,384 | 57,505 | 8,241 | 0.78 to 0.90 s |
  | 200,000 | `put_keyed_many`, sorted whole by the caller | 9,207 | 1,144 | 0.26 to 0.31 s |

  A failure while storing a `KeyedBatch` (an I/O error) may leave some of
  its operations applied and others not: each key holds its old record or
  its new one (none, for a remove).
- **Replacing a key range.** `replace_keyed_range(range, &mut batch)`
  (since 0.14) makes the records of `T` with keys in `range` exactly the
  puts of a `KeyedBatch`: a key the batch puts holds its value, every
  other record of the range is removed, and records outside the range are
  untouched. It returns a `ReplaceReport` with `stored` (the batch's puts),
  `replaced` (of those, keys that held a record) and `removed`.
  - An operation of the batch outside `range`, put or remove, is refused
    with `Error::KeyedBatchOutsideRange` before anything changes.
  - The replace joins the next publication (the next `sync`, or a round the
    change budget ends after the call) and is published whole: no round
    ends during the call, so a reader and a crash see the range's old
    records or its new ones, never a mix. A replace larger than the ring
    streams past it into the file, as a publication on a shared ring does,
    and the pages it frees are reused only after it is published.
  - A failure while replacing (an I/O error) poisons the writer: the part
    done is never published, and reopening the file shows the last
    publication.
  - Cost: each record of the range is read once in key order, the records
    removed are gathered in the handle's keyed read buffer and removed in
    key order, and the puts are stored as `put_keyed_batch` stores them.
    Storing allocates nothing; a key longer than the handle's buffers grows
    them once. Measured on 400,000 keys, replacing a range of 100,000 (25,000
    kept, 25,000 added, 75,000 removed) took 102 to 104 ms, against 110 to
    128 ms for a range read, `remove_keyed_many` and `put_keyed_batch`, and
    left the file 12 % larger, since pages freed are reused only after the
    replace is published.
  See [the design note](design/keyed-range-replace.md).
- **Value size.** A keyed value (the block's fields but its key) is held
  to the logical payload limit and to the record payload limit
  (`max_record_payload_len`), the most a reader reads: `put_keyed`,
  `put_keyed_many` and `KeyedBatch::push` refuse a longer value with `LimitExceeded` before
  anything is written (since 0.13.1). The heap blocks keyed storage grows
  by stay within the record payload limit, so a declared limit never stops
  it growing. A format with keyed storage holds at most 64 keyed block
  types in it: `FormatSpec::validate` refuses more with `InvalidFormatSpec`,
  and `varlit_format!` when the crate compiles.
- **Placement per block.** A keyed block type of such a format declares
  `keyed_storage = log` (inline or on the derive; manually
  `BlockIdentity::with_keyed_placement(KeyedPlacement::Log)`) to keep its
  records in the append log instead: it is then written with `push` /
  `delete` and read like the keyed blocks of a format without keyed
  storage, the generated methods are the log's (`push_<block>`,
  `delete_<block>`, `<blocks>_by_key`), and it takes none of the 64 types.
  The keyed storage calls refuse it with `InvalidFormatSpec`, as `push` and
  `delete` refuse a block in keyed storage with `KeyedStorageRequiresPut`.
  `keyed_storage = in_place` (`KeyedPlacement::InPlace`) restates the
  format's choice; `KeyedPlacement::Format`, the default, follows it.
  `VarlitBlock::KEYED_PLACEMENT` carries a derived block's setting into
  `VarlitBlock::IDENTITY`, `BlockIdentity::keyed_placement()` reads it back,
  and the identity in the format is what a handle follows
  (`FormatSpec::keyed_block_in_place(id)` resolves it against the format).
  `FormatSpec::validate` refuses a placement on a block without a key and
  `in_place` in a format without keyed storage. The free space, change
  budget and ring are the format's, not a block's. A block in the log
  changes the computed schema hash; a format that declares none hashes as
  before. See the
  [format author guide](format-author-guide.md#placement-per-block).
- **Reads.** `get_keyed(key, out)` encodes the key and reads the payload
  into a buffer the handle reserved at open, then decodes into `out`; it
  allocates nothing. The buffer is sized by the declared
  `max_record_payload_len`; without a finite limit the handle reserves
  nothing and the buffer grows to the largest record read. A lookup reads one 4 KiB page per tree level and, for a record over
  1 KiB, its overflow pages. A reader keeps 512 pages (2 MiB, taken when
  it opens) of its generation in memory and reads them from there.
- **Range reads.** `range_keyed(range, out, visit)` visits the
  records whose keys lie in `range` (any `RangeBounds` of the key) in key
  order, decoding each into `out` before `visit(&out)` runs; `visit` returns
  `false` to stop, and the call returns the records visited. Key order is
  the stored bytes' order: the key fields encoded big-endian, so unsigned
  integers and tuples of them are in numeric order (a signed field orders
  negative values after positive ones; a string, by length first). A
  reader's range is one snapshot; `visit` must not read the same handle's
  keyed storage (`Error::KeyedStorageBusy`).
- **Values in parts.** `read_keyed_value_parts(key, offset, buf, visit)`
  reads a record's encoded value from byte `offset` on through the caller's
  `buf`, of any size: each part fills `buf` (the last may be shorter) and is
  passed to `visit` as a `KeyedValuePart` (`value_len`, the whole value's
  length; `offset`, where the part starts; `bytes`, the part, in `buf`).
  `visit` returns `false` to stop. The call returns `Some(value_len)`, or
  `None` when the key has no record. A value up to the record payload limit
  is read with no more of it in memory than `buf` holds, and nothing is
  allocated.

  ```rust,ignore
  let mut buf = [0u8; 64 * 1024];
  let len = reader.read_blob_value_parts(&key, 0, &mut buf, &mut |part| {
      sink.write_all(part.bytes)?;        // part.offset, part.value_len
      Ok(true)                            // false stops after this part
  })?;
  ```

  - *The bytes* are the value keyed storage keeps, as `put_keyed` encoded
    it: the block's fields but its key fields (the key holds those), in the
    block's field encoding and byte order. They are what `get_keyed`
    decodes. A variable block stores each field as its field id and type
    (`u32` each), its length (`u64`) and its bytes; a fixed block stores
    the fields one after another. The call does not decode: the read limits
    on a decoded value's collections do not apply, and a value longer than
    the record payload limit is refused with `LimitExceeded` as `get_keyed`
    refuses it.
  - *No part*: an `offset` at or past the value's end, an empty value or an
    empty `buf` reads nothing and still returns the length, so a call with
    an empty buffer asks for the length alone. A `visit` that returns
    `false` after its first part makes the call a read of one part at an
    offset, left in `buf`.
  - *One call, one value.* A reader reads every part of a call from the
    generation it shows, and a writer cannot change the value while the
    call borrows the handle, so the parts of one call always belong to one
    value. A reader whose generation the writer's ring moves past during
    the call gets `Error::SnapshotExpired`: the parts it was given were
    that generation's, and it follows and reads again from the start. Two
    calls on a reader show the same value unless the reader followed
    between them; `value_len` differing between calls shows a value that
    changed in length, not one rewritten at the same length, so parts that
    must belong together come from one call.
  - *Cost.* The record is found once (one page per tree level). The bytes
    its leaf does not hold are in a chain of 4 KiB pages, each found
    through the one before: the call reads every page from the chain's
    start to the last part taken, once each, checking each as `get_keyed`
    does, and reads no page past the part `visit` stops at. The first part
    of a value of 1 MB thus costs its leaf and one or two pages; its last
    part, or the whole value through a buffer of any size, costs its leaf
    and each of its 247 chain pages once. A reader also reads the ring's
    header once per page it reads from the file, as a range read does.
  - *Damage.* A page whose checksum does not hold, a chain that ends
    early, loops, or holds a page that is not full before its end is an
    error, also when the page lies before `offset`; no part is made of it.
    A walk reads at most as many pages as the value's length has. A trusted
    handle (`ReadValidation::TRUSTED`) checks no checksum, as elsewhere.
  - `visit` must not read the same handle's keyed storage
    (`Error::KeyedStorageBusy`).
- **Visibility.** A writer sees its own puts and removes at once. Readers see
  them once they are published through the file's write-ahead ring: by
  `sync`, as one generation, or earlier by a put or remove that ends a round
  (one that filled the change budget or the ring), which publishes everything
  staged up to and including it. Each publication is atomic; a writer dropped
  without `sync` publishes nothing past the last round it ended. In a file
  whose log is a region (the default for a new file of a format that can
  hold one, see `LogStorage::Auto` in [FormatSpec](#formatspec)), and when
  matrix blocks share the ring,
  no round ends on its own: keyed changes are published by `sync` alone,
  together with the log records and matrix changes written with them.
  A reader keeps its generation until `follow`; one the ring has moved past
  gets `SnapshotExpired` and must `follow`.
- **Space.** Records live in a B-tree of 4 KiB pages, one tree per keyed
  block type: a record keeps its key fields once (in the key) and its other
  fields as the value, whole in its leaf up to 1 KiB, else its first bytes
  there and the rest in overflow pages. A full leaf moves cells to a
  neighbour with room before it splits; pages are kept at least half full
  and a leaf under a quarter full merges with a neighbour when both fit one
page; freed pages are reused once no reader can still show them. Beyond the
  records a file holds the tree's free space, the ring
  (`FormatSpec::with_ring_bytes`, 2 MiB by default) and pages not yet used:
  at most the larger of 1 MiB and an eighth of its pages, or what the last
  batch asked for, up to 16 MiB. These are appended as holes and take disk
  space only once written; none of these grows with the number of updates. After
  deletes, freed pages wait for new keys; the file does not shrink.
- **Change budget.** `KeyedStorage::with_change_budget(bytes)`, or
  `change_budget = B` in `in_place(..)` (1 MiB to 1 TiB, 64 MiB by default) bounds what one round of changes allocates. Past
  it the writer publishes the round by itself: changes before a `sync` may
  become visible, and survive a crash, in rounds of at most the budget. Not
  in a file whose log is a region or whose ring a matrix shares, where a
  large change streams past the ring and `sync` publishes it.
- **Refusals.** In a keyed-storage format, appending a keyed block to the log
  (`push_info`, `push_keyed`, `delete`) fails with
  `Error::KeyedStorageRequiresPut`; keyed calls on a format without keyed
  storage fail with `Error::InvalidFormatSpec`. Operations that read only the
  append log refuse a keyed-storage format: stream constructors
  (`StreamingUnsupported`), `merge_keyed_files`, `compact_keyed_file[s]`,
  `defragment`, `replace_block` and `replace_rewrite` (`InvalidFormatSpec`).
  An equal-size `replace_fixed` of an ordinary block works. A format cannot
  declare both keyed storage and `keyed_offset_chain`. A format may declare
  keyed storage and matrix blocks; they share one write-ahead ring.
- **Stats.** `keyed_storage_stats()` on `VarlitFile`, `VarlitReader`,
  `VarlitWriter` and the generated reader and writer of a keyed-storage format
  returns `KeyedStorageStats`: the generation shown (`generation`), `keys`,
  `live_bytes` (the bytes of the stored records: leaf entries and the items of
  records kept outside the leaves, headers and padding included),
  `heap_bytes` (every keyed page: leaves, index pages, item pages, the freed
  item log and pooled pages), `free_region_bytes` (pooled pages waiting for
  reuse), `leaf_pages` and `index_pages` (the interior pages of the key index),
  the height of the tallest tree (`height`; 1 when the root is a leaf, 0 when
  no key was ever stored), and cumulative counters since the handle opened:
  tree `lookups` (a reader's point lookups; a writer's lookups and the
  descents its puts and deletes make) and the whole tree pages they visited,
  found in memory (`page_hits`: a reader's page cache, a writer's page
  buffers) or read from the file (`page_loads`). Pages visited per lookup is
  `(page_hits + page_loads) / lookups`.

### Storage engine counters

`storage_stats()` on `VarlitFile`, `VarlitReader` and `VarlitWriter` returns
`StorageStats` (`#[non_exhaustive]`, `Default`), cumulative counts of what the
handle's matrix and keyed storage engines did since it opened. They are for
measurement, such as the scaling study in
[benchmarks](benchmarks.md#scaling-study); what each counts may change with
the implementation. Reading them does no I/O, allocates nothing and opens no
engine the handle has not opened (an engine not opened yet counts nothing).
All are zero for a format with neither matrix, keyed storage nor a log
region.

| Field | Counts |
| --- | --- |
| `barriers` | ordering barriers (`sync_data`-class calls) the write-ahead ring paid, one of them for the ring space a writer's open clears |
| `checkpoints` | ring checkpoints: ring contents copied to their places |
| `frames` | ring frames written |
| `in_place_writes` | positional writes checkpoints made |
| `segments` | segments the ring grew by |
| `keyed_splits`, `keyed_shifts`, `keyed_merges` | keyed tree leaf splits, full leaves that moved cells to a neighbour instead, merges of underfull pages |
| `keyed_rounds` | keyed rounds published because the change budget was spent |
| `keyed_checkpoints` | checkpoints the keyed storage ran itself |
| `tile_reads` | tiles a matrix reader located for cell reads |

Writer counters are zero on a reader and `tile_reads` is zero on a writer.
Counts only grow: take the difference across an operation to measure it.

## Collections

| Type | Meaning |
| --- | --- |
| `BlockVec<T>` | lazy typed collection for one block type (from `with_directory(&dir)?.blocks::<T>()`) |
| `BlockVec::len()` | number of visible records |
| `BlockVec::get(index, &mut out) -> bool` | decode one item into `out` |
| `BlockVec::get_into(index, &mut payload, &mut out) -> bool` | the same, through a caller payload buffer |
| `BlockVec::cursor()` | `BlockCursor`; `next_into(&mut out) -> bool` walks the items |
| `KeyedBlockVec<K, T>` | latest visible put per key after tombstones |
| `KeyedBlockVec::get(&key, &mut out) -> bool` | decode latest value for key into `out` |
| `KeyedBlockVec::keys()` | iterate known keys |

`BlockVec` and `KeyedBlockVec` read payload bytes lazily from the captured file
snapshot, even if the pathname is later replaced.

## Blocks And Codecs

| Trait | Implemented by |
| --- | --- |
| `VarlitBlock` | all stored block types |
| `VarlitKeyedBlock` | blocks with a stable key |
| `VarlitMerge` | keyed blocks with user-defined ops |
| `VarlitMatrixBlock` | matrix cell blocks |
| `VarlitEncode` / `VarlitDecode` | field and block payload codecs |
| `VarlitView` | variable blocks: `View` is the generated `<Block>View` of field spans ([field reads](#reading-a-record-or-one-field-a-buffer-at-a-time)) |
| `VarlitMigration<From, To>` | explicit semantic migration |

Most users get these implementations from `varlit_format!` or
`#[derive(VarlitBlock)]`. Implement codecs manually only for domain-specific
value types.

Decoding into a value you already own reuses its storage (vector and string
capacity) where the codec supports it. Every `_into` call accepts exactly what
its returning twin accepts, charges the same materialization budget, and on an
error leaves `out` valid with unspecified contents:

| API | Meaning |
| --- | --- |
| `decode_from_slice(bytes, endian)`, `decode_from_slice_into(bytes, endian, &mut out)` | decode a whole slice under the standard materialization limit; trailing bytes are an error |
| `Decoder::decode_from_slice_limited(bytes, endian, limit)`, `Decoder::decode_from_slice_limited_into(bytes, endian, limit, &mut out)` | the same with an explicit cumulative materialization limit |
| `Decoder::decode_from_slice_accounted(bytes, endian, &mut remaining)`, `Decoder::decode_from_slice_accounted_into(bytes, endian, &mut remaining, &mut out)` | the same, charging a budget the caller carries across calls; `remaining` is left at what is unspent, also after an error |
| `decoder.decode_value::<T>()`, `decoder.decode_value_into(&mut out)` | inside a custom codec: decode one value through this decoder's checked frame, input and budget. A codec that returns with a fresh decoder or breaks the cursor or budget boundary is refused |
| `decoder.decode_nested::<T>(bytes)`, `decoder.decode_nested_into(bytes, &mut out)` | decode a separate byte slice as one complete value, charged to this decoder's remaining budget |
| `VarlitDecode::decode_varlit_into(&mut out, decoder)` | the in-place hook a codec implements. The default decodes a fresh value through `decode_value` and assigns it; codecs owning heap storage override it to reuse that storage |

Canonical booleans are encoded only as `0` or `1`; other bytes are rejected.
Decoded `BTreeMap` and `HashMap` values reject duplicate keys instead of silently
keeping one value. `HashMap` encoding requires `Ord` for deterministic key order
but no longer requires `Clone`.

`VarlitBlock` requires a `const SCHEMA_FINGERPRINT: u64` with no default.
`#[derive(VarlitBlock)]` computes it deterministically (FNV-1a 64 over the
canonical schema: id, version, kind, endian, keyedness, ordered field
name/type identities, and each field's resolved codec `SCHEMA_ID`).

Typed registration validates against the format, not against whichever type
arrived first. When the `FormatSpec` declares an identity for the block id — as
every `varlit_format!`-generated spec does — that immutable
`(endian, keyedness, fingerprint)` triple is the authority, and a `T` that
disagrees is rejected with `Error::BlockSchemaFingerprintMismatch`,
`Error::BlockKeyednessMismatch`, or `Error::EndianMismatch` before anything is
cached or written. Call order therefore cannot decide which wire type a process
accepts.

Endian is compared *after resolution*, not as an opaque tag. Every typed path
resolves a block's byte order as `T::ENDIAN.unwrap_or(spec.endian())`, so the check
compares `registered.unwrap_or(spec.endian())` with `T::ENDIAN.unwrap_or(spec.endian())`.
A declared override that contradicts the format's own declaration is rejected —
that is the silent byte swap this exists to catch — while two declarations that
resolve to the same byte order are accepted, because they genuinely produce
identical bytes.

Every typed block contract is validated directly against the spec's immutable
`&'static` identity table. There is no first-use registration or process-global
cache. Generated formats supply the table automatically. Manual formats attach
it with `.with_block_identities(&[MyBlock::IDENTITY, OtherBlock::IDENTITY])`;
import `VarlitBlock` to use these associated constants. Each is a
`BlockIdentity`, built with `BlockIdentity::new(id, endian, keyed, fingerprint)`
and read with `id()`, `endian()`, `is_keyed()`, `fingerprint()` and
`keyed_placement()` (set with `with_keyed_placement`, see [keyed
storage](#keyed-storage)), `has_own_log_region()` (set with
`with_own_log_region`, see [a log region of a block's
own](#a-log-region-of-a-blocks-own)) and `in_hash_chain()` (cleared with
`without_hash_chain`, see [hash chain](#a-hash-chain-over-the-log-records)). Missing entries return
`Error::InvalidFormatSpec` before the codec runs. Raw record access does not
require a typed identity. A manual implementation mirroring a generated block
must reuse its schema fingerprint.

Keyedness is an invariant, not a free-form flag. A type that implements
`VarlitKeyedBlock` must declare `VarlitBlock::IS_KEYED = true`; every public
keyed generic entry point — keyed collections, stream push/delete, merge and
compact, low-level `VarlitFile`/reader/writer deletes, `keyed_blocks`,
`key_tail_offsets`, and the self-test keyed case — evaluates `KeyedBlockContract::<T>::OK`, turning an
`impl VarlitKeyedBlock` with `IS_KEYED = false` into a post-monomorphization
compile error. At run time a block impl is checked against the format's
declared identity for its id, which rejects a keyedness disagreement
(`Error::BlockKeyednessMismatch`). Manual
implementations must state `IS_KEYED` explicitly (no chain-unsafe default).

### References between storage kinds

A block field can name data elsewhere in the same file, typed by the block it
points at ([design note](design/typed-references.md)):

| Type | Names | Made with | Resolved with |
| --- | --- | --- | --- |
| `RecordRef<T>` | one log record of `T`: its record offset and its sequence | `RecordRef::from_append(&info)` from the `AppendInfo` that `push_info` (or a generated `push_<block>`) returns, or `from_parts(offset, sequence)` | `read_record_ref(&r, &mut scratch, &mut out)` |
| `RecordRange<T>` | the records of `T` from one record to another, both included, in log order | `RecordRange::new(first, last)`, `RecordRange::single(r)` | `read_record_range(&range, from, &mut payload, &mut out) -> Page`, page by page |
| `KeyRef<T>` | a key of keyed block `T` | `KeyRef::new(key)` | `read_key_ref(&r, &mut out)` |
| `MatrixRef<T>` | a region of the cells of matrix block `T` | `MatrixRef::new(region)` | `read_matrix_ref(&r, from, &mut out) -> MatrixPage`, page by page |

The four resolves are on `VarlitFile`, `VarlitReader` and `VarlitWriter`,
and use their buffers as `read_block_at`, `blocks_from`, `get_keyed` and
`read_matrix_region_into` use them. Once those buffers are warm, a record or
key resolve and a range page of a file whose log is one shared region allocate
nothing; a range page in a file with own log regions allocates what
`blocks_from` allocates there.

What a resolve checks, and what it refuses with:

- The target block is in the file's format, or `Error::UnregisteredBlock`.
- A record reference: the record at its offset is one of `T`'s
  (`Error::ReferenceTypeMismatch { expected, found }` otherwise), of `T`'s
  version (`Error::BlockVersionMismatch`), with the reference's sequence and
  inside the handle's snapshot (`Error::DanglingReference { block_id }`
  otherwise, also for a null reference and for an offset where no record
  starts).
- A range: both ends, as a record reference; a page cursor that is not one
  of this range's is refused with `Error::InvalidFollowCursor`.
  `RecordRange::new` refuses ends out of order, in two log regions, or with
  one of them null, with `Error::InvalidReference`; decoding such a range
  from a record fails as malformed input.
- A key reference: `T` is placed in keyed storage (a block kept in the log
  is refused as `get_keyed` refuses it), and the key has a record, or
  `Error::DanglingReference`.
- A matrix reference: as `read_matrix_region_into` checks a region
  (`Error::MatrixKeyOutOfBounds` for an empty region or one outside the
  extents). A matrix reference names a place, so it reads whatever the cells
  hold now.

A record reference survives what keeps the record where it is with its
sequence: appends, `sync`, and `replace_block` (a generated `replace_<block>`).
In an append-log file, `replace_rewrite`, `defragment`, compaction and merge
renumber or move records, and a reference made before them is then refused,
never read as another record. A file whose log is a region refuses those
rewrites, so its references hold for the file's life.

Crash consistency: in a file whose log is a region, the default for a new
file of a format with a ring, a reference and what it names published by the
same `sync` are seen together or not at all, by a reader and after a crash.
In an append-log file the log and the ring publish apart, and a reference a
crash left without its target is refused.

Each reference is a field of wire type `Bytes`; its `SCHEMA_ID` folds the
target block's id and version, so `RecordRef<A>` and `RecordRef<B>` are
different field types, and a block may refer to its own type. A reference
cannot be a matrix field, since it has no width fixed by its wire type.
`VarlitEmpty` gives the null reference (an empty region for `MatrixRef`, the
key's empty value for `KeyRef`); an optional reference is declared
`Option<RecordRef<T>>`.

## Matrix API

Matrix API exists on `VarlitFile`, `VarlitReader`, `VarlitWriter`, and generated
typed wrappers.

**Matrix reads take `&self`.** `read_matrix_cell`, `matrix_cell_payload_into`,
`read_matrix_aux_into`, `matrix_aux_len` and `matrix_cell_status` borrow their handle
by shared reference. Writes and `follow()` still require `&mut self`.
`copy_matrix_cell_bytes_from` also borrows its source handle by shared reference.
A shared borrow does not make the handle safe to share between threads.

Reader handles are `Send + !Sync`: each reading thread owns a reader and its
private caches, and creates its cursors there. Each query reads the reader's
snapshot; `follow(&mut self)` adopts later publications explicitly. A reader
does not hold back the writer: one that falls further behind than the
write-ahead ring holds gets `SnapshotExpired` instead of a mixed answer.

`crates/varlit/tests/matrix_concurrent_reads.rs` checks the shared-borrow entry
points, `Send` handle bounds and correct cell values through independent readers.
The ignored
`independent_reader_scaling_beats_one_thread_on_an_idle_host` is a manual
benchmark, not a CI performance guarantee. Historical shared-handle throughput
figures do not describe the current ownership model.

Matrix files written with the removed `VMAT` layout are refused. `matrix_generation()` returns the number of the published generation
the handle shows; `follow()` returns record bytes, so a matrix-only
publication returns zero from it. A tiled matrix keeps its write-ahead ring in
the primary file; there is no companion file, and `path()` names the file that
holds the matrix. `FormatSpec::with_ring_bytes(bytes)` sets the ring
size of new files; keyed storage in the same format shares it. `compact_matrix()` was removed in 0.13.0: overwrites
do not grow the file, so there is nothing to reclaim. See [durability](durability-model.md#matrix-storage-and-publication).

<a id="checkpoint-pauses"></a>
**Smaller automatic checkpoints.** By default an automatic checkpoint frees at
least half of the ring, or all of it when many small changes fill the writer's
index of what the ring holds. The ring grows with the file, and the pause with
it. `checkpoint_bytes: N;` (`FormatSpec::with_checkpoint_bytes`) stops each one
after about `N` ring bytes, so the same work comes in more, shorter pauses.
Every checkpoint pays two barriers, so a writer that never idles does fewer
publications a second, and more of its publications run a checkpoint: the
slowest step gets faster and the median one slower. `N`
should hold several publications: with less than one, a checkpoint still puts a
whole publication in place, and nearly every publication runs one. 4 MiB is a
place to start ([measurements](benchmarks.md#sim)). Two checkpoints stay whole:
the one `checkpoint()` runs, and the one before a publication too large for the
ring.

**Checkpoints the caller times.** A publication goes into the write-ahead ring;
a checkpoint later copies what the ring holds to its places and empties it.
The writer runs one itself when a publication finds the ring full, inside that
`sync()` or inside the put that filled it, and that step then takes as long as
the publications the ring gathered. `checkpoint()` (on `VarlitFile`,
`VarlitWriter` and the writers `varlit_format!` generates) syncs, then runs one
now, so the caller can put that pause where it costs least, between steps or
while it computes the next one. It pays up to three barriers and costs as much as
what was published since the last checkpoint; the ring empties, so the next
automatic one comes later. A reader whose snapshot is older than the newest
publication keeps answering from pages it already holds, and a read that
needs the file gets `SnapshotExpired` until it calls `follow()`, as after a
checkpoint the writer runs itself. A file with neither matrix blocks, keyed
storage nor a log region has no ring: the call only syncs. A failed checkpoint poisons
the writer, as a failed publication does, and the next writer's open finishes
it. The [sim benchmark](benchmarks.md#sim) measures a call after every step.

When to call it:

- **Steady step times matter** (a simulation step, a frame, a request with a
  deadline): call it after each step's `sync()`, or while computing the next
  step. In the 1 GB `sim` benchmark a call after every step brought the
  slowest steps from 113-134 ms to 47-52 ms and follower lag p99 from
  19-26 ms to 8.5-9.4 ms, without lowering steps a second; the typical step
  rose from about 15 to about 35 ms, because every step pays its own share.
- **Spacing the calls** trades the two: every 2 steps gave a step p99 of
  81-84 ms, every 4 steps 128-159 ms. Calling it less often than the ring
  fills on its own changes nothing.
- **Throughput only, or idle moments are rare:** leave it out. The automatic
  checkpoint does the same work when the ring is full.
- **Before a long pause or a hand-off** (end of a run, before readers open
  the file): one call leaves the ring empty, so the next writer's open and
  the readers have no ring generations to lay over the file.
- **Readers that hold old snapshots** must expect `SnapshotExpired` after it
  and `follow()`; frequent calls expire lagging readers sooner.

Why the writer does not do this itself: the lazy checkpoint, early ring
growth and write-back hint tried for #73 raised publish p99 from 5.3 to
217.5 ms and file growth from 308 to 413 MB, and were reverted
([design note](design/one-publication.md#outcome)).

| API | Meaning |
| --- | --- |
| `create_writer_with_dims(path, dims)` | create matrix file with runtime dimensions |
| `write_matrix_cell::<T>(key, &value)` | encode and write a slot, clearing commit first |
| `commit_matrix_cell::<T>(key)` | mark a written cell visible |
| `write_matrix_run_bytes::<T>(start, payloads)` | write and commit consecutive cells in storage order from encoded payloads (slot stride each); staged a tile row at a time, each tile's bitmap once |
| `put_matrix_run::<T>(start, &values)` | write and commit consecutive cells in storage order from typed values: `write_matrix_run_bytes` with the encoding done for the caller. The run's keys and every value's encoding are checked before any cell is staged; values pass through the handle's buffer a bounded batch at a time. Generated as `put_<block>_run(start, &values)` |
| `put_matrix_cells::<T>(&keys, &values)` | write and commit the cells `keys`, with the result of `put_matrix_cell` on each pair in turn; a repeated key keeps its last value. Every key and value is checked before anything is staged. The cells are then put in tile order a chunk of 4096 keys at a time (chunks in the batch's order): a tile a chunk touches is found and its commit bitmap read once, adjacent cells are staged as one range, and the bitmap is staged once per tile visit instead of once per cell. The order is sorted in a buffer the matrix reserved at open; the call allocates nothing. Measured 2026-12-09 on Linux, a 4096 x 4096 matrix of `u64` cells (64 x 64 tiles), two batches of 100,000 random cells, three runs: in no order 259,815 read and 390,309 write calls, 0.8 to 1.2 s, against 346,601, 548,330 and 1.3 to 1.8 s when the call put the cells in the order given (0.13.0); sorted by tile by the caller 112,561 and 247,172 calls, 0.5 to 0.6 s, against 126,594, 434,150 and 0.7 to 0.8 s. A failure while staging (an I/O error) may leave some cells of the batch staged and others not, in no particular order: each cell holds its old value or its new one |
| `put_matrix_region::<T>(region, &values)` | write and commit every cell of a `MatrixRegion` (rows `row_start..row_end`, columns `col_start..col_end`) from `values` in row-major order, with the result of `put_matrix_cell` on each cell. `values.len()` must equal the region's cell count (`MatrixSizeMismatch` otherwise); the region's bounds and every value's encoding are checked before anything is staged, so a bad region or value changes nothing. The region is put tile by tile: each tile it touches is found and its commit bitmap read once, the region's cells in each tile row are staged as one range (rows of a tile the region covers wide as one range), and the bitmap is staged once per tile instead of once per cell. Values pass through the handle's buffer and slots through the buffer the matrix reserved at open; a region of any size streams through them and through the write-ahead ring, and the call allocates nothing. Measured 2026-12-09 on Linux, release build, a 4096 x 4096 matrix of `u64` cells (64 x 64 tiles), a square region at row 100, column 300, put then synced and closed on a fresh copy of the file, three runs (the same cells by `put_matrix_cells` in row-major order, then by `put_matrix_cell` one at a time, in brackets): on tiles never written, 256 x 256 made 555 write calls in 0.07 to 0.08 s (675, 0.07 to 0.09 s; 131,075, 0.12 to 0.14 s) and 1024 x 1024 made 2,600 in 0.09 to 0.13 s (10,254, 0.15 to 0.18 s; 2,098,391, 0.86 to 0.94 s); on published tiles whose cells were not yet committed, 256 x 256 made 75 in 0.07 to 0.10 s (76, 0.09 to 0.10 s; 104,799, 0.17 to 0.20 s) and 1024 x 1024, larger than the 16 MiB ring, 996,621 in 0.71 to 0.76 s (1,001,928, 0.75 to 0.97 s; 2,094,697, 2.1 to 2.3 s); overwriting committed cells, 256 x 256 made 27 in 0.08 to 0.09 s (27, 0.09 to 0.11 s; 27, 0.09 to 0.11 s) and 1024 x 1024 996,234 in 0.64 to 0.78 s (997,675, 0.69 to 0.72 s; 997,686, 0.86 to 0.92 s). Read calls were 29 to 31 for 256 x 256 and 295 to 319 for 1024 x 1024 whichever call was used. A published tile's slots are staged one range per slot, so a region larger than the ring makes about one write call per cell whichever call is used. A failure while staging (an I/O error) may leave some cells of the region staged and others not, in no particular order: each cell holds its old value or its new one. Generated as `put_<block>_region(region, &values)` |
| `read_matrix_cell::<T>(key, &mut out)` | decode committed cell into `out` or return `MatrixNotCommitted` |
| `read_matrix_run_into::<T>(start, out)` | read consecutive cells into a caller-owned typed slice |
| `read_matrix_run_bytes_into::<T>(start, out)` | read verified encoded cells into a byte slice, length divisible by slot stride |
| `read_matrix_row_into::<T>(first_axis, out)` | read one complete storage row; slice length equals dimension 1 |
| `read_matrix_column_into::<T>(start, out)` | hold dimension 1 fixed and read `out.len()` cells along dimension 0 |
| `read_matrix_column_bytes_into::<T>(start, out)` | same selected cells packed into encoded bytes; length divisible by slot stride |
| `matrix_cell_status::<T>(key)` | committed/not committed status |
| `clear_matrix_cell::<T>(key)` | clear one cell commit bit |
| `clear_matrix_category(category)` | clear a whole commit category |
| `matrix_cell_payload_into::<T>(key, &mut out)` | checked raw payload bytes of a committed cell into `out` (cleared; ends `SLOT_STRIDE` bytes) |
| `write_matrix_aux(name, offset, bytes)` | write aux bytes (reserved in the matrix metadata, not commit-controlled, published through the ring) |
| `read_matrix_aux_into(name, offset, len, &mut out)` | read aux bytes into `out` (cleared; ends `len` bytes) |
| `read_matrix_region_into::<T>(region, out)` / `read_matrix_region_from::<T>(cursor, out)` | read a rectangle row-major into `out`; returns how many cells were filled and a cursor to continue from |
| `read_matrix_region_bytes_into::<T>(region, out)` / `read_matrix_region_bytes_from::<T>(cursor, out)` | the encoded counterparts: `out` receives whole `T::SLOT_STRIDE` payloads and the page's `filled` counts cells. An `out` whose length is not a multiple of the stride is `InvalidMatrixLayout` |
| `read_matrix_cells_into::<T>(keys, out)` | read the cells `keys` names, in any order and with repeats, into `out` in key order; `out.len()` must equal `keys.len()` (`MatrixSizeMismatch`) |
| `read_matrix_cells_bytes_into::<T>(keys, out)` | the encoded counterpart: `out` receives `keys.len()` whole payloads in key order, read as one snapshot; another length is `MatrixSizeMismatch`. `out` and 32 bytes per key are charged to `MaterializedBytes` |
| `matrix_resume_signal(category)` | `Clean` when none or all cells of the category are committed, `Partial` otherwise |
| `verify_matrix_metadata()` | check every existing tile's header and commit bitmap now and report damaged tiles |
| `rebuild_matrix_commit_from_crc::<T>()` | rewrite the block's commit bits: committed exactly where a written slot's CRC32 matches |
| `follow()` | adopt the newest published generation (read-only handles) |
| `write_matrix_cell_durable` | write/commit with ordered durability barrier, publish, then a post-commit hook |

A region read returns a `MatrixPage { filled, next }`: `filled` cells were
written to the front of `out`, and `next` is the `MatrixCursor` to pass to the
`_from` call, `None` once the region is read. A cursor reports `region()` and
`next_key()`, the next cell the continuation reads. `MatrixRegion::new(rows,
cols)`, `MatrixRegion::row(row, cols)` and `MatrixRegion::column(col, rows)`
build a region; `is_empty()` (no rows or no columns), `contains(key)`,
`cells()` (the cell count, `None` past `u64`) and `first()` (the first cell,
row-major) read it.

Matrix run and column reads take `&self` on `VarlitFile`, `VarlitReader` and
`VarlitWriter`. Format-first readers also expose `cell_run_into`,
`cell_run_bytes_into`, `cell_row_into`, `cell_column_into`, and
`cell_column_bytes_into` for a block named `Cell`, including
through the generated read trait.

**Select the contiguous direction in the schema.** `dims = [row, col]` stores
adjacent columns together; a run advances through those columns and then to the
next row. `dims = [col, row]` stores adjacent rows together within each column.
Declare the commit keyspace in the same order. Generated keys retain the named
fields; low-level `MatrixKey::new(first, second)` follows declaration order.
The growing dimension must remain the first axis for every matrix block.
Use `read_matrix_column_into(start, out)` for the opposite axis. It returns
`(start.first + i, start.second)` in declaration order: a logical column with
`dims = [row, col]`, or a logical row with `dims = [col, row]`. Its length is chosen
by the caller, including for growing files. This provides a bulk API over strided
storage; it does not change the physical layout.

For example, with a row-oriented block and 128 columns:

```ignore
let mut row = vec![Cell { value: 0 }; 128];
reader.read_matrix_row_into::<Cell>(42, &mut row)?;
// Several rows, or a partial row followed by later rows, use a run:
let mut cells = vec![Cell { value: 0 }; 4096];
reader.read_matrix_run_into::<Cell>(MatrixKey::new(42, 16), &mut cells)?;
// Hold column 16 fixed and read 256 successive rows starting at row 42:
let mut column = vec![Cell { value: 0 }; 256];
reader.read_matrix_column_into::<Cell>(MatrixKey::new(42, 16), &mut column)?;
```

A column read reads each selected cell the way `read_matrix_cell` does: its
tile's commit bitmap, then its slot. Only selected cells must be committed;
missing cells in the gaps do not cause `MatrixNotCommitted`. Typed column reads
decode in bounded batches. A column crosses tiles, so it reads one bitmap and
one slot per cell; choose schema order for the primary access direction. A
column call does not retain a transposed copy of the matrix.

Typed column reads budget the caller's output, at most 64 KiB of payload scratch
(or one larger cell), cumulative decode allocations, and compression workspace.
Encoded column reads budget output and compression workspace. Metadata scratch
is fixed-size. On an error discard the output, which may already contain a prefix.
Like run reads, column reads take `&self` and stay on the captured generation;
only explicit `follow` advances a reader.

A run crosses row boundaries internally. Within a row it reads each tile's
row segment with one bitmap read and one slot read, rather than calling
`read_matrix_cell` once per cell. A typed batch is at most 1,024 cells and
64 KiB of payload, except that a wider cell requires one slot-sized buffer.
The supplied output is charged to `MaterializedBytes`; typed reads also charge
one payload buffer and cumulative decoder allocations. Fixed metadata scratch
is additional. To process a large matrix under a small budget, reuse a small
output slice across runs. Matrix blocks cannot declare compression.

Every requested cell must be committed. Holes return `MatrixNotCommitted`,
checksum damage is refused, and readers use their existing captured generation.
A failed call may have changed an output prefix: discard that result. Empty
runs validate the registered type and read no cells. Encoded output uses the
file/type endianness, not a cast to native structs. These APIs add no implicit
sync, reader sharing or locks, and do not alter the file format. They read one
matrix block at a time; cross-block joins remain application work over batches.

`rebuild_matrix_commit_from_crc::<T>()` visits every tile of `T`'s block that
exists and rewrites its commit bitmap whole: a cell is committed exactly when
its slot was written and the stored CRC32 matches the payload. A cell written
but never committed, or cleared with `clear_matrix_cell`, keeps its bytes and is
committed by the rebuild. It does not read the old bitmap, so it works on a
damaged one, as `clear_matrix_category` does. `MatrixCommitQuarantined`,
`MatrixFatalCorruption` and `FormatSpec::with_matrix_fatal_forensics()` were
removed in 0.13.0. See
[recovery](recovery-model.md).

The hook of `write_matrix_cell_durable` runs **after** the cell is committed
and its generation published, so it cannot un-commit anything. A hook failure is reported as the
typed published outcome `Error::MatrixCommittedButHookFailed { event, source }`
(the event is boxed so `Error` stays small) rather than a bare error, so a caller can tell "not committed, retry the write"
from "committed, retry only the notification"; the carried `MatrixCommitEvent`
is the one the hook was given. Retrying the whole call after that error repeats
the durable write and re-runs the hook.

A failed publication is typed too. `Error::MatrixPublicationUncertain { event,
source }` means the handle's generation had not advanced when the error came:
the frames may or may not be on disk, and the next writer open decides whether
the cell is committed. `Error::MatrixCommittedButDurabilityUnproven { event,
source }` means the generation had advanced and a later step of `sync()`
failed. Both poison the writer and skip the hook. A barrier callback's own
error is returned unchanged, poisons the writer, and means nothing was
published. See [durability](durability-model.md#ordered-barrier-policy).

The helper reserves its event and error boxes before mutation with `try_box`.
The error box is reserved before the cell is written and the event box before it
is committed; refusal of either returns before the commit bit is set. A later source
error moves into the reserved box, so the existing post-commit variants require
no additional allocation. Successful durable cell writes therefore include two
small allocations. Record/index/replacement paths instead retain inline
`AllocationFailureContext` facts if detailed error storage is refused; do not
repeat an already completed append. See `docs/durability-model.md` under
"Allocator Failure And Published Outcomes" for recovery semantics and scope.

Matrix slot types must have a width fixed by the type itself, because a slot
needs a stride the compiler knows. Scalars and fixed arrays of them qualify.
`PackedBitmap` does **not**: it owns a `Vec<u8>` and encodes a `bit_len` plus a
variable byte string, so it is rejected as a matrix field — it remains a normal
variable-field codec with a stable non-zero `SCHEMA_ID`.

Classification is decided **entirely by the resolved type, never by the source
spelling**. The generated `SLOT_STRIDE` folds each element's
`VarlitEncode::WIRE_TYPE` (not `size_of`), and a wire type with no fixed width
fails const evaluation with `matrix fields must have a width fixed by their
type; this codec does not`. Two consequences, both intended:

- a **type alias** of a supported scalar works. `type Word = u32;` and
  `window: [Word; 4]` are ordinary 4-byte and 16-byte slots, because the alias
  resolves before `WIRE_TYPE` is read;
- a user type merely *named* `u32` or `PackedBitmap` is **not** admitted. It has
  no `VarlitEncode` impl (or one without a fixed width), so it fails at the same
  const check or at the trait bound.

The macro's own syntactic check is deliberately permissive: it rejects only
source shapes that can never denote a fixed-stride type at all — references, raw
pointers, slices, tuples, trait objects, `impl Trait`, function pointers — and
defers everything else to `SLOT_STRIDE`. It is a diagnostic aid, not the
authority.

Lower-level matrix calls take a `MatrixKey`, built with `MatrixKey::new(row, col)`
and read back with `row()` and `col()`: the cell's position along the first and
second declared dimension, the same axes a `MatrixRegion` calls rows and
columns. Generated format-first wrappers expose block-specific key structs such
as `CellKey { scan, ch }` and convert them into the runtime key internally.

**Tiles.** A matrix block's cells are stored, allocated and read back in tiles
of a fixed shape. A block declares it with `tile = [rows, cols]`; otherwise it
gets as many cells as fit 64 KiB with their 4-byte checksums (a power of two,
as close to square as powers of two allow, wider than tall). The shape is part
of the schema hash. `MatrixBlockDescriptor::tile` holds the declared shape
(`[0, 0]` for the default) and `effective_tile()` the shape in effect.
`VarlitMatrixBlock::TILE` is the shape a block type was generated with; a
manual implementation that leaves it out gets the default for its
`SLOT_STRIDE`, and a typed matrix call whose `T::TILE` differs from the
format's effective tile is refused with `InvalidMatrixLayout`.
`FormatSpec::validate` refuses an empty tile, one of more than
`MATRIX_MAX_TILE_CELLS` (2^20) cells, and one whose slots with their
checksums exceed `MATRIX_MAX_TILE_BYTES` (64 MiB), with `InvalidFormatSpec`.

Matrix cell read, write, and mmap access enforce the same typed registration
gate as the append-log APIs before any structural checks: a manual matrix
block that matches a registered block's id, shape, and stride but declares a
different `SCHEMA_FINGERPRINT` or keyedness is rejected with
`BlockSchemaFingerprintMismatch` / `BlockKeyednessMismatch` instead of
decoding foreign cells.

A damaged tile commit bitmap is not quarantined. Reads, writes, commits and
clears of that tile's cells, and the category's `matrix_resume_signal`, fail
with `InvalidMatrixLayout`; cells of other tiles stay readable.
`clear_matrix_category` resets the damaged bitmaps, and
`rebuild_matrix_commit_from_crc::<T>()` can follow in the same writer session
(`damage_in_place_is_reported_and_a_category_clear_recovers`). See
[recovery](recovery-model.md).

An overwrite stages the new slot in the writer; published bytes change only
through the write-ahead ring and its checkpoints, so readers keep their
snapshot until they follow or the ring passes them (`SnapshotExpired`).
An I/O error during a matrix mutation poisons the writer. `sync()` and explicit
Immediate publish the staged changes; `flush()` or dropping the writer does
not. Readers may overlap writes to the same cells, using a separate reader per
thread. See [durability](durability-model.md#matrix-storage-and-publication).

## Physical Layout API

Use this when the file bytes are not the Varlit-native container. The first
supported shape is an optional declared file header followed by an append stream
of declared segments with lead-in fields, caller metadata bytes, contiguous raw
bytes, optional footer fields, and finalized/backpatched offsets.

Physical layout declarations are field groups, not logical `VarlitBlock`
payload structs. `VarlitBlock` remains the native append-log payload unit;
`file_header`, segment `lead_in`, and `footer` describe bytes that sit around
metadata and raw regions.

| API | Meaning |
| --- | --- |
| `preset: varlit_native` | explicit native container preset; also the default |
| `preset: none` | custom layout owns byte zero |
| `preset: custom` | the same as `none` for the layout reader and writer; a distinct schema hash |
| `layout { file_header ... segment ... }` | declare file header, segment lead-in, metadata region, raw region, optional footer |
| `Format::create_layout_writer(path)` | create a generated `FormatLayoutWriter` for format-first layout declarations |
| `Format::create_layout_writer_with_header(path, fields)` | low-level header-field creation path |
| `Format::create_layout_writer_with_typed_header(path, header)` | generated typed header-field creation path when a `file_header` is declared |
| `Format::open_layout_writer(path)` | validate an existing custom-layout file and append more segments through `FormatLayoutWriter` |
| `Format::open_layout_reader(path)` | open a generated `FormatLayoutReader` |
| `Format::inspect_layout_file(path)` | inspect native or custom physical file framing through one result type |
| `Format::inspect_layout_file_report(path)` | inspect complete physical prefix plus terminal tail status without claiming strict open success |
| `FormatLayoutWriter::write_data_segment(...)` | generated segment writer from the declared segment name |
| `FormatLayoutWriter::write_data_segment_streamed(...)` | generated segment writer that streams metadata/raw bytes into the file |
| `FormatLayoutReader::data_segments()` | generated typed segment info collection |
| `FormatLayoutReader::file_header()` | generated typed file-header info when a `file_header` is declared |
| `FormatLayoutReader::read_data_segment_metadata_into(index, &mut out)` | generated metadata reader for the declared segment |
| `FormatLayoutReader::read_data_segment_metadata_range_into(index, offset, len, &mut out)` | generated bounded metadata subrange reader |
| `FormatLayoutReader::read_data_segment_raw_into(index, &mut out)` | generated raw-region reader for the declared segment |
| `FormatLayoutReader::read_data_segment_raw_range_into(index, offset, len, &mut out)` | generated bounded raw-region subrange reader |
| `LayoutWriter::write_segment(SegmentWrite)` | write lead-in, metadata, raw bytes, footer, then backpatch offsets |
| `LayoutWriter::write_segment_streamed(SegmentWriteStream)` | stream metadata and raw bytes while still counting/backpatching offsets |
| `SegmentWrite::fields` | caller values for lead-in fields |
| `SegmentWrite::footer_fields` | caller values for footer fields |
| `SegmentWriteStream::write_metadata` | closure that writes metadata bytes directly to the file |
| `SegmentWriteStream::write_raw` | closure that writes raw-region bytes directly to the file |
| `LayoutReader::file_header_len()` | validated header length before the first segment |
| `LayoutReader::file_header_fields()` | validated declared file-header values |
| `LayoutReader::file_header_field(name)` | read one validated file-header value |
| `LayoutReader::segment_count()` | how many segments the file holds |
| `LayoutReader::segment(index)` | one validated physical segment range, by value |
| `LayoutReader::segments()` | every segment in order, `Iterator<Item = Result<LayoutSegmentInfo>>` |
| `LayoutReader::segments_into(&mut Vec<..>)` | the same into a buffer you own |
| `LayoutSegmentInfo::field(name)` | read validated lead-in values such as ToC mask or version |
| `LayoutSegmentInfo::footer_field(name)` | read validated footer values |
| `LayoutReader::read_metadata_into(index, &mut out)` | read opaque metadata bytes for a segment into `out` (cleared, then exactly the bytes) |
| `LayoutReader::read_metadata_range_into(index, offset, len, &mut out)` | read a checked metadata byte range without loading the whole region |
| `LayoutReader::read_raw_into(index, &mut out)` | read contiguous raw-region bytes for a segment |
| `LayoutReader::read_raw_range_into(index, offset, len, &mut out)` | read a checked raw byte range without loading the whole region |
| `LayoutScanReport` | tolerant scan result with complete segments and optional `LayoutTailInfo` |
| `LayoutTailInfo` | terminal custom-layout scan status for truncated, invalid, or unmatched tails |
| `Format::open_layout_reader_with_limits(path, limits)` | open the typed physical reader with runtime tightening |
| `Format::open_layout_reader_trusted_unbounded(path)` | explicit trusted physical-reader boundary |
| `Format::open_layout_writer_with_limits(path, limits)` | open the typed physical writer with runtime tightening |
| `Format::inspect_layout_file_report_with_limits(path, limits)` | bounded tolerant physical scan |

Layout readers retain the opened object and captured length. Whole/range reads
use positional I/O on that object, so replacing the pathname after open does
not redirect the reader. `LayoutReader::spec()` returns a sanitized ordinary
spec; private trusted authorization is never exported from a handle.

Stream callbacks are prevalidated before the first file mutation. A returned
callback error rolls back the partial segment when possible. A callback panic is
not caught: unwinding leaves the writer poisoned so it cannot be reused.

This path is separate from `create_writer/open_reader`; native append-log APIs
still write the `VARVE1/2/3` (or `VARVF1/2/3`) container. TDMS-style files use `preset: none` so
the first bytes can be `TDSm`.

Example:

```rust
varlit_format! {
    pub format FramedFormat {
        magic: b"FRAM";
        version: 1;
        limits {
            scan_bytes: 1_073_741_824;
            segments: 1_000_000;
            index_bytes: 134_217_728;
            record_payload: 67_108_864;
        }
        schema_hash: computed;
        preset: none;

        layout {
            file_header Header {
                bytes signature = b"VRV!";
                u16 header_version = 1;
            }

            segment DataSegment repeat until_eof {
                lead_in LeadIn {
                    bytes tag = b"SEGM";
                    u32 toc_mask;
                    i64 next_segment_offset =
                        finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset =
                        finalize(target = raw_region_start, relative_to = after_lead_in);
                }
                metadata Metadata;
                raw_region Raw;
                footer Footer {
                    bytes write = b"END!";
                    u64 segment_len =
                        finalize(target = segment_end, relative_to = segment_start);
                }
            }
        }
    }
}
```

The macro also generates a typed physical-layout facade. For the example above,
the generated method names are derived from `DataSegment`:

```rust
let mut writer = FramedFormat::create_layout_writer("data.frame")?;
writer.write_data_segment(FramedFormatDataSegmentLayoutWrite {
    fields: FramedFormatDataSegmentLayoutFields { toc_mask: 0x1108 },
    footer_fields: FramedFormatDataSegmentLayoutFooterFields,
    metadata: b"objects",
    raw: b"raw channel bytes",
})?;
writer.flush()?;

let reader = FramedFormat::open_layout_reader("data.frame")?;
let header = reader.file_header();
assert_eq!(header.header_version()?, 1);
let first = reader.data_segment(0)?.unwrap();
assert_eq!(first.toc_mask()?, 0x1108);
let mut raw_slice = Vec::new();
reader.read_data_segment_raw_range_into(0, 8, 8, &mut raw_slice)?;
```

The generated wrapper still exposes the low-level `write_segment`,
`write_segment_streamed`, `read_metadata_into`, `read_metadata_range_into`,
`read_raw_into`, `read_raw_range_into`, and `segments` methods for adapters that need to bridge
dynamic metadata. Multiple segment descriptors are dispatched by their leading
literal lead-in prefix. A byte tag such as `bytes tag = b"DATA"` is the common
discriminator; immediately following literal numeric fields extend the dispatch
key. Generated segment-specific `index` parameters are per segment kind, while
the low-level range methods continue to use the global physical stream index.

`crates/varlit/examples/tdms_physical/common.rs` is a thin façade over the TDMS
example modules: `common/adapter.rs` contains the physical layout and
reader/writer adapter, `common/example_data.rs` contains fixture/scenario data,
and `common/verify.rs` contains self-verification. The combined
`tdms_physical_adapter` example exposes `write`, `append`, `read`, `read-bytes`,
and `inspect` subcommands, while the older `tdms_physical_writer` and
`tdms_physical_reader` examples are thin wrappers over the same shared
declaration. The adapter-authored file includes mixed TDMS raw channel objects
across three segments, a changed raw-data-index segment, TDMS-style
`same-as-previous` raw index reuse, bool/string/integer/float tagged
properties, and an adapter-owned `.vtidx` sidecar. The npTDMS harness verifies
exact channel values for signed/unsigned integer widths, single/double floats,
single/double floats with unit type ids, booleans, strings, timestamps, and
complex single/double floats. The reverse harness writes the scalar/channel
types that npTDMS can author correctly, parses them with the Varlit-based
adapter, appends a segment with Varlit, then verifies the result with both
npTDMS and the same adapter code. These examples are not a Varlit-provided TDMS
reader/writer feature.

`crates/varlit/examples/bmp_physical.rs` is the non-TDMS external-format smoke
example. `scripts/verify_bmp_with_pillow.py` writes a 24-bit BMP through
Varlit's generated layout writer and verifies it with Pillow, then writes a BMP
with Pillow and verifies the physical header and pixel payload through Varlit's
layout reader. The BMP example builds row-level chunk-index entries so padded
physical rows are represented as logical pixel chunks.

## Adapter Toolkit API

Use this layer when a custom physical layout has format-specific metadata or raw
region semantics. The toolkit is generic: TDMS, BMP, and future external
formats provide their own domain codecs and models.

| API | Meaning |
| --- | --- |
| `BinaryCursor::new(bytes, endian)` | checked endian-aware metadata/raw byte reader |
| `BinaryCursor::with_materialization_limit(bytes, endian, limit)` | cursor with an explicit cumulative ceiling for all owned arrays/strings |
| `Decoder::decode_from_slice_limited(bytes, endian, limit)` | canonical decode with a cumulative nested allocation budget |
| `BinaryWriter::new(endian)` | endian-aware byte builder for external metadata/raw payloads |
| `LengthPrefix` | implemented for `u8`, `u16`, `u32`, and `u64` length-prefixed values |
| `cursor.len_prefixed_bytes::<u32>()` | read a length-prefixed byte slice |
| `writer.len_prefixed_string::<u32>(value)` | write a length-prefixed UTF-8 string |
| `TaggedValueCodec` | user-owned mapping from external type ids to value enums |
| `ChunkIndexBuilder` | validate logical raw chunks against `LayoutSegmentInfo::raw_len` |
| `ChunkIndex::entries_for(key)` | inspect logical chunks for a stream/key |
| `SegmentReducer` | user-owned stateful reducer for segmented metadata |
| `reduce_segments_by_ref::<R, _>(...)` | run a reducer over segment metadata without copying segment info |
| `SidecarPolicy` | derive/check companion sidecar paths and main-file identity |
| `SidecarPolicy::inspect_with_scan_limit(...)` | inspect with an explicit fingerprint I/O ceiling |
| `SidecarPolicy::verify(main, expected)` | the verdict alone, reading only what the policy's flags consult: with `verify_main_fingerprint` off, one `metadata()` at any main-file size; `inspect` fingerprints whenever the sidecar exists, because its report publishes the identity |
| `SidecarPolicy::verify_with_scan_limit(...)` | the same, with an explicit fingerprint I/O ceiling — reached only when `verify_main_fingerprint` is set |
| `SidecarIdentity::from_main_file(...)` | fingerprint the captured extent up to the finite 256 MiB default |
| `SidecarIdentity::from_main_file_with_scan_limit(...)` | fingerprint with a caller-selected scan ceiling |
| `AdapterCheckReport` | compose physical tail status and adapter diagnostics |
| `AdapterTailStatus` | summarize expected end, available tail length, and evidence for damaged tails |
| `AdapterInputFile` | bridge path-backed and temporary byte-backed adapter inputs |
| `AdapterInputFile::from_bytes(ext, bytes)` | create an exclusive temporary input; clones keep it alive until the last drop |

The toolkit deliberately does not define TDMS object paths, scaling, DAQmx,
DataFrame/HDF export, or other domain semantics. It sits above the physical
layout layer and supplies reusable mechanics only — tagged-value codecs, chunk
index builders, segment reducers and adapter self-checks — while the adapter
author supplies the domain meaning as ordinary Rust types. TDMS is one
instantiation of those pieces, not a Varlit feature.

## Mmap And Zero-Copy

Feature-gated APIs:

| Feature | API | Meaning |
| --- | --- | --- |
| `mmap` | `unsafe mmap_payloads()` | mmap append-log payload windows |
| `mmap` | `unsafe mmap_payload_range(records)` | mmap only the records at resident positions `records` (positions relative to the range) |
| `mmap` | `unsafe VarlitFile::mmap_payload_window(entry)` | independently map one stored record payload |
| `mmap` | `unsafe mmap_matrix()` | mmap matrix slot windows |
| `mmap` | `unsafe mmap_matrix_cell::<T>(key)` | independently map one committed cell, patching only its COW pages |
| `mmap` | `MmapMatrix::cell_numeric::<T, N>(key)` | endian-aware numeric scalar read |
| `zero-copy` | `unsafe MmapPayloads::raw_fixed::<T>(index) -> Option<&T>` | raw fixed block view |
| `zero-copy` | `unsafe MmapMatrix::raw_cell::<T>(key)` | raw matrix cell view |
| `zero-copy` | `unsafe MmapPayloads::raw_fixed_or_decode::<T>(index, scratch)` | raw fixed view, or the record decoded where the view is refused for byte order or alignment (`RawView::Decoded`) |
| `zero-copy` | `unsafe MmapMatrix::raw_cell_or_decode::<T>(key)` | raw cell view, or the cell decoded on the same grounds |

Build raw types from `zerocopy::byteorder` numbers (`U32<LE>`, `F64<LE>`, ...;
`varlit::zerocopy` re-exports the crate): they have alignment 1 and state
their byte order, so a view of them is taken at any position and on every
host, and they are stored exactly as the plain number they hold. Declare the
order the fields state (`RAW_ENDIAN = Endian::Little` for `LE` fields).

A raw type of plain integer or float fields declares
`RAW_ENDIAN = Endian::NATIVE`, the byte order of the machine it is compiled
for. Its raw views open where that is the file's order and are refused with
`ZeroCopyEndianMismatch` elsewhere, instead of reading swapped values; and
they need the payload aligned for the type, which records and matrix slots
(packed with their checksums) generally are not. The `_or_decode` forms
return the value in place of a refused view (`RawView::Decoded`, which
`is_fallback()` reports): misaligned bytes are copied as they are
(`size_of::<T>()` bytes, no decoding), bytes in another order are decoded,
converting it. Every other refusal is returned as it is.

`mmap_payload_range(a..b)` maps from record `a`'s header to record `b - 1`'s
end and copies only those entries (a reversed range or one past the resident
records is `MmapRecordRangeOutOfBounds`); read a large file in successive ranges, or
map `seen..record_count()?` after each `follow()`:

```rust
let mut seen = 0;
loop {
    reader.follow()?;
    let now = reader.record_count()?;
    // SAFETY: the caller guarantees no process rewrites these records while mapped.
    let fresh = unsafe { reader.mmap_payload_range(seen..now)? };
    for entry in fresh.index_entries() {
        fresh.decode_block_into(entry, &mut scratch, &mut out)?;
    }
    seen = now;
}
```

For bounded mapping workloads, choose an individual window. `MmapPayloadWindow`
owns that mapping; `as_bytes()` borrows its bytes and `offset()` reports the
payload's logical file offset. The record route validates the supplied entry
against its captured snapshot and exposes stored bytes, including compression.
The matrix route checks cell visibility and optional CRC from the held generation.
Record windows apply the selected read checks before exposing bytes, including
with `IntegrityVerification::OnDemand`. Unset policy preserves the declared CRC
checks. Whole-file mappings verify a record on first access and retain a one-byte
success flag per record when optional checks are selected; `TRUSTED` omits those
flags. Repeated checked reads reuse successful verification for
the immutable mapping's lifetime. Individual windows perform selected checks once
at construction. CRC detects corruption; it does not authenticate a sender.
`MmapLen` bounds that cell's bytes; `MaterializedBytes` bounds intersecting COW
pages, charged at 4096 bytes each. COW patches are copied before the window is
returned, so modified matrix cells do not promise zero-copy construction.

Creating any file-backed mapping is unsafe. For the mapping's entire lifetime,
the caller must prevent mutation, truncation, replacement, and backing-object
invalidation through every handle, thread, and process. The implementation
clones the already-open file handle and validates snapshot extents, but those
checks cannot enforce external immutability. Zero-copy adds unsafe marker-trait
and raw-reference contracts. Normal fixed/matrix reads use owned canonical
decoding.

Once the caller establishes that external immutability boundary, the returned
safe window APIs stay memory-safe through these enforced invariants:

1. The mapping is read-only and is created from a clone of the already-open file
   handle, so a path rename or substitution cannot redirect the mapping.
2. Record, footer, matrix, and slot extents use checked arithmetic and are
   validated against the actual mapped length before exposure.
3. `MmapPayloads` owns a copied snapshot index and rejects any
   `RecordIndexEntry` that is not exactly in that snapshot.
4. Safe accessors perform checked slicing; selected matrix CRCs are verified
   before committed slot bytes are returned.
5. The mmap owner holds the mapping for its full RAII lifetime, and returned
   slices borrow that owner, so Rust prevents them from outliving the mapping.
6. Raw zero-copy access additionally validates registration, block kind,
   version, endian, exact size, and alignment before creating a typed reference.

These invariants describe the intended safety argument under the unsafe API's
preconditions; they are not a machine-checked proof of the mmap implementation.
If a caller cannot control every writer, it must use owned reads such as
`blocks::<T>(&mut payload, &mut out)`, `read_payload_into`, or matrix typed
reads instead of mmap.

## Compression API

| API | Meaning |
| --- | --- |
| `compression: variable_blocks(...)` | macro global variable-block compression |
| `CompressionPolicy::VariableBlocks` | runtime global compression |
| `BlockCompressionDescriptor` | runtime per-block compression override |
| `CompressionHeaderMode::RecordExplicit` | self-describing `VCMP` envelope per record |
| `CompressionHeaderMode::FileExplicit` | file-header compression metadata |
| `CompressionHeaderMode::FormatContract` | no metadata; static spec is contract |
| `ChunkedBytes::from_zstd_chunks` | caller-managed chunked blob helper |
| `ChunkedBytes::decode_to_vec()` | decode with the finite standard logical-payload ceiling |
| `ChunkedBytes::decode_to_vec_limited(limit)` | decode with an explicit caller ceiling |
| `ChunkedBytes::decoded_len()` | declared decoded length, without decoding or content authentication |
| `ChunkedBytes::stream_range(range, buffer, max_window_bytes, visit)` | stream selected decoded bytes through caller scratch; see [range streaming](chunk-streaming.md) |
| `ChunkedBytes::decode_into(writer, limit)` | write the whole payload one verified chunk at a time; see [verified decoding](chunk-streaming.md#writing-the-whole-payload-verified-chunk-by-chunk) |

Compression requires the `compression-zstd` feature when records are actually
compressed or decompressed. `ChunkedBytes` creates and verifies a CRC per chunk;
that needs no feature.

Whole-output decoding checks frame/chunk hints against complete encoded-block
output bounds before reserving output. The decoded-output limit is separate from
encoded input, native decoder workspace and caller-retained data. Range streaming
never grows its caller scratch, but zstd still owns its context/history workspace;
it is not an API for supplying all decoder storage externally. See
[range selection and retry](chunk-streaming.md).

## Update, Merge, Compact

| API | Meaning |
| --- | --- |
| `push_op::<T>(&key, &op)` | append user-defined operation |
| `delete::<T>(&key)` | append tombstone |
| `merge_keyed_files::<T, P>(spec, base, deltas, output)` | materialize ordered shards |
| `compact_keyed_file::<T, P>(spec, input, output)` | compact one file's final keyed state |
| `compact_keyed_files::<T, P>(spec, base, deltas, output)` | compact base plus deltas directly |
| `estimate_keyed_merge::<T, P>(spec, base, deltas)` | pre-flight `KeyedMergeEstimate`, decodes no values |
| `merge_keyed_files_with_key_limit::<T, P>(spec, base, deltas, output, max_distinct_keys)` | merge, refused typed at the key ceiling |
| `compact_keyed_files_with_key_limit::<T, P>(spec, base, deltas, output, max_distinct_keys)` | base+delta compact with the same ceiling |
| `compact_keyed_file_with_key_limit::<T, P>(spec, input, output, max_distinct_keys)` | single-input compact with the same ceiling |

Conflict order is shard order, then local sequence, then record ordinal. Later
delta shards win.

### Merge working storage

Merge and compact retain bounded index buffers and one operation's decoded
values. Per-key state, encoded value history and final ordering stay in bounded
RAM buffers until full, then spill independently to private unnamed files.
Explicit finite `max_index_bytes` is honored; the unbounded default uses 2 MiB
per buffer. These are per-buffer capacities, not a process-wide RAM limit;
fixed tree-page scratch and one key/record are additional minimum working space.
`max_materialized_bytes` applies to the current operation, not every value ever
seen. An explicitly requested owned `HashMap` still has a cumulative result limit.

Scratch disk usage grows with input history; disk exhaustion can fail the run.
The output path is replaced only after the complete result is written and synced.
Shard/sequence/physical ordering, tombstones, ops, and custom key equality are
preserved. `*_with_key_limit` remains an optional work/cardinality guard, counting
tombstoned keys too. This is bounded-memory execution, not a claim of measured
petabyte throughput.

`estimate_keyed_merge` still reports record counts and a hypothetical fully
resident structural size. Its byte fields and `peak_resident_structural_bytes()`
are **not current external-merge RAM or scratch-disk estimates**. They exclude
payload heap allocations and allocator overhead.

## Migration API

| API | Meaning |
| --- | --- |
| `VarlitMigration<From, To>` | user-defined semantic conversion |
| `blocks_migrated::<From, To, M>()` | read source-version blocks and convert |
| `copy_matrix_cell_bytes_from::<From, To>()` | copy compatible matrix slot payload bytes |

Normal typed reads reject block-version mismatch. Migration is explicit.

### Converting a stream file into a native file

```rust
pub fn convert_from_stream(
    source_spec: FormatSpec, source: impl AsRef<Path>,
    target_spec: FormatSpec, target: impl AsRef<Path>,
    payload: &mut Vec<u8>,
) -> Result<ConvertReport>; // on VarlitFile

pub struct ConvertReport { pub records: u64, pub tombstones: u64, pub skipped: u64 }
```

- It reads `source` through a stream reader of `source_spec`, so it copies
  the confirmed records only: nothing appended after the last `sync`.
- `target` must not exist; it is created with `target_spec`. The target
  format declares every block of the source with the same id, version,
  kind, keyedness, codec fingerprint and resolved byte order; otherwise the
  call returns `Error::InvalidFormatSpec` before it creates anything. The
  target may change the commit policy, integrity, compression and limits.
- Declare the target with `transaction_marker(..., linked)` to keep what
  the stream's sync markers gave readers: a native reader then sees durable
  commits only, and opens stay bounded as a stream open was.
- Each record's logical bytes go through `payload` and the target's write
  path, so compression and chunking follow the target. Deletes are copied as
  deletes. Sync markers and the creation nonce are left out (`skipped`).
- The new file is committed every 16,384 records or 4 MiB and made durable
  at the end. A failed conversion leaves an incomplete target: remove it and
  convert again.
- Refused: a target with `keyed_offset_chain` when the source holds keyed
  records or deletes (`KeyedChainRequiresKeyedApi`; a stream file stores no
  links to copy), and a target that keeps a source keyed block in keyed
  storage (`KeyedStorageRequiresPut`).
- Memory: `payload` and the target writer's own record buffer. A compressed
  source record is decompressed into a new buffer, as every read of one is.

## Diagnostics And Self-Test

| API | Meaning |
| --- | --- |
| `diagnostics()` | static spec report |
| `diagnose_file(path)` | actual file report |
| `self_test(path)` | disposable roundtrip builder |
| `check_file(path)` | generated typed inspection of a quiescent file; missing coverage cannot pass |
| `check_file_with_resource_limits(path, limits)` | same inspection with finite runtime limits |
| `FileCheckReport::{checks, preconditions, passed}` | condition results, external preconditions and strict aggregate result |
| `FileCheck { code, status, block_id, offset, records_checked, message, error }` | one condition (`#[non_exhaustive]`): its stable code, its status, the block and file offset it concerns if any, how many records it inspected, a fixed message, and the underlying error when one stopped it from passing |
| `FileCheckStatus::{Passed, Violated, Unverified, NotApplicable}` | `Violated`: the condition failed; `Unverified`: coverage, a limit, the environment or a feature stopped it from finishing; `NotApplicable`: the format does not require it. `passed()` holds when every check is `Passed` or `NotApplicable` and there is at least one |
| `FormatSelfTest::run_strict()` | all block samples required; warnings and skips fail |
| `FormatSelfTest::with_block(value)` | append/read sample block |
| `with_keyed_block(value)` | append/read keyed sample |
| `with_dims(dims)` | matrix runtime dimensions |
| `with_matrix_cell(key, value)` | write/commit/read matrix sample |
| `with_uncommitted_matrix_cell(key, value)` | verify uncommitted read rejection |
| `with_matrix_aux(name, offset, bytes)` | write/read aux sample |
| `cleanup(true)` | after the run, remove only files the run itself created (its native file and `.lock`), verified by object identity |

See the [application qualification template](self-check-guide.md#application-qualification-template)
for setup, status meanings and unsupported inspection routes. This is an opt-in
inspection API, separate from ordinary I/O and formal verification.

Report domains:

| Domain | Look first at |
| --- | --- |
| `FormatDefinition` | schema declaration, ids, policies |
| `CallerUsage` | API call, key, dims, commit state, block type |
| `FeatureGate` | Cargo features |
| `FileData` | actual bytes, corruption, wrong spec for file |
| `Environment` | filesystem, locks, concurrent processes |
| `LibraryInvariant` | possible Varlit bug after simple codecs are ruled out |

The self-test is non-destructive: it claims the target with exclusive create
(one exclusively created, lock-bound handle held through matrix
initialization) and refuses a pre-existing path as a `CallerUsage` failed step
instead of truncating it. `cleanup(true)` is identity-checked: the native file
is deleted only while the pathname still resolves to the object this run
created, and the `.lock` marker only after re-acquiring it through the writer
lock protocol, so a swapped-in foreign file or a foreign-owned marker
survives.

### Diagnostic and check codes

`diagnostics()` reports these codes. Where the domain column says "by error",
the domain is the one `classify_error` gives the underlying error.

| Code | Severity | Domain | Meaning |
| --- | --- | --- | --- |
| `format.spec.valid` | info | `FormatDefinition` | `FormatSpec::validate` accepted the format |
| `format.spec.invalid` | error | by error | `FormatSpec::validate` refused the format; the message is the error. The report ends here |
| `format.blocks.empty` | warning | `FormatDefinition` | the format registers no user block and no matrix block |
| `format.schema_hash.unpinned` | warning | `FormatDefinition` | `schema_hash` is 0, so the file header does not pin the schema |
| `format.schema_hash.literal_mismatch` | warning | `FormatDefinition` | a literal `schema_hash` differs from the hash computed from the declaration |
| `feature.compression_zstd.disabled` | error | `FeatureGate` | the format can write zstd-compressed records and the build lacks `compression-zstd` |
| `format.schema_hash.computed` | info | `FormatDefinition` | the message carries the computed schema hash |

`diagnose_file(path)` reports the codes above first and stops there if any is
an error. It then adds:

| Code | Severity | Domain | Meaning |
| --- | --- | --- | --- |
| `file.writer_lock.present` | warning | `Environment` | a writer lock marker exists for the file; the message names its process id |
| `file.writer_lock.inspect_failed` | warning | by error | the writer lock marker could not be inspected |
| `file.open_readonly.failed` | error | by error | the read-only open failed. The report ends with it, or with the `file.log_region.*` code that follows it to name the damaged part |
| `file.open_readonly.ok` | info | `FileData` | the file opened with the supplied format |
| `file.index_entries.refused` | error | by error | the record directory, or one entry of it, could not be read. The record walk stops and the report ends with it, or, for a file with a log region, with the `file.log_region.*` code that follows it |
| `file.record.payload_invalid` | error | by error | one record's logical payload could not be read under the format's read policy; the message names the block and the offset, and the walk continues |
| `file.records.scanned` | info | `FileData` | the number of records the walk covered |
| `file.manifest.ok` | info | `FileData` | the embedded manifest's format version, byte order and schema hash equal the supplied format's |
| `file.manifest.mismatch` | warning | `FileData` | the embedded manifest differs from the supplied format in one of those three |
| `file.manifest.missing` | warning | `FileData` | the format requests an embedded manifest and the file holds none |
| `file.manifest.invalid` | error | by error | the manifest record could not be read or decoded |

The `file.matrix.*` codes are listed under
[matrix file diagnostics](#matrix-file-diagnostics) and the
`file.log_region.*` codes under
[a file with a shared log region](#a-file-with-a-shared-log-region).

`FormatSelfTest::run_strict()` adds failed steps under these names
(`SelfTestStepReport::name`). The first two are checked before any file is
created, and a run that fails either creates none; the third is added after
the run:

| Step name | Domain | Meaning |
| --- | --- | --- |
| `coverage.block.<id>` | `CallerUsage` | no value roundtrip sample was supplied for the declared block `<id>` |
| `coverage.format` | `FormatDefinition` | the format registers no block, or its diagnostics hold a warning |
| `coverage.skipped` | `CallerUsage` | a step of the run was skipped, which a strict run does not accept |

`check_file` reports one `FileCheck` per code below, in this order, and one
`block.typed_payloads` per declared block. Every check starts as `Unverified`
("check did not complete"), so a check the inspection did not reach stays
`Unverified`. A check that stops on an error is `Violated`, except that a
resource-limit error or an error of the `Environment` or `FeatureGate` domain
leaves it `Unverified`.

| Code | Condition |
| --- | --- |
| `spec.valid` | `FormatSpec::validate` accepts the format. On failure no other check runs |
| `file.structure` | the file opens read-only and its record directory, including the chains of non-resident blocks, can be walked. For a custom physical layout: `inspect_layout_file` succeeds |
| `file.integrity` | every stored data CRC verifies (`verify_all`). `NotApplicable` for a format that stores no data CRC; `Unverified` for a custom physical layout |
| `registry.complete` | exactly one typed validator is registered for every declared block and each agrees with the declaration. `Unverified` for a format without blocks, when a merge-operation record is met (its codec is not registered), and for a manual keyed block without a typed key checker; `Violated` when a record's block has no validator |
| `schema.pinned` | the format's schema hash is nonzero and equals the computed one; `Unverified` otherwise |
| `file.writer_marker_absent` | no writer lock marker exists for the file. If one exists the check stays `Unverified` and the inspection stops |
| `file.manifest` | the embedded manifest equals the supplied format in format version, byte order and schema hash. `NotApplicable` when the format requests no manifest and the file holds none; `Unverified` when a requested manifest is missing; `Violated` when it differs |
| `file.published_extent` | the inspected records end exactly at the physical end of the file. `Unverified` for a file with a log region or a matrix, and whenever the file holds bytes past the last inspected record |
| `block.typed_payloads` | every record of the block (`block_id`) decodes as its registered type; `records_checked` counts them. `Unverified` when no record of the block was inspected, for a matrix block, when a codec or key callback panicked, and for a manual keyed block in a format with a keyed offset chain |

## Feature Flags

| Feature | Enables | Stability |
| --- | --- | --- |
| `compression-zstd` | zstd record compression | stable |
| `mmap` | mmap payload/matrix views | stable, `unsafe` entry points |
| `zero-copy` | raw mmap views; implies `mmap` | stable, `unsafe` entry points |
| `hash-chain` | SHA-256 and HMAC-SHA-256 for [hash chains](#a-hash-chain-over-the-log-records) (`Sha256Chain`, `HmacSha256Chain`); adds the `sha2` crate. A chain over an application's own `ChainHash` needs no feature | **experimental** |
| `experimental-matrix-reuse` | the `experimental_matrix` module: explicit opt-in matrix page reuse | **experimental**: own format and compatibility rules, see [experimental matrix reuse](experimental-matrix-reuse.md) |
| `__test-fault-injection` | fault-injection counters and hooks for the scalable-path tests | **test infrastructure**: not a production feature; the counters it exposes are `#[doc(hidden)]` |
| `integrity` | nothing | **deprecated** since 0.14.0: kept for one release so that `features = ["integrity"]` still builds; delete it from dependency feature lists |

Record, chunk, matrix and keyed-storage CRC checks, and the sync-marker and
published-end checksums, are compiled into every build. Through 0.13.7 the CRC
checks needed the `integrity` feature, and a build without it refused a format
that declared `integrity: crc32` with `IntegrityFeatureDisabled`.
All optional features are off by default. Resident, matrix, stream and
scan-control APIs require no Cargo feature, even when using
`default-features = false`. `high-cardinality-dev` was removed in 0.10.0;
delete that entry from dependency feature lists.
`__test-fault-injection` remains test infrastructure, outside normal API
stability expectations. The storage APIs themselves follow the same pre-1.0
minor-version policy as the rest of the library.

## Common Error Interpretation

| Error | Usually means |
| --- | --- |
| `InvalidMagic` | wrong file type or corrupt header |
| `SchemaHashMismatch` | reader spec does not match writer spec; also raised for files pinned with a computed hash from a previous hash-algorithm version |
| `BlockVersionMismatch` | block version changed without migration |
| `CompressionFeatureDisabled` | enable `compression-zstd` or disable compression |
| `IntegrityFeatureDisabled` | deprecated and no longer returned since 0.14.0; CRC checking is always compiled in |
| `MatrixDimensionsRequired` | matrix file creation needs runtime dimensions |
| `MatrixNotCommitted` | slot bytes exist but commit bit is clear |
| `SnapshotExpired { snapshot, checkpointed }` | a matrix reader's snapshot fell further behind than the write-ahead ring keeps; a checkpoint has written newer values in place. `follow()` or reopen, then read again |
| `FileRecreated` | `follow()` on a reader whose file was emptied and created again at the same path (the same file object): its matrix or keyed storage is another one than the reader opened. `is_current()` answers `false` for it. Open a new reader (`reopen`) |
| `UnsupportedContainer` | the file's container marker is not one this build and this format read: a 0.13 build given a file whose blocks are framed by the positional rule of 0.14 (`VARVF`), or a marker whose footer family disagrees with the format. Checked before the schema hash; the file is left unchanged |
| `StorageVersionMismatch { storage, expected, actual }` | the file's matrix, keyed storage or log region metadata is intact but was laid out by another library version than this build reads |
| `MatrixChecksumMismatch { offset, expected, actual }` | a cell's slot bytes do not match their stored CRC32 |
| `MatrixCellNotWritten` | `commit_matrix_cell` on a cell whose slot was never written |
| `InvalidMatrixLayout` | matrix metadata, ring header or a tile commit bitmap failed its check, or the geometry does not fit this spec. A damaged commit bitmap is cleared with `clear_matrix_category`; see [recovery](recovery-model.md) |
| `MatrixSizeMismatch` | encoded matrix payload does not match slot stride |
| `FormatVersionMismatch { expected, actual }` | container/layout version is not the one this build writes; the artifact is stale and regenerable. A matrix file written with the removed `VMAT` layout is instead refused with `SchemaHashMismatch` when the format declares a schema hash |
| `KeyedChainRequiresKeyedApi { block_id }` | generic `push`/`push_info` cannot maintain the keyed offset chain; use `push_keyed`/`push_keyed_info` or the generated keyed writer |
| `KeyedChainNotDeclared { block_id }` | `push_with_prev_key_info`/`delete_with_prev_key_info` was given a previous same-key offset on a format without `keyed_offset_chain`, which would not store it; nothing was written |
| `MmapRecordRangeOutOfBounds { start, end, records }` | `mmap_payload_range` was given a reversed range or one past the handle's resident records; nothing was mapped |
| `LimitExceeded { resource: "variable field ids" }` | decoding charged the materialization budget for distinct variable field ids above 63 and the budget ran out |
| `LimitExceeded { resource: "merge distinct keys" }` | a `*_with_key_limit` merge/compact hit the caller's `K-ever` ceiling; nothing was published |
| `BlockSchemaFingerprintMismatch` | a block impl disagrees with the format's declared identity for that block id |
| `BlockKeyednessMismatch` | a block impl disagrees with the format's declared keyedness for that block id |
| `PublishedButParentSyncPending` | atomic replacement published, but parent-directory durability is unconfirmed; not a rollback. Also returned by stream create, naming the complete stream file |
| `MatrixCommittedButHookFailed { event: Box<MatrixCommitEvent>, source }` | `write_matrix_cell_durable` committed the cell and published its generation, then the caller's post-commit hook failed. Not a rollback: retry the notification with the carried `MatrixCommitEvent`, not the whole call |
| `MatrixPublicationUncertain { event: Box<MatrixCommitEvent>, source }` | `write_matrix_cell_durable` failed while publishing, before the handle's generation advanced. The writer is poisoned and the hook did not run; reopen and read the cell before retrying |
| `MatrixCommittedButDurabilityUnproven { event: Box<MatrixCommitEvent>, source }` | `write_matrix_cell_durable` published the cell's generation and a later step of `sync()` failed. Not a rollback, and the hook did **not** run. The writer is poisoned; reopen and `sync`, then issue the notification with the carried event |
| `CommittedButDurabilityUnproven { sequence, source }` | `commit_durable`, or a `sync` or `close` under `transaction_marker(on_flush)`, appended the transaction's commit marker and the `flush`/`sync_all` after it failed. Not a rollback: the transaction is committed and `sequence` names the marker. Retry `sync`, not the transaction — re-running it appends a second marker |
| `WriterLockMarkerNotDedicated { path, reason }` | the `<target>.lock` marker path is a symlink/reparse point, a multi-link object, or not a regular file, so Varlit refused to truncate and rewrite it. Remove or un-alias the marker path |
| `PublishedButRebindFailed { sequence, source, parent_sync }` | replacement published but the writer could not rebind and was poisoned. `parent_sync: Some(_)` additionally means the parent-directory sync for the published pathname failed in the same publication, so the rename is not yet proved durable against power loss |
| `ReplacePublicationIndeterminate` | Windows `ReplaceFileW` 1176/1177 with unresolvable pathname state; temp preserved, writer poisoned, do not blindly retry |
| `WriterLockHeld` | another writer or stale lock exists |
| `WriterLockBreakRefused` | the explicit lock policy did not prove removal was allowed |
| `ScanCancelled { progress }` | an explicit scalable scan stopped cooperatively at the reported boundary |
| `BufferTooSmall { resource, required, provided }` | caller scratch is insufficient; provide a suitable buffer and retry. A nonempty chunk range requires at least one byte |
| `InvalidChunkedRange { start, end, len }` | decoded range is reversed or exceeds the declared decoded length |
| `LimitExceeded { resource: "file length" }` | the file's append log is longer than `max_file_len` (at open or `follow`), or an append would make it longer; a refused append changed nothing |
| `KeyedBatchOutsideRange { block_id }` | `replace_keyed_range` was given a batch with an operation outside the range; nothing changed |
| `ReferenceTypeMismatch { expected, found }` | a [typed reference](#references-between-storage-kinds) names a record of another block type |
| `DanglingReference { block_id }` | a typed reference names nothing the handle can read: a stale or null reference, or a key with no record |
| `InvalidReference` | a `RecordRange` whose ends are out of order, in two log regions, or null |
| `HashChainFeatureDisabled` | the format declares a SHA-256 or HMAC-SHA-256 hash chain and the build lacks the `hash-chain` feature |
| `ChainHashRequired { function }` | a hash-chain format needs a hasher of that function id: lend one with `set_chain_hash` |
| `ChainMismatch { kind, link_index, offset }` | `verify_chain` found the log and its hash chain disagree; `kind` says how |
| `BatchBufferNotLent` | `push_iter` / generated `push_<blocks>` was called with no buffer lent; nothing was appended |
| `ErrorContextAllocationFailed { context }` | detailed error storage was refused; inspect `AllocationFailureContext` for completed or uncertain publication before retrying |

### Further error variants

The tables below list the remaining variants by the part of the API that
returns them. `classify_error(&error)` gives the report domain of any variant
and `error_hint(&error)` a first action.

Decoding and file contents:

| Error | Returned when | What to do |
| --- | --- | --- |
| `UnsupportedEndian(byte)` | an open reads a file header whose endian byte is not a byte order the library defines. Checked before the comparison with the format's byte order (`EndianMismatch`) | the file was not written with this format, or its header is damaged |
| `InvalidUtf8` | a string payload, a metadata key or a `BinaryCursor::len_prefixed_string` value is not valid UTF-8 | the bytes are damaged or were written by another codec; with a custom codec, check that the writer and the reader agree |
| `TrailingBytes { remaining }` | a decode produced a complete value and `remaining` bytes of the payload were left over; also `BinaryCursor::finish()` with unread bytes | the reading type does not match the type that wrote the record (block version, field list or custom codec), or the payload is damaged |
| `SnapshotRangeOutOfBounds { offset, len, snapshot_len }` | a read asked for a byte range that ends past the length of the handle's snapshot: an offset that points beyond the bytes the handle opened, or a file truncated under the handle | check where the offset came from; a handle does not read past the length it opened or last followed to |
| `InvalidIndexCheckpoint` | `replace_block` or `defragment` checked the generation it had built, before publishing it, and an index checkpoint record in it did not match the records it covers (magic, version, record count, row contents or offsets) | nothing was published: the temporary file is removed and the original file is unchanged |
| `InvalidIndexSegment` | an index segment or digest record does not describe the file it was found in. An ordinary open does not return it: a scanning open falls back to the full record scan, and a lazy open reports `LazyOpenMetadataUnavailable` | use a scanning open; the record is derived data |
| `UnsupportedCompressionAlgorithm(byte)` | a stored compression algorithm byte is not one this build defines (only `1`, zstd) | the file was written by another version or is damaged |
| `InvalidChunkedBytes` | a `ChunkedBytes` envelope or the zstd frame of a compressed payload fails its structural checks; also `ChunkedBytes::from_zstd_chunks` with a chunk length of zero or above `u32::MAX` | for stored data, treat the value as damaged; for `from_zstd_chunks`, pass a chunk length in range |
| `ChunkChecksumMismatch { chunk_index, expected, actual }` | a chunk of a `ChunkedBytes` value decompressed to bytes whose CRC32 differs from the stored one | the chunk is damaged |
| `UnknownRecordFlags(bits)` | a record header carries flag bits this build does not define | the file was written by a later version or is damaged |
| `DecompressedLengthMismatch { expected, actual }` | a compressed record or chunk decompressed to a different length than the one stored with it | the record is damaged |
| `InvalidSchemaManifest` | the embedded schema manifest record cannot be decoded (unknown payload version or enum byte, or a malformed entry). `diagnose_file` reports it as `file.manifest.invalid` | the manifest record is damaged or was written by a later version |

API usage:

| Error | Returned when | What to do |
| --- | --- | --- |
| `InvalidImmediatePolicy` | `set_immediate_policy` was given an `ImmediatePolicy` whose record or byte threshold is zero | pass nonzero thresholds; the installed policy is unchanged |
| `DirectoryDoesNotDescribeThisFile { position, offset }` | `with_directory` checked the first and the last entry of the supplied directory and the record header at `offset` is not the record the entry describes, or the entry lies outside the handle's snapshot. Typical cause: a directory built before a replacement publication and used after it | rebuild the directory from the handle being read. The check covers two entries and is not a proof for the entries between them |
| `BlockNotResident { block_id }` | a read that resolves through the resident index (`blocks::<T>()`, the paged and buffer-filling block reads, `read_record_range`) was asked for a block the format declares non-resident | read the block through its [offset chain](#walking-a-chain) |
| `BlockKindMismatch { expected, actual }` | the block type's kind differs from the kind the format registers for its id; also `push` and the batch appends with a matrix block type, `replace_fixed` with a block that is not fixed, and a matrix call with a block that is not a matrix block | use the API of the block's kind, or correct the declaration |
| `ReplacementKeyMismatch` | `replace_block` on a derived keyed block was given a value whose key differs from the key of the record it replaces | nothing was written; a replacement keeps the key of the record it replaces |
| `MissingMergeTarget` | a merge or compaction met a merge-operation record (`push_op`) for a key that has no value at that point: never written, or deleted | write the value before the operations that apply to it |
| `MigrationBlockIdMismatch { from, to }` | `blocks_migrated::<From, To, M>()` was called with two block types of different ids | a migration maps one block id from an older version to a newer one |

Matrix:

| Error | Returned when | What to do |
| --- | --- | --- |
| `MatrixLayoutMissing` | a matrix call that takes a name and no block type (such as `matrix_aux_len`) reached a format without matrix blocks, or the handle's matrix storage is absent where an operation needs it. `classify_error` reports `LibraryInvariant` | check that the format declares matrix blocks; otherwise report it |
| `MatrixDimensionMissing(name)` | `create_with_dims` was given `MatrixDimensions` without a value for a dimension the format declares | supply every declared dimension |
| `MatrixBlockMissing(id)` | a block registered with the matrix kind has no entry in the format's matrix block list, or the opened matrix holds no block of that id. `FormatSpec::validate` refuses such a format ("matrix block missing matrix descriptor") and every open validates first | correct the format declaration |
| `MatrixCommitMissing(name)` | the name is not a commit category, single commit or per-channel commit the format declares, or the channel index is not below the declared channel count | use a declared name and channel |
| `MatrixAuxMissing(name)` | the format declares no aux region of that name | use a declared aux region |
| `MatrixAuxOutOfBounds { name, offset, len, byte_len }` | an aux read or write of `len` bytes at `offset` ends past the region's `byte_len` | keep the range inside the region |
| `MatrixNumericOutOfBounds { offset, len, payload_len }` | `MmapMatrix::cell_numeric_at` was asked for a value of `len` bytes at a byte offset that ends past the cell payload | keep the offset inside the slot |

Mmap and zero-copy:

| Error | Returned when | What to do |
| --- | --- | --- |
| `MmapEntryNotInSnapshot` | `MmapPayloads::payload_window(entry)` was given an entry that is not in the mapped index; `mmap_payload_window(entry)` was given an entry that starts before the append log or differs from the record at its offset | take entries from the same handle and snapshot as the mapping |
| `MmapPayloadOutOfBounds { offset, len }` | a payload window would lie outside the mapped bytes | take the entry from the handle the mapping was made from |
| `ZeroCopyBlockKindMismatch { actual }` | `raw_fixed` with a block that is not fixed, or `raw_cell` with a block that is not a matrix block | use the decoding accessors for other kinds |
| `ZeroCopyPayloadSizeMismatch { expected, actual }` | the stored payload or slot length differs from `size_of::<T>()` | the raw type does not match the stored layout; decode instead |

Physical layout:

| Error | Returned when | What to do |
| --- | --- | --- |
| `LayoutFieldMissing(name)` | a field the layout needs is absent: a caller-sourced field not passed to the layout writer, a field a generated accessor looks up, or one of the record header fields a native header declaration must contain | pass every caller field, or complete the declaration |
| `LayoutFieldUnexpected(name)` | a field was passed that the layout does not declare as caller-sourced, or header fields were passed to a layout without a file header | pass only declared caller fields |
| `LayoutFieldTypeMismatch(name)` | a field value has another `LayoutValue` type than the declared one, or does not fit the declared width | pass a value of the declared type and range |
| `LayoutLiteralMismatch { field, offset }` | a literal field of the file does not hold its declared bytes or number, or a finalized offset or length field does not hold the value computed from the segment | the file was not written with this layout, or is damaged |
| `LayoutTruncatedHeader { offset }` | the file is shorter than the declared file header | an incomplete file; `inspect_layout_file_report` returns it as `LayoutTailKind::TruncatedHeader` |
| `LayoutTruncatedLeadIn { offset }` | the file ends inside a segment's lead-in | an incomplete last segment; the report APIs return it as `LayoutTailKind::TruncatedLeadIn` |
| `LayoutInvalidSegmentBounds { offset }` | a segment's offsets are inconsistent, overflow, or place its end past the file | the segment at `offset` is damaged or incomplete |
| `LayoutSegmentMissing(name)` | a segment was written under a name the layout does not declare | use a declared segment name |
| `LayoutAmbiguousSegment { offset }` | more than one segment descriptor's dispatch key matched at `offset`. `FormatSpec::validate` refuses a layout in which one segment key is a prefix of another, and every open validates first | correct the layout declaration |
| `LayoutNoMatchingSegment { offset }` | no descriptor's dispatch key matched at `offset` and the layout has no fallback descriptor | the file was not written with this layout, or is damaged |
| `LayoutRepeatedOnceSegment { segment, offset }` | a segment declared `repeat: once` was written a second time, or a scan found a second one | write it once; on read, the file does not follow the layout |
| `LayoutSegmentIndexOutOfBounds { segment, index }` | a generated layout reader accessor was asked for an occurrence of `segment` the file does not have | check the segment count first |

Adapter toolkit:

| Error | Returned when | What to do |
| --- | --- | --- |
| `AdapterBounds { offset, len, available }` | `ChunkIndexBuilder::push` was given an entry whose byte range ends past the segment's raw region; `ChunkIndexEntry::absolute_offset` overflowed | the chunk description does not fit the segment it names |
| `InvalidAdapterExtension(extension)` | `AdapterInputFile::from_bytes` was given an extension that is not 1 to 32 ASCII letters, digits, `.`, `-` or `_`, starting and ending with a letter or digit and without `..` (one leading `.` is ignored) | pass a plain extension such as `tdms` |
| `AdapterUnsupportedType { type_id }`, `AdapterInvalidLength { value }`, `AdapterDiagnostic(message)` | the library does not construct these. They are provided for adapter code to return, as the `tdms_physical` example does, and `classify_error` reports the first two as `FileData` and the third as `CallerUsage` | see the adapter that returned it |

## Matrix file diagnostics

`diagnose_file` on a file whose format has matrix blocks runs
`verify_matrix_metadata()`, which checks every tile header and commit bitmap.
Each finding is reported as the warning `file.matrix.recovery_finding`, and
the counts of findings and recommended actions as the info diagnostic
`file.matrix.recovery_report`. If verification itself fails, the report ends
with the error `file.matrix.verification_failed`.

A tiled matrix never removes a range that holds data (the only blocks it gives
back are those of a region's unwritten hole, on Apple systems), so `diagnose_file` reports no storage warnings for a matrix file.
`matrix_storage_diagnostics()`, `MatrixStorageDiagnostics` and the zero-range
and sparse-zeroing accessors on `MatrixRecoveryReport` were removed in 0.13.0.

### A file with a shared log region

For a file whose log is a shared region (`log_storage: region`, or the default for a format that can hold one),
`diagnose_file` reports the region as the info diagnostic
`file.log_region.area` (area version, chunk 0 size, chunks present,
published end, record count, newest sequence, hash chain flag) and walks
the region's records in place of the append log: `file.records.scanned`
counts "log region records", and `file.record.payload_invalid` names a
record by its position in the region.

| Code | Domain | Meaning |
| --- | --- | --- |
| `file.log_region.area_invalid` | `FileData` | the fixed part of the region area is damaged |
| `file.log_region.version_unsupported` | `CallerUsage` | the area is intact and of a version this build does not read |
| `file.log_region.tail_invalid` | `FileData` | the tail entry or the next sequence is not one a writer publishes |
| `file.log_region.chunks_invalid` | `FileData` | a chunk offset is damaged, or the published end is past the chunks in the file |
| `file.log_region.tail_mismatch` | `FileData` | the file opened, and the tail entry does not describe the records below its end |
| `file.log_region.record_invalid` | `FileData` | the region's stream does not frame as a record below the published end, or the newest record the tail entry names is not where it says (the open refuses this one) |
| `file.log_region.undeclared` | `FormatDefinition` | the file has a region and the supplied format does not declare one (the matrix metadata carries layout version 4, the keyed storage metadata of a file without a matrix version 8 or 10, or the schema hash is the one the format computes with a region); the file is not damaged by this |
| `file.log_region.absent` | `FormatDefinition` | the supplied format declares a region and the file keeps its records in the append log (layout version 3, keyed storage metadata version 7 or 9, or the hash of the format without the declaration) |
| `file.log_region.chain_disagrees` | `FormatDefinition` | the area declares a hash chain and the supplied format does not, or the other way round |

The first four and the last three follow `file.open_readonly.failed`, which
carries the error itself, and so does `record_invalid` when the open refused
the newest record the tail entry names. `check_file` runs its structure, integrity and
typed payload checks over the region's records; its `file.published_extent`
check stays `Unverified` and carries no offset, since a record's end in a
region is not a file offset. All of this holds for a region file with a
matrix, for one with keyed storage alone and for a log-only format's file. In a file whose blocks have
[log regions of their own](#a-log-region-of-a-blocks-own), each region is
reported by its own `file.log_region.area`, and `tail_mismatch` holds each
region's records to that region's tail entry.

# API Changes

## 0.14.0

### The stream handles are deprecated

`VarlitStreamWriter::create` and `open`, `VarlitStreamReader::open`, and the
generated `create_stream_writer`, `open_stream_writer` and
`open_stream_reader` carry `#[deprecated]` and are planned for removal in the
release after 0.14. The handles they return work as before; only opening one
warns.

What replaces each part:

| Stream | Native |
| --- | --- |
| sync marker per `sync` | `transaction_marker(on_flush \| explicit, linked)`; `commit_durable`, or `sync` under `on_flush` |
| `follow`, `follow_events`, `follow_blocks` | `VarlitReader::follow`, then a paged read from `Page::resume` |
| `snapshot_status`, `committed_len` | `VarlitReader::snapshot_status`, `committed_len` |
| `verify_all_with_progress` | `VarlitReader::verify_all_with_progress` |
| `push_iter` with `BatchOptions` | `VarlitWriter::push_iter` or `push_batch` |

Existing stream files are converted once with
`VarlitFile::convert_from_stream`, into a format that declares the same blocks
with the new commit policy; see
[converting a stream file](api-reference.md#converting-a-stream-file-into-a-native-file).
To keep a stream file as it is for now, allow the lint where it is opened:
`#[allow(deprecated)]`.

### Integrity checking is always compiled in

The CRC code behind `integrity: crc32` and `integrity: crc32_with_header`,
the per-chunk CRCs of `ChunkedBytes`, the `header_tails` index and the
verified copy of `defragment` is now part of every build. Through 0.13.7 it
needed the `integrity` cargo feature, and a build without it refused these
operations with `Error::IntegrityFeatureDisabled`: whether a format could be
used depended on the features chosen elsewhere in the dependency graph.

What to change:

- Remove `integrity` from the feature list of the dependency:

  ```toml
  varlit = "0.14"
  ```

  The feature still exists on `varlit` and `varlit-core` and enables nothing,
  so a manifest that names it keeps building. It is deprecated and will be
  removed in a later release.
- `Error::IntegrityFeatureDisabled` is deprecated and is no longer returned.
  A `match` arm that names it now gets a deprecation warning; delete the arm.
  The variant will be removed together with the feature.
- `diagnose_spec` no longer reports the `feature.integrity.disabled`
  diagnostic.
- A `#[cfg(feature = "integrity")]` in a dependent crate refers to that
  crate's own feature, not to varlit's, and is unaffected.

Files are unchanged: the bytes written and the checks made for a given format
are the ones a 0.13 build with the feature wrote and made. No dependency is
added, because `crc32fast` was already compiled in every configuration for the
matrix, keyed-storage and sync-marker checksums.

### Facade path for the macros

`#[derive(VarlitBlock)]` and `varlit_format!` no longer read the calling
crate's `Cargo.toml` (through `proc-macro-crate`) to find out whether the
`varlit` dependency is renamed. Generated code names the facade `::varlit`
unless the declaration names another path. A crate that depends on `varlit`
under its own name needs no change. A crate that renames it, or reaches it
through a re-export, now fails to compile with E0433 ("cannot find `varlit`")
until it says where the facade is.

Before (0.13), with `vv = { package = "varlit", … }` in `Cargo.toml`:

```rust,ignore
#[derive(vv::VarlitBlock)]
#[varlit(id = 1, kind = "fixed")]
struct Point { x: u32 }

vv::varlit_format! {
    pub format App {
        magic: b"APP1";
        version: 1;
        blocks { fixed Cell(id = 2) { a: u32 } }
    }
}
```

After:

```rust,ignore
#[derive(vv::VarlitBlock)]
#[varlit(id = 1, kind = "fixed", crate = vv)]
struct Point { x: u32 }

vv::varlit_format! {
    pub format App {
        crate: vv;
        magic: b"APP1";
        version: 1;
        blocks { fixed Cell(id = 2) { a: u32 } }
    }
}
```

The value is a path (`vv`, `::vv`, `crate::deps::varlit`), not a string, and
a second `crate` on one declaration is a compile error. A format's `crate:`
also applies to the blocks it declares inline, matrix blocks included; a block
derived on its own needs its own `#[varlit(crate = …)]`.

Instead of adding the setting to each declaration, a crate can make the
default path resolve with one line at its root:

```rust,ignore
extern crate vv as varlit;
```

`varlit-macros` no longer depends on `proc-macro-crate`, which removes it and
`toml_edit`, `toml_parser`, `toml_datetime`, `winnow`, `indexmap`, `hashbrown`
and `equivalent` from the build of a crate that uses only varlit.

### Block declarations checked the same inline and derived

An inline block of `varlit_format!` and `#[derive(VarlitBlock)]` now read
their settings through one parser. Two declarations that compiled before are
refused:

- A setting given twice on one block or field. `#[varlit(id = 1, id = 2)]`,
  `fixed Point(id = 1, version = 1, version = 2)`, two `kind`, `key`,
  `endian`, `dims` or `category` settings, and two `field_id` or `default`
  settings on one field are compile errors ("duplicate id"). The last value
  used to be taken. Remove the one that is not meant.
- `#[varlit(version = 0)]` on a derived block ("block version must be
  non-zero"). An inline block already refused it, and `FormatSpec` validation
  refused to register such a block. Use a version from 1.

Nothing else changes for existing declarations. New spellings are accepted:
an inline block takes `endian = little|big`, `#[varlit(field_id = N)]` and
`#[varlit(default)]` on fields, doc comments, and string values
(`key = "id"`, `durability = "immediate"`); the derive takes bare values
(`kind = variable`, `key = [id]`, `endian = big`, `durability = immediate`,
`immediate_if = path`). The wire format and the schema fingerprint of an
existing block do not change. See
[the declaration table](format-author-guide.md#the-same-declarations-inline-and-derived).

### A declared `max_file_len` is enforced

`limits { file_len: N; }`, `ReadLimits::with_max_file_len` and the 16 GiB of
`ReadLimits::UNTRUSTED` were accepted and checked by nothing. They now bound
the append log's length: every open refuses a longer file with
`Error::LimitExceeded { resource: "file length", .. }`, a writer refuses the
append that would make the file longer before it writes anything, and a
`follow` that finds the file grown past the limit returns the same error and
keeps its snapshot.

What to change:

- A format that declares a `file_len` smaller than the files it writes must
  raise the value or remove the declaration. `ReadLimits::STANDARD`
  (`u64::MAX`) is no limit, and the declaration is optional.
- Code that opens existing files under `ReadLimits::UNTRUSTED` now gets
  `LimitExceeded` for a file over 16 GiB; pass a wider `max_file_len` for
  files you expect to be larger.
- A writer near its limit returns `LimitExceeded` from `push` or a batch
  push. The call changed nothing; the writer can still flush and close. A
  matrix or keyed write that has to extend the file returns the same error,
  and the file stays within the limit.

### Transactions are bounded and commits return `CommitOutcome`

A writer open cuts an uncommitted tail with one `set_len` whose cost grows
with the tail, about two seconds for 4 GiB on ext4. Every
`transaction_marker` format now bounds a transaction at 4 MiB
(`TransactionLimit::DEFAULT`): before a record that would append to a
transaction already holding the limit, the writer commits it on its own,
durably under `linked`. See
[transaction limit](durability-model.md#transaction-limit).

`VarlitFile` and `VarlitWriter`'s `commit`, `commit_durable`, `flush` and
`sync`, and the generated typed writers' methods, return
`Result<CommitOutcome>` instead of `Result<()>`:

| Outcome | Meaning |
| --- | --- |
| `Committed(info)` | the transaction was committed whole; `info` names its marker |
| `Split { last, auto_commits }` | the writer committed `auto_commits` pieces before `last` |
| `NotCommitted` | the call wrote no marker |

What to change:

- `writer.commit()?;` compiles as before. A function that ended with
  `writer.sync()` as its `Result<()>` value needs `.map(|_| ())`, or
  `writer.sync()?; Ok(())`. A match arm that returned the call's value
  needs the same.
- Code that relied on a transaction larger than 4 MiB being all or nothing
  must declare `max_transaction_bytes: inf;`
  (`FormatSpec::with_transaction_limit(TransactionLimit::Unbounded)`), or
  a limit larger than its transactions.
- `max_transaction_bytes: N;` sets another limit, at least
  `TransactionLimit::MIN_BYTES` (4096). The DSL refuses the key without
  `commit: transaction_marker(...)`.

### A new file keeps its log in a shared region by default

`LogStorage` has a new default, `LogStorage::Auto`. A format that declares
no `log_storage` and can hold a shared log region (log blocks,
`schema_hash: computed`, none of the policies a region refuses and, for a
log-only format, a record limit the ring fits in;
`FormatSpec::log_region_by_default()`) creates every new file with one. A
log-only format (no matrix blocks, no keyed storage) is one of them: its
file gets a 68 KiB write-ahead ring for the region (#154). A
file's log records are then published by the `sync` that publishes its
matrix and keyed changes, so a reader never sees the log ahead of the ring
or behind it (#85). An existing file opens in the form its schema hash
names: a file written by 0.13 or with the append log opens, and a writer
continues it, with the append log.

What to change:

- A file that a release before 0.14 must read, or that uses a call a
  region refuses (`seek_sequence`, mmap record views, manifests and
  markers), needs `log_storage: linear;`
  (`FormatSpec::with_log_storage(LogStorage::Linear)`) in its format. The
  hash does not change, so existing files open as before. A format with
  matrix blocks or keyed storage is refused by 0.13 releases even then;
  see [the next section](#new-files-with-a-ring-are-refused-by-013).
- A record pushed into a region file is visible to readers from the next
  `sync`, not from the push or a `flush`: in such a file `flush` publishes
  nothing, and a writer dropped without `sync` leaves none of the records
  it pushed since the last one.
- A log-only format's new file is at least about 134 KiB (its ring), and
  `replace_block`, native rewrite, in-place replacement (`replace_fixed`),
  `defragment` and layout inspection refuse it; a format that needs small files or those calls declares
  `log_storage: linear;`. A spec with `schema_hash` 0 refuses to open a
  log-only region file instead of reading it as an empty append log.
- `FormatSpec::log_storage()` of a declared spec now answers `Auto` where
  it answered `Linear`; a handle's `spec().log_storage()` answers the form
  the file has. Code that matched on the enum needs an arm for `Auto`
  (the enum is `#[non_exhaustive]`).

### New files with a ring are refused by 0.13

A file this release creates with a write-ahead ring (a format with matrix
blocks, keyed storage or a log region) has ring header version 4, whose
frames are chained and checked over a digest of their bodies (#111, #121),
and keyed storage it creates carries metadata version 9, or 10 with a log
region area, whose pages carry an identity. 0.13 releases refuse such a
file on every open and write nothing to it. A file with a matrix is refused
with `InvalidMatrixLayout`. 0.13.0 to 0.13.6 refuse a file whose log is a
region with `SchemaHashMismatch` (the region is folded into the schema hash),
and keyed storage alone with `InvalidCanonicalEncoding("keyed storage
metadata is missing: the file's creation did not finish; create it
again")`, whose advice does not apply to these files; 0.13.7 refuses both
with `StorageVersionMismatch`. No setting creates the
earlier versions: a file that 0.13 must read has to be created by 0.13. A file
created by an earlier release keeps its ring and keyed storage versions
when this release writes to it, and 0.13 still reads it
([write-ahead ring](spec.md#write-ahead-ring),
[page identity](spec.md#page-identity)).

An open of keyed storage whose metadata record is intact but of a version
the build does not read now answers `StorageVersionMismatch { storage:
"keyed storage", .. }` instead of `InvalidCanonicalEncoding`, which stays
the answer for a missing or damaged record.

### `transaction_marker` files this release writes to are refused by 0.13

A `transaction_marker` format that is neither `single_barrier` nor `linked`
writes a new commit marker in a file this release creates: 12 bytes,
`"VCM4"` and the offset up to which the file was under a completed storage
barrier, in place of the 4-byte `"VCMT"`. It is what lets an open tell a
transaction torn by a power loss from damage
([What a marker proves](durability-model.md#what-a-marker-proves)). 0.13
releases refuse a file that holds one with `InvalidCommitMarker` and write
nothing to it. No setting writes the earlier marker. A file created by 0.13
is continued with the new one too: the first marker this release writes to
it follows a `sync_data` and names the whole file before it, and from then on
0.13 refuses the file. Reading such a file with this release changes nothing
in it; a file that 0.13 must go on reading has to be written by 0.13 alone.

What changes for such a format:

- After a power loss, a writer open or `open_recover` with `truncate_tail`
  ends the file before the first record that did not reach storage and keeps
  everything the last `sync()`, `commit_durable` or checkpoint covered.
  Earlier releases refused the file on every route when the marker of a
  `flush()` or `commit()` had arrived and part of a record before it had not.
- A writer open reads back, with their checksums, the records the newest
  marker does not name proven: at most what was written since the last
  barrier.
- A writer that commits with `flush()` or `commit()` and never syncs gets a
  `sync_data` before a marker once per 64 MiB written, and before its first
  marker when it opened a file with more than 1 MiB unproven.

### A log block can have a region of its own

New, nothing to change in existing code: `log_region = own` on a plain log
block of a format whose log is a region puts the block's records in a
region of their own (#153). The items: `BlockIdentity::with_own_log_region`
and `has_own_log_region`, `VarlitBlock::OWN_LOG_REGION` (default `false`),
`FormatSpec::own_log_regions`, `FormatSpec::log_region_of` and
`FormatSpec::MAX_OWN_LOG_REGIONS`. A format that uses it computes another
schema hash, so a build without it refuses the file; a format that does not
hashes as before. In such a file a record offset of an own region is
`region << 56 | position`, `record_map_from` resumes only from the start
and `verify_chain` only from genesis
([API reference](api-reference.md#a-log-region-of-a-blocks-own)).

### Replacing a keyed range from a batch

New, nothing to change in existing code: `VarlitFile::replace_keyed_range`
(also on `VarlitWriter`, and the generated `replace_<block>_range` on the
writer of a format with keyed storage) makes a key range hold exactly the
puts of a `KeyedBatch` (#92). It returns the new `ReplaceReport`; a batch
operation outside the range is refused with the new
`Error::KeyedBatchOutsideRange`. A `match` on `Error` already has a
wildcard arm, since the enum is `#[non_exhaustive]`
([API reference](api-reference.md#keyed-storage),
[design note](design/keyed-range-replace.md)).

### References between storage kinds

New, nothing to change in existing code: `RecordRef<T>`, `RecordRange<T>`,
`KeyRef<T>` and `MatrixRef<T>` are field types that name a log record, a
span of log records, a key in keyed storage or a region of a matrix block,
and `read_record_ref`, `read_record_range`, `read_key_ref` and
`read_matrix_ref` on `VarlitFile`, `VarlitReader` and `VarlitWriter` resolve
them, refusing a reference that names something else (#86). Three error
variants are new: `Error::ReferenceTypeMismatch`,
`Error::DanglingReference` and `Error::InvalidReference`
([API reference](api-reference.md#references-between-storage-kinds),
[design note](design/typed-references.md)).

### Batch writes are applied in key and tile order

`put_keyed_many` and `remove_keyed_many` (and the generated `_many`
methods) apply a batch a chunk of `KeyedStorage::batch_order()` items
(16,384 by default) at a time, each chunk sorted by key, and
`put_matrix_cells` puts a batch in tile order (#82). The result is the same
as before: a key given twice keeps its later value. What changes:

- A batch put or remove that fails while storing (an I/O error) may leave
  some items stored and others not, in no particular order, where it used
  to leave a prefix of the batch. Each key or cell holds its old value or
  its new one. Code that resumed a failed batch after the prefix it
  assumed stored must store the whole batch again.
- A keyed writer reserves the order, 16 bytes per entry, when it opens.
  `KeyedStorage::with_batch_order(0)` keeps the order given and reserves
  nothing.

New with it: `KeyedBatch<T>` and `put_keyed_batch` (generated
`put_<block>_batch`), a batch in buffers the caller owns, sorted whole, and
`put_matrix_region` (generated `put_<block>_region`)
([keyed storage](api-reference.md#keyed-storage),
[matrix API](api-reference.md#matrix-api)).

### Reading a keyed value in parts

New, nothing to change in existing code: `read_keyed_value_parts(key,
offset, buf, visit)` on `VarlitFile`, `VarlitReader` and `VarlitWriter`
(generated `read_<block>_value_parts`) reads a keyed value as stored, from
any offset, through a buffer of the caller's of any size, passing each
part to `visit` as a `KeyedValuePart`; it returns the value's length, or
`None` for a key with no record (#91). A value up to the record payload
limit no longer needs a buffer of its size
([keyed storage](api-reference.md#keyed-storage)).

### A hash chain over the log (experimental)

New, nothing to change in existing code: `hash_chain: sha256 | hmac_sha256
| custom(N);` in `varlit_format!` (`FormatSpec::with_hash_chain`) folds
every log record into a running hash whose head the file keeps (#99).
`chain_head`, `verify_chain`, `verify_chain_with` and `set_chain_hash` are
on `VarlitFile`; a block opts out with `hash_chain = off`. SHA-256 and
HMAC-SHA-256 need the new off-by-default `hash-chain` cargo feature, which
adds `sha2`; without it such a format answers
`Error::HashChainFeatureDisabled`. A function of the application's own
(ids 128 to 255, the `ChainHash` trait) needs no feature. New errors:
`HashChainFeatureDisabled`, `ChainHashRequired` and `ChainMismatch`. A
format that declares no chain hashes as before
([format author guide](format-author-guide.md#a-hash-chain-over-the-log-hash_chain),
[design note](design/log-hash-chain.md#implementation)).

### Variable blocks in positional slots

A variable block has no end marker of its own. 0.13 wrote one in a
positional slot (an element of `Vec<T>`, a field of a fixed block,
`Option<T>`, `[T; N]`, a tuple, a map key or value, one field of a key of
several fields) with nothing around it, so the next decode read it to the
end of the record: such a value read back only when the variable block
ended the record, and otherwise failed or came back changed (#196).

0.13.3 refused these values instead: a fixed or matrix block field holding
a variable block that is not the last field was a compile error, and an
encode that would put a byte after a variable block returned
`InvalidCanonicalEncoding`. 0.14 lifts both, since it writes and reads such
values.

| Change | Effect |
| --- | --- |
| Standalone codec (`encode_to_vec`, `encode_into`, `decode_from_slice` and the other `*_limited`/`*_accounted`/`*_into` forms) | A variable block in a positional slot is now `u64 length` followed by its bytes, in every slot, the last one included. Bytes such a value encoded to under 0.13 do not decode; a whole variable block and a variable block's field keep their bytes |
| New files | A format with a variable block in a positional slot writes the container marker `VARVF1/2/3` and the framed rule. 0.13 refuses such a file at open with `UnsupportedContainer`. Every other format writes `VARVE1/2/3` and the bytes it wrote before |
| Existing files | A `VARVE` file is read and appended to by the 0.13 rule, so what 0.13 read back from it still reads back. A value that rule cannot read back is refused with `InvalidCanonicalEncoding`, as in 0.13.3. `convert` keeps the source file's rule |
| `keyed_batch` | Refused with `InvalidFormatSpec` when the block holds a variable block in a positional slot and the file's rule differs from the codec's, as the batch encodes values without the file |
| Hand-built `BlockIdentity::new` | Carries no positional information: a new file of such a spec keeps the `VARVE` rule. Use `VarlitBlock::IDENTITY` or `varlit_format!` |

See [the spec](spec.md#variable-blocks-in-positional-slots).

### Other additions

New, nothing to change in existing code (details in the
[changelog](../CHANGELOG.md#0140-beta1---unreleased)):

- linked commits, `transaction_marker(on_flush | explicit, linked)`, under
  which `commit` and `flush` publish nothing and `commit_durable` (or
  `sync` under `on_flush`) publishes
  ([linked commit](durability-model.md#linked-commit));
- `VarlitWriter::push_batch` and `push_iter`, with `lend_batch_buffer` and
  `take_batch_buffer` (generated `push_<blocks>_in` and `push_<blocks>`);
- `committed_len`, `snapshot_status`, `verify_all_with_progress` on the
  native handles and `Page::resume`
  ([following a writer](api-reference.md#following-a-writer-with-a-native-reader));
- `checkpoint` on `VarlitFile`, `VarlitWriter` and the generated writers;
- `storage_stats()` and `StorageStats`
  ([counters](api-reference.md#storage-engine-counters));
- keyed placement per block, `keyed_storage = log | in_place`
  (`KeyedPlacement`, `BlockIdentity::with_keyed_placement`), which changes
  the computed schema hash of a format that uses it;
- in a file whose log is a region, `delete` of a keyed block kept in the
  log, `push_op` and `write_metadata` are accepted instead of refused.

### Behaviour fixed

- A record with a `HashMap` field is no longer refused with `LimitExceeded`
  when it fits the limit; it is accepted and refused at exactly the sizes
  the same record with a `BTreeMap` field is. `KeyedBatch::push` of such a
  block no longer fails once the batch holds more bytes than one record may;
  it fails only when the batch is full, with `"keyed batch bytes"`, as for
  any other block (#199).
- Crash recovery, as in 0.13.7: zeros in the place of a whole record header
  are a torn tail under every commit policy (0.13.6 failed every open with
  `InvalidCanonicalEncoding("duplicate native record sequence")`); under
  `transaction_marker`, an uncommitted record whose footer does not decode is
  cut like one whose checksum fails; a lock marker that is zero bytes
  followed by the rest of a marker is broken as stale under policies other
  than `Refuse`; a last record header with block version 0 is a torn tail
  like an all-zero one; and a record whose fields do not decode but whose
  checksum fails returns `ChecksumMismatch` instead of the decoding error
  (`InvalidCanonicalEncoding`, `InvalidCompressionHeader`,
  `InvalidCommitMarker` and the like). With a matching checksum the decoding
  error is returned as before. Only a tail is cut: a header of block version
  0 with an intact record after it (under `transaction_marker`, an intact
  commit marker) is damage, and damage before a verifying commit marker is
  refused on every route. A checksum mismatch between two
  commit markers, which 0.13.6 cut back to the first under
  `recovery: truncate_tail` and on writer opens with
  `IntegrityVerification::AtOpen`, deleting committed transactions, is now
  refused with `ChecksumMismatch` and nothing is cut. A last record whose
  footer is all zeros, with nothing intact after it, is a torn tail where
  the walk may stop before an unfinished record (under `record_footer` with
  an appended log, and under `recovery: truncate_tail`) instead of failing
  every open with `InvalidRecordFooter`. Classifying a damaged record reads
  its payload only within `max_record_payload_len` and charges what it reads
  to `max_scan_bytes`.
- A copy-on-write replacement (`replace_block`, `replace_rewrite`,
  `replace_fixed`, `defragment`) holds the single-writer lock on the
  published file from before publication, and an open keeps the lock its
  probe took, as in 0.13.7. A second writer that opened the file through a
  hard link while a replacement was being published could acquire it, and
  the first writer's next call then failed with `PublishedButRebindFailed`;
  it is now refused with `WriterLockHeld`. On Windows this publishes by a
  rename through the locked handle (POSIX semantics) instead of
  `ReplaceFileW`, so the published file keeps the replacement's security
  descriptor and attributes (read-only is still copied) and not the replaced
  file's; a volume without that rename still uses `ReplaceFileW`. See the
  [durability model](durability-model.md#single-writer-lock-on-the-native-file-object).
- A reader's open or `follow()` that a writer's recovery overtakes (the
  recovery cuts a crashed writer's tail below the length the reader
  measured) ends at the cut instead of returning `Io(UnexpectedEof)`, as in
  0.13.7.
- In a file whose log is a region, a writer and `open_recover` cut a torn
  storage append at the end of the file under every recovery policy: a
  header of any length, a header that does not decode with nothing after
  it, and zeros where a header should be when no intact record follows
  them. Zeros followed by an intact record are still refused, with
  `ChecksumMismatch` at the zeros.
- Appending to a `VARVE` file refuses a value that puts bytes after an
  unframed variable block with `InvalidCanonicalEncoding` and writes
  nothing, as 0.13.3 did; such a value could not be read back. A `KeyRef`
  to a key of a variable block is framed like the key itself.
- `snapshot_status` on a reader of a region file reports what `follow`
  adopts, also after a checkpoint has passed the reader's snapshot.
- Opening a log-only region file under read limits too tight for its ring
  returns `InvalidFormatSpec("the write-ahead ring is larger than the record
  payload limit")` instead of `SchemaHashMismatch`. The message lost the
  word "declared", since the ring may be the default one.
- An open of a region file frames the newest record the region's tail
  entry names and refuses, with `InvalidCanonicalEncoding`, an end, newest
  start or newest sequence that does not match it; `verify_all` refuses a
  record count that does not match the records walked. `diagnose_file`
  names the open's refusal `file.log_region.record_invalid`.

### Dependencies

`varlit-core` no longer depends on `windows-sys` (#76) and depends on
`tempfile` only for its tests (#79), and `varlit-macros` no longer depends
on `proc-macro-crate` (see [above](#facade-path-for-the-macros)). Nothing
in the API changes with them. The new `hash-chain` feature is the only one
that adds a dependency.

## 0.13.8

Update the Cargo dependency requirement to `0.13.8`. No API or file format
change. On Windows a rewrite again leaves the file with the access
control list it had: 0.13.7 published the rewritten file with the list its
directory hands down. See the
[durability model](durability-model.md#single-writer-lock-on-the-native-file-object).

## 0.13.7

Update the Cargo dependency requirement to `0.13.7`. No documented public
item changed and the file format is unchanged. Behaviour that changes: zeros
in the place of a whole record header, which a crash leaves when the file grew
and its bytes did not reach the disk, are a torn tail under every commit
policy: readers stop before them, a strict open returns `CorruptTail` and
`recovery: truncate_tail` cuts them, where 0.13.6 failed every open with
`InvalidCanonicalEncoding("duplicate native record sequence")`. Under
`transaction_marker`, an uncommitted record whose footer does not decode is
cut like one whose checksum fails instead of returning `InvalidRecordFooter`.
A lock marker that is zero bytes followed by the rest of a marker is broken
as stale under policies other than `Refuse`. A last record header with block
version 0 is a torn tail like an all-zero one, and a record whose fields do not
decode but whose checksum fails returns `ChecksumMismatch` instead of the
decoding error (`InvalidCanonicalEncoding`, `InvalidCompressionHeader`,
`InvalidCommitMarker` and the like); with a matching checksum the decoding
error is returned as before. Only a tail is cut: a header of block version 0
with an intact record after it (under `transaction_marker`, an intact commit
marker) is damage, and damage before a verifying commit marker is refused on
every route. A checksum mismatch between two commit
markers, which 0.13.6 cut back to the first under `recovery: truncate_tail`
and on writer opens with `IntegrityVerification::AtOpen`, deleting committed
transactions, is now refused with `ChecksumMismatch` and nothing is cut.
A last record whose footer is all zeros, with nothing intact after it, is
a torn tail where the walk may stop before an unfinished record (under
`record_footer`, and under `recovery: truncate_tail`) instead of failing
every open with `InvalidRecordFooter`. Classifying a damaged record reads
its payload only within `max_record_payload_len` and charges what it reads
to `max_scan_bytes`.

Also changed:

- A copy-on-write replacement (`replace_block`, `replace_rewrite`,
  `replace_fixed`, `defragment`) holds the single-writer lock on the
  published file from before publication, and an open keeps the lock its
  probe took. A second writer that opened the file through a hard link while
  a replacement was being published could acquire it, and the first writer's
  next call then failed with `PublishedButRebindFailed`; it is now refused
  with `WriterLockHeld`. On Windows this publishes by a rename through the
  locked handle (POSIX semantics) instead of `ReplaceFileW`, so the published
  file is the replacement itself: it is given the replaced file's access
  control list and read-only attribute before the rename, and not its owner,
  audit list, other attributes or alternate data streams; a volume without
  that rename still uses `ReplaceFileW`. See the
  [durability model](durability-model.md#single-writer-lock-on-the-native-file-object).
- A reader's open or `follow()` that a writer's recovery overtakes (the
  recovery cuts a crashed writer's tail below the length the reader
  measured) ends at the cut instead of returning `Io(UnexpectedEof)`.
- A file that 0.14 created with its log in a shared region, or with keyed
  storage metadata of version 9 or 10, is refused with
  `StorageVersionMismatch` (`storage: "log region"` or `"keyed storage"`).
  0.13.6 refused the first with `SchemaHashMismatch` and the second with
  `InvalidCanonicalEncoding("keyed storage metadata is missing: the file's
  creation did not finish; create it again")`. The files are still refused
  and left unchanged. The first needs a spec with a pinned schema hash; with
  `schema_hash` left 0 such a file still reads as an empty append log.

## 0.13.6

Update the Cargo dependency requirement to `0.13.6`. No documented public
item changed and the file format is unchanged. Behaviour that changes: under
a `WriterLockBreakPolicy` other than `Refuse`, a lock marker cut short while it
was written is broken as stale instead of returning `WriterLockMalformed`
(#219); and a writer or `open_recover` cuts off a storage append whose header
was only partly written, from four header bytes on, instead of returning
`CorruptTail` (#220).

## 0.13.5

Update the Cargo dependency requirement to `0.13.5`. No documented public
item changed and the file format is unchanged. Behaviour that changes: a
`transaction_marker` file whose published end has one blank slot beside one
that fails its checksum, which a crash during the first slot write after
`defragment` or `replace_block` leaves, now reads to its last commit; 0.13.3
and 0.13.4 showed fresh readers no records until a writer opened it (#218).

## 0.13.4

Update the Cargo dependency requirement to `0.13.4`. No documented public
item changed and the file format is unchanged. Behaviour that changes: a file
whose last record is a matrix or keyed storage record that runs past the end
of the file, which a writer killed inside that append leaves, now opens.
Readers stop before the record, and a writer or `open_recover` cuts it off;
0.13.3 refused every open of such a file with `CorruptTail` (#214).

## 0.13.3

Update the Cargo dependency requirement to `0.13.3`. No documented public
item changed and the file format is unchanged. Behaviour that changes:

- `VarlitFile::open_lazy` and `open_recover` (and `open_recover_with_report`)
  now take the liveness bit like `open`: in a `liveness: footer_flags`
  format, `opened_after_crash()` reports an abandoned predecessor on these
  routes too, and under `recovery: mark_tail` `open_recover` keeps a crashed
  writer's tail marked dead instead of truncating it. Its `RecoveryReport`
  then counts the kept records in `records_preserved`, and `recovered_len`
  is the length after the marking commit (#193).
- A value that would put bytes after a variable block is refused before
  anything is written (see below, #196).
- A record with a `HashMap` field is no longer refused with `LimitExceeded`
  when it fits the limit; it is accepted and refused at exactly the sizes
  the same record with a `BTreeMap` field is (#199).

### A variable block is refused where it cannot be read back

A derived `kind = "variable"` block is its field records and nothing else,
with no length or terminator of its own, and its decode reads records until
its input ends. Where something followed it, `push` and `encode_to_vec`
succeeded and every later read failed: a `Vec` of two variable blocks read
as `InvalidCanonicalEncoding("duplicate variable field")`, and a fixed block
with a variable block before another field as `UnexpectedEof` (#196). Such
values are now refused before anything is written. The wire format does
not change: every value that read back before encodes to the same bytes.

A variable block reads back where nothing follows it in a bounded region:

- a whole record, or a field of a variable block (each field has its own
  length);
- the last field of a fixed or matrix block. A fixed or matrix block whose
  field holding a variable block is not its last, directly or inside an
  `Option`, `Vec`, array, map or tuple, through a type alias or not, is a
  compile error ("holds a variable-kind block ... can only be the last
  field"). A fixed block that ends in a variable block reads to its end in
  turn, and follows the same rules as a variable block;
- the only element of a `Vec<T: VarlitBlock>`, `[T; 1]`, the last element
  of a tuple, the value of a map's only entry, or an `Option`'s value.

A `Vec` or map of variable blocks therefore holds at most one element or
entry, a map may not use one as its key, and an array of them has length 0
or 1. The encode of a value that puts any byte after a variable block
returns `Error::InvalidCanonicalEncoding` ("a variable-kind block has no
length of its own ...") and nothing is written: `push` and the batch pushes
return the error and the file is unchanged. To store several, make the
element type `kind = "fixed"` (it reads its fields in order) or wrap each in
a variable block field of its own.

## 0.13.2

Update the Cargo dependency requirement to `0.13.2`. No public item changed
and the file format is unchanged. Calls that could already fail fail in more
cases:

- Opening a matrix file whose stored extents exceed the format's declared
  matrix limits returns the limit error `create` returns, and one whose
  stored extents do not match the length of its metadata record returns
  `InvalidMatrixLayout`.
- A native or stream open that starts from an anchor counts the records
  before the anchor toward `max_records` and returns `LimitExceeded` past it;
  a stream reader's `follow` returns `LimitExceeded` where it stopped without
  an error.
- `merge_keyed_files`, `compact_keyed_files`, their `_with_key_limit` forms
  and `compact_keyed_file` return an `Io` error of kind `NotFound` when the
  name of their temporary file no longer names the file they created.
- `replace`, `replace_block`, `replace_rewrite`, `replace_fixed` and
  `defragment` return `PublishedButRebindFailed` when the file found at the
  writer's path after the rename is not the one published.
- A writer's open fails with the read error when a read inside the file fails
  while it checks a publication it would reject, instead of counting the read
  as a mismatch.

## 0.13.1

Update the Cargo dependency requirement to `0.13.1`. No public item changed.
Calls that could already fail fail in more cases:

- `put_keyed` and `put_keyed_many` (and the generated `put_<block>` and
  `put_<block>_many`) return `LimitExceeded` for a keyed value longer than
  the format's record payload limit, before anything is written. 0.13.0
  stored it, and readers could not read it.
- `FormatSpec::validate`, and so `create` and `open`, return
  `InvalidFormatSpec` for a format with keyed storage and more than 64 keyed
  block types, and for a format with keyed storage or matrix blocks whose
  declared `ring_bytes` exceeds its record payload limit. `varlit_format!`
  refuses more than 64 keyed block types in a `keyed_storage` format at
  compile time.

## 0.13.0

Update the Cargo dependency requirement from `0.12.1` to `0.13.0`. Cargo does
not cross a pre-1.0 minor version automatically. Rust 1.95 remains the minimum
supported version. This release has breaking changes:

- Typed reads decode into a value the caller owns (see
  [caller-owned decoding](#caller-owned-decoding)).
- Matrix storage is tiled and the `VMAT` layout is removed. A matrix spec's
  schema hash now includes its tile shape, so matrix files written by 0.12.x
  are refused (with `SchemaHashMismatch` when the format declares a schema
  hash); recreate them.
- The stream `.vks` state sidecar is removed (see
  [stream state sidecar removal](#stream-state-sidecar-removal)). A stream file
  carries its durable boundary in a `VPUB` header block; stream files written
  by earlier versions open as they are. Earlier versions are not tested
  against stream files written by 0.13.0.
- `DeviceFlush` chooses whether durable syncs also flush the drive cache
  (`Full`, the default, or `Os`; see
  [drive cache flush](durability-model.md#drive-cache-flush-deviceflush)).
  `FileMatrixDurabilityBarrier` is no longer a unit struct: write
  `FileMatrixDurabilityBarrier::default()`.
- The public surface is narrowed and made extensible (see
  [API stability](#api-stability)): most public enums and output, option and
  descriptor structs are `#[non_exhaustive]`, descriptors are built with
  `new(..)`, internal constants and helpers moved to the hidden
  `varlit::__private`, three internal traits are sealed, and the facade pins
  its two implementation crates to the exact same version.
- The indexed primary is removed (see
  [indexed primary removal](#indexed-primary-removal)). Indexed files are not
  converted: read their data with the release that wrote them and rewrite it
  as a native file, a stream or a matrix.

VCHK and experimental STREUSE2 formats are unchanged. In a format with data
checksums, a variable record longer than 64 KiB is now written with a CRC per
64 KiB chunk (a `VRCK` table inside the payload, marked by a new record flag);
0.12.x refuses that flag as unknown. Stricter validation can reject damaged metadata that an
older reader accepted.

| Addition | Application use |
| --- | --- |
| Generated `check_file`, `check_file_with_resource_limits`; `FileCheckReport` | Inspect API-produced files with automatic typed registry coverage and explicit violated/unverified conditions |
| `FormatSelfTest::run_strict` | Require every declared block sample, strict read checks, no warnings or skipped steps; existing `run` is preserved |
| `ReadValidation` and `ReadLimits::with_read_validation` | Select data CRC and additional structure checks independently; leave unset to retain existing behavior |
| `ReadLimits::read_validation` and `effective_read_validation` | Inspect the optional override and resolve record-payload checks against the stored integrity policy |
| `ChunkedBytes::decoded_len` and `stream_range` | Read a selected decoded range with a fixed caller buffer after whole-output admission/refusal |
| `ChunkedBytes::decode_into` | Write the whole payload to an `io::Write`, buffering one chunk and writing only chunks that passed their length and CRC checks |
| `Decoder::decode_value` | Compose custom codecs with checked decoder identity and retained input/budget authority |
| `TryClone::{try_clone, try_clone_slice}` | Clone supported owned values with allocation refusal and partial-output cleanup |
| `try_box`, `try_box_uninit`, `try_box_with` | Return Box allocation refusal; optionally reserve before initialization |
| `ScanCancellationToken::try_new` | Create a cancellation token with a fallible shared allocation |
| `Error::BufferTooSmall`, `InvalidChunkedRange` | Distinguish empty streaming scratch from an invalid decoded range |
| `Error::ErrorContextAllocationFailed`, `AllocationFailureContext` | Preserve completed or uncertain publication facts when detailed error storage is refused |

`ReadLimits` and `Error` were already non-exhaustive. Existing `Clone`, token
`new`/`default` and convenience builders keep their original contracts. Internal
shared owners now use fallible allocation through a private `triomphe` dependency;
no dependency-specific owner type is exposed in place of a public std `Arc`.



### API stability

0.13.0 is the release where the public surface can change, so it is narrowed
here to let later releases add to it without breaking callers.

- **`#[non_exhaustive]`** on the policy, status and diagnostic enums (for
  example `CommitPolicy`, `IntegrityPolicy`, `CompressionPolicy`,
  `RecoveryPolicy`, `DeviceFlush`, `WireType`, `FileCheckStatus`,
  `MatrixCorruptionKind`) and on the output, option and descriptor structs
  (for example `RecoveryReport`, `AppendInfo`, `BatchAppendInfo`,
  `SnapshotStatus`, `FormatSpec`, `BatchOptions`, `StreamOptions`,
  `ScanOptions`). A `match` on one of these enums needs a `_` arm; fields
  stay readable. `BlockKind` is not marked: generated code matches on it.
- **Constructors instead of struct literals.** Descriptor types build with
  `new(..)` taking every field in declaration order: `BlockDescriptor`,
  `FieldDescriptor`, `MatrixBlockDescriptor`, `MatrixDimensionDescriptor`,
  `MatrixCommitDescriptor`, `MatrixAuxDescriptor`, `VariableCompression`, the
  layout descriptors (`LayoutSpec`, `LayoutPartDescriptor`,
  `SegmentDescriptor`, `FileHeaderDescriptor`, `LeadInDescriptor`,
  `FooterDescriptor`, `MetadataDescriptor`, `RawRegionDescriptor`,
  `LayoutFieldDescriptor`, `LayoutFinalize`) and the layout writer inputs
  (`SegmentWrite`, `SegmentWriteStream`, `LayoutFieldValue`). In a
  `&'static [...]` argument, wrap the array in `const { .. }`.
- **Builders for options:** `BatchOptions::new(max_records, max_bytes)`,
  `with_max_records`, `with_max_bytes`; `StreamOptions::with_limits`;
  `ScanOptions::with_progress`, `with_cancellation`;
  `ScanProgressOptions::with_every_records`, `with_every_bytes`;
  `FormatSpec::with_schema_hash` replaces `FormatSpec { schema_hash, ..spec }`.
- **Moved to the hidden `varlit::__private`:** the internal block ids
  (`COMMIT_BLOCK_ID`, `TOMBSTONE_BLOCK_ID`, `OP_BLOCK_ID`, `SEGMENT_BLOCK_ID`
  and the rest), `RECORD_MUTABLE_FLAG_DEAD`, `FIELD_INLINE`, `try_box`,
  `try_box_uninit`, `try_box_with`, and the items generated code uses
  (`FieldsCodec`, `RecordField(s)`, `RecordValidator`, `BuiltinCodec`,
  `BulkCodec`, `BulkField`, `encode_field_in_place`, `view_set`,
  `view_wire_mismatch`). Nothing in `__private` is covered by semantic
  versioning.
- **Hidden and unstable:** `FormatSpec::effective_layout()` and the
  `LayoutPlan*` types.
- **Sealed:** `RecordDirectory`, `MatrixNumeric` and `LengthPrefix` can no
  longer be implemented outside the crate.
- **Feature renamed:** `scalable-fault-injection` is now
  `__test-fault-injection`, test infrastructure only.
- **Exact pins:** `varlit` depends on `varlit-core` and `varlit-macros` with
  `=` requirements, because generated code relies on the matching core.

### Removed and changed during the 0.13 pre-releases

| Removed | Use instead |
| --- | --- |
| `write_matrix_sidecar`, `read_matrix_sidecar`, `read_matrix_sidecar_with_generation`, `matrix_sidecar_resume_signal`, `matrix_verified_sidecar_resume_signal`, `matrix_verified_sidecar_resume_signal_with_generation` (on `VarlitFile`, `VarlitReader`, `VarlitWriter`) and `MatrixSidecarManifest` | `matrix_resume_signal(category)` for commit progress; keep resume state in your own records or matrix aux, which publish with the matrix. Existing sidecar files are not read; delete them |
| `MatrixResumeSignal::{ResumeAvailable, RestartRecommended, DiscardRecommended}` | `MatrixResumeSignal::{Clean, Partial}` from `matrix_resume_signal` |
| `MatrixRecoveryAction::DiscardSidecar`, `MatrixCorruptionKind::Sidecar` | Nothing: there is no matrix sidecar to discard or report |
| `Error::{InvalidMatrixSidecar, MatrixSidecarMismatch, MatrixSidecarChecksumMismatch}` | Nothing: no API returns them |
| `matrix_generation_path()` on `VarlitFile`, `VarlitReader`, `VarlitWriter` and generated handles | `path()`: the matrix and its write-ahead ring live in the primary file |
| Generated `AppFormat::read_payload`, `read_payload_limited`, `read_logical_payload`, `read_logical_payload_limited`, `read_logical_payload_with_resource_limits`; hidden `RecordIndexEntry::__read_payload`, `__read_payload_limited`, `__read_logical_payload_limited` | `read_payload_into(&entry, &mut buf)` / `read_logical_payload_into(&entry, &mut buf)` on an open handle. For ceilings, open with `open_readonly_with_limits` / `open_reader_with_limits` and set `record_payload` / `logical_payload`; the read is bound to the opened object, not to whatever the path names now |
| `AllocationFailureContext::PublishedIndex` | Nothing: no operation produced it |
| `FormatSpec::with_matrix_ring_bytes(bytes)`, `FormatSpec::matrix_ring_bytes()`, the `FormatSpec::matrix_ring_bytes` field | `FormatSpec::with_ring_bytes(bytes)` and `ring_bytes()`: one ring setting for matrix blocks, keyed storage, or the ring they share. `ring_bytes: N;` in `varlit_format!` is unchanged |
| `KeyedStorage::with_ring_bytes(bytes)`, the `KeyedStorage::ring_bytes` field | `FormatSpec::with_ring_bytes(bytes)`: `spec.with_keyed_storage(KeyedStorage::IN_PLACE).with_ring_bytes(bytes)` |
| `matrix_cell_payload::<T>(key) -> Result<Vec<u8>>` (on `VarlitFile`, `VarlitReader`, `VarlitWriter`) | `matrix_cell_payload_into::<T>(key, &mut out)`: `out` is cleared and ends the cell's `SLOT_STRIDE` bytes; the same `MaterializedBytes` limit applies |
| `read_matrix_aux(name, offset, len) -> Result<Vec<u8>>` (on `VarlitFile`, `VarlitReader`, `VarlitWriter`) and generated `read_<aux>_aux(offset, len)` | `read_matrix_aux_into(name, offset, len, &mut out)` and generated `read_<aux>_aux_into(offset, len, &mut out)` |
| `LayoutReader::read_metadata(index)`, `read_metadata_range(index, offset, len)`, `read_raw(index)`, `read_raw_range(index, offset, len)` and the generated layout reader's forwards and per-segment `read_<segment>_metadata`, `read_<segment>_metadata_range`, `read_<segment>_raw`, `read_<segment>_raw_range` | The same names with `_into`, taking `&mut Vec<u8>` last and returning `Result<()>`; the same `MaterializedBytes` and `RecordPayloadLen` limits apply |

| Before | Now |
| --- | --- |
| A format with matrix blocks and keyed storage whose ring was set through the API: the larger of the matrix ring and keyed storage's ring (2 MiB by default) | The declared `with_ring_bytes` value exactly; unset, the larger of the two defaults as before. Through `ring_bytes: N;` it was already `N`. Schema hashes and file layouts are unchanged |
| `FormatSpec::with_ring_growth_percent(p)` with `p > 100` clamped to 100 | Refused by `validate()` (so by every create and open) with `InvalidFormatSpec("ring growth must be 0 to 100 percent of the file")` |
| `VarlitBlock::IDENTITY: (u32, Option<Endian>, bool, u64)`; `FormatSpec::block_identities: &[(u32, Option<Endian>, bool, u64)]`; `block_identity(id) -> Option<(..)>` | `BlockIdentity`: `BlockIdentity::new(id, endian, keyed, fingerprint)`, read with `id()`, `endian()`, `is_keyed()`, `fingerprint()`. `&[MyBlock::IDENTITY]` is unchanged. The computed schema hash is the same |
| `varlit::FieldWalk`, `varlit::matrix_default_tile`, `varlit::MATRIX_DEFAULT_TILE_BYTES` | Hidden in `varlit::__private` (generated code only). Read a block's tile with `MatrixBlockDescriptor::effective_tile()` or `VarlitMatrixBlock::TILE` |
| Struct literals of `BlockResidencyDescriptor`, `BlockCompressionDescriptor`, `ReadValidation`, `LayoutTailInfo`, `LayoutSegmentInfo`, `MatrixCommitEvent` | `BlockResidencyDescriptor::new(block_id, resident)`, `BlockCompressionDescriptor::new(block_id, compression)`, `ReadValidation::new(data_crc, structure)` (or its constants), `LayoutTailInfo::new(offset, file_len, kind)`, `LayoutSegmentInfo::new(name)` then set the public fields, `MatrixCommitEvent::new(block_id, category, key, slot_offset, slot_len)`. In a `&'static [..]` argument, wrap the array in `const { .. }` |
| Exhaustive `match` on `Endian`, `LayoutPreset`, `SegmentRepeat`, `LayoutPartKind`, `LayoutBytesSource`, `LayoutFieldType`, `LayoutFieldSource`, `LayoutAnchor`, `LayoutValue`, `TaggedValue`, `ChunkLayout` | Add a `_` arm: these enums are `#[non_exhaustive]` |
| Struct literals or exhaustive patterns of `BlockEvent`, `ImmediateEvent`, `Anchor`, `LayoutSegmentInfo`, `LayoutTailInfo`, `AdapterTailStatus`, `Diagnostic`, `FormatDiagnostics`, `SchemaBlockDescriptor`, `SchemaFieldDescriptor`, `BatchAppendError`, `Page`, `MatrixPage`, `RecordPage`, `HeaderSlots`, `GrowingMatrixDimension`, `MatrixRegion` | Read the fields or use `..` in patterns; these are `#[non_exhaustive]` outputs. Build `HeaderSlots`, `MatrixRegion` and `AdapterTailStatus` with their existing `new(..)`, and declare a growing dimension with `FormatSpec::with_growing_matrix_dimension(name, rows_per_chunk)` |
| Public fields of `FormatSpec` (`spec.magic`, `spec.blocks`, `spec.read_limits`, `spec.index_policy`, ...) | Getters of the same name: `spec.magic()`, `spec.blocks()`, `spec.read_limits()`, `spec.index_policy()`, ... Set through the `with_*` methods; `with_version(version)` and `with_endian(endian)` are new for the two settings that had none. `spec.ring_bytes` is `ring_bytes()`; `spec.anchors` is `effective_anchors()`; the declared `ring_growth_percent` is no longer readable, `ring_growth_percent()` returns the effective share. Assigning a field (`spec.endian = ..`) becomes `spec = spec.with_endian(..)` |
| Public fields and struct literals of `IndexPolicy` (`IndexPolicy { header_tails: true, .. }`, `policy.keyed_offset_chain`) | `IndexPolicy` is `#[non_exhaustive]`: build from its constants or `IndexPolicy::new(..)` and the `with_*` setters, read with `scan_on_open()`, `checkpoint_on_flush()`, `block_offset_chain()`, `keyed_offset_chain()`, `segment_on_flush()`, `open_digest_on_flush()`, `header_tails()` |
| `KeyedStorage { free_space_permille, change_budget }` fields and literals; `KeyedStorage::budget()` | `#[non_exhaustive]`: `KeyedStorage::IN_PLACE.with_free_space_percent(p).with_change_budget(b)`, read with `free_space_percent()` (percent, not permille) and `change_budget()` (renamed from `budget()`; the effective budget, 64 MiB when unset) |
| Public fields, struct literals and `Default` of `RecordIndexEntry` (`entry.block_id`, `entry.record_offset`, `RecordIndexEntry::default()`) | `#[non_exhaustive]`, read-only: `block_id()`, `block_version()`, `sequence()`, `record_offset()`, `payload_offset()`, `payload_len()`, `footer_offset()`, `prev_same_block_offset()`, `prev_same_key_offset()`, `is_committed()` (was `committed`). Page buffers start from `RecordIndexEntry::EMPTY` (`vec![RecordIndexEntry::EMPTY; n]`). `flags`, `checksum`, `uncompressed_len_hint` and `mutable_flags` have no getter: use `is_compressed()`, `is_chunked()`, `is_dead()`. Entries can no longer be forged or edited outside the crate |
| `MatrixKey { scan, ch }` literals and `key.scan`, `key.ch` | `MatrixKey::new(row, col)` (unchanged) and `key.row()`, `key.col()`: the first and second declared dimension |
| Generated `AppReader::from_inner(reader) -> AppReader`, and the same for `AppWriter`, `AppLayoutReader`, `AppLayoutWriter`, `AppStreamReader` and `AppStreamWriter` | `from_inner(handle) -> Result<Self>` on all six |
| Generated `from_inner` wrapped any handle | Each refuses a handle whose spec has another magic (`Error::InvalidMagic`) or another computed schema hash (`Error::SchemaHashMismatch`); limits may differ. `AppFormat::open_reader`, `open_layout_reader`, `open_stream_reader` and the other generated constructors are unchanged. `LayoutSegmentInfo` wrappers (`AppPartInfo::from_inner`) hold no spec and still wrap any value |

`ReadLimits::max_sidecar_len`, `with_max_sidecar_len` and the DSL key
`limits { sidecar: .. }` are removed with the sidecar API; delete the
`sidecar: ..;` line from a format's `limits` block. `VarlitFile::prime_keyed_tails` is now `#[doc(hidden)]`, like
`VarlitWriter::prime_keyed_tails`: generated writers call it from `from_inner`.

Added in the same release, so the builder, the handles and the generated
wrappers reach the same things:

| Addition | Use |
| --- | --- |
| `FormatSpecBuilder::keyed_storage`, `ring_bytes`, `ring_growth_percent`, `anchors`, `device_flush` | The builder forms of `FormatSpec::with_keyed_storage`, `with_ring_bytes`, `with_ring_growth_percent`, `with_anchors` and `with_device_flush`; a built spec now reproduces every setting a generated spec carries |
| `VarlitReader::keyed_storage_stats`, `VarlitWriter::keyed_storage_stats`, generated reader and writer `keyed_storage_stats` (keyed-storage formats) | As `VarlitFile::keyed_storage_stats`, without going through `file()` |
| Generated reader `inner(&self) -> &VarlitReader` | Borrow the wrapped reader, as the generated writer's `inner()` does |
| `VarlitStreamReader::spec()`, `VarlitStreamWriter::spec()` | The spec a stream handle was opened with, as `VarlitReader::spec()` and `LayoutReader::spec()` return theirs |
| `VarlitFile::metadata_into(key, &mut out)`, `VarlitReader::metadata_into`, `with_directory(&dir)?.metadata_into` | `metadata(key)` into the caller's buffer; `false` with `out` empty when the key has no value |

### Caller-owned decoding


**Breaking.** A read
that returned a decoded block now takes `out: &mut T` and decodes into it,
reusing the vectors and strings `out` already owns. A steady read loop keeps one
`out` and one `scratch` alive and allocates nothing per record once both have
grown to the largest record they hold. `scratch` holds unchunked records and the
small fields of chunked ones; large byte and numeric fields of a chunked record
are read straight into `out`. File bytes, schema fingerprints and
materialization limits are unchanged; an in-place decode is charged exactly what
a fresh decode is charged and is refused at the same limit.

| Before | Now |
| --- | --- |
| `VarlitFile::blocks::<T>()` / `VarlitReader::blocks::<T>() -> Result<BlockVec<T>>` | `blocks::<T>(&mut payload, &mut out) -> Result<Page>`, continued with `blocks_from::<T>(page.next?, &mut payload, &mut out)`; see [paged reads](api-reference.md#reading-a-block-type-page-by-page). A `BlockVec<T>` remains at `with_directory(&dir)?.blocks::<T>()`; `decode_blocks_into` collects every record |
| Generated `<plural>() -> Result<BlockVec<T>>` for a block without a key (resident reader and writer) | `<plural>_page(&mut payload, &mut out) -> Result<Page>` and `<plural>_page_from(cursor, &mut payload, &mut out)`. A keyed block's accessor is now `<plural>_by_key()` (`KeyedBlockVec`) and a stream reader's `<plural>_cursor()` (`StreamingBlocks`) |
| `BlockVec::get(i) -> Result<Option<T>>` | `get(i, &mut out) -> Result<bool>` |
| `BlockVec::get_into(i, &mut payload) -> Result<Option<T>>` | `get_into(i, &mut payload, &mut out) -> Result<bool>` |
| `BlockVec::iter()` / `BlockIter` (an `Iterator`) | `cursor()` / `BlockCursor::next_into(&mut out) -> Result<bool>` |
| `KeyedBlockVec::get(&k) -> Result<Option<T>>` | `get(&k, &mut out) -> Result<bool>` |
| `StreamingBlocks<T>`: `Iterator<Item = Result<T>>` | `next_into(&mut out) -> Result<bool>`; no longer an `Iterator` |
| `read_block_at::<T>(offset) -> Result<T>` | `read_block_at::<T>(offset, &mut scratch, &mut out) -> Result<()>` |
| `decode_block_into::<T>(&entry, &mut scratch) -> Result<T>` | `decode_block_into::<T>(&entry, &mut scratch, &mut out) -> Result<()>` |
| `read_header_block::<T>() -> Result<Option<T>>` | `read_header_block::<T>(&mut out) -> Result<bool>` |
| `read_matrix_cell::<T>(key) -> Result<T>`, generated cell getters | `read_matrix_cell::<T>(key, &mut out) -> Result<()>` |
| experimental `MatrixReader::get::<T>(key) -> Result<T>` | `get::<T>(key, &mut out) -> Result<()>` |
| `decode_blocks_into(&mut Vec<T>)` (cleared, then pushed) | same signature; existing elements are decoded into, the vector only grows past its old length |

`false` means "absent" (no record at that index, key or header slot, or end of
walk) and leaves `out` untouched. After an error `out` is a valid value with
unspecified contents.

### Durability and reads

| Change | Effect |
| --- | --- |
| `transaction_marker(<mode>, linked)` (`TransactionMarkerMode::{OnFlushLinked, ExplicitLinked}`, `CommitPolicy::linked`, `LINKED_COMMIT_BOUND`) | Stream-style commits for native files: one barrier per `commit_durable`, no record footer, and opens whose cost does not grow with the file or any transaction. Requires anchors; refuses segments, open digests, header tails, `mark_tail`, matrix blocks, keyed storage and record replacement. See [durability model](durability-model.md#linked-commit) |
| `transaction_marker(<mode>, single_barrier)` (`TransactionMarkerMode::{OnFlushSingleBarrier, ExplicitSingleBarrier}`, `CommitPolicy::single_barrier`) | `commit_durable` with one storage barrier instead of two; open verifies the newest transaction before committing it. Opt-in; requires `crc32_with_header`. See [durability model](durability-model.md#single-barrier-commit) |
| Stream `sync()` | One storage barrier per sync: a sync marker closes the records since the last sync, `sync_all` makes them durable, and the end is then written into the file's `VPUB` block (one 24-byte write, made durable by the next barrier). Readers open at that end and verify the markers after it; a writer open recovers automatically. See [stream state sidecar removal](#stream-state-sidecar-removal) |
| `MmapPayloads::decode_block_into(&entry, &mut scratch, &mut out)` | Decode straight from a read-only mapping, with the same id/version, checksum, length and materialization checks as the copying read |
| Tiled matrix storage | Cells live in tiles of the spec's `tile = [rows, cols]` shape and are overwritten in place through a write-ahead ring inside the file; overwrites do not grow the file (`overwrites_keep_the_file_size_and_new_tiles_add_one_tile`). A reader that falls behind the ring gets `SnapshotExpired`. The `VMAT` layout and its generation log are removed; 0.12.x matrix files are refused (with `SchemaHashMismatch` when the format declares a schema hash). `FormatSpec::with_matrix_ring_bytes` sets the ring size. See [durability model](durability-model.md#matrix-storage-and-publication) |
| Matrix settings and errors left from `VMAT` | Removed: `MatrixMetadataResidency`, `MatrixMetadataVerification` and the `ReadLimits` matrix residency, verification, generation-cache and directory-cache fields, setters and accessors; `FormatSpec::matrix_fatal_forensics` and `with_matrix_fatal_forensics()`; `compact_matrix()`; `matrix_recovery_report()`; `matrix_storage_diagnostics()` and `MatrixStorageDiagnostics`; the zero-range and sparse-zeroing accessors of `MatrixRecoveryReport`; and the error variants `MatrixCommitQuarantined`, `MatrixFatalCorruption`, `MatrixChunkNotReopenable`, `MatrixChunkClosed`, `InvalidMatrixChunk` and `MatrixDimensionMismatch`. Open runs no matrix verification; `verify_matrix_metadata()` checks tiles on request and returns a `MatrixRecoveryReport`. `matrix_generation_path()` was removed (it returned `path()`). See [migration guide](migration-guide.md#upgrading-from-0121-to-0130) and [recovery model](recovery-model.md) |
| `diagnose_file` on a matrix file | Runs `verify_matrix_metadata()` and reports each finding as `file.matrix.recovery_finding`; a failed verification is the error `file.matrix.verification_failed`. It previously reported no matrix findings |
| `unsafe mmap_payload_range(records)`, `record_count()` (`VarlitFile`, `VarlitReader`) | Map only the records at resident positions `records`. `MmapLen`, `Records` and `IndexBytes` are charged for the range, not the file; a following reader maps only `seen..record_count()?`. Out-of-range positions return `MmapRecordRangeOutOfBounds` |

Additions supporting this:

| Addition | Use |
| --- | --- |
| `VarlitEmpty` (`T::empty()`) | A starting value for `out`; derived for every `VarlitBlock` and finite key, implemented for scalars, `String`, `Vec`, `Option`, arrays, maps and tuples up to 4. A hand-written `VarlitBlock` used as an output implements it itself |
| `VarlitDecode::decode_varlit_into` | In-place decode hook; the default decodes a fresh value and assigns it. Derived blocks, `Vec` of fixed-width values, `Vec<u8>`, `String`, `Option`, `Vec<String>` and record sequences override it to reuse capacity |
| `Decoder::decode_value_into`, `decode_nested_into`, `decode_from_slice_limited_into`, `decode_from_slice_accounted_into`, `decode_from_slice_into` | In-place counterparts of the value decodes, through the same checked decoder frame and budget |
| `Vec<T: VarlitBlock>` as a block field | Whole records as one field (compound-array layout), bounded and fallible like other sequences. In 0.13 a `Vec` of a variable block read back only when it held at most one element; 0.14 frames each element ([variable blocks in positional slots](#variable-blocks-in-positional-slots)) |

### Lazy open and explicit scan selection

`VarlitFile::open_readonly_lazy`, `VarlitFile::open_lazy`, their report variants,
and the `VarlitWriter` lazy facade now return errors without an automatic full
scan. This is a behavior change with unchanged signatures and file bytes.
The selected summary is header tails when declared, otherwise the trailing digest.

Callers can match `LazyOpenMetadataUnavailable { metadata }` or
`LazyOpenVerificationRequiresScan` and choose `open_readonly_scan` / `open_scan`.
Other errors retain their variants. Directory-free `reopen_readonly` uses the
same strict lazy policy. Explicit scans also return errors on failure;
a writer scan can perform normal uncommitted-tail recovery.

To retain the previous automatic behavior, use `open_readonly_lazy_or_scan` or
`open_lazy_or_scan`, optionally suffixed `_with_report`. These opt-in APIs can
report `LazyOpenSource::FullScan`. Normal native `open`/`open_readonly` scan APIs
and stream constructors retain their existing selection and return types.
See the [API contract](api-reference.md#an-open-that-reads-no-record).

### Indexed primary removal

**Breaking.** The indexed primary — a native file plus a `.vki` sidecar holding
a disk B-tree of the latest record per key — is removed. Updating keyed records
grew its files without bound, and it could never reclaim superseded versions.
The replacement design is [bounded keyed storage](design/bounded-keyed-storage.md);
it is not implemented.

| Removed | Use instead |
| --- | --- |
| `VarlitIndexedWriter`, `VarlitIndexedReader`; generated `create_indexed_writer`, `open_indexed_writer`, `restore_indexed_writer`, `open_indexed_reader` and the `<Format>IndexedWriter` / `<Format>IndexedReader` types | Stream handles (`create_stream_writer`, `open_stream_writer`, `open_stream_reader`) for append and follow; resident handles (`create_writer`, `open_reader`, `keyed_blocks`) for lookup by key |
| `rebuild_disk_index`, `rebuild_disk_index_with_progress`, `DiskIndexRebuildReport` and the generated `rebuild_disk_index` | None: stream files need no rebuild |
| Lookup by key on a sidecar: generated `get_<block>`, `lookup_entry`, `historical_distinct_keys`, indexed `compact_index` | Resident `keyed_blocks::<T>()?.get(&key, &mut out)` or the generated `<blocks>()?.get(&key, &mut out)` |
| `DiskIndexPlan`, `DiskIndexedBlock`, `DiskIndexEntry`, `DiskIndexKeyTag`, `VarlitDiskKey` | None |
| `DiskIndexError::PageReclaimed`, `DiskIndexOptions::max_tail_records` | None (the whole stream sidecar API is removed too, see below) |
| Block attribute `key_index = disk` / `key_index = memory` | Delete it; it is now a compile error. Keyed blocks without it keep working |
| `.vki` sidecar files | Delete them after rewriting the data |

Stream `sync()` and stream reader `follow()` now run through the
Kani-verified `commit` and `follow` drivers in
`crates/varlit-core/src/publication_protocol.rs`. A stream writer's Immediate
policy counters start at the first caller write; the creation nonce and
embedded manifest records no longer count. Native and matrix files are
unchanged. See the [migration guide](migration-guide.md#indexed-primary-removed).

### Stream state sidecar removal

**Breaking.** A stream file no longer has a `<file>.vks` companion. Its durable
boundary is in the file: `create` publishes the start of the sync-marker chain
in a `VPUB` header block, and each `sync()` writes its end there after its one
storage barrier. A reader opens at the published end and exposes every later
sync whose marker verifies; on a clean file it frames nothing. A writer open
recovers automatically: it takes its state from the stream summary of the
newest intact anchor before the published end (anchors are written every
4 MiB by default), keeps every later sync whose marker verifies, cuts the rest,
syncs and publishes the kept end. Stream files written by earlier versions open
as they are, framed from the header; an existing `.vks` is ignored.

| Removed | Use instead |
| --- | --- |
| `StreamOptions::state`; `DiskIndexOptions`, `DiskIndexBatchOptions`, `DiskIndexConfirmPolicy`, `DiskIndexDigest`, `DiskIndexMode` | `StreamOptions { limits }`, its only field |
| `DiskIndexError`; `Error::DiskIndex`, `Error::IndexBusy`, `Error::PublishedButIndexStale` | None. A stream open reports a lost published end as `CorruptTail` and a damaged earlier sync as `ChecksumMismatch` |
| `VarlitStreamWriter::restore_checkpoint_and_open`; generated `restore_stream_writer` | `VarlitStreamWriter::open` / generated `open_stream_writer`, which recovers |
| `bootstrap_stream_checkpoint`, `bootstrap_stream_checkpoint_with_progress`, `StreamBootstrapReport` and their generated counterparts | None: there is nothing to build |
| `VarlitStreamWriter::compact_index`, `IndexCompaction` and the generated writer `compact_index` | None: there is nothing to compact |
| `VarlitStreamReader::release_snapshot` and the generated reader `release_snapshot` | None: a reader pins nothing |
| `.vks` files | Delete them at any time |

`SnapshotStatus` is now `{ committed_len, records_behind, bytes_behind }`: the
end of the prefix the reader holds and the confirmed records and bytes past it,
which is what `follow()` would adopt now. It has no generation or pin fields.
`VarlitStreamWriter::create` syncs the parent directory and returns
`PublishedButParentSyncPending`, naming the stream file, when that fails; a
plain `open` resumes the file. See the
[migration guide](migration-guide.md#stream-state-sidecar-removed) and
[scalable I/O](scalable-io.md#durability-and-recovery).

### Composing custom decoders

Use `decoder.decode_value::<T>()?` to compose codecs. Library-owned containers and
generated codecs use this boundary, including custom `decode_array` overrides.
Completed charges remain spent on ordinary errors. Replacing the borrowed decoder
with a fresh value is rejected even when the public settings match. Invalid
replacement or a panicking callback exhausts that frame's cursor and budget;
catching the panic cannot refund them. Nested decoding preserves the parent's
input. Accounted decoding exhausts the shared ledger before entering a callback
and restores only the admitted remaining amount on return.

Existing trait implementations keep compiling. The hidden defaulted
`VarlitDecode::__VARLIT_BUILTIN` constant and opaque `BuiltinCodec<T>` evidence are
reserved for library-owned implementations; safe downstream code cannot construct
or transfer evidence to a different type. This removes redundant checks around
built-in scalar composition without skipping input/resource validation. Directly
calling `T::decode_varlit` remains possible and places composition responsibility
on that caller. User callback allocation, termination and destructor behavior are
outside this boundary's guarantee. See the [state contract](verification/state-transitions.md).

### Selecting read checks

Use `ReadLimits::MISSING.with_read_validation(policy)` with a runtime resource
override to change only the check selection. Passing `STANDARD` also supplies
standard resource values, which can replace a format's declared values. Ordinary
opens preserve the unset compatibility behavior; they do not implicitly select
`TRUSTED`. `FULL` and `CRC_ONLY` require stored CRCs and the `integrity` feature.

The option changes read-side consistency work, not wire identity, writer CRCs,
allocation ceilings or publication boundaries. `TRUSTED` does not authorize
`TrustedUnbounded`. Explicit verification, recovery and index reconstruction do
not inherit an unchecked payload-read choice. See the
[API selection table](api-reference.md#read-validation) and
[I/O contract](design/read-validation-policy-review.md).

### Retrying after an error

For whole-output chunk refusal, the caller can choose a range and a smaller
buffer using [range streaming](chunk-streaming.md). This requires an already
available `ChunkedBytes`; it does not bypass the enclosing record's limits.
Callbacks may receive bytes before a later checksum error, so discard staged
output on failure and restart the requested range on retry.

For writes, inspect the operation result before retrying. In particular,
`ErrorContextAllocationFailed` can describe an append that completed, a durable
generation, or uncertain publication. It does not mean that no mutation occurred.
Existing writer-poisoning and recovery rules still apply; see
[error interpretation](api-reference.md#common-error-interpretation).

### Temporary storage and repeated reads

`VARLIT_SPILL_DIR` selects an existing writable directory for disposable spills.
`VARLIT_SPILL_MAX_BYTES` limits each spill file's logical length; unset, the
limit is 4 GiB. Database size is not capped, and atomic replacement
files still live beside their destination. Configure these variables before
starting handles or worker threads. See [spill policy](scalable-io.md#private-spill-policy).

Native follow retains checked scan progress, and native marks reuse validated
boundary metadata where available. Initial admission and invalidated caches can
still require a scan. Ordinary directory rows are now 13 bytes; eligible rewritten
directories can use a compressed private representation. These changes do not
alter persistent user-file formats or increase configured budgets.

Earlier release notes are available in the [version history](https://github.com/shim9610/varlit/blob/9343ea1754947d3af8e03dfa525d6ba5af856008/docs/api-changes.md).

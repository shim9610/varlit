# Format Author Guide

Use Varlit when you want a typed, append-friendly binary format with a stable
format contract. The primary API is format-first: declare the format, blocks,
fields, and policies, and `varlit_format!` generates the block structs plus typed
reader/writer wrappers.

If you are new to the crate, read this together with:

- `docs/quickstart.md` for the shortest working example.
- `docs/how-it-works.md` for the runtime model behind the generated API.
- `docs/api-reference.md` for method names and public extension points.

## Define A Format

```rust
use varlit::varlit_format;

varlit_format! {
    pub format AppFormat {
        magic: b"APPDATA";
        version: 1;
        limits {
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
        }
        endian: little;
        schema_hash: computed;
        extension: "vrv";
        index: [scan_on_open, checkpoint_on_flush, block_offset_chain, keyed_offset_chain];
        commit: transaction_marker(on_flush);
        manifest: embedded;

        blocks {
            fixed Point(id = 100) {
                x: u32,
                y: u32,
            }

            variable User(id = 101, key = [id]) {
                id: u64,
                name: String,
                flags: u32 = default,
            }
        }
    }
}
```

This generates `Point`, `User`, `AppFormatReader`, `AppFormatWriter`,
`AppFormatRead`, and `AppFormatWrite`. Required record metadata such as block
ids, field ids, wire types, payload lengths, commit marker handling, CRC checks
when enabled, and offset-chain footers are handled by the generated code and
runtime writer. Application code should not hand-build Varlit record headers or
offset chains in normal use.

The `limits` block is optional operational policy, not wire schema. Prefer
choosing limits where a reader or writer is opened. Standard policy leaves the
append log itself uncapped and bounds one-shot payload/materialization work.

`file_len` is optional and the examples in this guide leave it out. It bounds
nothing a reader allocates; that is the work of `records`, `index_bytes`,
`scan_bytes`, `record_payload` and `logical_payload`. A format that declares
it gets what it says: no handle opens a file whose append log is longer, and a
writer refuses the append that would make it longer, before writing anything.
Declare it when a file must not outgrow a size you chose, and leave room for
what a flush or sync adds after the last record. See
[Known Limitations
§2.1](known-limitations.md#21-varlitfile-scans-the-whole-file-at-open-and-holds-a-record-index).
Generated `*_with_resource_limits` methods may raise or lower optional format
defaults; compatibility `*_with_limits` methods only tighten. Do not use
trusted-unbounded methods for files supplied by users, networks, or other
processes.

Choose `fixed` for records whose canonical encoded payload size should stay
stable. Fixed blocks still use Varlit's canonical field codec, not Rust memory
layout. Choose `variable` for evolvable records. Variable fields are encoded as
field id, wire type, length, and payload, so unknown field ids with known wire
types can be skipped.

Every field type of a generated or derived block must implement
`VarlitEmpty`: reads decode into a value you own (`Point::empty()`, then
`read_*(.., &mut out)` or a paged `points(&mut payload, &mut out)`), so a block
needs a value to start from. The built-in field types already do.

### Per-block options

Besides `id` and `key = [..]`, a block declaration accepts:

| Option | Effect |
| --- | --- |
| `version = N` | the block's wire version, checked on read (`BlockVersionMismatch`) |
| `key_values = [Name = (..), ..]` / `key_domain = [field = a..b, ..]` | a finite key set; generates a key enum. See [scalable I/O](scalable-io.md) |
| `endian = little` / `big` | the block's byte order, over the format's `endian` |
| `durability = immediate` / `deferred` | whether appending this block forces an Immediate publication. See [Immediate policy](immediate-policy.md) |
| `immediate_if = path` | a predicate that decides Immediate per value |
| `keyed_storage = in_place` / `log` | where this keyed block's records live in a format that declares `keyed_storage`. See [keyed storage](#placement-per-block) |
| `log_region = own` / `shared` | whether a plain log block's records get a log region of their own in a file whose log is a region. See [the table below](#the-same-declarations-inline-and-derived) |
| `hash_chain = off` / `on` | whether the format's hash chain covers this block's records. See [hash chain](#a-hash-chain-over-the-log-hash_chain) |

A field takes `#[varlit(field_id = N)]` to pin its wire id, and
`#[varlit(default)]` as another spelling of `= default`. Without `field_id` a
field's id is its position in the block, counted from 1, so pin the ids of a
variable block before you remove or reorder a field:

```rust,ignore
variable User(id = 101, key = [id], endian = big) {
    #[varlit(field_id = 1)]
    id: u64,
    // Field id 2 belonged to a field that was removed.
    #[varlit(field_id = 3)]
    name: String,
    #[varlit(field_id = 4, default)]
    flags: u32,
}
```

A block and its fields also take doc comments (`/// ...`), which are carried
to the generated struct. Each option may be given once; a second one is a
compile error.

`key_index = ..` was removed; the compiler error points to its replacement,
keyed storage.

### The same declarations inline and derived

A block can be declared inline in `varlit_format!` or as a struct with
`#[derive(VarlitBlock)]`. The inline declaration expands to that derive, and
both read their settings through the same parser: the names, the accepted
values and the compile-time checks are the same. A value has a bare spelling
and a string spelling, and both forms take either one.

| Declaration | Inline block | `#[derive(VarlitBlock)]` | Support |
| --- | --- | --- | --- |
| block id | `Name(id = 1)` | `#[varlit(id = 1)]` | both; required, below `0xFFFF_FF00` |
| block version | `version = 2` | `version = 2` | both; non-zero, 1 when not given |
| kind | the leading `fixed` / `variable` / `matrix` | `kind = fixed` or `kind = "fixed"`; `fixed` when not given | both; the inline form has no `kind` key because the keyword says it |
| key | `key = [a, b]` or `key = "a, b"` | the same | both; not empty, no field twice, every field exists. An inline matrix block is addressed by `dims` and refuses `key` |
| byte order | `endian = big` or `endian = "big"` | the same | both |
| durability | `durability = immediate` or `"immediate"` | the same | both; not on a matrix block |
| Immediate predicate | `immediate_if = path` or `"path"` | the same | both; not on a matrix block |
| keyed placement | `keyed_storage = log` or `"log"`; `in_place` or `"in_place"` | the same | both; keyed blocks only. An inline `in_place` block needs the format's `keyed_storage`, checked when the crate compiles; for a derived one `FormatSpec::validate` checks it |
| log region | `log_region = own` or `"own"`; `shared` or `"shared"` | the same | both; plain log blocks only, at most 7 per format, in a file whose log is a region. `FormatSpec::validate` refuses a keyed or matrix block, an eighth one, and a format whose log is not a region |
| hash chain membership | `hash_chain = off` or `"off"`; `on` or `"on"` | the same | both; `on` when not given |
| facade path | `crate: vv;` on the format | `#[varlit(crate = vv)]` | both; an inline block takes the format's |
| field id | `#[varlit(field_id = 3)]` on the field | the same | both; non-zero, unique, the position when not given |
| defaulted field | `#[varlit(default)]` or `name: T = default` | `#[varlit(default)]` | both; variable blocks only. `= default` is not Rust field syntax, so a struct cannot take it |
| doc comments | `///` on the block and its fields | `///` on the struct and its fields | both |
| a setting given twice | compile error | compile error | both |
| finite key | `key_values = [..]` / `key_domain = [..]` | none | inline only: it generates the key enum and replaces the key fields with it, which a derive cannot do to the struct it is attached to |
| matrix placement | `dims = [..]`, `category = ..`, `tile = [r, c]` | none | inline only: they refer to the format's `dims` and `commit: cell_bitmap` and generate `VarlitMatrixBlock`. A derived `kind = "matrix"` block implements that trait by hand |
| other attributes, other derives, field visibility | none | any | derive only: an inline block is generated with `Clone`, `Debug`, `PartialEq` and the format's visibility |
| generic parameters, tuple structs | none | compile error | neither |

Format settings (`magic`, `version`, `limits`, `endian`, `schema_hash`,
`extension`, `index`, `commit`, `integrity`, `liveness`, `recovery`,
`manifest`, `compression`, `keyed_storage`, `log_storage`, `hash_chain`,
`max_transaction_bytes`, `ring_bytes`,
`ring_growth`, `checkpoint_bytes`, `device_flush`, `header_slots`, `preset`, `layout`, `dims`, `aux`, `blocks`)
belong to the format and have no block or derive counterpart (a block's
`keyed_storage = ..` chooses a placement; the storage and its options are the
format's). They are the
same in `pub format` and `pub struct` declarations, except that matrix
settings, finite keys and the generated typed API need inline blocks.

A shared log region keeps the log records of a format in a region
published through its write-ahead ring (that of its matrix blocks, of its
`keyed_storage`, or, in a format with neither, a 68 KiB ring the region
brings), so one `sync` publishes log records, matrix
cells and keyed values together, and a record is visible to readers from
that `sync` on, never before: a `flush` publishes nothing, and a writer
dropped without `sync` leaves none of the records it pushed since the last
one ([design](design/log-as-matrix.md#what-step-4-writes-and-reads)). With the
append log a reader can see a step's log records before the matrix and
keyed changes of the same step.

A format that declares no `log_storage` gets a region in every new file
where it can hold one: it has log blocks, declares `schema_hash: computed`,
and declares none of the policies a region refuses
(`FormatSpec::log_region_by_default()` says whether it does). An existing
file opens in the form it was written in, told by the schema hash in its
header, so a file written before this default, or with the append log, keeps
opening and stays a file of the append log. `log_storage: region;` asks for
a region always; it needs `schema_hash: computed` and changes the hash, and
releases before 0.14 refuse a region file. The policies and calls a region
does not hold are refused (commit markers, segments, digests, offset
chains, `replace_block`, mmap record views, among others; the design note
lists them). A log-only format's region file is at least about 134 KiB,
for its ring. A `delete` of
a keyed block placed in the log is kept: its tombstone goes into the region
as history, and so do the records of `push_op` and `write_metadata`. `log_storage: linear;` keeps the
append log in every new file, for a format whose files must be read by a
release before 0.14 or that uses one of those calls.

### A hash chain over the log: `hash_chain`

`hash_chain: sha256;` (experimental) folds every log record into a running
hash and keeps its head in the file, so a reader can show the log was not
changed after a head was taken. Keep a head outside the file (after a
`commit` or `sync`, `chain_head()?` gives one; `ChainHead::to_bytes` makes
48 bytes of it) and check the file against it later with
`verify_chain(None, Some(head))`. Without a held head, a pass shows only that
the records agree with the heads stored beside them: someone who rewrites
the file can recompute those.

- `sha256` and `hmac_sha256` need the `hash-chain` cargo feature, off by
  default; a build without it refuses the format with
  `HashChainFeatureDisabled`. `hmac_sha256` is keyed: lend the writer an
  `HmacSha256Chain::new(&key)` with `set_chain_hash`, and verify with the
  same key. Without the key, a rewrite cannot produce heads that verify.
- `custom(N)`, `N` from 128 to 255, is your own function: implement
  `ChainHash` and lend it with `set_chain_hash` before the first append. No
  feature is needed.
- Every log block is covered, with its deletes, ops and metadata entries;
  a block opts out with `hash_chain = off` (inline or in `#[varlit(..)]`).
- It needs `schema_hash: computed` (the chain changes the hash, so a build
  that does not know it refuses the file) and either `commit:
  transaction_marker(..)` (a link record goes before each commit marker) or
  a log region, declared with `log_storage: region;` or the one a format
  gets by default (the head goes into the region's tail entry at `sync`).
- Calls that rewrite history are refused: `defragment`, `replace_block`,
  `replace_rewrite`, in-place replacement, `mark_record_dead`, keyed merge
  and compaction, and stream handles; `FormatSpec::validate` refuses
  `index: header_tails` with a chain.

The construction and the record layouts are in the
[spec](spec.md#hash-chain) and the
[design note](design/log-hash-chain.md#implementation).

### Naming the facade: `crate`

Generated code names the facade as `::varlit::…`. When your crate depends on
it under another name (`vv = { package = "varlit", … }`) or reaches it
through a re-export, say where it is once per declaration:

```rust,ignore
vv::varlit_format! {
    pub format AppFormat {
        crate: vv;
        magic: b"APPDATA";
        // …
    }
}

#[derive(vv::VarlitBlock)]
#[varlit(id = 100, kind = "fixed", crate = vv)]
struct Point { x: u32, y: u32 }
```

The value is a path (`vv`, `::vv`, `crate::deps::varlit`), not a string, and
may be given once. `crate:` in a format also applies to the blocks it declares
inline; a block derived on its own takes `#[varlit(crate = …)]`. Instead of
either, `extern crate vv as varlit;` at the crate root makes the default
`::varlit` resolve.

### Keyed storage

```rust
keyed_storage: in_place;                    // 5 % free space per page
keyed_storage: in_place(free_space = 2%);   // 1 to 5 %
keyed_storage: in_place(free_space = 2%, change_budget = 16_777_216);
ring_bytes: 33_554_432;                     // optional: a 32 MiB write-ahead ring
ring_growth: 25;                            // optional: the ring may grow to 25 % of the file
checkpoint_bytes: 4_194_304;                // optional: shorter pauses, at some cost in throughput
```

`ring_bytes` sizes the write-ahead ring new files get: keyed storage's own
ring, in a format with matrix blocks the matrix's ring that keyed storage
shares, or in a log-only format whose log is a region the ring the region
brings. Without it keyed storage alone gets 2 MiB, a matrix twice its slot
bytes, at most 16 MiB, and a log-only region `FormatSpec::MIN_RING_BYTES`
(68 KiB). A larger ring checkpoints less often and lets readers
keep a snapshot across more publications; it takes its bytes in the file, and
every handle keeps an index of its ranges of about a fifth of its size. The
value must lie in `FormatSpec::MIN_RING_BYTES..=FormatSpec::MAX_RING_BYTES`
(64 MiB), checked when the crate compiles; the size is recorded in the file, so
it can change between builds without affecting files already written. Its
manual form is `FormatSpec::with_ring_bytes`, one setting whatever uses the
ring. `ring_growth` (0 to 100, default 12) is how large a share of the file
the ring may grow to (`FormatSpec::with_ring_growth_percent`; above 100 is
refused). The ring grows by appending segments when publications outrun
checkpoints, and a segment stays in the file once added: a file updated in
place grows by up to that share in exchange for fewer checkpoints. In the
`cells` benchmark (1 GB of 1 KiB cells updated 64 at a time) the default grew
the file by 35 MB and made 42 % more updates per second than `ring_growth: 0`,
which keeps the ring at its first segment and the file at its size.
`checkpoint_bytes` bounds what one automatic checkpoint puts in place
([checkpoint pauses](api-reference.md#checkpoint-pauses)). `change_budget = B` in `in_place(..)` bounds what one round of
changes allocates (1 MiB to 1 TiB, default 64 MiB). The ring options are
refused in a format with no ring: no keyed storage, no matrix blocks, and a
log that is not a region (neither `log_storage: region;` nor the default
region, which needs `schema_hash: computed` and no `log_storage: linear;`).
None of them is part of the schema hash.

With this declaration a format stores its keyed blocks in a B-tree inside the
file, updated in place, instead of appending every update to the log. The file
then follows the live data rather than the number of updates, and lookup by key
reads only the pages on the path. Generated methods are `put_<block>`,
`remove_<block>`, `get_<block>(&key, &mut scratch, &mut out)`,
`range_<block>(..)`, `read_<block>_value_parts(..)` (a value's encoded
bytes in parts through a buffer of any size) and, on the writer,
`replace_<block>_range(range, &mut batch)`, which makes a key range hold
exactly the puts of a `KeyedBatch` (see
[keyed storage](api-reference.md#keyed-storage)); the manual form is
`FormatSpec::with_keyed_storage(KeyedStorage::IN_PLACE)` with
`with_free_space_percent` and `with_change_budget`, and the ring through
`FormatSpec::with_ring_bytes`.

It cannot be combined with `keyed_offset_chain`; with matrix blocks it shares
their write-ahead ring and publishes with them. In such
a format, `push_*` / `delete_*` of a keyed block fail with
`KeyedStorageRequiresPut`; stream handles, keyed merge and compaction,
`defragment`, `replace_block` and `replace_rewrite` refuse the format. See
[keyed storage](api-reference.md#keyed-storage) for the full API and how
publication works.

#### Placement per block

`keyed_storage` on the format places every keyed block type in keyed storage.
A keyed block overrides that for itself with `keyed_storage = log`: its
records are then appended to the log, every version kept, like the keyed
blocks of a format without keyed storage.

```rust
keyed_storage: in_place;
blocks {
    variable Balance(id = 1, key = [account]) { account: u64, note: String, }
    variable Audit(id = 2, key = [account], keyed_storage = log) {
        account: u64,
        change: String,
    }
}
```

`Balance` gets `put_balance`, `get_balance`, `remove_balance` and the other
keyed storage methods; `Audit` gets `push_audit`, `delete_audit` and
`audits_by_key`, and its writer keeps the keyed tail map of a log block.
`keyed_storage = in_place` restates the format's choice and changes nothing.
The derive takes the same setting (`#[varlit(keyed_storage = "log")]`), and a
manual `FormatSpec` takes it on the block's identity:
`MyBlock::IDENTITY.with_keyed_placement(KeyedPlacement::Log)`.
`FormatSpec::keyed_block_in_place(id)` answers where a block type lives.

How the choices combine:

- The tuning (`free_space`, `change_budget`, the ring) belongs to the one
  keyed storage of the format. A block type chooses only whether it is in it.
- Only block types in keyed storage count toward its 64 keyed block types.
- Each block type is written the way it is placed: `put_keyed` and the other
  keyed storage calls refuse a block placed in the log
  (`InvalidFormatSpec`), and `push` / `delete` refuse a block in keyed storage
  (`KeyedStorageRequiresPut`).
- What refuses a keyed-storage format still refuses it with a block in the
  log: `keyed_offset_chain`, stream handles, keyed merge and compaction,
  `defragment`, `replace_block` and `replace_rewrite`.
- A format without `keyed_storage` has every keyed block in the log.
  `keyed_storage = log` is accepted there and changes nothing;
  `keyed_storage = in_place` is refused, as is either value on a block
  without a key: a compile error where the macro sees it (a block without
  a key, an inline `in_place` block), and `InvalidFormatSpec` from
  `FormatSpec::validate` in every case.
- A block placed in the log changes the computed schema hash, so a build
  that looks for its records in the other place refuses the file. A format
  that names no placement, or only restates `in_place`, hashes as it did
  before: files written by 0.13 open unchanged.

## Matrix Blocks

Matrix blocks are for runtime-sized grids that need direct cell access and
same-size overwrite. A matrix file stores its runtime dimensions at create time
in a metadata record and keeps cells in fixed-shape tiles, which are internal
records of the append log appended the first time one of their cells is
written. Each tile's commit bitmap is the only normal read-time validity
source.

The intended authoring shape is:

```rust
varlit_format! {
    pub format AnalysisFormat {
        magic: b"ANALYSIS";
        version: 1;
        limits {
            record_payload: 67_108_864;
            materialized_bytes: 268_435_456;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        schema_hash: computed;

        dims {
            n_scans: u32,
            n_channels: u32,
        }

        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };

        blocks {
            matrix AnalysisCell(id = 10, dims = [scan, ch], category = analysis) {
                rfu: [f32; WELLS_PER_CELL],
            }
        }
    }
}
```

**A cell's own shape is compile-time; the grid's shape is runtime.** `dims`
declares the matrix's runtime dimensions, chosen when the file is created, and
those names address cells — they are what `dims = [scan, ch]` selects from. A
cell's *payload* is an ordinary canonical-codec field, so an array in one needs
a length Rust can see:

```rust
const WELLS_PER_CELL: usize = 96;
```

An earlier version of this example wrote `rfu: [f32; n_wells_max]` with
`n_wells_max` declared under `dims`. That does not compile — a runtime dimension
is not a constant — and it is the exact confusion this paragraph exists to
prevent. If the per-cell length is genuinely not known until create time, it is
not a fixed array in a cell; make it a third matrix dimension, or an append-log
variable block.

Matrix storage uses `(scan, ch)` addressing and fixed-stride slot payloads.
A block may declare its tile shape (`tile = [rows, cols]`); otherwise it gets
the largest power of two of cells whose slots fit 64 KiB. The tile shape is
part of the schema hash. Log blocks coexist with the matrix in the same file:
in a shared log region where the format gets one (see
[above](#the-same-declarations-inline-and-derived)), otherwise in the append
log beside the matrix records.

Each reader captures one confirmed generation of slot bytes, commit bitmaps
and aux data. The writer overwrites cells in place through a write-ahead ring
inside the primary file; readers remain safe while it writes. Explicit `sync()`
or Immediate publishes the staged changes as a new generation; `flush()` and
drop do not. Readers advance through `follow(&mut self)` and queries take
`&self`. Use one reader per thread. A reader that falls further behind than
the ring holds gets `SnapshotExpired` and must `follow()`; the ring size
is set with `FormatSpec::with_ring_bytes` (`ring_bytes` in `varlit_format!`). Everything is in the primary
file; there is no companion file. The byte layout is in the
[matrix wire contract](spec.md#tiled-matrix-wire-contract), and the
durability rules in the [durability model](durability-model.md).

Rules to keep stable:

- Block ids must be explicit `u32` values below `0xFFFF_FF00`.
- Bump a block `version` for incompatible payload changes.
- Reuse generated field positions only for the same meaning and compatible codec.
- Use `= default` only on variable blocks, and only when the Rust default is a valid fallback.
- Pin `#[varlit(field_id = N)]` on the fields of a variable block that will change; never reuse a retired id.
- Use `key = [field]` or `key = [a, b]` only on fields that identify the value.

## Derive-First Form

The older derive-first form remains available when block structs need to live
outside the format declaration. It takes the same block and field settings as
an inline block; see
[the table above](#the-same-declarations-inline-and-derived).

```rust
use varlit::{VarlitBlock, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 100, version = 1, kind = "fixed")]
struct Point {
    x: u32,
    y: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 101, version = 1, kind = "variable", key = "id")]
struct User {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    name: String,
    #[varlit(field_id = 3, default)]
    flags: u32,
}

varlit_format! {
    pub struct AppFormat {
        magic: b"APPDATA";
        version: 1;
        limits {
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
        }
        endian: little;
        index: checkpoint_on_flush;
        manifest: embedded;
        blocks: [Point, User];
    }
}
```

## Register A Format

`varlit_format!` pins the file contract: magic bytes, format version, endian,
optional resource defaults, optional schema hash, optional extension, optional integrity, optional commit
policy, optional checkpoint/offset-chain index, optional recovery policy,
optional embedded manifest, optional variable-block compression, and registered
blocks.

The static `FormatSpec` is authoritative for typed access. Embedded manifests
are diagnostic; they help inspection and support, but they do not dynamically
load unknown schemas.

Useful inspection helpers:

```rust
let spec = AppFormat::spec();
let computed = spec.computed_schema_hash();
let dump = spec.schema_debug_dump();
let diagnostics = AppFormat::diagnostics();
```

`schema_hash: computed;` is the convenient default in format-first declarations.
For release-pinned schemas, `computed_schema_hash()` can be used to decide what
literal value to pin. The hash covers wire layout, not just field membership:
fields are hashed in declaration order with their encoding ordinal, and each
block's endian override, keyedness, and generated codec fingerprint are folded
in (`FormatSpec::SCHEMA_HASH_ALGORITHM_VERSION` names the algorithm revision,
currently 3). Each field also contributes its codec's `SCHEMA_ID`, so a
hand-written codec must declare one (the derive refuses a field whose codec does
not) and must revise it whenever its bytes change; see
`docs/custom-codec-guide.md`. Reordering field declarations changes the hash
because it changes the canonical bytes. Omitting `schema_hash` stores 0 and disables the open-time
comparison entirely — only do that when schema locking is deliberately
unwanted. Such a format also keeps the append log in new files: a log region
needs a pinned schema hash.

For generated API and file sanity checks, use `AppFormat::self_test(path)` with
representative sample values and `AppFormat::diagnose_file(path)` for existing
files. See `docs/self-check-guide.md`.

Use `AppFormat::inspect_layout_file(path)` when you need to inspect physical
framing. It validates either the Varlit-native preset or a custom physical layout
and returns file-header length plus segment/raw/footer ranges.

## Variable Compression

Compression is disabled by default. Enable it only for variable user blocks
whose canonical payloads are large enough to benefit. The macro-level syntax
sets one global variable-block policy:

```rust
varlit_format! {
    pub struct CompressedFormat {
        magic: b"APPDATA";
        version: 1;
        limits {
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
        }
        endian: little;
        extension: "vrv";
        compression: variable_blocks(
            zstd,
            level = default,
            header = record_explicit,
            min_len = 1024,
            only_if_smaller = true,
            max_len = 67108864,
        );
        blocks: [User];
    }
}
```

The zstd backend is optional; build or test with `--features compression-zstd`
when a format actually writes or reads compressed records.

For finer control in derive-first or manually assembled specs, attach
block-specific policies with `FormatSpec::with_block_compression`. These
overrides are intentionally limited to `record_explicit` compression, so each
compressed block carries its own `VCMP` envelope and no extra file-header
contract is required:

```rust
use varlit::{
    BlockCompressionDescriptor, CompressionAlgorithm, CompressionHeaderMode,
    CompressionLevel, VariableCompression,
};

static BLOCK_COMPRESSION: &[BlockCompressionDescriptor] = &[BlockCompressionDescriptor::new(
    LargeBlob::ID,
    VariableCompression::new(
        CompressionAlgorithm::Zstd,
        CompressionLevel::Fast,
        CompressionHeaderMode::RecordExplicit,
        1024,             // min_uncompressed_len
        true,             // only_if_smaller
        64 * 1024 * 1024, // max_uncompressed_len
    ),
)];

let spec = AppFormat::spec().with_block_compression(BLOCK_COMPRESSION);
```

Block-specific compression only accepts registered `variable` blocks. Fixed
blocks and internal records remain uncompressed.

Compression modes:

- `record_explicit`: stores a `VCMP` envelope in each compressed record. This is
  the safest default because the record carries algorithm, level, and logical
  length.
- `file_explicit`: stores algorithm and level once in a `VARVE2` file header
  extension. This is smaller per record, but the format must keep
  `max_len <= u32::MAX`.
- `format_contract`: stores no algorithm/level bytes. Use
  `spec.with_computed_schema_hash()` and pin that hash, because the static
  format spec is the compression contract.

Physical APIs such as `scan()`, `read_payload_into(&entry, &mut buf)` on an open
handle, and mmap payload windows expose stored compressed bytes. Typed reads through
`blocks::<T>(&mut payload, &mut out)` / `blocks_from`, migration reads, and
merge/materialization return decompressed logical values.

## Length Limits And Caller Policy

Varlit defines the wire contract and generated reader/writer shape; it does not
know every domain's safe maximum string, vector, map, chunk, or decompressed
payload size. Built-in codecs avoid avoidable allocation-before-validation, but
format authors should still enforce domain limits in custom codecs, adapters,
compression `max_len`, or caller validation.

For caller-managed compressed blobs, prefer
`ChunkedBytes::decode_to_vec_limited(limit)` when a domain ceiling should replace
the standard decoded-output ceiling. If whole-output materialization is refused,
the caller can choose the `stream_range` API (available in 0.13.0) with a fixed
buffer and explicit decoder-window policy. That requires an already available `ChunkedBytes`
and does not override the enclosing record's limits. Callback output remains
provisional until success; see [range streaming](chunk-streaming.md).

For physical records, open the handle with
`open_readonly_with_limits` (or `open_reader_with_limits`) and read through
`read_payload_into(&entry, &mut buf)`, which caps stored bytes at
`record_payload`, or `read_logical_payload_into(&entry, &mut buf)`, which also
caps the post-decompression logical allocation at `logical_payload`, before
either allocation. These are caller policy controls; Varlit does not guess a
global domain ceiling.

## Integrity Policy

The declarations below specify stored checksums. The 0.13.0
`ReadLimits::with_read_validation` API independently selects optional read checks;
it does not change these declarations or their schema fingerprints. An unset
override preserves existing behavior. CRC-on choices require a checksum-bearing
format; all choices retain bounds, decoder limits and publication guards. Use
the [read-validation table](api-reference.md#read-validation) to configure a
runtime override rather than changing the format's stored integrity policy.

`integrity: none` performs structural parsing only. It does not detect payload
bit flips unless decoding happens to fail.

`integrity: crc32` validates each record payload; no Cargo feature is needed.
In `VARVE3` files, the record CRC covers the stored payload plus the
record footer, so commit/offset metadata is validated with the payload.

`integrity: crc32_with_header` additionally covers the native 32-byte record
header with the checksum field normalized to zero. Use it when block id,
version, flags, sequence, payload length, or length hints must be protected by
the record checksum too.

Checkpoint payload CRC mismatches are fatal; recovery truncates incomplete
tails but does not hide complete CRC mismatches in visible records.
Transaction-marker readers may ignore corrupt tail after the latest valid
marker because that tail is not part of the reader snapshot.

## An Editable Region In The Header

Append is the wrong shape for a fact that changes — a watermark, a processing
state, a pointer into an external system. `header_slots` reserves a **fixed**
run of bytes in the file header that a caller rewrites in place, for the life of
the file, without republishing it.

```rust
varlit_format! {
    pub struct AppFormat {
        magic: b"MYFORMAT";
        version: 1;
        endian: little;
        schema_hash: computed;
        header_slots {
            capacity: 256;        // bytes; fixed for the life of the file
            integrity: rolling;   // none | rolling | sealed
            blocks: [Watermark];  // only these may be written there
        }
        blocks: [Sample, Watermark];
    }
}
```

All three keys have to be there except `integrity`, which defaults to `none`.
Neither of the other two has a defensible default: a region with no declared
blocks can hold nothing, and a capacity picked by the macro would be a size you
discover from a failure rather than choose.

`capacity` is the whole region's entry area in bytes. Each block costs its
canonical encoded length plus twelve bytes of entry framing (`block_id u32 |
block_version u16 | reserved u16 | len u32`), and a rewrite of a block already
there reclaims its bytes first — so the budget is against the set of blocks held
at once, not against how many times you write them.

Then:

```rust
let mut file = AppFormat::create("f.varlit")?;
file.write_header_block(&Watermark { label: "ingested".into(), at: 42 })?;

let mut mark = Watermark::empty();
let found = file.read_header_block::<Watermark>(&mut mark)?; // &self, no I/O
let left = file.header_slots_free_bytes()?;
```

Sizing it: `header_slots_used()` after one write of each block you intend to
hold tells you the real cost, and `header_slots_free_bytes()` is what remains.

The ceiling on `capacity` is 64 KiB unless the format raises it. The region
shares the file-header extension budget, and that budget is the `header_extension`
key in `limits { ... }`:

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

A capacity above the budget is refused at create, not clamped. The budget also
bounds what a reader will accept from a header it has not parsed yet, so declare
it in **every** copy of the format declaration: a reader left at the 64 KiB
default refuses, at open, a file a declaring writer produced.
A write that would not fit is refused with `Error::LimitExceeded` before any
byte is written, so a region that is too small fails loudly at the write rather
than quietly at the read.

### Choosing `integrity`

| you want | declare | it costs |
| --- | --- | --- |
| editable forever, never verified | `integrity: none` | nothing |
| every read verified | `integrity: rolling` | one pass over the region per write and per read |
| the value frozen at a point you pick | `integrity: sealed` | the same, plus one `seal_header_slots()` call |

`sealed` is the freeze point: before the call the region is editable and the
checksum is advisory, after it reads verify and writes fail with
`Error::InvalidFormatSpec`. It is one-way. `seal_header_slots()` on `none` or
`rolling` is refused rather than ignored, because there is nothing there for it
to mean.

The checksum is FNV-1a 32 rather than a crc32, and it does not depend on the
format's `integrity` policy: a `rolling` region verifies in a format that
declares `integrity: none`.

### What it costs when you do not declare it

Nothing, measurably: the header bytes and `computed_schema_hash()` are the ones
your format produced before the option existed. Two refusals to know about — the
capacity is part of the schema hash, so it cannot be changed for an existing
file, and a matrix block cannot be one of the region's blocks
(`InvalidFormatSpec`). A format declaring matrix blocks may declare the region:
the matrix's records start after the file header, wherever it ends
(`header_tails_and_header_slots_combine_with_a_matrix`).

## Commit And Offset Chains

`commit: none;` keeps the legacy append behavior. `commit: record_footer;`
stores a footer after each record and treats a valid footer as that record's
commit flag. `commit: transaction_marker(on_flush);` writes an internal marker
on `flush`, while `transaction_marker(explicit)` writes one only when
`commit()` is called. Adding `single_barrier` — `transaction_marker(on_flush,
single_barrier)` or `transaction_marker(explicit, single_barrier)` — makes
`commit_durable()` issue one storage barrier instead of two; open then verifies
the newest transaction's records before trusting it. It requires
`integrity: crc32_with_header` and refuses `recovery: mark_tail`. See
[single-barrier commit](durability-model.md#single-barrier-commit).

Adding `linked` instead — `transaction_marker(on_flush, linked)` or
`transaction_marker(explicit, linked)` — gives the stream format's commit:
each marker carries the CRC of every byte since the previous one, so records
need no footer, `commit_durable()` takes one barrier, and no open does work
that grows with the file or a transaction. `commit()` and `flush()` publish
nothing under it; readers see durable commits. It requires anchors (the
default) and refuses `segment_on_flush`, `open_digest_on_flush`,
`header_tails`, `recovery: mark_tail`, matrix blocks and keyed storage. See
[linked commit](durability-model.md#linked-commit).

A transaction is bounded: once one holds 4 MiB, the writer commits it on
its own before the next record (durably under `linked`), so a crash never
leaves more than about that much for an open to cut. The commit that closes
the transaction returns `CommitOutcome::Split { last, auto_commits }`
instead of `Committed(info)`. `max_transaction_bytes: N;` sets another
limit (at least 4096), and `max_transaction_bytes: inf;` keeps every
transaction whole, with an open cost that grows with the uncommitted tail.
The key is accepted only with `commit: transaction_marker(...)`. See
[transaction limit](durability-model.md#transaction-limit).

```rust
varlit::varlit_format! {
    struct Telemetry {
        magic: b"TELEMTRY"; version: 1; endian: little;
        commit: transaction_marker(explicit, linked);
        max_transaction_bytes: 16777216;
        blocks: [Sample];
    }
}
```

`device_flush: os;` makes every durable sync stop at the operating system's
plain sync instead of also flushing the drive's write cache; it changes
anything only on Apple platforms and is not part of the schema. See
[drive cache flush](durability-model.md#drive-cache-flush-deviceflush).

`commit()` is a logical visibility marker, not a hidden fsync. Use
`commit_durable()` when records covered by an explicit marker must be flushed
and synced before the marker is published and synced.

Offset chains are enabled through `index`:

```rust
index: [scan_on_open, block_offset_chain, keyed_offset_chain];
```

The writer automatically fills `prev_same_block_offset` for each block id and,
for generated keyed writers, `prev_same_key_offset` for the key. User code never
has to calculate or patch offsets.

### Making Open Stop Scanning

Open builds a resident record index, and by default it builds it by reading
every record in the file. `segment_on_flush` replaces that walk: each commit
point appends an internal **segment** record covering the records it added,
chained to the previous one through `prev_same_block_offset`, and open follows
that chain backwards from the end of the file without reading a data record.

It is not a DSL clause, on purpose. A block is the unit your declaration names;
a segment is varlit's internal lookup unit, and choosing its granularity is not
something a format author should have to do. Turn it on where the rest of the
runtime policy lives:

```rust
const SPEC: FormatSpec = MyFormat::SPEC
    .with_index_policy(MyFormat::SPEC.index_policy().with_segment_on_flush(true));
```

It requires `block_offset_chain` (which it turns on for you — the chain is that
footer field) and a `crc32` integrity policy, it gives up in-place fixed
replacement, and it replaces `checkpoint_on_flush` — declaring both is refused,
because with the chain on a checkpoint is a periodic full copy of the index that
nothing reads. Each segment record carries 73 bytes per record it covers, so the
bytes it costs are set by how often you flush; it pays for itself at a commit
point every few hundred records and not at a commit point per record.

**Finish writing with `flush()`.** Open finds the chain by looking at the record
at the end of the file, so a writer that stops on a data record leaves nothing to
start from and the open scans the whole file — correct, but with none of the
benefit and no warning. The shape that bites is a loop with no final flush:

```rust
for i in 0..n {
    writer.push(&block)?;
    if i % 256 == 255 { writer.flush()?; }
}
writer.flush()?;   // Ensure the final record exposes the segment chain.
```

A file it cannot account for — one written before you enabled it, one whose
writer appended past its last commit point, a truncated tail — opens by the old
scan and produces the identical index. See `docs/known-limitations.md` §2.1.

### Making Open Stop Building An Index

`segment_on_flush` makes the open-time walk cheap. `open_digest_on_flush` asks a
different question: what if the open does not build an index at all?

Three facts are the only reason an open reads a file it is not indexing — where
the committed file ends, what sequence the next append takes, and where each
block's newest record sits. None of them is in any single record. A **digest** is
those three, written at each commit point:

```rust
const SPEC: FormatSpec = MyFormat::SPEC
    .with_index_policy(MyFormat::SPEC.index_policy().with_open_digest_on_flush(true));
```

```rust
let file = VarlitFile::open_readonly_lazy(SPEC, path)?;   // frames one record
let mut buffer = Vec::new();
let mut map = file.record_map(&mut buffer)?;             // reads nothing yet
let hit = map.find(|entry| entry.block_id() == Note::ID)?; // walks until it finds
```

A segment carries an index entry per record it covers, so what it costs on disk
tracks your record count. A digest carries 12 bytes per *distinct block id*, so
it does not: the same format at 200 and at 2,000 records writes exactly the same
128-byte digest. That is what makes the digest the one you can leave on for a
file that will hold a billion records.

The two are not alternatives — declare both if some of your readers want the
index cheaply and others want no index at all. A digest also composes with
`checkpoint_on_flush`, which a segment does not. Both combinations are for
read-only lazy opens: a lazy *writer* open (`open_lazy`) refuses a format with
`segment_on_flush` or `checkpoint_on_flush` (`Error::LazyWriterIndexPolicy`).

The trade is that a digest open has **no record directory**, so `scan` and
`keyed_blocks` return `Error::NoResidentDirectory` rather than answering (the
paged `blocks` / `blocks_from` walk the records themselves and work). They are not withdrawn: `with_directory(&map)` answers all of them
against whatever prefix the map has walked, and `block_chain`,
`block_tail_offset`, `read_block_at` and every entry-taking `_into` read need no
directory at all — which is why the digest carries the block tails.

It requires `block_offset_chain` (which it turns on for you). A lazy open is
strict: a file it cannot account for returns
`Error::LazyOpenMetadataUnavailable` instead of scanning. A caller that wants
the scan as a fallback asks for it with `open_readonly_lazy_or_scan`, and
`open_readonly_lazy_or_scan_with_report` says which path answered
(`LazyOpenSource::{Digest, FullScan}`). **Finish writing with `flush()`** here
too, and for the same reason.

### When A Later Append Must Not Be Able To Hide The Answer

The digest has one property that is a real limit rather than a cost: it is a
*record*, and it is usable only while it is the file's last one. Anything
appended after it — a partial write, records from a run that then crashed —
hides it, and a lazy open returns `LazyOpenMetadataUnavailable` (or, through
`_lazy_or_scan`, reads everything). The moment you most
need a cheap resume is the moment that is most likely.

`index: header_tails` writes the same table into a fixed region of the **file
header**, where nothing appended can move it or bury it:

```rust
varlit_format! {
    pub struct MyFormat {
        // ...
        integrity: crc32;
        index: header_tails;
        commit: transaction_marker(on_flush);
        blocks: [Note, Reading];
    }
}
```

```rust
let (file, source) = VarlitFile::open_readonly_lazy_with_report(SPEC, path)?;
assert_eq!(source, LazyOpenSource::HeaderTails);
```

**What it costs.** A fixed region sized by your declaration and nothing else:
`8 + 2 x (28 + 12 x (blocks + 10) + 4)` bytes, so **360 bytes for a two-block
format**, the same at two hundred records and at two billion. The `+ 10` is one
slot per block id varlit reserves for its own records. The update rides
the durability request that already ends a commit, so there is **no extra
`fsync`**. Opening from header tails reads the commit marker and declared block
tails instead of scanning every data-record header.

**What it requires.** `block_offset_chain`, which it turns on for you;
`integrity: crc32` (or `crc32_with_header`); and a `transaction_marker` commit
policy. The checksum is not optional here for a reason the other options do not
have: the region is overwritten *in place* at a constant length, so a torn write
leaves a region that frames perfectly and names records that are not there. Each
of the two slots carries its own checksum, and that is the only thing that
separates the two. The commit policy is required because a slot names a commit
marker — with no marker there is nothing to name, and the region would stay cold
for the life of the file while still costing its bytes.

**What the handle can do.** It keeps no resident directory, which is the point —
a resume must not cost memory proportional to the file. So `scan`,
`keyed_blocks` and `mmap_payloads` refuse with `NoResidentDirectory`; the paged
`blocks::<T>(&mut payload, &mut out)` walks the records itself, and
`record_map` is how you build a directory as far as a question needs. Keyed lookups work: `key_tail_offsets` rebuilds from the chains at
a cost bounded by the keyed records rather than by the file, which is what makes
a keyed resume on a 600,000-record file affordable. Bounded by the keyed records
*and by every tombstone in the file*: deletions are their own block with their
own chain, one chain shared by all keyed blocks, and the rebuild walks it whole
because it cannot know which entries belong to the block being asked about
without decoding them.

**What it refuses.** `open_digest_on_flush` — the two are answers to the
same question with different safety properties, so declare one. A format
declaring matrix blocks is not refused: the matrix's records are in the append
log after the header (`header_tails_and_header_slots_combine_with_a_matrix`).

**What it gives up on an in-place replacement.** `replace_fixed` and
`unsafe replace_fixed_in_place_exclusive` reset the region to cold, so the next
strict lazy open returns `LazyOpenMetadataUnavailable` (`_lazy_or_scan` scans
and reports `LazyOpenSource::FullScan`) and the commit after it warms the region
again. Nothing moves in such a replacement, so the offsets in the table would
still be true — but the table does not only answer offsets. The high-water mark
an open resumes from is *derived* from the commit marker the slot names, and
that derivation assumes a record's sequence rises with its offset. An in-place
replacement is the one operation that breaks it: it takes a fresh sequence and
writes it before the marker. So the region goes out of use whole rather than
answering two facts correctly and one wrongly. A digest cannot take this route —
it is a record, with no cold state — which is why it refuses the operation
outright instead.

**Turning it on changes the schema hash**, because the region lives in the
header and so moves every record offset in the file. An existing file does not
open with it and cannot be given the region in place; write a new one.

**How a reader knows the table is still true.** A table at a fixed offset is
always present and always "last", so unlike the digest its position proves
nothing. It records the offset of the commit marker it was written for, and an
open frames that record, requires it to be a commit marker, then walks forward —
at most a segment and a digest may follow one — and requires the walk to land
exactly on the end of the file. Anything else — a file appended to since that
commit, a table left over from an earlier one, a torn slot — makes a strict lazy
open return `LazyOpenMetadataUnavailable`. Handle that error, or open with
`open_readonly_lazy_or_scan`, which then scans and answers identically, only
slower.

## Dead Records And Crash Recovery

Two options, and they are a pair. Declare the first to be able to say a record
is dead; declare both to stop a crash from deleting a writer's last work.

### `liveness: footer_flags`

Without it, a varlit record can stop being the answer in exactly two ways, and
neither reaches a block with no key. A tombstone names a block id and a **key**,
never an offset — every delete entry point requires `T: VarlitKeyedBlock`. And a
`replace_*` publishes a whole new file in which the superseded record simply is
not there, which is a rewrite, not a mark.

`liveness: footer_flags` turns the record footer's trailing `reserved` word into
a mutable flag word and **takes it out of the record checksum**:

```rust
varlit_format! {
    pub struct Log {
        magic: b"MYLOG001";
        version: 1;
        endian: little;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Reading];
    }
}
```

```rust
writer.mark_record_dead(offset)?;        // four bytes, in place
file.record_is_dead(offset)?;            // or entry.is_dead()
```

**It costs no bytes.** The word is already in every footer such a format writes;
only its meaning and its checksum coverage change. What it does cost is a
different schema hash — excluding four bytes changes the checksum of every
record, so an existing file does not open under it.

**Why the footer and not the header.** The word has to be writable *after* the
record was written, and putting it in the footer outside the checksum means the
record's checksum stays valid (nothing re-reads the payload to recompute a CRC),
`crc32_with_header` is unaffected (it covers the header), and a reader that
already framed the record does not disagree with the disk — the seven fields
that establish a record's identity are all header fields.

**A dead record is advisory and is still there.** It still frames, `blocks`,
`scan` and `record_map` still return it, and every chain that pointed at it
still does. Hiding it would silently change what a chain walk means. What
consumes the mark is a defragmenting rewrite — the operation that can actually
drop a record and rebuild the chains that named it.

**Be clear about the trade:** those four bytes are the only part of a record no
checksum covers. A flipped bit there is detected by nothing. A set flag says
"the writer marked this", never "these bytes are sound". That is the price of a
field that can change without rewriting the record.

Requires a record footer, so declare a commit policy or an offset chain.
Internal records — commit markers, segments, digests — cannot be marked:
dropping those would drop the records that say where the commit boundary is.

### `recovery: mark_tail`

varlit's default answer to a crash is `recovery: strict`: at the next read-write
open, every record past the last commit marker is deleted. (`recovery:
truncate_tail` deletes the same tail; they differ in what `open_recover` does
with a half-written record — it truncates one, where `strict` returns
`Error::CorruptTail`.) It is correct and cheap, and it is also the only
operation in varlit that destroys data you might have wanted — those records
framed, they are structurally complete, and the writer simply never got to say
so.

```rust
        liveness: footer_flags;
        recovery: mark_tail;
```

Now that tail is kept, every record in it is marked dead, and a commit marker is
appended. Read the verdict with `writer.opened_after_crash()`.

**How a crash is told from a clean shutdown.** A writer sets a bit in the file
header when it takes the object and clears it when it releases. The writer lock
answers the other half — "is anybody holding it now" — and it is an *object*
lock, so hard links and other path aliases cannot dodge it:

| lock | header bit | verdict |
| --- | --- | --- |
| held by someone else | set | a writer is working normally |
| free | clear | the last writer released cleanly |
| free | **set** | the last writer died without releasing |

This is the only durable record varlit keeps of a writer's lifecycle. The signal
it replaces — "does the file end exactly at a commit point" — can only describe
a suffix, never an interior record, and the next open truncates that suffix away
before anything can ask.

**Only a crashed writer's tail is kept.** An uncommitted tail left by an orderly
writer is that writer's business, and truncating it is the contract it was
written under.

**Why a commit marker is appended.** Without it the file ends past its last
marker, and the *next* marker written would make the whole tail count as
committed — records the original writer never committed, becoming visible
retroactively. Committing them here, flagged dead, is the honest statement: they
arrived, they were never committed by their writer, they are kept, and a
defragmenting rewrite may drop them.

**What is still cut.** A half-written record is the expected find in a crashed
tail. Everything that framed before it is kept; it and anything after it never
became a record and is truncated. So is everything from the first record whose
checksum does not match: a record whose payload was lost cannot be read, dead
or not. An I/O error while the tail is read fails the open and cuts nothing.
On a format with a hash chain that takes a custom hasher, the open marks the
tail before the application can lend its hasher; the records it writes to do so
are covered by the next link, at the first commit point after
`set_chain_hash`.

**What it costs.** The file keeps bytes `truncate_tail` would have reclaimed,
until something defragments it. Refused without `liveness: footer_flags` (no
word to write the verdict in) and without a transaction marker (nothing to name
a boundary with).

### Reclaiming the space: `defragment()`

Marking a record dead costs four bytes and frees nothing. The operation that
frees something is a defragmenting rewrite:

```rust
let report = writer.defragment()?;
// report.records_dropped, report.bytes_before, report.bytes_after
```

It rewrites the file without the records marked dead and publishes the result
the way `replace_*` does — a temp file in the same directory, synced, renamed
over the pathname. **A reader open across it keeps its own generation whole**:
the old object is unlinked but alive for as long as a handle holds it, so reads
in flight neither fail nor change their answers. That handle learns about the
new generation the same way it learns about any republish — `is_current()`, then
`reopen_readonly()`.

The cost of that route is **peak disk**: both generations exist at once. An
in-place compaction would avoid it and would break every reader open at the
time, which is the trade this chose against.

Every internal record is kept. The derived ones — index checkpoints, segments,
open digests — are rebuilt from the records actually written rather than copied,
because their payloads *are* record offsets and a rewrite moves them.

**Both offset chains are rebuilt, not shifted.** A dropped record's successors
are relinked to the nearest surviving predecessor in the same chain, and a link
whose whole chain was dropped is cleared rather than pointed at whatever now
occupies that offset.

Refused without `liveness: footer_flags` — nothing would ever be dead, so it
would be a whole-file copy that achieves nothing — and for custom layouts,
matrix storage, keyed storage, a format with a non-resident block, and a handle
that keeps no resident directory. The directory and the offset remapping share
the index buffer budget (`max_index_bytes`) and spill to private,
page-compressed temporary storage that scales with the record count.

## Custom Physical Layout

Most formats should use the Varlit-native append log. Use custom physical layout
when you need the file bytes themselves to follow another segmented format, for
example a TDMS-style lead-in with ToC mask, next segment offset, raw data
offset, metadata bytes, and contiguous raw channel data.

`preset: none;` gives your layout ownership of byte zero. You can declare a
literal or caller-filled file header, segment lead-in fields, opaque metadata
bytes, raw-region bytes, and optional footer fields:

These declarations are physical field groups. They intentionally do not reuse
`VarlitBlock`: logical blocks describe native append-log payloads, while
`file_header`, `lead_in`, and `footer` describe bytes used to frame a custom
external format.

```rust
varlit_format! {
    pub format PhysicalFormat {
        magic: b"PHYS";
        version: 1;
        limits {
            scan_bytes: 8_589_934_592;
            segments: 4_000_000;
            index_bytes: 536_870_912;
            record_payload: 268_435_456;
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

For format-first declarations, the macro generates a typed physical-layout
facade. `PhysicalFormat::create_layout_writer` returns
`PhysicalFormatLayoutWriter`, and `segment DataSegment` generates
`write_data_segment`, `write_data_segment_streamed`, `data_segments`,
`data_segment`, `read_data_segment_metadata`,
`read_data_segment_metadata_range`, `read_data_segment_raw`, and
`read_data_segment_raw_range`. A declared `file_header` also generates
`file_header()` on the layout reader. Caller fields become typed Rust struct
fields; literal and finalized fields are supplied, validated, or backpatched by
Varlit, then exposed through typed info getters.
Finalized numeric fields may use the numeric width required by the target
format. For example, BMP-style headers can use `u32 file_size` relative to
`segment_start`, while TDMS-style headers can use `u64 next_segment_offset`
relative to `after_lead_in`.

Formats can declare more than one segment descriptor. The reader chooses the
descriptor at each file offset from the leading literal lead-in prefix, for
example `bytes tag = b"CTRL"` versus `bytes tag = b"DATA"`. Literal numeric
fields immediately after the tag can extend that prefix, which lets a format use
one byte tag plus a literal kind field. Generated typed reader indexes are per
segment kind: `read_data_segment_raw(0)` reads the first `DataSegment` even if a
different segment appears before it in the physical stream.

The low-level `LayoutWriter::write_segment(SegmentWrite)` and
`write_segment_streamed(SegmentWriteStream)` paths remain exposed through the
generated wrapper for dynamic adapters. Reopen the same file with
`open_layout_writer` when you need to validate the existing segment stream and
append more segments. `open_layout_reader` validates literal tags, offset
fields, header/footer bounds, exposes typed getters on generated
`...LayoutInfo`, and still offers opaque `read_metadata_into`,
`read_metadata_range_into`, `read_raw_into`, and `read_raw_range_into` methods,
which fill a buffer you own. Use `inspect_layout_file_report` when
an adapter needs to separate a valid complete prefix from a truncated or invalid
tail before deciding whether the file should be rejected or reported as an
incomplete external-format file.

Returned callback errors trigger truncation back to the original EOF and leave
the writer reusable only when rollback succeeds. A failed rollback poisons the
writer. Panics are not caught; unwinding through a streaming callback also
leaves that handle poisoned. Do not retain or reuse it after catching such a
panic outside Varlit.

For concrete compatibility checks, `crates/varlit/examples/tdms_physical/common.rs`
is a façade over split TDMS example modules. The physical adapter implementation
lives in `tdms_physical/common/adapter.rs`, fixture/scenario data lives in
`tdms_physical/common/example_data.rs`, and self-verification lives in
`tdms_physical/common/verify.rs`. The example writes a three-segment file with
real `TDSm` lead-ins, TDMS object metadata,
mixed raw channel objects, a changed raw-data-index segment,
`same-as-previous` raw-index reuse, bool/string/integer/float tagged
properties, an adapter-owned `.vtidx` sidecar, and appended raw samples using
the generated physical-layout writer plus adapter toolkit helpers. The combined
`tdms_physical_adapter` example exposes `write`, `append`, `read`, `read-bytes`,
and `inspect` subcommands, and the older writer/reader examples are thin
wrappers over the same shared declaration. The optional Python harness verifies
adapter-authored create+append files with `npTDMS` across signed/unsigned
integer widths, single/double floats, single/double floats with unit type ids,
booleans, strings, timestamps, and complex single/double floats. The reverse
harness creates a two-segment scalar type matrix with `npTDMS`, parses it
through the same Varlit-based adapter code, appends one segment with Varlit, then
verifies the appended file with both npTDMS and Varlit. These examples are not a
Varlit-provided TDMS reader/writer feature:

```powershell
python -m venv .venv-tdms
.\.venv-tdms\Scripts\python.exe -m pip install -r scripts\requirements-tdms-harness.txt
.\.venv-tdms\Scripts\python.exe scripts\verify_tdms_with_nptdms.py
.\.venv-tdms\Scripts\python.exe scripts\verify_nptdms_multichannel_with_varlit.py
.\.venv-tdms\Scripts\python.exe scripts\verify_bmp_with_pillow.py
```

`npTDMS` and Pillow are used only as external verification harness dependencies,
not as Rust crate dependencies or runtime dependencies of Varlit.

## Read And Write

```rust
let mut writer = AppFormat::create_writer("data.varlit")?;
writer.push_point(&Point { x: 1, y: 2 })?;
writer.push_user(&User { id: 7, name: "Ada".to_string(), flags: 0 })?;
writer.flush()?; // writes buffered bytes and checkpoint/manifest records
writer.sync()?;  // fsync when the caller needs durable storage

let reader = AppFormat::open_reader("data.varlit")?;
// Unkeyed blocks are read a page at a time into caller buffers.
let mut payload = Vec::new();
let mut page_buf: [Point; 64] = std::array::from_fn(|_| Point::empty());
let mut page = reader.points_page(&mut payload, &mut page_buf)?;
loop {
    for point in &page_buf[..page.filled] { /* use point */ }
    let Some(next) = page.next else { break };
    page = reader.points_page_from(next, &mut payload, &mut page_buf)?;
}
let users = reader.users_by_key()?; // keyed: KeyedBlockVec, latest put per key
```

Readers are snapshot-on-open and move forward with `follow()`. Writers are
single-writer per file: exclusion is an OS lock on the file object itself, and
the `.lock` marker next to it carries diagnostic and stale-lock data. Default create/open/recover paths refuse an existing lock; stale
lock handling is explicit through `inspect_writer_lock` and
`open_with_lock_policy`.

The older `create`, `open`, and `open_readonly` helpers remain available and
return `VarlitFile` directly. Prefer `create_writer` and `open_reader` in new
examples when you want API intent to be obvious.

### Pointing from one block at another

A field can name a record of another block, a span of them, a key or a
matrix region, typed by its target, and the reader checks it when it follows
it:

```rust
varlit_format! {
    pub format Run {
        magic: b"RUNIDX01";
        version: 1;
        schema_hash: computed;
        keyed_storage: in_place;
        blocks {
            variable Event(id = 2) { step: u64, body: Vec<u8>, }
            variable Phase(id = 1, key = [name]) {
                name: u64,
                events: RecordRange<Event>,
            }
        }
    }
}

let first = RecordRef::from_append(&writer.push_event(&event_a)?);
let last = RecordRef::from_append(&writer.push_event(&event_b)?);
writer.put_phase(&Phase { name: 1, events: RecordRange::new(first, last)? })?;
writer.sync()?; // the phase and the events it names publish together

let page = reader.inner().read_record_range(&phase.events, None, &mut payload, &mut buf)?;
```

A reference that no longer names what it was made for is refused, not read as
something else. References and the records they name survive a crash together
in a file whose log is a region: every new file of a format that declares
`log_storage: region;`, or that gets a region by default
(`FormatSpec::log_region_by_default()`)
([references](api-reference.md#references-between-storage-kinds)).

## Performance Check

Run the ignored smoke tests when a format change touches indexing, scanning,
manifest output, integrity, compression, codecs, merge, compact, mmap, or
zero-copy paths. The default ignored smoke test also exercises the external
adapter toolkit path so cursor, chunk-index, and reducer changes show up in the
same regression pass:

```powershell
cargo test -p varlit --test perf_smoke -- --ignored --nocapture
cargo test -p varlit --features mmap --test perf_smoke -- --ignored --nocapture
cargo test -p varlit --features mmap,zero-copy --test perf_smoke -- --ignored --nocapture
```

The output is a regression guard, not a product benchmark. Large unexplained
slowdowns on open, scan, keyed materialization, merge, or compact should block
the change until understood.

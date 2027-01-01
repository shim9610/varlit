# Varlit

Version: **0.14.0-beta.1** · Rust **1.95+** · MIT OR Apache-2.0

Varlit defines typed binary block formats in Rust. Declare the block layouts and
policies, append application-sized blocks, and let independent readers follow
published data. The library provides codecs, reads into caller-owned buffers,
in-place keyed storage, tiled matrices, explicit durability, recovery and
optional compression or memory mapping.

This branch holds the beta of 0.14, which is not on crates.io: depend on it
from the repository. Its API and file format may still change before 0.14.0.

```toml
[dependencies]
varlit = { version = "0.14.0-beta.1", git = "https://github.com/shim9610/varlit" }
```

The published release is 0.13.8
([its documentation](https://docs.rs/varlit/0.13.8)).

0.13.0 changes the API and the matrix and stream file layouts: upgrading
from 0.12.1 is covered by the
[migration guide](https://github.com/shim9610/varlit/blob/main/docs/migration-guide.md#upgrading-from-0121-to-0130).
0.14 changes the API again (commits return `CommitOutcome`,
the stream handles are deprecated) and keeps the log of a new file in a shared
region that earlier releases do not read; see the
[0.14 upgrade notes](https://github.com/shim9610/varlit/blob/main/docs/api-changes.md#0140).

Start with the [quickstart](https://github.com/shim9610/varlit/blob/main/docs/quickstart.md), which writes grouped samples
through the native writer. See [API changes](https://github.com/shim9610/varlit/blob/main/docs/api-changes.md) when upgrading.
How Varlit compares with SQLite, HDF5 and Parquet, and why it is measured that
way, is on the [benchmarks](https://github.com/shim9610/varlit/blob/main/docs/benchmarks.md) page.

## Examples

Each example declares its own format with `varlit_format!`. A declaration is a
file format of its own: its files are read by the reader generated from the same
declaration, and a reader generated from another declaration refuses them. The
examples below are complete programs; CI runs them
(`python3 scripts/check_docs.py --quickstart`).

### Append and follow a stream

Records are appended in batches; `sync()` makes them durable and visible, and a
reader in another thread or process follows only what each sync published. The
format commits with linked transaction markers, which keep opens bounded however
large the file grows.

```rust
use varlit::{VarlitEmpty, varlit_format};

varlit_format! {
    pub format Capture {
        magic: b"CAPTURE";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        commit: transaction_marker(on_flush, linked);
        blocks {
            variable Frame(id = 1) {
                first_sample: u64,
                samples: Vec<u32>,
            }
        }
    }
}

fn main() -> varlit::Result<()> {
    let path = "capture.varlit";
    let mut writer = Capture::create_writer(path)?;
    let frame = |n: u64| Frame { first_sample: n * 1024, samples: vec![7; 1024] };
    let mut buffer = vec![0u8; 1 << 20]; // stages each batch, reused

    // Append a batch of frames; sync() makes them durable and visible.
    writer.push_frames_in((0..4).map(frame), &mut buffer)
        .map_err(|failure| failure.source)?;
    writer.sync()?;

    // A reader in another thread or process sees what was synced.
    let mut reader = Capture::open_reader(path)?;
    let mut payload = Vec::new();
    let mut page: Vec<Frame> = (0..16).map(|_| Frame::empty()).collect(); // decoded into, reused
    let read = reader.frames_page(&mut payload, &mut page)?;
    assert_eq!(read.filled, 4);

    // More data later: the reader follows only what the next sync published,
    // and reads on from where its last page ended.
    writer.push_frames_in((4..6).map(frame), &mut buffer)
        .map_err(|failure| failure.source)?;
    writer.sync()?;
    reader.follow()?;
    let read = reader.frames_page_from(read.resume, &mut payload, &mut page)?;
    assert_eq!(read.filled, 2);
    assert_eq!(page[1].first_sample, 5 * 1024);
    Ok(())
}
```

### Update records by key in place

`keyed_storage: in_place` keeps one record per key in a B-tree inside the file.
`put_*` and `remove_*` change it in place, `sync()` publishes the changes
atomically, and a lookup reads only the pages on its path.

```rust
use varlit::{VarlitEmpty, varlit_format};

varlit_format! {
    pub format Accounts {
        magic: b"ACCOUNTS";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        keyed_storage: in_place;
        blocks {
            fixed Account(id = 1, key = [id]) { id: u64, balance: i64, }
        }
    }
}

fn main() -> varlit::Result<()> {
    let path = "accounts.varlit";
    let mut writer = Accounts::create_writer(path)?;
    for id in 0..1000 {
        writer.put_account(&Account { id, balance: 100 })?;
    }
    // Updating a key rewrites its record in place; the file does not grow
    // with the number of updates.
    writer.put_account(&Account { id: 7, balance: 250 })?;
    writer.remove_account(&8)?;
    writer.sync()?; // publishes every change above as one generation

    let reader = Accounts::open_reader(path)?;
    let mut out = Account::empty();
    assert!(reader.get_account(&7, &mut out)?);
    assert_eq!(out.balance, 250);
    assert!(!reader.get_account(&8, &mut out)?);
    Ok(())
}
```

### Overwrite cells of a matrix

Matrix blocks address fixed-size cells by their dimensions. Cells are
overwritten in place through a write-ahead ring inside the file (at most
16 MiB by default, or `ring_bytes: N;`); a reader keeps the generation it opened until it calls `follow()`.

```rust
use varlit::{MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Grid {
        magic: b"GRIDDEMO";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = data) {
                value: f64,
            }
        }
    }
}

fn main() -> varlit::Result<()> {
    let path = "grid.varlit";
    let dims = MatrixDimensions::from_pairs([("row", 1024), ("col", 1024)]);
    let mut writer = Grid::spec().create_writer_with_dims(path, dims)?;

    // Write a cell, then mark it committed.
    let key = MatrixKey::new(3, 5);
    writer.write_matrix_cell(key, &Cell { value: 1.5 })?;
    writer.commit_matrix_cell::<Cell>(key)?;
    writer.sync()?; // publishes the cells as one generation

    let mut reader = Grid::spec().open_reader(path)?;
    let mut out = Cell::empty();
    reader.read_matrix_cell::<Cell>(key, &mut out)?;
    assert_eq!(out.value, 1.5);

    // Overwrites go through the write-ahead ring, in place; a reader keeps
    // its generation until it follows.
    writer.write_matrix_cell(key, &Cell { value: 2.5 })?;
    writer.commit_matrix_cell::<Cell>(key)?;
    writer.sync()?;
    reader.read_matrix_cell::<Cell>(key, &mut out)?;
    assert_eq!(out.value, 1.5);
    reader.follow()?;
    reader.read_matrix_cell::<Cell>(key, &mut out)?;
    assert_eq!(out.value, 2.5);
    Ok(())
}
```

### Publish a log, the latest state and a matrix together

One file can hold all three, and one `sync()` publishes them as one generation:
a reader, or an open after a crash, finds every change of a `sync` or none of
it. A block can point at records, keys and matrix regions elsewhere in the
file, and the pointers are typed and checked when they are followed (new in
0.14).

```rust
use varlit::{
    MatrixDimensions, MatrixRef, MatrixRegion, RecordRange, RecordRef, VarlitEmpty, varlit_format,
};

varlit_format! {
    pub format Lab {
        magic: b"LABDEMO1";
        version: 1;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        dims { run: u32, bin: u32, }
        commit: cell_bitmap { keyspace = [run, bin]; categories = [data]; };
        blocks {
            // The log: every reading, in the order it was taken.
            variable Reading(id = 1) { at_ms: u64, volts: Vec<f32>, }
            // The latest state, one record per run, pointing at the other two.
            variable Run(id = 2, key = [number]) {
                number: u64,
                readings: RecordRange<Reading>,
                spectrum: MatrixRef<Bin>,
            }
            // The result: one row per run.
            matrix Bin(id = 3, dims = [run, bin], category = data) { power: f32, }
        }
    }
}

fn main() -> varlit::Result<()> {
    let path = "lab.varlit";
    let dims = MatrixDimensions::from_pairs([("run", 100), ("bin", 8)]);
    let mut writer = Lab::spec().create_writer_with_dims(path, dims)?;
    writer.sync()?;
    let mut reader = Lab::spec().open_reader(path)?;

    // Run 7: three readings, a row of the matrix, and the record naming both.
    let mut taken = Vec::new();
    for i in 0..3u64 {
        let reading = Reading { at_ms: i * 10, volts: vec![i as f32; 4] };
        taken.push(RecordRef::from_append(&writer.push_info(&reading)?));
    }
    let row = MatrixRegion::row(7, 0..8);
    let bins: Vec<Bin> = (0..8u8).map(|bin| Bin { power: f32::from(bin) }).collect();
    writer.put_matrix_region(row, &bins)?;
    writer.put_keyed(&Run {
        number: 7,
        readings: RecordRange::new(taken[0], taken[2])?,
        spectrum: MatrixRef::new(row),
    })?;

    // Nothing of it is visible before the sync; all of it is after.
    let mut run = Run::empty();
    reader.follow()?;
    assert!(!reader.get_keyed(&7u64, &mut run)?);
    writer.sync()?;
    reader.follow()?;
    assert!(reader.get_keyed(&7u64, &mut run)?);

    // Follow the pointers, into buffers of the caller.
    let mut payload = Vec::new();
    let mut readings: Vec<Reading> = (0..16).map(|_| Reading::empty()).collect();
    let page = reader.read_record_range(&run.readings, None, &mut payload, &mut readings)?;
    assert_eq!(page.filled, 3);
    assert_eq!(readings[2].at_ms, 20);
    let mut spectrum: Vec<Bin> = (0..8).map(|_| Bin::empty()).collect();
    let page = reader.read_matrix_ref(&run.spectrum, None, &mut spectrum)?;
    assert_eq!(page.filled, 8);
    assert_eq!(spectrum[5].power, 5.0);
    Ok(())
}
```

## New in 0.14

- **One publication for everything in the file.** A new file keeps its log in
  a region the write-ahead ring covers where its format allows it, so log
  records, keyed values and matrix cells of one `sync()` appear together, as
  in the [example above](#publish-a-log-the-latest-state-and-a-matrix-together).
- **[Typed references](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#references-between-storage-kinds)** from a block to
  records, keys and matrix regions of the same file.
- **Linked commits**, `transaction_marker(on_flush, linked)`: append and
  follow in a native file, which replaces the stream handles.
  [`convert_from_stream`](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#converting-a-stream-file-into-a-native-file)
  copies existing stream files over.
- **Batches**: [`push_batch`](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#appending-many-records-with-one-write) for
  the log, `put_keyed_batch` and `replace_keyed_range` for
  [keyed storage](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#keyed-storage), `put_matrix_region` for a
  [matrix](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#matrix-api).
- **Pauses**: `checkpoint()` chooses when the write-ahead ring is emptied,
  [`checkpoint_bytes`](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#checkpoint-pauses)
  bounds how much one automatic checkpoint does, and `storage_stats()` counts what the storage did.
- **A [hash chain](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#a-hash-chain-over-the-log-records)** over the log
  shows whether its history was changed (experimental).

## Choose the storage path

| Workload | Start with | Layout choice |
| --- | --- | --- |
| Append/follow logging | Native reader/writer with `commit: transaction_marker(on_flush, linked)` | Pack related samples into a block; buffer several blocks per publication |
| Keyed block lookup | Native reader/writer with `keyed_storage: in_place` | One record per key, updated in place, so the file follows the live data rather than the number of updates; `put_*` / `get_*` / `remove_*` / `range_*`. Without it, keyed blocks are appended and lookup is resident |
| Direct grid/cell access | Matrix blocks | Choose dimensions, cell size and tile shape; cells are overwritten in place through a write-ahead ring |
| Several of these in one file | One format with log, keyed and matrix blocks | One `sync()` publishes all of them together; keep `schema_hash: computed` and leave `log_storage` undeclared, or declare `region` |
| Small files, direct native record access | Native reader/writer | Open may scan all records and spill directory rows |

Block packing, buffered append batches and publication are separate decisions.
A batch does not pack independent input records into one encoded block. For
high-rate acquisition, choose the physical block size first and amortize `sync()`
over a publication batch. See [batch sizing and routing](https://github.com/shim9610/varlit/blob/main/docs/scalable-io.md#choose-the-physical-block-before-choosing-the-batch-size).

One writer owns mutations. Readers have independent snapshots and caches; use a
reader per thread and explicitly follow new publications. Multiple producers
can feed the writer through a bounded queue. Durability and visibility depend on
the selected policy; [the durability model](https://github.com/shim9610/varlit/blob/main/docs/durability-model.md) explains
`flush`, `sync`, transaction markers and matrix and keyed-storage publication.

## Features and contracts

| Cargo feature | Use |
| --- | --- |
| `compression-zstd` | Zstandard compression and decoding |
| `hash-chain` | SHA-256 and HMAC-SHA-256 for the experimental log hash chain |
| `mmap` | Mapped byte views with stable backing-file requirements |
| `zero-copy` | Typed raw views; includes `mmap` |
| `experimental-matrix-reuse` | Explicit opt-in experimental matrix page reuse |
| `__test-fault-injection` | Failure hooks for development and qualification |
| `integrity` | Deprecated and empty: CRC creation and verification are always compiled in |

Default features are empty. Finite keys, and the stream APIs (deprecated in
0.14), are available without extra feature flags; a hash chain over a custom
`ChainHash` needs no feature. The experimental page-reuse format has its own
compatibility rules.

Read validation can select CRC and additional structure checks independently.
Bounds, resource/decoder limits, finite traversal and publication guards remain
required. Ordinary opens preserve their existing validation policy. See the
[read-policy table](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md#read-validation) and [security contract](https://github.com/shim9610/varlit/blob/main/SECURITY.md).

Resource limits bound specified resources rather than total process memory.
Some public convenience allocations and application code remain infallible.
Mapped backing files must remain stable for the view lifetime. Platform sparse
allocation and durability depend on the actual filesystem. See
[known limitations](https://github.com/shim9610/varlit/blob/main/docs/known-limitations.md) before adoption.

## Documentation

| Guide | Purpose |
| --- | --- |
| [Quickstart](https://github.com/shim9610/varlit/blob/main/docs/quickstart.md) | Grouped append and reading published data |
| [How it works](https://github.com/shim9610/varlit/blob/main/docs/how-it-works.md) | Blocks, generated APIs and storage model |
| [API reference](https://github.com/shim9610/varlit/blob/main/docs/api-reference.md) | Public operations, errors and resource policies |
| [Scalable I/O](https://github.com/shim9610/varlit/blob/main/docs/scalable-io.md) | Stream handles (deprecated in 0.14): batching, follow and bounded caches |
| [Format author guide](https://github.com/shim9610/varlit/blob/main/docs/format-author-guide.md) | Schema, compression and matrix declarations |
| [Custom codecs](https://github.com/shim9610/varlit/blob/main/docs/custom-codec-guide.md) | Codec identity and allocation accounting |
| [Durability](https://github.com/shim9610/varlit/blob/main/docs/durability-model.md) / [recovery](https://github.com/shim9610/varlit/blob/main/docs/recovery-model.md) | Publication, failure results and repair |
| [Update and compact](https://github.com/shim9610/varlit/blob/main/docs/update-compact-guide.md) | Replacement, keyed updates and reclamation |
| [Chunk range streaming](https://github.com/shim9610/varlit/blob/main/docs/chunk-streaming.md) | Read decoded ranges with fixed caller scratch |
| [Wire specification](https://github.com/shim9610/varlit/blob/main/docs/spec.md) | Persistent bytes and compatibility obligations |
| [Migration](https://github.com/shim9610/varlit/blob/main/docs/migration-guide.md) | Version upgrades and explicit conversions |
| [Self-check](https://github.com/shim9610/varlit/blob/main/docs/self-check-guide.md) / [verification](https://github.com/shim9610/varlit/blob/main/docs/verification.md) | Diagnostics and qualification commands |

## Performance and verification

[Benchmarks](https://github.com/shim9610/varlit/blob/main/docs/benchmarks.md) states the purpose, the method and the latest
results, including where Varlit is behind.
[`tools/format-bench`](https://github.com/shim9610/varlit/blob/main/tools/format-bench/README.md) compares Varlit with SQLite,
HDF5 and Parquet on grid, OLTP, analytics, mixed-stream and cell workloads, and
its `ab.py` compares two Varlit revisions. The manual *Performance A/B*
workflow runs that comparison on hosted runners; a change is flagged only when
the run ranges do not overlap and the medians differ by 5 % or more. Hosted
runners vary, so treat those numbers as comparisons, not absolute figures.
[`tools/storage-bench`](https://github.com/shim9610/varlit/blob/main/tools/storage-bench/README.md) keeps the older storage
workload definitions.

CI covers native Linux, Windows and macOS (Intel and Apple Silicon), 32-bit x86 Linux and Windows, s390x
big-endian Linux under QEMU, feature interactions, external API consumers,
package archives, CodeQL, Kani, Verus, Loom, coverage and deliberate-defect
controls. The Sanitizers workflow, part of the required gate, runs Miri (including 32-bit and
big-endian targets), ASan/leak checks and a 90-second fuzz smoke run per target,
starting from the saved corpus and the committed seed corpus. Scheduled
workflows grow the fuzz corpus and run longer qualification profiles. Scopes and
exclusions are in the [verification guide](https://github.com/shim9610/varlit/blob/main/docs/verification.md).

## Contributing

See [CONTRIBUTING.md](https://github.com/shim9610/varlit/blob/main/CONTRIBUTING.md), [CODE_OF_CONDUCT.md](https://github.com/shim9610/varlit/blob/main/CODE_OF_CONDUCT.md)
and [SECURITY.md](https://github.com/shim9610/varlit/blob/main/SECURITY.md). Source and documentation history are retained in
Git. Varlit was renamed from Varve in 0.12.0; old versioned wire markers remain.

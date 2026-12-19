#![forbid(unsafe_code)]
//! Format-first, append-friendly custom binary formats for Rust.
//!
//! Varlit turns a *declaration* of a binary format into the format: you write
//! the header identity, resource limits, durability and integrity policies, and
//! the block set once, and the macro generates the on-disk contract together
//! with the typed Rust API that reads and writes it. Each declaration is a
//! file format of its own: its files are read by the reader generated from
//! the same declaration, and a reader generated from another declaration
//! refuses them.
//!
//! A declaration chooses its storage paths. Records are appended to a log,
//! and readers take a snapshot at open and follow new publications; stream
//! handles append and follow at a cost that does not grow with the file; keyed
//! storage keeps one record per key in a B-tree inside the file, updated in
//! place; matrix blocks address fixed-size cells in tiles overwritten in place.
//! Matrix and keyed-storage changes go through a write-ahead ring inside the
//! file and are published atomically.
//!
//! The README is deliberately not inlined here: it is packaged alongside this
//! crate, but its path differs between the repository checkout and the
//! published `.crate`, so `include_str!` would break one of the two.
//!
//! # Crate layout
//!
//! `varlit` is a facade. It re-exports the entire runtime from
//! [`varlit_core`](https://docs.rs/varlit-core) and the two procedural macros
//! from [`varlit_macros`](https://docs.rs/varlit-macros). Depend on `varlit`
//! alone; the other two crates are implementation packages and their direct
//! use is not a supported configuration.
//!
//! | Entry point | Purpose |
//! | --- | --- |
//! | [`varlit_format!`] | declare a whole format: header identity, limits, policies, blocks, and the typed API generated from them |
//! | [`VarlitBlock`] (derive) | declare one stored record type outside a format declaration |
//! | [`FormatSpec`] | the resolved, immutable format contract a handle is opened against |
//! | [`VarlitFile`], [`VarlitReader`], [`VarlitWriter`] | untyped handles; the generated wrappers sit on top of these |
//! | [`VarlitEncode`] / [`VarlitDecode`] | field and block payload codecs, including custom ones |
//!
//! # Getting started
//!
//! ```
//! use varlit::{VarlitEmpty, varlit_format};
//!
//! varlit_format! {
//!     pub format AppFormat {
//!         magic: b"APPF";
//!         version: 1;
//!         endian: little;
//!         schema_hash: computed;
//!         manifest: embedded;
//!         index: [scan_on_open, block_offset_chain, keyed_offset_chain];
//!         commit: transaction_marker(on_flush);
//!
//!         blocks {
//!             fixed Point(id = 1) {
//!                 x: u32,
//!                 y: u32,
//! }
//!
//!             variable User(id = 2, key = [id]) {
//!                 id: u64,
//!                 name: String,
//! }
//! }
//! }
//! }
//!
//! # fn main() -> varlit::Result<()> {
//! # let dir = std::env::temp_dir().join(format!("varlit-doctest-{}", std::process::id()));
//! # std::fs::create_dir_all(&dir).unwrap();
//! # let path = dir.join("app.appf");
//! {
//!     let mut writer = AppFormat::create_writer(&path)?;
//!     writer.push_point(&Point { x: 1, y: 2 })?;
//!     writer.push_user(&User { id: 7, name: "Ada".to_string() })?;
//!     writer.flush()?;
//! }
//!
//! let reader = AppFormat::open_reader(&path)?;
//! let mut points: Vec<Point> = Vec::new();
//! reader.points_decoded_into(&mut points)?; // decodes into a Vec you own
//! assert_eq!(points, vec![Point { x: 1, y: 2 }]);
//! let mut user = User::empty(); // reads decode into a value you own
//! assert!(reader.users_by_key()?.get(&7, &mut user)?);
//! assert_eq!(user.name, "Ada");
//! # std::fs::remove_dir_all(&dir).unwrap();
//! # Ok(())
//! # }
//! ```
//!
//! Before wiring a new format into application logic, run
//! [`FormatSelfTest`]: it exercises the generated APIs, codecs, keyed lookup,
//! and a file round-trip for representative values, and reports which layer to
//! look at when something disagrees.
//!
//! # Keyed values in parts
//!
//! A format that declares `keyed_storage` keeps one record per key, updated
//! in place. A record's value can be read whole into a block
//! (`get_<block>`), or as its encoded bytes in parts through a buffer of any
//! size ([`VarlitFile::read_keyed_value_parts`], generated as
//! `read_<block>_value_parts`), so a large value never needs a buffer of its
//! own size:
//!
//! ```
//! use varlit::{KeyedValuePart, varlit_format};
//!
//! varlit_format! {
//!     pub format Blobs {
//!         magic: b"DOCPARTS";
//!         version: 1;
//!         keyed_storage: in_place;
//!         blocks {
//!             variable Blob(id = 1, key = [id]) {
//!                 id: u64,
//!                 bytes: Vec<u8>,
//! }
//! }
//! }
//! }
//!
//! # fn main() -> varlit::Result<()> {
//! # let dir = std::env::temp_dir().join(format!("varlit-doctest-parts-{}", std::process::id()));
//! # std::fs::create_dir_all(&dir).unwrap();
//! # let path = dir.join("blobs.varlit");
//! let mut writer = Blobs::create_writer(&path)?;
//! writer.put_blob(&Blob { id: 7, bytes: vec![1; 100_000] })?;
//! writer.sync()?;
//!
//! let reader = Blobs::open_reader(&path)?;
//! let mut buf = [0u8; 4096]; // any size; the value is 100 KB
//! let mut seen = 0u64;
//! let len = reader.read_blob_value_parts(&7, 0, &mut buf, &mut |part: KeyedValuePart<'_>| {
//!     assert_eq!(part.offset, seen); // parts follow on, each filling `buf`
//!     seen += part.bytes.len() as u64;
//!     Ok(true) // `false` stops after this part
//! })?;
//! assert_eq!(len, Some(seen)); // `None` when the key has no record
//!
//! // From an offset: the last 100 bytes alone.
//! let mut last = Vec::new();
//! reader.read_blob_value_parts(&7, seen - 100, &mut buf, &mut |part| {
//!     last.extend_from_slice(part.bytes);
//!     Ok(true)
//! })?;
//! assert_eq!(last, vec![1; 100]);
//! # drop((reader, writer));
//! # std::fs::remove_dir_all(&dir).unwrap();
//! # Ok(())
//! # }
//! ```
//!
//! The bytes are the value as keyed storage keeps it: the block's fields but
//! its key fields.
//!
//! # Appending many records with one write
//!
//! A writer's `push_<block>` makes one write per record. The batch forms
//! stage records in a buffer you own and write each full buffer once
//! ([`VarlitWriter::push_batch`], generated as `push_<blocks>_in`). The file
//! and the writer end up exactly as after the same single pushes; the buffer
//! only sets how many bytes one write carries, and no size of it refuses a
//! record. The writer allocates no staging buffer of its own.
//!
//! ```
//! use varlit::{BatchOptions, varlit_format};
//!
//! varlit_format! {
//!     pub format Samples {
//!         magic: b"DOCBATCH";
//!         version: 1;
//!         blocks {
//!             variable Sample(id = 1) {
//!                 n: u64,
//!                 bytes: Vec<u8>,
//! }
//! }
//! }
//! }
//!
//! # fn main() -> varlit::Result<()> {
//! # let dir = std::env::temp_dir().join(format!("varlit-doctest-batch-{}", std::process::id()));
//! # std::fs::create_dir_all(&dir).unwrap();
//! # let path = dir.join("samples.varlit");
//! let samples: Vec<Sample> = (0..1000).map(|n| Sample { n, bytes: vec![7; 100] }).collect();
//! let mut writer = Samples::create_writer(&path)?;
//!
//! // Stage in a buffer passed with the call.
//! let mut buffer = vec![0u8; 64 * 1024];
//! let info = writer.push_samples_in(&samples, &mut buffer).map_err(|error| error.source)?;
//! assert_eq!(info.records, 1000);
//! assert!(info.write_calls < 10); // about two 64 KiB writes, not 1000
//!
//! // Or lend the buffer once and push without naming it. The writer keeps
//! // the allocation as it is and gives the same one back.
//! writer.lend_batch_buffer(buffer);
//! writer.push_samples(&samples, BatchOptions::default()).map_err(|error| error.source)?;
//! let buffer = writer.take_batch_buffer().expect("the lent buffer");
//! assert_eq!(buffer.capacity(), 64 * 1024);
//! writer.sync()?;
//! # drop(writer);
//! # std::fs::remove_dir_all(&dir).unwrap();
//! # Ok(())
//! # }
//! ```
//!
//! # Cargo features
//!
//! All features are off by default; the default build is the pure-Rust core
//! with no optional dependencies. Finite keys and scan control are part of
//! this default API, as are the stream handles (deprecated since 0.14.0); no
//! Cargo feature is required. The former
//! `high-cardinality-dev` feature has been removed.
//!
//! | Feature | Adds | Stability |
//! | --- | --- | --- |
//! | `integrity` | nothing: CRC checking is always compiled in since 0.14.0 | **deprecated**, kept for one release so `features = ["integrity"]` still builds |
//! | `compression-zstd` | zstd compression of variable-block payloads and of [`ChunkedBytes`] | stable |
//! | `mmap` | read-only memory-mapped payload and matrix windows | stable, `unsafe` entry points |
//! | `zero-copy` | raw typed views over mapped bytes; implies `mmap` | stable, `unsafe` entry points |
//! | `hash-chain` | SHA-256 and HMAC-SHA-256 for `hash_chain: sha256` / `hmac_sha256`; adds the `sha2` crate. A chain over an application's own `ChainHash` (`custom(N)`) needs no feature | **experimental** |
//! | `experimental-matrix-reuse` | opt-in page slot reuse and automatic-follow owned matrix reads | **experimental**, disabled by default |
//! | `__test-fault-injection` | fault-injection counters and hooks used by the scalable-path tests | **test infrastructure**: not a production feature, and the counters it exposes are `#[doc(hidden)]` |
//!
//! Requesting a feature-gated operation without its feature is a typed error
//! ([`Error::CompressionFeatureDisabled`]) rather than a silent fallback.
//! Integrity checking (`integrity: crc32` and the CRCs of chunked payloads,
//! matrices and keyed storage) needs no feature.
//!
//! # Guides
//!
//! The repository carries the long-form documentation; these are the entry
//! points, under `docs/` at
//! <https://github.com/shim9610/varlit>:
//!
//! | Guide | Covers |
//! | --- | --- |
//! | `quickstart.md` | shortest path from declaration to a file |
//! | `format-author-guide.md` | declaring a format clause by clause, and what each clause generates |
//! | `spec.md` | the normative wire contract, including streams, tiled matrices and keyed storage, and the `varlit_format!` macro contract |
//! | `how-it-works.md` | how a declaration becomes a file: the storage paths, the published end, streams, matrices and keyed storage, with diagrams |
//! | `api-reference.md` | the complete public surface, feature by feature |
//! | `custom-codec-guide.md` | writing a codec, and the mandatory `SCHEMA_ID` identity contract |
//! | `durability-model.md` | what `flush`, `sync`, and `commit_durable` promise |
//! | `recovery-model.md` | how damaged files are classified and what may be rebuilt |
//! | `scalable-io.md` | stream handles: append and follow without rescanning the file |
//! | `known-limitations.md` | the scale contracts, resource budgets, and what is not verified |
//! | `migration-guide.md` | version-to-version behaviour changes |
//!
//! [`ChunkedBytes`]: crate::ChunkedBytes
//! [`Error::CompressionFeatureDisabled`]: crate::Error::CompressionFeatureDisabled
//! [`FormatSelfTest`]: crate::FormatSelfTest
//! [`FormatSpec`]: crate::FormatSpec
//! [`VarlitDecode`]: crate::VarlitDecode
//! [`VarlitEncode`]: crate::VarlitEncode
//! [`VarlitFile`]: crate::VarlitFile
//! [`VarlitReader`]: crate::VarlitReader
//! [`VarlitWriter`]: crate::VarlitWriter

pub use varlit_core::*;
pub use varlit_macros::{VarlitBlock, varlit_format};

#[doc(hidden)]
pub mod __core {
    pub use varlit_core::*;
}

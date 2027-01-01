//! New source-level interfaces need executable valid/invalid contracts.
//! The frozen legacy inventory records the existing surface, not a claim of
//! complete historical coverage. New entries cannot join by refreshing it.
#![cfg(all(feature = "compression-zstd", feature = "mmap"))]
#![allow(deprecated)] // exercises the deprecated stream handles

#[path = "support/pages.rs"]
mod pages;

#[path = "common/private_tempdir.rs"]
mod private_tempdir;
use quote::ToTokens;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use syn::visit::Visit;
#[allow(dead_code)]
#[path = "support/source_audit.rs"]
mod source_audit;
use source_audit::{Audit, Surface};
#[allow(dead_code)]
#[path = "support/validation_cases.rs"]
mod cases;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The workspace interface inventory. Building it runs `cargo metadata` and
/// parses every library crate, so the tests of this binary share one copy.
fn inventory() -> &'static BTreeMap<String, Surface> {
    static INVENTORY: std::sync::OnceLock<BTreeMap<String, Surface>> = std::sync::OnceLock::new();
    INVENTORY.get_or_init(build_inventory)
}

fn build_inventory() -> BTreeMap<String, Surface> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = std::process::Command::new(cargo)
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(&root)
        .output()
        .expect("run Cargo metadata for coverage inventory");
    assert!(
        output.status.success(),
        "Cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let members: BTreeSet<_> = metadata["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    let mut surfaces = BTreeMap::new();
    for package in metadata["packages"].as_array().unwrap() {
        if !members.contains(package["id"].as_str().unwrap()) {
            continue;
        }
        let name = package["name"].as_str().unwrap();
        let Some(library) = package["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| {
                target["kind"].as_array().unwrap().iter().any(|kind| {
                    matches!(
                        kind.as_str(),
                        Some("lib" | "proc-macro" | "rlib" | "dylib" | "cdylib" | "staticlib")
                    )
                })
            })
        else {
            continue;
        };
        let entrypoint = Path::new(library["src_path"].as_str().unwrap());
        let prefix = match name {
            "varlit" => "facade",
            "varlit-core" => "core",
            "varlit-macros" => "macros",
            other => other,
        };
        let mut audit = Audit {
            root: entrypoint.parent().unwrap().into(),
            crate_name: prefix.into(),
            inventory_only: true,
            generator_crate: library["kind"]
                .as_array()
                .unwrap()
                .iter()
                .any(|kind| kind == "proc-macro"),
            ..Audit::default()
        };
        audit.inspect_file(entrypoint);
        assert!(audit.errors.is_empty(), "{}", audit.errors.join("\n"));
        // Empty libraries still own their Cargo features and will be inventoried
        // as soon as a declaration is added. No directory allowlist to maintain.
        surfaces.extend(audit.inventory);
        for (feature, dependencies) in package["features"].as_object().unwrap() {
            let mut dependencies: Vec<_> = dependencies
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            dependencies.sort_unstable();
            let signature =
                source_audit::fingerprint(&serde_json::to_string(&dependencies).unwrap());
            surfaces.insert(
                format!("feature/{name}/{feature}@{signature}"),
                Surface {
                    signature,
                    reference: feature.clone(),
                },
            );
        }
    }
    assert!(!surfaces.is_empty(), "empty workspace interface inventory");
    surfaces
}

struct Contract {
    symbol: &'static str,
    exercise: Option<&'static str>,
    valid_source: &'static str,
    invalid_source: &'static str,
    valid: fn() -> TestResult,
    invalid: fn() -> TestResult,
}

// A row contains runnable callbacks, not a test-name string. Both bodies are
// compiled and executed by the gate. The source check catches empty/stub rows;
// choosing meaningful assertions still requires review.
macro_rules! contract {
    (@exercise) => { None };
    (@exercise $name:literal) => { Some($name) };
    ($symbol:literal, $(generated $exercise:literal,)? valid $valid:block, invalid $invalid:block) => {
        Contract {
            symbol: $symbol,
            exercise: contract!(@exercise $($exercise)?),
            valid_source: stringify!($valid),
            invalid_source: stringify!($invalid),
            valid: {
                // Contract bodies share a fixture prelude and deliberately
                // assert constants or pass empty ranges as invalid input.
                #[allow(unused_variables, clippy::assertions_on_constants, clippy::reversed_empty_ranges, clippy::unneeded_struct_pattern)]
                fn valid() -> TestResult { $valid }
                valid
            },
            invalid: {
                #[allow(unused_variables, clippy::assertions_on_constants, clippy::reversed_empty_ranges, clippy::unneeded_struct_pattern)]
                fn invalid() -> TestResult { $invalid }
                invalid
            },
        }
    };
}

#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Probe {
    value: u64,
}

/// A variable block in an append log: a replacement can change the file's
/// length.
mod replaced {
    #[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
    #[varlit(id = 97, version = 1, kind = "variable")]
    pub struct Text {
        pub text: String,
    }

    varlit::varlit_format! {
        pub struct ReplacedFormat { magic: b"VREPLACE"; version: 1; endian: little; schema_hash: computed; integrity: crc32; log_storage: linear; blocks: [Text]; }
    }
}

varlit::varlit_format! {
    struct ProbeFormat { magic: b"VCONTRACT"; version: 1; endian: little; integrity: crc32_with_header; blocks: [Probe]; }
}

/// Variable blocks in positional slots (#196). The declarations match those
/// `tests/fixtures/positional-unframed/legacy.varlit` was written from (see
/// its README), so the fixture reads back through this module.
mod positional {
    /// A variable block: no end of its own, so its decode reads to the end
    /// of its input.
    #[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
    #[varlit(id = 60, version = 1, kind = "variable")]
    pub struct Item {
        #[varlit(field_id = 1)]
        pub a: u64,
        #[varlit(field_id = 2)]
        pub name: String,
    }

    /// A variable block whose field is a `Vec` of variable blocks.
    #[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
    #[varlit(id = 61, version = 1, kind = "variable")]
    pub struct Outer {
        #[varlit(field_id = 1)]
        pub items: Vec<Item>,
    }

    /// A fixed block whose last field is a variable block.
    #[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
    #[varlit(id = 67, version = 1, kind = "fixed")]
    pub struct TailItem {
        pub tail: u32,
        pub inner: Item,
    }

    /// A variable block holding a variable block as a field: no positional
    /// slot.
    #[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
    #[varlit(id = 68, version = 1, kind = "variable")]
    pub struct Holder {
        #[varlit(field_id = 1)]
        pub item: Item,
        #[varlit(field_id = 2)]
        pub n: u64,
    }

    varlit::varlit_format! {
        pub struct Legacy { magic: b"NVB3"; version: 1; endian: little; blocks: [Item, Outer, TailItem, Holder]; }
    }

    // No block puts a variable block in a positional slot.
    varlit::varlit_format! {
        pub struct Plain { magic: b"NVB4"; version: 1; endian: little; blocks: [Item, Holder]; }
    }

    /// Written by the unframed rule of 0.13: `Outer { items: [item(1)] }`,
    /// `TailItem { tail: 9, inner: item(2) }`, `Holder { item: item(3), n: 4 }`.
    pub const LEGACY_FILE: &[u8] = include_bytes!("fixtures/positional-unframed/legacy.varlit");

    pub fn item(i: u64) -> Item {
        Item {
            a: i * 7 + 1,
            name: format!("item-{i}"),
        }
    }

    /// The six container-marker bytes after a format's magic.
    pub fn marker(path: &std::path::Path, magic_len: usize) -> std::io::Result<[u8; 6]> {
        let bytes = std::fs::read(path)?;
        Ok(bytes[magic_len..magic_len + 6].try_into().unwrap())
    }

    /// The marker a new file of `spec` is created with.
    pub fn created_marker(
        spec: varlit::FormatSpec,
        magic_len: usize,
    ) -> Result<[u8; 6], Box<dyn std::error::Error>> {
        let directory = super::private_tempdir::private_tempdir()?;
        let path = directory.path().join("created.varlit");
        varlit::VarlitFile::create(spec, &path)?;
        Ok(marker(&path, magic_len)?)
    }

    /// The legacy fixture copied into a private directory.
    pub fn legacy_path()
    -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
        let directory = super::private_tempdir::private_tempdir()?;
        let path = directory.path().join("legacy.varlit");
        std::fs::write(&path, LEGACY_FILE)?;
        Ok((directory, path))
    }

    /// `items` in a `Vec` as the unframed rule of 0.13 wrote them: the count,
    /// then each block's bytes with no length in front.
    pub fn unframed_vec(items: &[Item]) -> varlit::Result<Vec<u8>> {
        let mut bytes = (items.len() as u64).to_le_bytes().to_vec();
        for item in items {
            bytes.extend_from_slice(&varlit::encode_to_vec(item, varlit::Endian::Little)?);
        }
        Ok(bytes)
    }
}

/// A fixed record of plain `u32` fields, declared in the host's byte order:
/// viewed raw on a little-endian host, decoded on a big-endian one.
#[cfg(feature = "zero-copy")]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    varlit::VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[repr(C)]
#[varlit(id = 91, version = 1, kind = "fixed")]
struct RawProbe {
    x: u32,
    y: u32,
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawFixedBlock for RawProbe {
    const RAW_ENDIAN: varlit::Endian = varlit::Endian::NATIVE;
}

/// The same layout declared big-endian: its raw view is refused on every host.
#[cfg(feature = "zero-copy")]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    varlit::VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[repr(C)]
#[varlit(id = 92, version = 1, kind = "fixed")]
struct ForeignRawProbe {
    x: u32,
    y: u32,
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawFixedBlock for ForeignRawProbe {
    // Big-endian, the order the little-endian fixture is not: refused on
    // every host, never a promise the file's order lets through.
    const RAW_ENDIAN: varlit::Endian = varlit::Endian::Big;
}

#[cfg(feature = "zero-copy")]
varlit::varlit_format! {
    struct RawProbeFormat { magic: b"VRAWPRB"; version: 1; endian: little; blocks: [RawProbe, ForeignRawProbe, Probe]; }
}

/// A file of `RawProbe { 1, 2 }` and `ForeignRawProbe { 3, 4 }`, mapped.
#[cfg(feature = "zero-copy")]
fn raw_probe_fixture()
-> Result<(tempfile::TempDir, varlit::VarlitFile, varlit::MmapPayloads), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("raw.varlit");
    let mut writer = RawProbeFormat::create(&path)?;
    writer.push(&RawProbe { x: 1, y: 2 })?;
    writer.push(&ForeignRawProbe { x: 3, y: 4 })?;
    writer.push(&Probe { value: 5 })?;
    writer.sync()?;
    drop(writer);
    let file = RawProbeFormat::open_readonly(&path)?;
    // SAFETY: the fixture owns the file and never modifies it while mapped.
    let mapped = unsafe { file.mmap_payloads()? };
    Ok((directory, file, mapped))
}

/// A matrix cell of one plain `u32`, declared big-endian: its raw view is
/// refused on every host.
#[cfg(feature = "zero-copy")]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    varlit::VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[repr(C)]
#[varlit(id = 93, version = 1, kind = "matrix")]
struct ForeignWord {
    value: u32,
}

#[cfg(feature = "zero-copy")]
impl varlit::VarlitMatrixBlock for ForeignWord {
    const DIMENSIONS: [&'static str; 2] = ["row", "col"];
    const CATEGORY: &'static str = "word";
    const SLOT_STRIDE: u64 = 4;
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawMatrixBlock for ForeignWord {
    // Big-endian, the order the little-endian fixture is not: refused on
    // every host, never a promise the file's order lets through.
    const RAW_ENDIAN: varlit::Endian = varlit::Endian::Big;
}

/// A 2x2 matrix of `ForeignWord` whose cell (1, 0) holds 9, mapped.
#[cfg(feature = "zero-copy")]
fn foreign_word_fixture()
-> Result<(tempfile::TempDir, varlit::VarlitFile, varlit::MmapMatrix), Box<dyn std::error::Error>> {
    use varlit::VarlitBlock as _;
    static BLOCKS: &[varlit::BlockDescriptor] = &[varlit::BlockDescriptor::new(
        ForeignWord::ID,
        "ForeignWord",
        ForeignWord::VERSION,
        varlit::BlockKind::Matrix,
        ForeignWord::FIELDS,
    )];
    static DIMS: &[varlit::MatrixDimensionDescriptor] = &[
        varlit::MatrixDimensionDescriptor::new("row"),
        varlit::MatrixDimensionDescriptor::new("col"),
    ];
    static COMMITS: &[varlit::MatrixCommitDescriptor] = &[varlit::MatrixCommitDescriptor::new(
        "word",
        varlit::MatrixCommitKind::Cell,
    )];
    static MATRIX_BLOCKS: &[varlit::MatrixBlockDescriptor] = &[varlit::MatrixBlockDescriptor::new(
        ForeignWord::ID,
        ["row", "col"],
        "word",
        4,
        [0, 0],
    )];
    let spec = varlit::FormatSpec::new(
        b"VRAWWORD",
        1,
        varlit::Endian::Little,
        0,
        varlit::IndexPolicy::ScanOnOpen,
        varlit::IntegrityPolicy::None,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[ForeignWord::IDENTITY])
    .with_matrix_spec(DIMS, COMMITS, MATRIX_BLOCKS)
    .with_read_limits(varlit::ReadLimits::finite_all(u64::MAX));
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("word.varlit");
    let key = varlit::MatrixKey::new(1, 0);
    let mut writer = spec.create_writer_with_dims(
        &path,
        varlit::MatrixDimensions::from_pairs([("row", 2), ("col", 2)]),
    )?;
    writer.write_matrix_cell(key, &ForeignWord { value: 9 })?;
    writer.commit_matrix_cell::<ForeignWord>(key)?;
    writer.sync()?;
    drop(writer);
    let file = spec.open_readonly(&path)?;
    // SAFETY: the fixture owns the file and never modifies it while mapped.
    let mapped = unsafe { file.mmap_matrix()? };
    Ok((directory, file, mapped))
}

varlit::varlit_format! {
    pub format OwnershipHeader {
        magic: b"OWHD"; version: 1; preset: none;
        layout {
            file_header Header { bytes magic = b"OWHD"; u16 kind; }
            segment Data repeat until_eof {
                lead_in Lead { bytes magic = b"DATA"; u16 kind;
                    i64 next = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw = finalize(target = raw_region_start, relative_to = after_lead_in);
                }
                metadata Meta; raw_region Raw;
            }
        }
    }
}
varlit::varlit_format! {
    pub format PagedDsl {
        magic: b"PGDSL"; version: 1;
        blocks { fixed Tally(id = 72) { value: u64, } }
    }
}

/// A `PagedDsl` file of `count` tallies, for the generated paged accessors.
fn paged_dsl(
    count: u64,
) -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("paged.vdsl");
    let mut writer = PagedDsl::create_writer(&path)?;
    for value in 0..count {
        writer.push_tally(&Tally { value })?;
    }
    writer.flush()?;
    drop(writer);
    Ok((directory, path))
}

varlit::varlit_format! {
    pub format OwnershipIndex {
        magic: b"OWIX"; version: 1; index: keyed_offset_chain;
        blocks { variable OwnedEntry(id = 71, key = [id]) { id: u64, value: u64, } }
    }
}

fn probe(
    damaged: bool,
) -> Result<(tempfile::TempDir, varlit::VarlitFile, u64), Box<dyn std::error::Error>> {
    use std::io::{Seek, SeekFrom, Write};
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("contract.varlit");
    let mut writer = ProbeFormat::spec().create(&path)?;
    let record = writer.push_info(&Probe { value: 19 })?;
    writer.sync()?;
    drop(writer);
    let reader = ProbeFormat::spec().open_readonly(&path)?;
    if damaged {
        let entry = reader.record_entry_at(record.record_offset)?;
        let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
        file.seek(SeekFrom::Start(entry.payload_offset()))?;
        file.write_all(&[0x7f])?;
    }
    Ok((directory, reader, record.record_offset))
}

/// `read_block_at` into a fresh `Probe`, returning it by value for the asserts.
fn read_probe_at(reader: &varlit::VarlitFile, offset: u64) -> varlit::Result<Probe> {
    let mut probe = <Probe as varlit::VarlitEmpty>::empty();
    reader.read_block_at::<Probe>(offset, &mut Vec::new(), &mut probe)?;
    Ok(probe)
}

fn read_policy_probe(
    policy: varlit::ReadValidation,
    damaged: bool,
    limited: bool,
) -> Result<varlit::Result<Probe>, Box<dyn std::error::Error>> {
    let (directory, _original, offset) = probe(damaged)?;
    let mut limits = varlit::ReadLimits::STANDARD.with_read_validation(policy);
    if limited {
        limits = limits.with_max_record_payload_len(0);
    }
    Ok(ProbeFormat::spec()
        .open_readonly_with_limits(directory.path().join("contract.varlit"), limits)
        .and_then(|reader| read_probe_at(&reader, offset)))
}

struct ReplacingCodec;
impl varlit::VarlitDecode for ReplacingCodec {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;
    fn decode_varlit(d: &mut varlit::Decoder<'_>) -> varlit::Result<Self> {
        *d = varlit::Decoder::new_limited(&[], varlit::Endian::Little, u64::MAX);
        Ok(Self)
    }
}

varlit::varlit_format! {
    struct QualificationProbe {
        magic: b"QUALIFY"; version: 1; endian: little; schema_hash: computed;
        // Damaged at a payload's file offset: the append log.
        integrity: crc32_with_header; log_storage: linear; blocks: [Probe];
    }
}

fn qualification_probe(
    damaged: bool,
) -> Result<varlit::FileCheckReport, Box<dyn std::error::Error>> {
    use std::io::{Seek, SeekFrom, Write};
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("qualify.varlit");
    let mut writer = QualificationProbe::create(&path)?;
    let entry = writer.push_info(&Probe { value: 19 })?;
    let offset = writer
        .record_entry_at(entry.record_offset)?
        .payload_offset();
    writer.sync()?;
    drop(writer);
    if damaged {
        let mut bytes = std::fs::OpenOptions::new().write(true).open(&path)?;
        bytes.seek(SeekFrom::Start(offset))?;
        bytes.write_all(&[0x7f])?;
    }
    Ok(QualificationProbe::check_file(&path)?)
}

/// Inverts one byte in place, as a lost or torn page would.
fn flip_byte(path: &Path, offset: u64) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let mut byte = [0u8];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut byte)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(&[!byte[0]])
}

/// A codec whose every element encode is refused.
struct RefusingEncode;
impl varlit::VarlitEncode for RefusingEncode {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;
    fn encode_varlit(&self, _encoder: &mut varlit::Encoder) -> varlit::Result<()> {
        Err(varlit::Error::InvalidCanonicalEncoding(
            "contract element refusal",
        ))
    }
}

/// In-place decode presence flags: a defaulted field absent from the bytes is
/// reset, a required one is refused.
#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 72, version = 1, kind = "variable")]
struct IntoWindow {
    #[varlit(field_id = 1)]
    w: u64,
    #[varlit(field_id = 2, default)]
    added: Vec<u32>,
}
#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 72, version = 1, kind = "variable")]
struct IntoWindowRequiredOnly {
    #[varlit(field_id = 1)]
    w: u64,
}
#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 72, version = 1, kind = "variable")]
struct IntoWindowDefaultOnly {
    #[varlit(field_id = 2)]
    added: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 73, version = 1, kind = "variable", key = "id")]
struct KeyedProbe {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    body: String,
}

varlit::varlit_format! {
    struct KeyedProbeFormat { magic: b"VKEYEDPR"; version: 1; endian: little; integrity: crc32_with_header; blocks: [KeyedProbe]; }
}

/// The keyed collection over `KeyedProbe { id: 7, .. }`, built before the
/// optional damage so that only the later read meets it.
fn keyed_probe(
    damaged: bool,
) -> Result<(tempfile::TempDir, varlit::KeyedBlockVec<u64, KeyedProbe>), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("keyed.varlit");
    let mut writer = KeyedProbeFormat::spec().create(&path)?;
    writer.push_keyed(&KeyedProbe {
        id: 7,
        body: "seven".into(),
    })?;
    writer.sync()?;
    let mut entries = Vec::new();
    writer.block_entries_into::<KeyedProbe>(&mut entries)?;
    drop(writer);
    let keyed = KeyedProbeFormat::spec()
        .open_readonly(&path)?
        .keyed_blocks::<KeyedProbe>()?;
    if damaged {
        flip_byte(
            &path,
            entries[0].payload_offset() + entries[0].payload_len() - 1,
        )?;
    }
    Ok((directory, keyed))
}

varlit::varlit_format! {
    pub format IntoSlots {
        magic: b"VINTOSLT"; version: 1; schema_hash: computed;
        header_slots { capacity: 256; integrity: rolling; blocks: [SlotMark]; }
        blocks {
            variable SlotMark(id = 77) { at: u64, }
            variable SlotOther(id = 78) { at: u64, }
        }
    }
}

/// A file whose header region holds `SlotMark { at: 5 }`.
fn slots_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("slots.varlit");
    let mut writer = IntoSlots::create_writer(&path)?;
    writer.write_header_block(&SlotMark { at: 5 })?;
    drop(writer);
    Ok((directory, path))
}

varlit::varlit_format! {
    pub format GridMatrix {
        magic: b"VGRIDMTX"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix GridCell(id = 74, dims = [row, col], category = data) { value: u64, } }
    }
}

/// Issue #80: the facade reached through a re-export module and named to the
/// macros with `crate = …` / `crate: …;`, including the derive that the format
/// emits for its matrix block.
mod facade_reexport {
    pub use ::varlit as facade;
}

#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed", crate = crate::facade_reexport::facade)]
struct PathedProbe {
    value: u64,
}

varlit::varlit_format! {
    pub format PathedGrid {
        crate: crate::facade_reexport::facade;
        magic: b"VPATHGRD"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix PathedCell(id = 78, dims = [row, col], category = data) { value: u64, } }
    }
}

/// Issue #89: one block declared inline and once more by derive, each with
/// the value spellings the other form started with. Invalid declarations are
/// compile errors, pinned by the `declaration_parity_compile_contracts`
/// trybuild cases; the contracts here run what the accepted ones generate.
fn parity_hot<T>(_: &T) -> bool {
    true
}

/// The derived twin carries the inline block's name, which the computed
/// schema hash covers, so it lives in a module of its own.
mod parity_twin {
    use super::parity_hot;

    #[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
    #[varlit(id = 96, version = 2, kind = variable, key = [id], endian = big)]
    #[varlit(durability = immediate, immediate_if = parity_hot)]
    pub struct ParityNote {
        #[varlit(field_id = 1)]
        pub id: u64,
        #[varlit(field_id = 5)]
        pub text: String,
        #[varlit(field_id = 9, default)]
        pub flags: u32,
    }

    varlit::varlit_format! {
        pub struct ParityDerivedFormat { magic: b"VPARITY"; version: 1; endian: little; schema_hash: computed; blocks: [ParityNote]; }
    }
}
use parity_twin::{ParityDerivedFormat, ParityNote as ParityDerived};

varlit::varlit_format! {
    pub format ParityInline {
        magic: b"VPARITY"; version: 1; endian: little; schema_hash: computed;
        blocks {
            /// The inline twin of `ParityDerived`.
            variable ParityNote(id = 96, version = 2, key = "id", endian = "big", durability = "immediate", immediate_if = "parity_hot") {
                /// The key.
                #[varlit(field_id = 1)]
                id: u64,
                #[varlit(field_id = 5)]
                text: String,
                #[varlit(field_id = 9)]
                flags: u32 = default,
            }
        }
    }
}

/// `ParityDerived` without its byte order: another schema under the same magic.
#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 96, version = 2, kind = variable, key = [id], durability = immediate)]
struct ParityLittle {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 5)]
    text: String,
    #[varlit(field_id = 9, default)]
    flags: u32,
}

varlit::varlit_format! {
    struct ParityLittleFormat { magic: b"VPARITY"; version: 1; endian: little; schema_hash: computed; blocks: [ParityLittle]; }
}

/// Records of the parity blocks that lack one field: the defaulted one, and
/// the required one.
#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 97, kind = variable)]
struct ParityNoFlags {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 5)]
    text: String,
}

#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 98, kind = variable)]
struct ParityNoText {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 9)]
    flags: u32,
}

fn parity_note() -> ParityNote {
    ParityNote {
        id: 0x0102_0304_0506_0708,
        text: String::from("seven"),
        flags: 3,
    }
}

fn parity_derived() -> ParityDerived {
    ParityDerived {
        id: 0x0102_0304_0506_0708,
        text: String::from("seven"),
        flags: 3,
    }
}

fn parity_path() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("parity.varlit");
    Ok((directory, path))
}

/// A 2x2 `PathedGrid` whose cell (1, 0) holds 42.
fn pathed_grid_fixture()
-> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("pathed.varlit");
    let mut writer = PathedGrid::create_writer_with_dims(&path, PathedGridDims { row: 2, col: 2 })?;
    writer.put_pathed_cell(PathedCellKey { row: 1, col: 0 }, &PathedCell { value: 42 })?;
    writer.sync()?;
    drop(writer);
    Ok((directory, path))
}

varlit::varlit_format! {
    pub format ShapedMatrix {
        magic: b"VSHAPEDM"; version: 1; endian: little;
        dims { item: u32, one: u32, group: u32, }
        commit: cell_bitmap { keyspace = [item, one]; categories = [items, starts]; };
        blocks {
            matrix ShapedItem(id = 75, dims = [item, one], category = items) { value: u64, }
            matrix ShapedStart(id = 76, dims = [group, one], category = starts) { at: u64, }
        }
    }
}

varlit::varlit_format! {
    pub format ChunkFmt {
        magic: b"VCHUNKFX"; version: 1; endian: little; integrity: crc32_with_header;
        blocks { variable ChunkBlob(id = 78, key = [id]) { id: u64, bytes: Vec<u8>, } }
    }
}

varlit::varlit_format! {
    pub format KeyedStore {
        magic: b"VCKEYED"; version: 1; schema_hash: computed; integrity: crc32;
        keyed_storage: in_place(free_space = 2%);
        blocks { variable KeyedValue(id = 83, key = [id]) { id: u64, bytes: Vec<u8>, } }
    }
}

varlit::varlit_format! {
    pub format TunedRing {
        magic: b"VCTUNED"; version: 1; schema_hash: computed; integrity: crc32;
        keyed_storage: in_place(free_space = 3%, change_budget = 4_194_304);
        ring_bytes: 1_048_576;
        ring_growth: 30;
        blocks { variable TunedValue(id = 84, key = [id]) { id: u64, bytes: Vec<u8>, } }
    }
}

// Issue #87: one keyed-storage format with a block that follows it, a block
// placed in the log and a block that restates the format's choice.
varlit::varlit_format! {
    pub format PlacedStore {
        magic: b"VCPLACED"; version: 1; schema_hash: computed; integrity: crc32;
        keyed_storage: in_place;
        blocks {
            variable PlacedValue(id = 101, key = [id]) { id: u64, bytes: Vec<u8>, }
            variable LoggedValue(id = 102, key = [id], keyed_storage = log) { id: u64, bytes: Vec<u8>, }
            variable RestatedValue(id = 103, key = [id], keyed_storage = "in_place") { id: u64, bytes: Vec<u8>, }
        }
    }
}

// Issue #153: log blocks with a log region of their own beside one that
// shares the region every other log block uses.
varlit::varlit_format! {
    pub format OwnStore {
        magic: b"VCOWNLOG"; version: 1; schema_hash: computed; integrity: crc32;
        keyed_storage: in_place; log_storage: region;
        blocks {
            variable OwnShared(id = 201) { step: u64, }
            variable OwnBalance(id = 204, key = [account]) { account: u64, }
            variable OwnFirst(id = 202, log_region = own) { step: u64, bytes: Vec<u8>, }
            variable OwnSecond(id = 203, log_region = "own") { step: u64, }
        }
    }
}

/// `OwnStore`'s blocks with the shared one given a region of its own too.
const OWN_ALL: &[varlit::BlockIdentity] = &[
    <OwnShared as varlit::VarlitBlock>::IDENTITY.with_own_log_region(true),
    <OwnFirst as varlit::VarlitBlock>::IDENTITY,
    <OwnSecond as varlit::VarlitBlock>::IDENTITY,
    <OwnBalance as varlit::VarlitBlock>::IDENTITY,
];

/// Eight blocks with a log region of their own: one more than a file holds.
const OWN_TOO_MANY: &[varlit::BlockIdentity] = &[
    varlit::BlockIdentity::new(301, None, false, 1).with_own_log_region(true),
    varlit::BlockIdentity::new(302, None, false, 1).with_own_log_region(true),
    varlit::BlockIdentity::new(303, None, false, 1).with_own_log_region(true),
    varlit::BlockIdentity::new(304, None, false, 1).with_own_log_region(true),
    varlit::BlockIdentity::new(305, None, false, 1).with_own_log_region(true),
    varlit::BlockIdentity::new(306, None, false, 1).with_own_log_region(true),
    varlit::BlockIdentity::new(307, None, false, 1).with_own_log_region(true),
    varlit::BlockIdentity::new(308, None, false, 1).with_own_log_region(true),
];

/// `PlacedStore`'s keyed block given a log region of its own.
const OWN_KEYED: &[varlit::BlockIdentity] = &[
    <PlacedValue as varlit::VarlitBlock>::IDENTITY.with_own_log_region(true),
    <LoggedValue as varlit::VarlitBlock>::IDENTITY,
    <RestatedValue as varlit::VarlitBlock>::IDENTITY,
];

/// A new `OwnStore` file and its writer.
fn own_writer()
-> Result<(tempfile::TempDir, std::path::PathBuf, OwnStoreWriter), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("own.varlit");
    let writer = OwnStore::create_writer(&path)?;
    Ok((directory, path, writer))
}

/// A record's block id, sequence and record offset.
type Walked = (u32, u64, u64);

/// Every record of `path` as a whole-file walk returns it.
fn own_walk(path: &std::path::Path) -> Result<Vec<Walked>, Box<dyn std::error::Error>> {
    let reader = OwnStore::open_reader(path)?;
    let mut entries = Vec::new();
    reader.inner().index_entries_into(&mut entries)?;
    assert_eq!(reader.inner().verify_all()?, entries.len());
    Ok(entries
        .iter()
        .map(|entry| (entry.block_id(), entry.sequence(), entry.record_offset()))
        .collect())
}

/// `PlacedStore`'s blocks with every identity following the format.
const PLACED_FOLLOWING: &[varlit::BlockIdentity] = &[
    <PlacedValue as varlit::VarlitBlock>::IDENTITY,
    <LoggedValue as varlit::VarlitBlock>::IDENTITY
        .with_keyed_placement(varlit::KeyedPlacement::Format),
    <RestatedValue as varlit::VarlitBlock>::IDENTITY
        .with_keyed_placement(varlit::KeyedPlacement::Format),
];

/// `ProbeFormat`'s unkeyed block placed as only a keyed block can be.
const PROBE_LOGGED: &[varlit::BlockIdentity] =
    &[<Probe as varlit::VarlitBlock>::IDENTITY.with_keyed_placement(varlit::KeyedPlacement::Log)];
const PROBE_PLACED: &[varlit::BlockIdentity] =
    &[<Probe as varlit::VarlitBlock>::IDENTITY
        .with_keyed_placement(varlit::KeyedPlacement::InPlace)];

/// A new `PlacedStore` file and its writer.
fn placed_writer()
-> Result<(tempfile::TempDir, std::path::PathBuf, PlacedStoreWriter), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("placed.varlit");
    let writer = PlacedStore::create_writer(&path)?;
    Ok((directory, path, writer))
}

fn logged_value(id: u64, fill: u8) -> LoggedValue {
    LoggedValue {
        id,
        bytes: vec![fill; 9],
    }
}

/// Whether `result` is the refusal of a keyed storage call on a block placed
/// in the log.
fn refused_as_logged<T>(result: varlit::Result<T>) -> bool {
    matches!(result, Err(varlit::Error::InvalidFormatSpec(message)) if message.contains("placed in the append log"))
}

/// A keyed-storage file holding ids 1..=3, synced.
fn keyed_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("keyed.varlit");
    let mut writer = KeyedStore::create_writer(&path)?;
    for id in 1..=3u64 {
        writer.put_keyed_value(&KeyedValue {
            id,
            bytes: vec![id as u8; 10 * id as usize],
        })?;
    }
    writer.sync()?;
    Ok((directory, path))
}

varlit::varlit_format! {
    pub format RefStore {
        magic: b"VCREFS01";
        version: 1;
        endian: little;
        schema_hash: computed;
        keyed_storage: in_place;
        blocks {
            variable RefIndex(id = 91, key = [name]) {
                name: u64,
                first: varlit::RecordRef<RefEvent>,
                events: varlit::RecordRange<RefEvent>,
                peer: varlit::KeyRef<RefIndex>,
            }
            fixed RefEvent(id = 92) { step: u64, }
            fixed RefNote(id = 93) { step: u64, }
        }
    }
}

varlit::varlit_format! {
    pub format RefGrid {
        magic: b"VCREFGRD";
        version: 1;
        dims { scan: u32, ch: u32, }
        commit: cell_bitmap { keyspace = [scan, ch]; categories = [data]; };
        blocks {
            matrix RefCell(id = 94, dims = [scan, ch], category = data) { value: u64, }
        }
    }
}

/// A typed-reference file: events of steps 0 to 4, a note after the
/// second, and index record 1 naming events 1 to 3 and record 2. Returns
/// the event references and the note's.
type RefFixture = (
    tempfile::TempDir,
    std::path::PathBuf,
    Vec<varlit::RecordRef<RefEvent>>,
    varlit::RecordRef<RefNote>,
);

fn refs_fixture() -> Result<RefFixture, Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("refs.varlit");
    let mut writer = RefStore::create_writer(&path)?;
    let mut events = Vec::new();
    let mut note = varlit::RecordRef::null();
    for step in 0..5 {
        events.push(varlit::RecordRef::from_append(
            &writer.push_ref_event(&RefEvent { step })?,
        ));
        if step == 1 {
            note = varlit::RecordRef::from_append(&writer.push_ref_note(&RefNote { step })?);
        }
    }
    for name in [1, 2] {
        writer.put_ref_index(&RefIndex {
            name,
            first: events[name as usize],
            events: varlit::RecordRange::new(events[1], events[3])?,
            peer: varlit::KeyRef::new(3 - name),
        })?;
    }
    writer.sync()?;
    Ok((directory, path, events, note))
}

/// The steps of every record `range` names, through pages of two.
fn ref_range_steps(
    read: impl Fn(
        Option<varlit::PageCursor>,
        &mut Vec<u8>,
        &mut [RefEvent],
    ) -> varlit::Result<varlit::Page>,
) -> varlit::Result<Vec<u64>> {
    let mut out = vec![<RefEvent as varlit::VarlitEmpty>::empty(); 2];
    let mut payload = Vec::new();
    let (mut steps, mut from) = (Vec::new(), None);
    loop {
        let page = read(from, &mut payload, &mut out)?;
        steps.extend(out[..page.filled].iter().map(|event| event.step));
        match page.next {
            Some(next) => from = Some(next),
            None => return Ok(steps),
        }
    }
}

/// A 4 by 2 matrix whose cell (scan, ch) holds `scan * 10 + ch`.
fn ref_grid_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("grid.varlit");
    let mut writer = RefGrid::spec().create_writer_with_dims(
        &path,
        varlit::MatrixDimensions::from_pairs([("scan", 4), ("ch", 2)]),
    )?;
    for scan in 0..4 {
        for ch in 0..2 {
            let key = varlit::MatrixKey::new(scan, ch);
            writer.write_matrix_cell(
                key,
                &RefCell {
                    value: scan * 10 + ch,
                },
            )?;
            writer.commit_matrix_cell::<RefCell>(key)?;
        }
    }
    writer.sync()?;
    Ok((directory, path))
}

fn ref_cells() -> Vec<RefCell> {
    vec![<RefCell as varlit::VarlitEmpty>::empty(); 8]
}

/// Storage counters after real work: a keyed writer with a 1 MiB ring that
/// stores, publishes and removes enough records to split, merge, run rounds,
/// checkpoint and grow its ring; a reader of the 2x2 `AuxGrid` fixture after
/// one cell read; and that fixture's writer after a put. Returns (keyed
/// writer, matrix writer, matrix reader). Run once for every contract.
fn storage_stats_after_work() -> Result<StatsAfterWork, Box<dyn std::error::Error>> {
    static WORK: std::sync::OnceLock<Result<StatsAfterWork, String>> = std::sync::OnceLock::new();
    Ok(WORK
        .get_or_init(|| do_storage_work().map_err(|error| error.to_string()))
        .clone()?)
}

type StatsAfterWork = (
    varlit::StorageStats,
    varlit::StorageStats,
    varlit::StorageStats,
);

fn do_storage_work() -> Result<StatsAfterWork, Box<dyn std::error::Error>> {
    let dir = private_tempdir::private_tempdir()?;
    let mut keyed = varlit::VarlitFile::create(TunedRing::spec(), dir.path().join("work"))?;
    for n in 0..3000u64 {
        let id = n * 7919 % 3000;
        let len = 64 + (id % 7) as usize * 300;
        keyed.put_keyed(&TunedValue {
            id,
            bytes: vec![id as u8; len],
        })?;
        if n % 500 == 499 {
            keyed.sync()?;
        }
    }
    for id in 0..2900u64 {
        keyed.remove_keyed::<TunedValue>(&id)?;
    }
    keyed.sync()?;
    // One round of 6 MiB: past the 4 MiB change budget.
    for id in 10_000..10_096u64 {
        keyed.put_keyed(&TunedValue {
            id,
            bytes: vec![1; 64 << 10],
        })?;
    }
    keyed.sync()?;
    let keyed_stats = keyed.storage_stats()?;
    let (_grid, path) = aux_grid_fixture()?;
    let reader = varlit::VarlitFile::open_readonly(AuxGrid::spec(), &path)?;
    let mut cell = AuxCell { value: 0 };
    reader.read_matrix_cell(varlit::MatrixKey::new(0, 0), &mut cell)?;
    let reader_stats = reader.storage_stats()?;
    let mut writer = varlit::VarlitFile::open(AuxGrid::spec(), &path)?;
    writer.put_matrix_cell(varlit::MatrixKey::new(1, 1), &AuxCell { value: 5 })?;
    writer.sync()?;
    Ok((keyed_stats, writer.storage_stats()?, reader_stats))
}

/// The parts a read-only handle gives of `id`'s value in [`keyed_fixture`]'s
/// file from `offset` through a buffer of `buf` bytes, each as (value
/// length, offset, bytes), and the length the call returned. A value there
/// is 24 bytes of field header and vector length, then the vector.
#[allow(clippy::type_complexity)]
fn keyed_parts(
    path: &std::path::Path,
    id: u64,
    offset: u64,
    buf: usize,
) -> varlit::Result<(Option<u64>, Vec<(u64, u64, Vec<u8>)>)> {
    let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), path)?;
    let mut buf = vec![0u8; buf];
    let mut parts = Vec::new();
    let len = file.read_keyed_value_parts::<KeyedValue>(&id, offset, &mut buf, &mut |part| {
        parts.push((part.value_len, part.offset, part.bytes.to_vec()));
        Ok(true)
    })?;
    Ok((len, parts))
}

fn keyed_out() -> KeyedValue {
    KeyedValue {
        id: 0,
        bytes: Vec::new(),
    }
}

/// A file with one chunked record (id 1, 200 000 bytes) and one short one
/// (id 2, no bytes).
fn chunk_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let native = directory.path().join("chunks.varlit");
    let big = ChunkBlob {
        id: 1,
        bytes: (0..200_000u32).map(|i| (i % 251) as u8).collect(),
    };
    let small = ChunkBlob {
        id: 2,
        bytes: Vec::new(),
    };
    let mut writer = ChunkFmt::spec().create_writer(&native)?;
    writer.push_keyed(&big)?;
    writer.push_keyed(&small)?;
    writer.sync()?;
    drop(writer);
    Ok((directory, native))
}

/// The fixture's entries: the chunked record first, then the short one.
fn chunk_entries(
    path: &std::path::Path,
) -> Result<Vec<varlit::RecordIndexEntry>, Box<dyn std::error::Error>> {
    let reader = ChunkFmt::spec().open_reader(path)?;
    let mut entries = Vec::new();
    reader.block_entries_into::<ChunkBlob>(&mut entries)?;
    Ok(entries)
}

varlit::varlit_format! {
    pub format AuxGrid {
        magic: b"VAUXGRID"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        aux { notes: 8, }
        blocks { matrix AuxCell(id = 86, dims = [row, col], category = data) { value: u64, } }
    }
}

/// A 2x2 matrix with aux `notes` holding 1..=8 and cell (0, 0) holding 11.
fn aux_grid_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("aux-grid.varlit");
    let mut writer = AuxGrid::create_writer_with_dims(&path, AuxGridDims { row: 2, col: 2 })?;
    writer.put_aux_cell(AuxCellKey { row: 0, col: 0 }, &AuxCell { value: 11 })?;
    writer.write_notes_aux(0, &[1, 2, 3, 4, 5, 6, 7, 8])?;
    writer.sync()?;
    drop(writer);
    Ok((directory, path))
}

/// An `OwnershipHeader` layout file with one segment: metadata `meta`, raw
/// bytes `data`.
fn layout_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("layout.owhd");
    let mut writer = OwnershipHeader::create_layout_writer_with_typed_header(
        &path,
        OwnershipHeaderHeaderLayoutFields { kind: 1 },
    )?;
    writer.write_data(OwnershipHeaderDataLayoutWrite {
        fields: OwnershipHeaderDataLayoutFields { kind: 7 },
        footer_fields: OwnershipHeaderDataLayoutFooterFields,
        metadata: b"meta",
        raw: b"data",
    })?;
    writer.flush()?;
    drop(writer);
    Ok((directory, path))
}

/// A `ProbeFormat` file with metadata `owner` written twice (`old`, then
/// `new`).
fn metadata_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("metadata.varlit");
    let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?;
    file.write_metadata("owner", b"old")?;
    file.write_metadata("owner", b"new")?;
    file.sync()?;
    drop(file);
    Ok((directory, path))
}

/// A builder holding `ProbeFormat`'s required settings.
fn probe_builder() -> varlit::FormatSpecBuilder {
    let spec = ProbeFormat::spec();
    varlit::FormatSpec::builder()
        .magic(spec.magic())
        .version(spec.version())
        .endian(spec.endian())
        .integrity_policy(spec.integrity_policy())
        .blocks(spec.blocks())
        .block_identities(spec.block_identities())
}

/// The `KeyedStore` settings as a builder.
fn keyed_builder() -> varlit::FormatSpecBuilder {
    let spec = KeyedStore::spec();
    varlit::FormatSpec::builder()
        .magic(spec.magic())
        .version(spec.version())
        .endian(spec.endian())
        .integrity_policy(spec.integrity_policy())
        .blocks(spec.blocks())
        .block_identities(spec.block_identities())
}

/// A 2x2 matrix whose cell (0, 0) holds 11.
fn grid_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("grid.varlit");
    let mut writer = GridMatrix::create_writer_with_dims(&path, GridMatrixDims { row: 2, col: 2 })?;
    writer.put_grid_cell(GridCellKey { row: 0, col: 0 }, &GridCell { value: 11 })?;
    writer.sync()?;
    drop(writer);
    Ok((directory, path))
}

/// A 2x2 matrix with every cell committed: (r, c) holds 10 * r + c + 1.
fn full_grid_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("full-grid.varlit");
    let mut writer = GridMatrix::create_writer_with_dims(&path, GridMatrixDims { row: 2, col: 2 })?;
    for row in 0..2u64 {
        for col in 0..2u64 {
            let key = GridCellKey { row, col };
            writer.write_grid_cell(
                key,
                &GridCell {
                    value: 10 * row + col + 1,
                },
            )?;
            writer.commit_grid_cell(key)?;
        }
    }
    writer.sync()?;
    drop(writer);
    Ok((directory, path))
}

varlit::varlit_format! {
    pub format IntoStream {
        magic: b"VINTOSTR"; version: 1; integrity: crc32_with_header;
        blocks {
            variable StreamEntry(id = 75) { id: u64, value: u64, }
            variable OtherEntry(id = 76) { id: u64, }
        }
    }
}

/// A stream reader over a file holding `StreamEntry { id: 7, value: 70 }`,
/// opened before the optional damage so that only the later read meets it.
fn stream_fixture(
    damaged: bool,
) -> Result<(tempfile::TempDir, IntoStreamStreamReader), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("stream.varlit");
    let mut writer = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?;
    let info = writer.push_stream_entry(&StreamEntry { id: 7, value: 70 })?;
    writer.sync()?;
    drop(writer);
    let reader = IntoStream::open_stream_reader(&path, varlit::StreamOptions::default())?;
    if damaged {
        flip_byte(&path, info.payload_offset)?;
    }
    Ok((directory, reader))
}

varlit::varlit_format! {
    struct ResumeProbe {
        magic: b"VRESUMEP"; version: 1; endian: little; integrity: crc32_with_header;
        index: header_tails; commit: transaction_marker(on_flush); blocks: [Probe];
    }
}

/// A file of three `Probe` records, its first record offset and its end.
fn resume_probe()
-> Result<(tempfile::TempDir, std::path::PathBuf, u64, u64), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("resume.varlit");
    let mut writer = ResumeProbe::spec().create(&path)?;
    for value in 0..3 {
        writer.push(&Probe { value })?;
    }
    writer.flush()?;
    drop(writer);
    let file = varlit::VarlitFile::open_readonly_lazy(ResumeProbe::spec(), &path)?;
    let mut buffer = Vec::new();
    let start = file.record_map(&mut buffer)?.resume_offset();
    let mut map = file.record_map(&mut buffer)?;
    map.fill()?;
    let end = map.resume_offset();
    Ok((directory, path, start, end))
}

varlit::varlit_format! {
    struct BarrierProbe {
        magic: b"VBARRIER"; version: 1; endian: little; integrity: crc32_with_header;
        recovery: truncate_tail; index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit, single_barrier); blocks: [Probe];
    }
}
varlit::varlit_format! {
    struct WeakBarrierProbe {
        magic: b"VWEAKBAR"; version: 1; endian: little; integrity: crc32;
        recovery: truncate_tail; index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(on_flush, single_barrier); blocks: [Probe];
    }
}

/// Commits `Probe { value: 1 }` durably, then `Probe { value: 2 }` in a second
/// transaction, optionally tears that second record, and returns the values a
/// fresh read-only open reports as committed.
fn single_barrier_probe(
    spec: varlit::FormatSpec,
    tear: bool,
) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("barrier.varlit");
    let mut file = spec.create(&path)?;
    file.push(&Probe { value: 1 })?;
    file.commit_durable()?;
    let torn = file.push_info(&Probe { value: 2 })?.payload_offset;
    // Only a transaction no barrier covered can be torn.
    if tear {
        file.commit()?;
    } else {
        file.commit_durable()?;
    }
    drop(file);
    if tear {
        flip_byte(&path, torn)?;
    }
    let reader = spec.open_readonly(&path)?;
    let (mut scratch, mut out, mut values) = (
        Vec::new(),
        <Probe as varlit::VarlitEmpty>::empty(),
        Vec::new(),
    );
    for entry in reader.block_chain(<Probe as varlit::VarlitBlock>::ID)? {
        reader.decode_block_into(&entry?, &mut scratch, &mut out)?;
        values.push(out.value);
    }
    values.reverse();
    Ok(values)
}

varlit::varlit_format! {
    struct LinkedProbe {
        magic: b"VLINKPRB"; version: 1; endian: little; integrity: crc32;
        recovery: truncate_tail; index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit, linked); blocks: [Probe];
    }
}

/// Commits `Probe { value: 1 }` and `Probe { value: 2 }` in two durable
/// transactions under `spec`, then reopens as a writer and returns the
/// values it kept, oldest first.
fn linked_probe(spec: varlit::FormatSpec) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("linked.varlit");
    let mut file = spec.create(&path)?;
    file.push(&Probe { value: 1 })?;
    file.commit_durable()?;
    file.push(&Probe { value: 2 })?;
    if spec.commit_policy().marker_on_flush() {
        file.sync()?;
    } else {
        file.commit_durable()?;
    }
    drop(file);
    let writer = spec.open(&path)?;
    let (mut scratch, mut out, mut values) = (
        Vec::new(),
        <Probe as varlit::VarlitEmpty>::empty(),
        Vec::new(),
    );
    for entry in writer.block_chain(<Probe as varlit::VarlitBlock>::ID)? {
        writer.decode_block_into(&entry?, &mut scratch, &mut out)?;
        values.push(out.value);
    }
    values.reverse();
    Ok(values)
}

varlit::varlit_format! {
    struct LimitProbe {
        magic: b"VLIMITPB"; version: 1; endian: little; integrity: crc32;
        recovery: truncate_tail; index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit); max_transaction_bytes: 4096;
        blocks: [Probe];
    }
}

/// How a commit ends the transaction a limit probe pushed.
type LimitEnd<W> = fn(&mut W) -> varlit::Result<varlit::CommitOutcome>;

/// Pushes probes `0..records` as one transaction under `spec`, ends it
/// with `end`, and returns what `end` reported with the values a writer
/// reopen then keeps, oldest first.
fn limit_probe(
    spec: varlit::FormatSpec,
    records: u64,
    end: LimitEnd<varlit::VarlitFile>,
) -> Result<(varlit::CommitOutcome, Vec<u64>), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("limit.varlit");
    let mut file = spec.create(&path)?;
    for value in 0..records {
        file.push(&Probe { value })?;
    }
    let outcome = end(&mut file)?;
    drop(file);
    Ok((outcome, limit_kept(spec, &path)?))
}

/// [`limit_probe`] through the [`varlit::VarlitWriter`] wrapper.
fn limit_writer_probe(
    spec: varlit::FormatSpec,
    records: u64,
    end: LimitEnd<varlit::VarlitWriter>,
) -> Result<(varlit::CommitOutcome, Vec<u64>), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("limit.varlit");
    let mut writer = spec.create_writer(&path)?;
    for value in 0..records {
        writer.push(&Probe { value })?;
    }
    let outcome = end(&mut writer)?;
    drop(writer);
    Ok((outcome, limit_kept(spec, &path)?))
}

/// The probe values a writer reopen of `path` keeps, oldest first.
fn limit_kept(
    spec: varlit::FormatSpec,
    path: &std::path::Path,
) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    let writer = spec.open(path)?;
    let (mut scratch, mut out, mut values) = (
        Vec::new(),
        <Probe as varlit::VarlitEmpty>::empty(),
        Vec::new(),
    );
    for entry in writer.block_chain(<Probe as varlit::VarlitBlock>::ID)? {
        writer.decode_block_into(&entry?, &mut scratch, &mut out)?;
        values.push(out.value);
    }
    values.reverse();
    Ok(values)
}

/// Whether `spec` with `limit` is refused as an invalid spec.
fn limit_refused(spec: varlit::FormatSpec, limit: varlit::TransactionLimit) -> bool {
    matches!(
        spec.with_transaction_limit(limit).validate(),
        Err(varlit::Error::InvalidFormatSpec(_))
    )
}

/// `spec` with tail hints, which walk history a linked file must not walk.
fn linked_refused(spec: varlit::FormatSpec) -> bool {
    matches!(
        spec.with_index_policy(spec.index_policy().with_header_tails(true))
            .validate(),
        Err(varlit::Error::InvalidFormatSpec(_))
    )
}

varlit::varlit_format! {
    struct TailProbe {
        magic: b"VTAILPRB"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32; index: header_tails; commit: transaction_marker(on_flush);
        blocks: [Probe];
    }
}

/// An 8 KiB spacing with 256-byte anchors, so a few thousand probes cross
/// many anchors.
const SMALL_ANCHORS: varlit::AnchorPolicy = varlit::AnchorPolicy::every(13, true);

/// `records` probes written under `policy`, closed.
fn anchored_probe(
    policy: varlit::AnchorPolicy,
    records: u64,
) -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("anchored.varlit");
    let mut file = ProbeFormat::spec().with_anchors(policy).create(&path)?;
    for value in 0..records {
        file.push(&Probe { value })?;
    }
    file.flush()?;
    drop(file);
    Ok((directory, path))
}

/// Damages every anchor the file holds whole.
fn damage_all_anchors(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let layout = ProbeFormat::spec()
        .open_readonly(path)?
        .anchor_layout()
        .ok_or("an anchored file")?;
    let physical = std::fs::metadata(path)?.len();
    let mut k = 1;
    while layout.anchor_physical(k).ok_or("an anchor")? + layout.hole() <= physical {
        damage_anchor(path, k)?;
        k += 1;
    }
    assert!(k > 2, "the fixture crossed too few anchors");
    Ok(())
}

/// Flips a byte inside anchor `k`'s reserved range.
fn damage_anchor(path: &std::path::Path, k: u64) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{Seek, SeekFrom, Write};
    let layout = ProbeFormat::spec()
        .open_readonly(path)?
        .anchor_layout()
        .ok_or("an anchored file")?;
    let at = layout.anchor_physical(k).ok_or("an anchor")? + 16;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    file.seek(SeekFrom::Start(at))?;
    let mut byte = [0u8; 1];
    std::io::Read::read_exact(&mut file, &mut byte)?;
    file.seek(SeekFrom::Start(at))?;
    file.write_all(&[byte[0] ^ 0xff])?;
    Ok(())
}

/// A probe file of `records` records and the page/cursor helpers its paged
/// contracts share.
fn paged_probe(
    records: u64,
) -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    anchored_probe(varlit::AnchorPolicy::NONE, records)
}

/// A cursor past the end of any 20-record probe: taken from a much longer one.
fn buf_of(n: usize) -> Vec<varlit::RecordIndexEntry> {
    vec![varlit::RecordIndexEntry::EMPTY; n]
}

fn foreign_cursor() -> Result<varlit::PageCursor, Box<dyn std::error::Error>> {
    let (_d, path) = paged_probe(400)?;
    let file = ProbeFormat::spec().open_readonly(&path)?;
    let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 300];
    Ok(file
        .index_entries(&mut buf)?
        .next
        .ok_or("a long probe pages")?)
}

// ---------------------------------------------------------------------------
// Field-walk fixtures: a chunked record decoded field by field from storage
// ---------------------------------------------------------------------------

varlit::varlit_format! {
    pub format WalkFmt {
        magic: b"VWALKFX1"; version: 1; endian: little; integrity: crc32_with_header;
        blocks { variable WalkRow(id = 79) {
            id: u64, samples: Vec<u32>, text: String, flags: Vec<bool>,
        } }
    }
}

// The same block read with a count its data cannot hold.
varlit::varlit_format! {
    pub format WalkWrongFmt {
        magic: b"VWALKFX1"; version: 1; endian: little; integrity: crc32_with_header;
        blocks { variable WalkWrong(id = 79) { id: u64, samples: Vec<u64>, } }
    }
}

fn walk_row() -> WalkRow {
    WalkRow {
        id: 7,
        samples: (0..50_000u32)
            .map(|i| i.wrapping_mul(2_654_435_761))
            .collect(),
        text: "walk".repeat(25_000),
        flags: (0..10_000).map(|i| i % 3 == 0).collect(),
    }
}

/// A file holding [`walk_row`] as one chunked record.
fn walk_fixture() -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("walk.varlit");
    let mut writer = WalkFmt::spec().create_writer(&path)?;
    writer.push(&walk_row())?;
    writer.sync()?;
    Ok((directory, path))
}

type WalkFn =
    fn(&mut WalkRow, &mut varlit::__core::__private::RecordFields<'_>) -> varlit::Result<()>;

thread_local! {
    static WALK: std::cell::Cell<Option<WalkFn>> = const { std::cell::Cell::new(None) };
}

/// `WalkRow` under another name, whose field walk is whatever [`walk_with`]
/// was given: how a contract drives a `RecordFields` by hand.
struct WalkProbe(WalkRow);

impl varlit::VarlitEncode for WalkProbe {
    const WIRE_TYPE: varlit::WireType = <WalkRow as varlit::VarlitEncode>::WIRE_TYPE;
    fn encode_varlit(&self, encoder: &mut varlit::Encoder) -> varlit::Result<()> {
        self.0.encode_varlit(encoder)
    }
}

impl varlit::VarlitDecode for WalkProbe {
    const WIRE_TYPE: varlit::WireType = <WalkRow as varlit::VarlitDecode>::WIRE_TYPE;
    fn decode_varlit(decoder: &mut varlit::Decoder<'_>) -> varlit::Result<Self> {
        decoder.decode_value::<WalkRow>().map(Self)
    }
}

impl varlit::VarlitBlock for WalkProbe {
    const ID: u32 = <WalkRow as varlit::VarlitBlock>::ID;
    const VERSION: u16 = <WalkRow as varlit::VarlitBlock>::VERSION;
    const KIND: varlit::BlockKind = <WalkRow as varlit::VarlitBlock>::KIND;
    const ENDIAN: Option<varlit::Endian> = <WalkRow as varlit::VarlitBlock>::ENDIAN;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = <WalkRow as varlit::VarlitBlock>::SCHEMA_FINGERPRINT;
    const __VARLIT_FIELDS: Option<varlit::__core::__private::FieldsCodec<Self>> =
        Some(varlit::__core::__private::FieldsCodec::new(
            |out, fields| (WALK.get().expect("walk_with sets it"))(&mut out.0, fields),
        ));
}

/// Runs `walk` over the fixture's record and returns what it left in the row.
fn walk_with(path: &std::path::Path, walk: WalkFn) -> varlit::Result<WalkRow> {
    WALK.set(Some(walk));
    let reader = WalkFmt::spec().open_reader(path)?;
    let mut entries = Vec::new();
    reader.block_entries_into::<WalkProbe>(&mut entries)?;
    let mut out = WalkProbe(<WalkRow as varlit::VarlitEmpty>::empty());
    reader.decode_block_into(&entries[0], &mut Vec::new(), &mut out)?;
    Ok(out.0)
}

/// How far a reader opened after one synced entry trails once `synced` more
/// entries are synced and one more is appended without a sync, and the end
/// of the prefix it holds.
fn stream_lag(synced: u64) -> Result<(varlit::SnapshotStatus, u64), Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("lag.varlit");
    let mut writer = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?;
    writer.push_stream_entry(&StreamEntry { id: 0, value: 0 })?;
    writer.sync()?;
    let reader = IntoStream::open_stream_reader(&path, varlit::StreamOptions::default())?;
    for id in 1..=synced {
        writer.push_stream_entry(&StreamEntry { id, value: id })?;
        writer.sync()?;
    }
    writer.push_stream_entry(&StreamEntry { id: 99, value: 99 })?;
    let status = reader.snapshot_status()?;
    let held = reader.committed_len();
    drop(writer);
    Ok((status, held))
}

/// Writes three `Probe`s under `flush`, syncs, and returns how many records a
/// fresh read-only open of the file reports.
fn flushed_probe(flush: varlit::DeviceFlush) -> Result<usize, Box<dyn std::error::Error>> {
    let dir = private_tempdir::private_tempdir()?;
    let path = dir.path().join("flush.varlit");
    let spec = ProbeFormat::spec().with_device_flush(flush);
    assert_eq!(spec.device_flush(), flush);
    {
        let mut file = spec.create(&path)?;
        for value in 0..3 {
            file.push(&Probe { value })?;
        }
        file.sync()?;
    }
    let reader = ProbeFormat::spec().open_readonly(&path)?;
    Ok(crate::pages::all_entries!(reader).len())
}

#[cfg(feature = "compression-zstd")]
varlit::varlit_format! {
    pub format CompressedVc {
        magic: b"VCOMPVC"; version: 1; endian: little; integrity: crc32_with_header;
        compression: variable_blocks(zstd, level = default, header = record_explicit, min_len = 1, only_if_smaller = false, max_len = 1048576);
        blocks { variable CompressedRow(id = 91) { id: u64, bytes: Vec<u8>, } }
    }
}

/// A one-block format spec over `blocks`, to show what validation refuses.
fn dup_block_spec(blocks: &'static [varlit::BlockDescriptor]) -> varlit::FormatSpec {
    varlit::FormatSpec::new(
        b"DUPBLK",
        1,
        varlit::Endian::Little,
        0,
        varlit::IndexPolicy::new(true, false, false, false),
        varlit::IntegrityPolicy::None,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        blocks,
    )
}

#[cfg(feature = "__test-fault-injection")]
thread_local! {
    static PUBLISHED_WINDOWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A publication-window hook that counts the replacements published on this
/// thread.
#[cfg(feature = "__test-fault-injection")]
fn count_published_windows(point: &'static str, _path: &Path) {
    if point == "replace.published" {
        PUBLISHED_WINDOWS.set(PUBLISHED_WINDOWS.get() + 1);
    }
}

/// Publishes one replacement on this thread and returns how many times the
/// counting hook ran for it.
#[cfg(feature = "__test-fault-injection")]
fn published_windows_of_one_replacement() -> Result<usize, Box<dyn std::error::Error>> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("window.varlit");
    {
        let mut writer = ProbeFormat::spec().create_writer(&path)?;
        writer.push(&Probe { value: 1 })?;
        writer.flush()?;
        writer.sync()?;
    }
    let mut writer = ProbeFormat::spec().open_writer(&path)?;
    PUBLISHED_WINDOWS.set(0);
    writer.replace(0, &Probe { value: 2 })?;
    Ok(PUBLISHED_WINDOWS.get())
}

mod chain_probe {
    varlit::varlit_format! {
        pub format ChainProbe {
            magic: b"VCHAINPR";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: none;
            commit: transaction_marker(on_flush);
            hash_chain: custom(200);
            blocks {
                fixed Tick(id = 1) { step: u64, }
                fixed Noise(id = 2, hash_chain = off) { step: u64, }
            }
        }
    }

    /// FNV-1a 64 spread over 32 bytes: any function can be lent.
    #[derive(Default)]
    pub struct Fnv(pub u64);

    impl varlit::ChainHash for Fnv {
        fn function_id(&self) -> u8 {
            200
        }
        fn reset(&mut self) {
            self.0 = 0xcbf2_9ce4_8422_2325;
        }
        fn update(&mut self, bytes: &[u8]) {
            for byte in bytes {
                self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        fn finish(&mut self) -> [u8; 32] {
            let mut out = [0; 32];
            for (at, chunk) in out.chunks_mut(8).enumerate() {
                chunk.copy_from_slice(&(self.0 ^ at as u64).to_le_bytes());
            }
            out
        }
    }

    /// A keyed function with another id than the format declares.
    #[derive(Default)]
    pub struct Other(pub Fnv);

    impl varlit::ChainHash for Other {
        fn function_id(&self) -> u8 {
            201
        }
        fn keyed(&self) -> bool {
            true
        }
        fn reset(&mut self) {
            self.0.reset();
        }
        fn update(&mut self, bytes: &[u8]) {
            self.0.update(bytes);
        }
        fn finish(&mut self) -> [u8; 32] {
            self.0.finish()
        }
    }
}
use chain_probe::{ChainProbe, Fnv, Noise as ChainNoise, Other as OtherHash, Tick as ChainTick};
use varlit::ChainHash as _;

/// A handle on a chained file with the application hash lent.
fn chain_file(path: &Path, create: bool) -> varlit::Result<varlit::VarlitFile> {
    let mut file = if create {
        varlit::VarlitFile::create(ChainProbe::spec(), path)?
    } else {
        varlit::VarlitFile::open(ChainProbe::spec(), path)?
    };
    file.set_chain_hash(Box::new(Fnv::default()))?;
    Ok(file)
}

/// A chained file with two commits, and the head after each.
fn chain_fixture() -> Result<
    (
        tempfile::TempDir,
        std::path::PathBuf,
        [varlit::ChainHead; 2],
    ),
    Box<dyn std::error::Error>,
> {
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("chain");
    let mut file = chain_file(&path, true)?;
    file.push(&ChainTick { step: 1 })?;
    file.push(&ChainNoise { step: 1 })?;
    file.commit()?;
    let first = file.chain_head()?.ok_or("no head after the first commit")?;
    file.push(&ChainTick { step: 2 })?;
    file.commit()?;
    let second = file
        .chain_head()?
        .ok_or("no head after the second commit")?;
    drop(file);
    Ok((directory, path, [first, second]))
}

/// The mismatch a chain verification reported, if it reported one.
fn chain_mismatch(
    result: varlit::Result<varlit::ChainReport>,
) -> Option<varlit::ChainMismatchKind> {
    match result {
        Err(varlit::Error::ChainMismatch { kind, .. }) => Some(kind),
        _ => None,
    }
}

/// A plain probe file with `records` records and a reader on it.
fn follow_probe(
    records: u64,
) -> Result<(tempfile::TempDir, std::path::PathBuf, varlit::VarlitWriter), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("follow");
    let mut writer = ProbeFormat::spec().create_writer(&path)?;
    for value in 0..records {
        writer.push(&Probe { value })?;
    }
    writer.flush()?;
    writer.sync()?;
    Ok((directory, path, writer))
}

varlit::varlit_format! {
    struct ProbeMarked { magic: b"VCONTMARK"; version: 1; endian: little; integrity: crc32_with_header; commit: transaction_marker(explicit, single_barrier); blocks: [Probe]; }
}

/// Writes `Probe`s 0..3 through a stream writer and returns the directory,
/// the stream file and a path for the converted file.
fn stream_probe()
-> Result<(tempfile::TempDir, std::path::PathBuf, std::path::PathBuf), Box<dyn std::error::Error>> {
    let dir = private_tempdir::private_tempdir()?;
    let (source, out) = (dir.path().join("s.varlit"), dir.path().join("t.varlit"));
    let mut writer = varlit::VarlitStreamWriter::create(
        ProbeFormat::spec(),
        &source,
        varlit::StreamOptions::default(),
    )?;
    for value in 0..3 {
        writer.push_info(&Probe { value })?;
    }
    writer.sync()?;
    drop(writer);
    Ok((dir, source, out))
}

/// The `Probe` values a converted file holds.
fn probe_values(
    spec: varlit::FormatSpec,
    path: &std::path::Path,
) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    let reader = spec.open_reader(path)?;
    let (mut entries, mut scratch, mut values) = (Vec::new(), Vec::new(), Vec::new());
    reader.block_entries_into::<Probe>(&mut entries)?;
    for entry in &entries {
        let mut probe = Probe { value: 0 };
        reader.decode_block_into(entry, &mut scratch, &mut probe)?;
        values.push(probe.value);
    }
    Ok(values)
}

const CONTRACTS: &[Contract] = &[
    contract!("core/codec.rs::codec::VarlitDecode::const:__VARLIT_BULK@0849371dcc74d2a2",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:raw_numeric@59ecb444da197c3f", generated "decode_block_into",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:raw_numeric@cda29e3269fd0b1f", generated "decode_block_into",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::struct:BulkCodec@253d4ad21b3759f9",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::struct:BulkField@29d14566e2f40aaf",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:FieldsCodec@8f6c864a2e8aec53",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:RecordField@1e30a50d407e2735",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:RecordFields@cacfbb84965cbbf2",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::RecordField::fn:id@9beca0d42b8b6909",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::RecordField::fn:wire_type@cec14d111df8ea19",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::RecordFields < '_ >::fn:decode_into@bf2236dfe7270d0c",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::RecordFields < '_ >::fn:next@969a1b1f72a64dab",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::struct:FieldsCodec@253d4ad21b3759f9",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::struct:RecordField@cbf29ce484222325",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::struct:RecordFields@29d14566e2f40aaf",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:BulkCodec@5f46784de6ff371e",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:BulkField@9675f29ac7d24d30",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:FieldsCodec@06aba1fa6e180d39",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:RecordField@05727259a520adf3",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:RecordFields@6225ce539686d080",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitKeyedBlock::fn:__varlit_decode_key_into@0289dc7ed56c6ab4",
        valid { use varlit::VarlitKeyedBlock; let key = varlit::encode_to_vec(&9u64, varlit::Endian::Big)?; let mut out = KeyedProbe { id: 1, body: "kept".into() }; let mut d = varlit::Decoder::new(&key, varlit::Endian::Big); KeyedProbe::__varlit_decode_key_into(&mut out, &mut d)?; assert_eq!(out, KeyedProbe { id: 9, body: "kept".into() }); assert_eq!(d.remaining(), 0); Ok(()) },
        invalid { use varlit::VarlitKeyedBlock; let key = [0u8; 3]; let mut out = <KeyedProbe as varlit::VarlitEmpty>::empty(); let mut d = varlit::Decoder::new(&key, varlit::Endian::Big); assert!(KeyedProbe::__varlit_decode_key_into(&mut out, &mut d).is_err()); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitKeyedBlock::fn:__varlit_decode_value_fields_into@e5323dc854122bda",
        valid { use varlit::VarlitKeyedBlock; let probe = KeyedProbe { id: 7, body: "b".into() }; let mut e = varlit::Encoder::new(varlit::Endian::Little); probe.__varlit_encode_value(&mut e)?; let value = e.into_inner(); let mut out = KeyedProbe { id: 42, body: "stale".into() }; let mut d = varlit::Decoder::new(&value, varlit::Endian::Little); KeyedProbe::__varlit_decode_value_fields_into(&mut out, &mut d)?; assert_eq!(out, KeyedProbe { id: 42, body: "b".into() }); Ok(()) },
        invalid { use varlit::VarlitKeyedBlock; let value = varlit::encode_to_vec(&KeyedProbe { id: 7, body: "b".into() }, varlit::Endian::Little)?; let mut out = <KeyedProbe as varlit::VarlitEmpty>::empty(); let mut d = varlit::Decoder::new(&value[..value.len() - 1], varlit::Endian::Little); assert!(KeyedProbe::__varlit_decode_value_fields_into(&mut out, &mut d).is_err()); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitKeyedBlock::fn:__varlit_encode_value@8b8bbc222265fc7b",
        valid { use varlit::VarlitKeyedBlock; let probe = KeyedProbe { id: 7, body: "b".into() }; let mut e = varlit::Encoder::new(varlit::Endian::Little); probe.__varlit_encode_value(&mut e)?; let value = e.into_inner(); let whole = varlit::encode_to_vec(&probe, varlit::Endian::Little)?; assert!(value.len() < whole.len()); assert!(!value.windows(8).any(|w| w == 7u64.to_le_bytes())); Ok(()) },
        invalid { use varlit::VarlitKeyedBlock; let probe = KeyedProbe { id: 7, body: "b".into() }; let mut e = varlit::Encoder::new(varlit::Endian::Little); probe.__varlit_encode_value(&mut e)?; let value = e.into_inner(); let mut out = <KeyedProbe as varlit::VarlitEmpty>::empty(); let mut d = varlit::Decoder::new(&value, varlit::Endian::Little); assert!(matches!(d.decode_value_into(&mut out), Err(varlit::Error::MissingField { .. }))); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitKeyedBlock::fn:__varlit_decode_value_into@3ec06270c801a5ac",
        valid { use varlit::VarlitKeyedBlock; let probe = KeyedProbe { id: 7, body: "b".into() }; let mut e = varlit::Encoder::new(varlit::Endian::Little); probe.__varlit_encode_value(&mut e)?; let value = e.into_inner(); let mut out = KeyedProbe { id: 1, body: "stale".into() }; let mut d = varlit::Decoder::new(&value, varlit::Endian::Little); KeyedProbe::__varlit_decode_value_into(&7, &mut out, &mut d)?; assert_eq!(out, probe); assert_eq!(d.remaining(), 0); Ok(()) },
        invalid { use varlit::VarlitKeyedBlock; let probe = KeyedProbe { id: 7, body: "b".into() }; let mut e = varlit::Encoder::new(varlit::Endian::Little); probe.__varlit_encode_value(&mut e)?; let value = e.into_inner(); let mut out = <KeyedProbe as varlit::VarlitEmpty>::empty(); let mut d = varlit::Decoder::new(&value[..value.len() - 1], varlit::Endian::Little); assert!(KeyedProbe::__varlit_decode_value_into(&7, &mut out, &mut d).is_err()); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitBlock::const:__VARLIT_FIELDS@8bb7b8524e1aa856",
        valid { let (_d, path) = walk_fixture()?; let h = WalkFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkRow>(&mut entries)?; let mut scratch = Vec::new(); let mut row = <WalkRow as varlit::VarlitEmpty>::empty(); h.decode_block_into(&entries[0], &mut scratch, &mut row)?; assert_eq!(row, walk_row()); assert!(scratch.capacity() < 4096); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<u32>>> = <Vec<u32> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_some()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkRow>> = <WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let walked = walk_with(&path, |out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { let mut seen = 0; while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; seen += 1; assert_eq!(field.id(), seen); match field.id() { 1 => { assert_eq!(field.wire_type(), <u64 as varlit::VarlitDecode>::WIRE_TYPE); fields.decode_into(&field, &mut out.id)? } 2 => fields.decode_into(&field, &mut out.samples)?, 3 => fields.decode_into(&field, &mut out.text)?, _ => fields.decode_into(&field, &mut out.flags)?, } } assert_eq!(seen, 4); Ok(()) })?; assert_eq!(walked, walk_row()); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let h = WalkWrongFmt::spec().open_reader(&path)?; let mut entries = Vec::new(); h.block_entries_into::<WalkWrong>(&mut entries)?; let mut wrong = <WalkWrong as varlit::VarlitEmpty>::empty(); assert!(matches!(h.decode_block_into(&entries[0], &mut Vec::new(), &mut wrong), Err(varlit::Error::UnexpectedEof))); let bulk: Option<varlit::__core::__private::BulkCodec<Vec<String>>> = <Vec<String> as varlit::VarlitDecode>::__VARLIT_BULK; assert!(bulk.is_none()); let unfilled: Option<fn(&mut varlit::__core::__private::BulkField<'_>)> = None; assert!(unfilled.is_none()); let codec: Option<varlit::__core::__private::FieldsCodec<WalkProbe>> = <WalkProbe as varlit::VarlitBlock>::__VARLIT_FIELDS; assert!(codec.is_some()); let refused = walk_with(&path, |_out: &mut WalkRow, fields: &mut varlit::__core::__private::RecordFields<'_>| { while let Some(field) = fields.next()? { let field: varlit::__core::__private::RecordField = field; if field.id() == 2 { assert_eq!(field.wire_type(), <Vec<u64> as varlit::VarlitDecode>::WIRE_TYPE); let mut wide: Vec<u64> = Vec::new(); assert!(matches!(fields.decode_into(&field, &mut wide), Err(varlit::Error::UnexpectedEof))); let mut text = String::new(); return fields.decode_into(&field, &mut text); } } Ok(()) }); assert!(refused.is_err()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheck::field:block_id@fed9d3e59fe29e18",
        valid { let report = qualification_probe(false)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.block_id, Some(1)); Ok(()) },
        invalid { let report = qualification_probe(true)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.block_id, Some(1)); assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheck::field:code@a29a3e1b26944a31",
        valid { let report = qualification_probe(false)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.code, "block.typed_payloads"); Ok(()) },
        invalid { let report = qualification_probe(true)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.code, "block.typed_payloads"); assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheck::field:error@f1c4c51ad2c3dca4",
        valid { let report = qualification_probe(false)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert!(c.error.is_none()); Ok(()) },
        invalid { let report = qualification_probe(true)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert!(c.error.is_some()); assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheck::field:message@a29a3e1b26944a31",
        valid { let report = qualification_probe(false)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.message, "check completed"); Ok(()) },
        invalid { let report = qualification_probe(true)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert!(!c.message.is_empty()); assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheck::field:offset@0504e5cb6c5993db",
        valid { let report = qualification_probe(false)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert!(c.offset.is_some()); Ok(()) },
        invalid { let report = qualification_probe(true)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert!(c.offset.is_some()); assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheck::field:records_checked@4d35d3193e8d66f2",
        valid { let report = qualification_probe(false)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.records_checked, 1); Ok(()) },
        invalid { let report = qualification_probe(true)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.records_checked, 0); assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheck::field:status@b264600bb885d58f",
        valid { let report = qualification_probe(false)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.status, varlit::FileCheckStatus::Passed); Ok(()) },
        invalid { let report = qualification_probe(true)?; let c = report.checks().iter().find(|c| c.block_id == Some(1)).unwrap(); assert_eq!(c.status, varlit::FileCheckStatus::Violated); assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheckReport::fn:checks@2119a90258941a3e",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(report.checks().iter().all(|c| c.error.is_none())); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); assert!(report.checks().iter().any(|c| c.error.is_some())); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheckReport::fn:passed@fc2e046a72543323",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheckReport::fn:preconditions@a9b749d031dc723d",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(!report.preconditions().is_empty()); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); assert!(!report.preconditions().is_empty()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheckStatus::variant:NotApplicable@99e9951548b15d3f",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::NotApplicable)); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::NotApplicable)); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheckStatus::variant:Passed@f39e32f2714673d9",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(report.checks().iter().all(|c| c.status != varlit::FileCheckStatus::Violated)); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::Passed)); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::Violated)); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::Passed)); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheckStatus::variant:Unverified@c94578030c702562",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(report.checks().iter().all(|c| c.status != varlit::FileCheckStatus::Unverified)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let report = QualificationProbe::check_file(dir.path().join("missing"))?; assert!(!report.passed()); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::Unverified)); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::FileCheckStatus::variant:Violated@fedc9a584729feb7",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(report.checks().iter().all(|c| c.status != varlit::FileCheckStatus::Violated)); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::Violated)); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::RecordValidator::fn:keyed@80f13f289fc95211",
        valid { let dir = private_tempdir::private_tempdir()?; let r = varlit::__core::check_file(OwnershipIndex::spec(), dir.path().join("missing"), &[varlit::__core::__private::RecordValidator::keyed::<OwnedEntry>()])?; assert!(r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[varlit::__core::__private::RecordValidator::keyed::<OwnedEntry>()])?; assert!(!r.passed()); assert!(!r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::RecordValidator::fn:of@dff8df83dcb8825e",
        valid { let dir = private_tempdir::private_tempdir()?; let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[varlit::__core::__private::RecordValidator::of::<Probe>()])?; assert!(r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let v = varlit::__core::__private::RecordValidator::of::<Probe>(); let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[v, v])?; assert!(!r.passed()); assert!(!r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::enum:FileCheckStatus@cbf29ce484222325",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(report.checks().iter().all(|c| c.status != varlit::FileCheckStatus::Violated)); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::Violated)); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::fn:check_file@b1b57b61204f2e51",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("ok"); { let mut w = QualificationProbe::create(&path)?; w.push(&Probe { value: 1 })?; w.sync()?; } let r = QualificationProbe::check_file_with_resource_limits(&path, varlit::ReadLimits::STANDARD)?; assert!(r.passed(), "{r:#?}"); let r = QualificationProbe::check_file(&path)?; assert!(r.passed()); let r = varlit::check_file(QualificationProbe::spec(), &path, &[varlit::__core::__private::RecordValidator::of::<Probe>()])?; assert!(r.passed()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let r = QualificationProbe::check_file(dir.path().join("missing"))?; assert!(!r.passed()); let r = QualificationProbe::check_file_with_resource_limits(dir.path().join("missing"), varlit::ReadLimits::STANDARD)?; assert!(!r.passed()); let r = varlit::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[])?; assert!(!r.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::struct:FileCheck@cbf29ce484222325",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); let c: &varlit::FileCheck = &report.checks()[0]; assert_eq!(c.status, varlit::FileCheckStatus::Passed); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); let c: &varlit::FileCheck = report.checks().iter().find(|c| c.error.is_some()).unwrap(); assert_eq!(c.status, varlit::FileCheckStatus::Violated); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::struct:FileCheckReport@cbf29ce484222325",
        valid { let report: varlit::FileCheckReport = qualification_probe(false)?; assert!(report.passed()); Ok(()) },
        invalid { let report: varlit::FileCheckReport = qualification_probe(true)?; assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/conformance.rs::conformance::struct:RecordValidator@cbf29ce484222325",
        valid { let dir = private_tempdir::private_tempdir()?; let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[varlit::__core::__private::RecordValidator::of::<Probe>()])?; assert!(r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let v = varlit::__core::__private::RecordValidator::of::<Probe>(); let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[v, v])?; assert!(!r.passed()); assert!(!r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) }
    ),
    contract!("core/diagnostics.rs::diagnostics::FormatSelfTest::fn:run_strict@47cc67381b8bce09",
        valid { let dir = private_tempdir::private_tempdir()?; let r = QualificationProbe::self_test(dir.path().join("ok")).with_block(Probe { value: 1 }).cleanup(true).run_strict(); assert!(r.passed(), "{r:#?}"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let r = QualificationProbe::self_test(dir.path().join("missing")).run_strict(); assert!(!r.passed()); assert!(!dir.path().join("missing").exists()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:FileCheck@86941e1d8527cdb2",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); let c: &varlit::FileCheck = &report.checks()[0]; assert_eq!(c.status, varlit::FileCheckStatus::Passed); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); let c: &varlit::FileCheck = report.checks().iter().find(|c| c.error.is_some()).unwrap(); assert_eq!(c.status, varlit::FileCheckStatus::Violated); Ok(()) }
    ),
    contract!("core/lib.rs::::export:FileCheckReport@6df6600a85461108",
        valid { let report: varlit::FileCheckReport = qualification_probe(false)?; assert!(report.passed()); Ok(()) },
        invalid { let report: varlit::FileCheckReport = qualification_probe(true)?; assert!(!report.passed()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:FileCheckStatus@71ad0e33bf874f7c",
        valid { let report = qualification_probe(false)?; assert!(report.passed()); assert!(report.checks().iter().all(|c| c.status != varlit::FileCheckStatus::Violated)); Ok(()) },
        invalid { let report = qualification_probe(true)?; assert!(!report.passed()); assert!(report.checks().iter().any(|c| c.status == varlit::FileCheckStatus::Violated)); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:RecordValidator@b5b12efe8f715b20",
        valid { let dir = private_tempdir::private_tempdir()?; let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[varlit::__core::__private::RecordValidator::of::<Probe>()])?; assert!(r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let v = varlit::__core::__private::RecordValidator::of::<Probe>(); let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[v, v])?; assert!(!r.passed()); assert!(!r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) }
    ),
    contract!("core/lib.rs::::export:check_file@b50c368a3166740f",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("ok"); { let mut w = QualificationProbe::create(&path)?; w.push(&Probe { value: 1 })?; w.sync()?; } let r = QualificationProbe::check_file_with_resource_limits(&path, varlit::ReadLimits::STANDARD)?; assert!(r.passed(), "{r:#?}"); let r = QualificationProbe::check_file(&path)?; assert!(r.passed()); let r = varlit::check_file(QualificationProbe::spec(), &path, &[varlit::__core::__private::RecordValidator::of::<Probe>()])?; assert!(r.passed()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let r = QualificationProbe::check_file(dir.path().join("missing"))?; assert!(!r.passed()); let r = QualificationProbe::check_file_with_resource_limits(dir.path().join("missing"), varlit::ReadLimits::STANDARD)?; assert!(!r.passed()); let r = varlit::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[])?; assert!(!r.passed()); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitBlock::const:__VARLIT_RECORD_VALIDATOR@d3e4bf9be9e11041",
        valid { let dir = private_tempdir::private_tempdir()?; let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[<Probe as varlit::VarlitBlock>::__VARLIT_RECORD_VALIDATOR])?; assert!(r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let v = <Probe as varlit::VarlitBlock>::__VARLIT_RECORD_VALIDATOR; let r = varlit::__core::check_file(QualificationProbe::spec(), dir.path().join("missing"), &[v, v])?; assert!(!r.passed()); assert!(!r.checks().iter().any(|c| c.code == "registry.complete" && c.status == varlit::FileCheckStatus::Passed)); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:expand_format@ef12c6a368e02955", generated "check_file",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("ok"); { let mut w = QualificationProbe::create(&path)?; w.push(&Probe { value: 1 })?; w.sync()?; } let r = QualificationProbe::check_file_with_resource_limits(&path, varlit::ReadLimits::STANDARD)?; assert!(r.passed(), "{r:#?}"); let r = QualificationProbe::check_file(&path)?; assert!(r.passed()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let r = QualificationProbe::check_file(dir.path().join("missing"))?; assert!(!r.passed()); let r = QualificationProbe::check_file_with_resource_limits(dir.path().join("missing"), varlit::ReadLimits::STANDARD)?; assert!(!r.passed()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::VarlitDecode::const:__VARLIT_BUILTIN@902bd1bc3b4320a2",
        valid { let evidence:Option<varlit::__core::__private::BuiltinCodec<u64>>=<u64 as varlit::VarlitDecode>::__VARLIT_BUILTIN; assert!(evidence.is_some()); Ok(()) },
        invalid { let evidence:Option<varlit::__core::__private::BuiltinCodec<ReplacingCodec>>=<ReplacingCodec as varlit::VarlitDecode>::__VARLIT_BUILTIN; assert!(evidence.is_none()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::struct:BuiltinCodec@253d4ad21b3759f9",
        valid { let evidence:Option<varlit::__core::__private::BuiltinCodec<u64>>=<u64 as varlit::VarlitDecode>::__VARLIT_BUILTIN; assert!(evidence.is_some()); Ok(()) },
        invalid { let evidence:Option<varlit::__core::__private::BuiltinCodec<ReplacingCodec>>=<ReplacingCodec as varlit::VarlitDecode>::__VARLIT_BUILTIN; assert!(evidence.is_none()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:BuiltinCodec@5f0b4276d9bf6c37",
        valid { let evidence:Option<varlit::__core::__private::BuiltinCodec<u64>>=<u64 as varlit::VarlitDecode>::__VARLIT_BUILTIN; assert!(evidence.is_some()); Ok(()) },
        invalid { let evidence:Option<varlit::__core::__private::BuiltinCodec<ReplacingCodec>>=<ReplacingCodec as varlit::VarlitDecode>::__VARLIT_BUILTIN; assert!(evidence.is_none()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::Decoder < 'a >::fn:decode_value@7a987c34ca158f10",
        valid { let bytes=7u64.to_le_bytes(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(d.decode_value::<u64>()?,7); Ok(()) },
        invalid { let mut d=varlit::Decoder::new_limited(&[],varlit::Endian::Little,8); assert!(d.decode_value::<ReplacingCodec>().is_err()); assert_eq!(d.materialization_remaining(),0); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:unsigned@240e5fcd78cd3def", generated "decode_value",
        valid { let bytes=7u64.to_le_bytes(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(d.decode_value::<u64>()?,7); Ok(()) },
        invalid { let mut d=varlit::Decoder::new(&[0;7],varlit::Endian::Little); assert!(d.decode_value::<u64>().is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:signed@5cf1ba49e26da49e", generated "decode_value",
        valid { let bytes=(-7i64).to_le_bytes(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(d.decode_value::<i64>()?,-7); Ok(()) },
        invalid { let mut d=varlit::Decoder::new(&[0;7],varlit::Endian::Little); assert!(d.decode_value::<i64>().is_err()); Ok(()) }
    ),
    // #196: a tuple's elements are positional, so a variable block in one is
    // framed by its `u64` length and read back from that bounded input.
    contract!("core/codec.rs::codec::macro:tuple_codec@4681e305feea9f85", generated "decode_value",
        valid { let bytes=varlit::encode_to_vec(&(7u64,8u64),varlit::Endian::Little)?; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(d.decode_value::<(u64,u64)>()?,(7,8)); let value=(positional::item(1),positional::item(2)); let one=varlit::encode_to_vec(&value.0,varlit::Endian::Little)?; let bytes=varlit::encode_to_vec(&value,varlit::Endian::Little)?; assert_eq!(&bytes[..8],&(one.len() as u64).to_le_bytes()); assert_eq!(&bytes[8..8+one.len()],&one[..]); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(d.decode_value::<(positional::Item,positional::Item)>()?,value); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let bytes=7u64.to_le_bytes(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(d.decode_value::<(u64,ReplacingCodec)>().is_err()); let mut bytes=varlit::encode_to_vec(&(positional::item(1),7u32),varlit::Endian::Little)?; bytes[..8].copy_from_slice(&(u64::MAX/2).to_le_bytes()); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(matches!(d.decode_value::<(positional::Item,u32)>(),Err(varlit::Error::UnexpectedEof | varlit::Error::LengthOverflow { .. }))); let unframed=positional::unframed_vec(&[positional::item(1)])?; let mut d=varlit::Decoder::new(&unframed[8..],varlit::Endian::Little); assert!(d.decode_value::<(positional::Item,u32)>().is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:vec_seq_codec@205dbef4697c0ba6", generated "decode_value",
        valid { let value=vec![String::from("a"),String::from("bc")]; let bytes=varlit::encode_to_vec(&value,varlit::Endian::Little)?; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(d.decode_value::<Vec<String>>()?,value); Ok(()) },
        invalid { let bytes=u64::MAX.to_le_bytes(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(d.decode_value::<Vec<String>>().is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:vec_seq_codec@83385d869280e38e", generated "decode_value_into",
        valid { let value=vec![String::from("a"),String::from("bc")]; let bytes=varlit::encode_to_vec(&value,varlit::Endian::Little)?; let mut out=vec![String::from("stale");5]; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); d.decode_value_into(&mut out)?; assert_eq!(out,value); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&vec![String::from("abc")],varlit::Endian::Little)?; *bytes.last_mut().unwrap()=0xff; let mut out=vec![String::from("keep")]; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(matches!(d.decode_value_into(&mut out),Err(varlit::Error::InvalidUtf8))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:vec_fixed_codec@b2d2597fc5b05bb7", generated "decode_value",
        valid { for endian in [varlit::Endian::Little,varlit::Endian::Big] { let bytes=varlit::encode_to_vec(&vec![7u16,0x0102],endian)?; let mut d=varlit::Decoder::new(&bytes,endian); assert_eq!(d.decode_value::<Vec<u16>>()?,vec![7,0x0102]); } Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&vec![7u16,8],varlit::Endian::Little)?; bytes[..8].copy_from_slice(&u64::MAX.to_le_bytes()); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(d.decode_value::<Vec<u16>>().is_err()); let fresh=varlit::encode_to_vec(&vec![7u16,8],varlit::Endian::Little)?; let mut d=varlit::Decoder::new_limited(&fresh,varlit::Endian::Little,3); assert!(matches!(d.decode_value::<Vec<u16>>(),Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:vec_fixed_codec@c53813d292f58196", generated "decode_value_into",
        valid { let bytes=varlit::encode_to_vec(&vec![true,false,true],varlit::Endian::Little)?; let mut out=vec![false;9]; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); d.decode_value_into(&mut out)?; assert_eq!(out,[true,false,true]); Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&vec![true,false],varlit::Endian::Little)?; *bytes.last_mut().unwrap()=2; let mut out=Vec::<bool>::new(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(d.decode_value_into(&mut out).is_err()); Ok(()) }
    ),
    // #196: a fixed block's fields are positional; a variable-kind field is
    // written behind its length and read back, in place too, from it.
    contract!("macros/modules/block_derive.rs::block_derive::generator:expand_varlit_block@7649f22118e7d48a", generated "decode_value_into",
        valid { let bytes=varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?; let mut out=<Probe as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); d.decode_value_into(&mut out)?; assert_eq!(out,Probe{value:7}); let value=positional::TailItem{tail:3,inner:positional::item(1)}; let one=varlit::encode_to_vec(&value.inner,varlit::Endian::Little)?; let bytes=varlit::encode_to_vec(&value,varlit::Endian::Little)?; let mut expected=3u32.to_le_bytes().to_vec(); expected.extend_from_slice(&(one.len() as u64).to_le_bytes()); expected.extend_from_slice(&one); assert_eq!(bytes,expected); let mut out=positional::TailItem{tail:9,inner:positional::item(40)}; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); d.decode_value_into(&mut out)?; assert_eq!(out,value); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?; let mut out=<Probe as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes[..bytes.len()-1],varlit::Endian::Little); assert!(d.decode_value_into(&mut out).is_err()); let mut bytes=varlit::encode_to_vec(&positional::TailItem{tail:3,inner:positional::item(1)},varlit::Endian::Little)?; let short=(bytes.len()-12-1) as u64; bytes[4..12].copy_from_slice(&short.to_le_bytes()); let mut out=<positional::TailItem as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(d.decode_value_into(&mut out).is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::VarlitEncode::const:__VARLIT_UNDELIMITED@b954a11692021bac",
        valid { assert!(<positional::Item as varlit::VarlitEncode>::__VARLIT_UNDELIMITED); let two=vec![positional::item(1),positional::item(2)]; let bytes=varlit::encode_to_vec(&two,varlit::Endian::Little)?; assert_eq!(varlit::decode_from_slice::<Vec<positional::Item>>(&bytes,varlit::Endian::Little)?,two); Ok(()) },
        invalid { assert!(!<Probe as varlit::VarlitEncode>::__VARLIT_UNDELIMITED); assert!(!<positional::TailItem as varlit::VarlitEncode>::__VARLIT_UNDELIMITED); let mut expected=1u64.to_le_bytes().to_vec(); expected.extend_from_slice(&7u64.to_le_bytes()); assert_eq!(varlit::encode_to_vec(&vec![Probe{value:7}],varlit::Endian::Little)?,expected); let unframed=positional::unframed_vec(&[positional::item(1),positional::item(2)])?; assert!(varlit::decode_from_slice::<Vec<positional::Item>>(&unframed,varlit::Endian::Little).is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::VarlitDecode::const:__VARLIT_UNDELIMITED@b954a11692021bac",
        valid { assert!(<positional::Item as varlit::VarlitDecode>::__VARLIT_UNDELIMITED); let value=Some(positional::item(4)); let bytes=varlit::encode_to_vec(&value,varlit::Endian::Little)?; assert_eq!(varlit::decode_from_slice::<Option<positional::Item>>(&bytes,varlit::Endian::Little)?,value); Ok(()) },
        invalid { assert!(!<positional::TailItem as varlit::VarlitDecode>::__VARLIT_UNDELIMITED); assert!(!<Probe as varlit::VarlitDecode>::__VARLIT_UNDELIMITED); let mut bytes=varlit::encode_to_vec(&vec![positional::item(1)],varlit::Endian::Little)?; let len=bytes.len(); bytes[8..16].copy_from_slice(&((len-16-1) as u64).to_le_bytes()); assert!(varlit::decode_from_slice::<Vec<positional::Item>>(&bytes,varlit::Endian::Little).is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::VarlitEncode::const:__VARLIT_POSITIONAL_UNDELIMITED@cd30f364aafc8751",
        valid { assert!(<positional::TailItem as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(<positional::Outer as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(<(positional::Item,u32) as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(<Vec<positional::Item> as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert_eq!(&positional::created_marker(positional::Legacy::spec(),4)?,b"VARVF1"); Ok(()) },
        invalid { assert!(!<positional::Item as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(!<positional::Holder as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(!<Probe as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(!<(u64,u64) as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert_eq!(&positional::created_marker(positional::Plain::spec(),4)?,b"VARVE1"); Ok(()) }
    ),
    contract!("core/codec.rs::codec::fn:encode_positional@f525404e3bcf1156",
        valid { let value=positional::item(1); let one=varlit::encode_to_vec(&value,varlit::Endian::Little)?; let mut e=varlit::Encoder::new(varlit::Endian::Little); varlit::__private::encode_positional(&value,&mut e)?; varlit::__private::encode_positional(&7u64,&mut e)?; let bytes=e.into_inner(); let mut expected=(one.len() as u64).to_le_bytes().to_vec(); expected.extend_from_slice(&one); expected.extend_from_slice(&7u64.to_le_bytes()); assert_eq!(bytes,expected); Ok(()) },
        invalid { let mut e=varlit::Encoder::new(varlit::Endian::Little); varlit::__private::encode_positional(&positional::item(1),&mut e)?; let bytes=e.into_inner(); assert!(varlit::decode_from_slice::<positional::Item>(&bytes,varlit::Endian::Little).is_err()); let mut d=varlit::Decoder::new(&bytes[..bytes.len()-1],varlit::Endian::Little); assert!(varlit::__private::decode_positional::<positional::Item>(&mut d).is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:encode_positional@34ba72ee9467ae41",
        valid { let mut e=varlit::Encoder::new(varlit::Endian::Little); varlit::__private::encode_positional(&positional::item(2),&mut e)?; let bytes=e.into_inner(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(varlit::__private::decode_positional::<positional::Item>(&mut d)?,positional::item(2)); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let mut e=varlit::Encoder::new(varlit::Endian::Little); varlit::__private::encode_positional(&positional::item(2),&mut e)?; let mut bytes=e.into_inner(); bytes[..8].copy_from_slice(&u64::MAX.to_le_bytes()); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(matches!(varlit::__private::decode_positional::<positional::Item>(&mut d),Err(varlit::Error::UnexpectedEof | varlit::Error::LengthOverflow { .. }))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::fn:decode_positional@a78b4a85ea1dcc73",
        valid { let bytes=varlit::encode_to_vec(&(positional::item(5),9u32),varlit::Endian::Little)?; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert_eq!(varlit::__private::decode_positional::<positional::Item>(&mut d)?,positional::item(5)); assert_eq!(varlit::__private::decode_positional::<u32>(&mut d)?,9); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&positional::item(5),varlit::Endian::Little)?; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(varlit::__private::decode_positional::<positional::Item>(&mut d).is_err()); let mut framed=((bytes.len()+1) as u64).to_le_bytes().to_vec(); framed.extend_from_slice(&bytes); let mut d=varlit::Decoder::new(&framed,varlit::Endian::Little); assert!(matches!(varlit::__private::decode_positional::<positional::Item>(&mut d),Err(varlit::Error::UnexpectedEof))); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:decode_positional@50fa9bc51afe5a79",
        valid { let bytes=varlit::encode_to_vec(&vec![positional::item(6)],varlit::Endian::Little)?; let mut d=varlit::Decoder::new(&bytes[8..],varlit::Endian::Little); assert_eq!(varlit::__private::decode_positional::<positional::Item>(&mut d)?,positional::item(6)); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&vec![positional::item(6)],varlit::Endian::Little)?; let mut d=varlit::Decoder::new(&bytes[8..bytes.len()-1],varlit::Endian::Little); assert!(varlit::__private::decode_positional::<positional::Item>(&mut d).is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::fn:decode_positional_into@0737ebd673d81ee5",
        valid { let bytes=varlit::encode_to_vec(&(positional::item(5),9u32),varlit::Endian::Little)?; let mut out=positional::item(77); let mut tail=0u32; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); varlit::__private::decode_positional_into(&mut d,&mut out)?; varlit::__private::decode_positional_into(&mut d,&mut tail)?; assert_eq!((out,tail),(positional::item(5),9)); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&(positional::item(5),9u32),varlit::Endian::Little)?; bytes[..8].copy_from_slice(&u64::MAX.to_le_bytes()); let mut out=positional::item(77); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(matches!(varlit::__private::decode_positional_into(&mut d,&mut out),Err(varlit::Error::UnexpectedEof | varlit::Error::LengthOverflow { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:decode_positional_into@c28f279299ff1ecc",
        valid { let bytes=varlit::encode_to_vec(&vec![positional::item(6)],varlit::Endian::Little)?; let mut out=<positional::Item as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes[8..],varlit::Endian::Little); varlit::__private::decode_positional_into(&mut d,&mut out)?; assert_eq!(out,positional::item(6)); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&vec![positional::item(6)],varlit::Endian::Little)?; let mut out=<positional::Item as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes[8..bytes.len()-1],varlit::Endian::Little); assert!(varlit::__private::decode_positional_into(&mut d,&mut out).is_err()); Ok(()) }
    ),
    // The thread-local rule is set only while a file of 0.13 and earlier
    // (`VARVE` marker) is read or written, and restored after it.
    contract!("core/codec.rs::codec::macro:thread_local@2f5af7687b425cc5", generated "open_readonly",
        valid { let (_d, path)=positional::legacy_path()?; assert_eq!(&positional::marker(&path,4)?,b"VARVE1"); let file=varlit::VarlitFile::open_readonly(positional::Legacy::spec(),&path)?; assert_eq!(pages::all_blocks!(file, positional::Outer)?.0,[positional::Outer{items:vec![positional::item(1)]}]); assert_eq!(pages::all_blocks!(file, positional::TailItem)?.0,[positional::TailItem{tail:9,inner:positional::item(2)}]); assert_eq!(pages::all_blocks!(file, positional::Holder)?.0,[positional::Holder{item:positional::item(3),n:4}]); Ok(()) },
        invalid { let (_d, path)=positional::legacy_path()?; let file=varlit::VarlitFile::open_readonly(positional::Legacy::spec(),&path)?; assert_eq!(pages::all_blocks!(file, positional::Outer)?.0.len(),1); let unframed=positional::unframed_vec(&[positional::item(1)])?; assert!(varlit::decode_from_slice::<Vec<positional::Item>>(&unframed,varlit::Endian::Little).is_err()); assert_ne!(varlit::encode_to_vec(&vec![positional::item(1)],varlit::Endian::Little)?,unframed); Ok(()) }
    ),
    contract!("macros/modules/block_derive.rs::block_derive::generator:positional_undelimited_tokens@a3f39e8eaaf1443a", generated "create",
        valid { assert!(<positional::TailItem as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(<positional::Outer as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); let directory=private_tempdir::private_tempdir()?; let path=directory.path().join("framed.varlit"); let mut file=varlit::VarlitFile::create(positional::Legacy::spec(),&path)?; file.push(&positional::TailItem{tail:1,inner:positional::item(1)})?; file.sync()?; drop(file); assert_eq!(&positional::marker(&path,4)?,b"VARVF1"); let file=varlit::VarlitFile::open_readonly(positional::Legacy::spec(),&path)?; assert_eq!(pages::all_blocks!(file, positional::TailItem)?.0,[positional::TailItem{tail:1,inner:positional::item(1)}]); Ok(()) },
        invalid { assert!(!<positional::Holder as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); assert!(!<positional::Item as varlit::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED); let directory=private_tempdir::private_tempdir()?; let path=directory.path().join("plain.varlit"); let file=varlit::VarlitFile::create(positional::Plain::spec(),&path)?; drop(file); assert_eq!(&positional::marker(&path,4)?,b"VARVE1"); Ok(()) }
    ),
    // Issue #89: the block and field settings an inline block and a derive
    // share. A refused declaration is a compile error (the trybuild cases of
    // `declaration_parity_compile_contracts`); these rows run what an accepted
    // one generates, on the twin blocks `ParityNote` and `ParityDerived`.
    contract!("macros/modules/block_decl.rs::block_decl::generator:note_block_setting@3f946eb6a3f9d3c5", generated "decode_value_into",
        valid { assert_eq!(<ParityNote as varlit::VarlitBlock>::SCHEMA_FINGERPRINT,<ParityDerived as varlit::VarlitBlock>::SCHEMA_FINGERPRINT); let bytes=varlit::encode_to_vec(&parity_note(),varlit::Endian::Big)?; let mut out=<ParityNote as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); d.decode_value_into(&mut out)?; assert_eq!(out,parity_note()); let bytes=varlit::encode_to_vec(&parity_derived(),varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); d.decode_value_into(&mut out)?; assert_eq!(out,parity_derived()); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&parity_derived(),varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes[..bytes.len()-1],varlit::Endian::Big); assert!(d.decode_value_into(&mut out).is_err()); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_version_decl@6088ae435445c403", generated "decode_value_into",
        valid { assert_eq!(<ParityNote as varlit::VarlitBlock>::VERSION,2); assert_eq!(<ParityDerived as varlit::VarlitBlock>::VERSION,2); let bytes=varlit::encode_to_vec(&parity_derived(),varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); d.decode_value_into(&mut out)?; assert_eq!(out,parity_derived()); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&parity_derived(),varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes[..bytes.len()-1],varlit::Endian::Big); assert!(d.decode_value_into(&mut out).is_err()); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_kind_decl@9090079cf84d674e", generated "decode_value_into",
        valid { assert_eq!(<ParityDerived as varlit::VarlitBlock>::KIND,varlit::BlockKind::Variable); let bytes=varlit::encode_to_vec(&ParityNoFlags{id:7,text:String::from("seven")},varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); out.flags=9; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); d.decode_value_into(&mut out)?; assert_eq!((out.id,out.text.as_str(),out.flags),(7,"seven",0)); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&ParityNoText{id:7,flags:3},varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); assert!(matches!(d.decode_value_into(&mut out),Err(varlit::Error::MissingField { field_id: 5, .. }))); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_endian_decl@84c33de253c7ad59", generated "push_parity_note",
        valid { assert_eq!(<ParityNote as varlit::VarlitBlock>::ENDIAN,Some(varlit::Endian::Big)); assert_eq!(<ParityDerived as varlit::VarlitBlock>::ENDIAN,Some(varlit::Endian::Big)); let (_directory, path)=parity_path()?; let mut writer=ParityInline::create_writer(&path)?; writer.push_parity_note(&parity_note())?; writer.sync()?; drop(writer); let bytes=std::fs::read(&path)?; assert!(bytes.windows(8).any(|window| window==[1,2,3,4,5,6,7,8])); let reader=ParityDerivedFormat::spec().open_readonly(&path)?; let mut out=[<ParityDerived as varlit::VarlitEmpty>::empty()]; let page=reader.blocks::<ParityDerived>(&mut Vec::new(),&mut out)?; assert_eq!(page.filled,1); assert_eq!(out,[parity_derived()]); Ok(()) },
        invalid { let (_directory, path)=parity_path()?; let mut writer=ParityInline::create_writer(&path)?; writer.push_parity_note(&parity_note())?; writer.sync()?; drop(writer); assert_ne!(ParityLittleFormat::spec().schema_hash(),ParityInline::spec().schema_hash()); let refused = ParityLittleFormat::spec().open_readonly(&path).err(); assert!(matches!(refused, Some(varlit::Error::SchemaHashMismatch { expected, .. }) if expected == ParityLittleFormat::spec().schema_hash()), "{refused:?}"); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_durability_decl@7e65f0540b7fa662", generated "immediate_if",
        valid { assert!(<ParityNote as varlit::VarlitBlock>::IMMEDIATE); assert!(<ParityDerived as varlit::VarlitBlock>::IMMEDIATE); assert!(varlit::VarlitBlock::immediate_if(&parity_derived())); Ok(()) },
        invalid { assert!(!<Probe as varlit::VarlitBlock>::IMMEDIATE); assert!(!varlit::VarlitBlock::immediate_if(&Probe{value:7})); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_immediate_if_decl@528dd50f2ad3a364", generated "immediate_if",
        valid { assert!(varlit::VarlitBlock::immediate_if(&parity_note())); assert!(varlit::VarlitBlock::immediate_if(&parity_derived())); Ok(()) },
        invalid { assert!(!varlit::VarlitBlock::immediate_if(&ParityLittle{id:7,text:String::new(),flags:0})); assert!(<ParityLittle as varlit::VarlitBlock>::IMMEDIATE); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_key_decl@91235479c468d0ec", generated "validate_replacement",
        valid { assert!(<ParityNote as varlit::VarlitBlock>::IS_KEYED); let mut new=parity_note(); new.text.push('!'); assert!(<ParityNote as varlit::VarlitReplaceBlock>::validate_replacement(&parity_note(),&new).is_ok()); Ok(()) },
        invalid { let mut new=parity_note(); new.id=9; assert!(matches!(<ParityNote as varlit::VarlitReplaceBlock>::validate_replacement(&parity_note(),&new),Err(varlit::Error::ReplacementKeyMismatch))); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:check_key_fields@b67f35654a8fdd55", generated "validate_replacement",
        valid { assert!(<ParityDerived as varlit::VarlitBlock>::IS_KEYED); let mut new=parity_derived(); new.flags=0; assert!(<ParityDerived as varlit::VarlitReplaceBlock>::validate_replacement(&parity_derived(),&new).is_ok()); Ok(()) },
        invalid { let mut new=parity_derived(); new.id=9; assert!(matches!(<ParityDerived as varlit::VarlitReplaceBlock>::validate_replacement(&parity_derived(),&new),Err(varlit::Error::ReplacementKeyMismatch))); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_field_attr@e6d2a10b937e172a", generated "decode_value_into",
        valid { let ids: Vec<u32>=<ParityDerived as varlit::VarlitBlock>::FIELDS.iter().map(|field| field.id).collect(); assert_eq!(ids,[1,5,9]); assert_eq!(<ParityDerived as varlit::VarlitBlock>::FIELDS[2].presence,varlit::FieldPresence::Defaulted); let bytes=varlit::encode_to_vec(&ParityNoFlags{id:7,text:String::from("seven")},varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); out.flags=9; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); d.decode_value_into(&mut out)?; assert_eq!((out.id,out.text.as_str(),out.flags),(7,"seven",0)); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&ParityNoText{id:7,flags:3},varlit::Endian::Big)?; let mut out=<ParityDerived as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); assert!(matches!(d.decode_value_into(&mut out),Err(varlit::Error::MissingField { field_id: 5, .. }))); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:check_field_ids@85d44149a28dfefd", generated "decode_value_into",
        valid { let ids: Vec<u32>=<ParityNote as varlit::VarlitBlock>::FIELDS.iter().map(|field| field.id).collect(); assert_eq!(ids,[1,5,9]); let bytes=varlit::encode_to_vec(&parity_note(),varlit::Endian::Big)?; let mut out=<ParityNote as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); d.decode_value_into(&mut out)?; assert_eq!(out,parity_note()); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&ParityNoText{id:7,flags:3},varlit::Endian::Big)?; let mut out=<ParityNote as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); assert!(matches!(d.decode_value_into(&mut out),Err(varlit::Error::MissingField { field_id: 5, .. }))); Ok(()) }
    ),
    contract!("macros/modules/format_parse.rs::format_parse::generator:split_inline_attrs@b926b65190c3b21d", generated "decode_value_into",
        valid { let ids: Vec<u32>=<ParityNote as varlit::VarlitBlock>::FIELDS.iter().map(|field| field.id).collect(); assert_eq!(ids,[1,5,9]); assert_eq!(<ParityNote as varlit::VarlitBlock>::FIELDS[2].presence,varlit::FieldPresence::Defaulted); let bytes=varlit::encode_to_vec(&ParityNoFlags{id:7,text:String::from("seven")},varlit::Endian::Big)?; let mut out=<ParityNote as varlit::VarlitEmpty>::empty(); out.flags=9; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); d.decode_value_into(&mut out)?; assert_eq!((out.id,out.text.as_str(),out.flags),(7,"seven",0)); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&ParityNoText{id:7,flags:3},varlit::Endian::Big)?; let mut out=<ParityNote as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Big); assert!(matches!(d.decode_value_into(&mut out),Err(varlit::Error::MissingField { field_id: 5, .. }))); Ok(()) }
    ),
    // Issue #80: generated code reaches the facade through the declared
    // `crate` path (a re-export module here), for the derive, the format, and
    // the derive the format emits for its matrix block.
    contract!("macros/lib.rs::::generator:derive_varlit_block@72c3e92b8d1a4856", generated "decode_value_into",
        valid { let bytes=varlit::encode_to_vec(&PathedProbe{value:7},varlit::Endian::Little)?; let mut out=<PathedProbe as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); d.decode_value_into(&mut out)?; assert_eq!(out,PathedProbe{value:7}); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&PathedProbe{value:7},varlit::Endian::Little)?; let mut out=<PathedProbe as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes[..bytes.len()-1],varlit::Endian::Little); assert!(d.decode_value_into(&mut out).is_err()); Ok(()) }
    ),
    contract!("macros/lib.rs::::generator:parse_facade_path@ce1f573d38436172", generated "decode_value_into",
        valid { let bytes=varlit::encode_to_vec(&PathedProbe{value:7},varlit::Endian::Little)?; let mut out=<PathedProbe as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); d.decode_value_into(&mut out)?; assert_eq!(out,PathedProbe{value:7}); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&PathedProbe{value:7},varlit::Endian::Little)?; let mut out=<PathedProbe as varlit::VarlitEmpty>::empty(); let mut d=varlit::Decoder::new(&bytes[..bytes.len()-1],varlit::Endian::Little); assert!(d.decode_value_into(&mut out).is_err()); Ok(()) }
    ),
    contract!("macros/lib.rs::::generator:rebrand_facade@974cc953c5d0d8e4", generated "pathed_cell",
        valid { let (_directory, path) = pathed_grid_fixture()?; let reader = PathedGrid::open_reader(&path)?; let mut out = <PathedCell as varlit::VarlitEmpty>::empty(); reader.pathed_cell(PathedCellKey { row: 1, col: 0 }, &mut out)?; assert_eq!(out, PathedCell { value: 42 }); Ok(()) },
        invalid { let (_directory, path) = pathed_grid_fixture()?; let reader = PathedGrid::open_reader(&path)?; let mut out = <PathedCell as varlit::VarlitEmpty>::empty(); assert!(matches!(reader.pathed_cell(PathedCellKey { row: 2, col: 0 }, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("macros/lib.rs::::generator:rebrand_facade_tokens@13f2b73f09be336e", generated "pathed_cell",
        valid { let (_directory, path) = pathed_grid_fixture()?; let reader = PathedGrid::open_reader(&path)?; let mut out = <PathedCell as varlit::VarlitEmpty>::empty(); reader.pathed_cell(PathedCellKey { row: 1, col: 0 }, &mut out)?; assert_eq!(out, PathedCell { value: 42 }); Ok(()) },
        invalid { let (_directory, path) = pathed_grid_fixture()?; let reader = PathedGrid::open_reader(&path)?; let mut out = <PathedCell as varlit::VarlitEmpty>::empty(); assert!(matches!(reader.pathed_cell(PathedCellKey { row: 2, col: 0 }, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("macros/lib.rs::::generator:varlit_format@fe9fb8045249678b", generated "pathed_cell",
        valid { let (_directory, path) = pathed_grid_fixture()?; let reader = PathedGrid::open_reader(&path)?; let mut out = <PathedCell as varlit::VarlitEmpty>::empty(); reader.pathed_cell(PathedCellKey { row: 1, col: 0 }, &mut out)?; assert_eq!(out, PathedCell { value: 42 }); Ok(()) },
        invalid { let (_directory, path) = pathed_grid_fixture()?; let reader = PathedGrid::open_reader(&path)?; let mut out = <PathedCell as varlit::VarlitEmpty>::empty(); assert!(matches!(reader.pathed_cell(PathedCellKey { row: 2, col: 0 }, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("macros/modules/block_derive.rs::block_derive::generator:seen_ident@eb2d230ef54d4dca", generated "decode_from_slice_into",
        valid { let bytes=varlit::encode_to_vec(&IntoWindowRequiredOnly{w:3},varlit::Endian::Little)?; let mut out=IntoWindow{w:9,added:vec![1,2]}; varlit::decode_from_slice_into(&bytes,varlit::Endian::Little,&mut out)?; assert_eq!(out,IntoWindow{w:3,added:Vec::new()}); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&IntoWindowDefaultOnly{added:vec![1]},varlit::Endian::Little)?; let mut out=IntoWindow{w:9,added:vec![1,2]}; assert!(matches!(varlit::decode_from_slice_into(&bytes,varlit::Endian::Little,&mut out),Err(varlit::Error::MissingField { .. }))); Ok(()) }
    ),
    contract!("core/file/mmap_views.rs::file::mmap_views::MmapPayloads::fn:raw_fixed_or_decode@def55b45760add3d",
        valid { #[cfg(feature = "zero-copy")] { let (_d, _file, mapped) = raw_probe_fixture()?; let mut scratch = Vec::new(); // SAFETY: the fixture never modifies the mapped file.
            let native = unsafe { mapped.raw_fixed_or_decode::<RawProbe>(0, &mut scratch)? }.expect("record"); assert_eq!(*native, RawProbe { x: 1, y: 2 }); // SAFETY: as above. The fallback is taken exactly when the raw view is refused (byte order, or alignment).
            assert_eq!(native.is_fallback(), unsafe { mapped.raw_fixed::<RawProbe>(0) }.is_err()); // SAFETY: as above.
            let foreign = unsafe { mapped.raw_fixed_or_decode::<ForeignRawProbe>(0, &mut scratch)? }.expect("record"); assert!(foreign.is_fallback()); assert_eq!(*foreign, ForeignRawProbe { x: 3, y: 4 }); assert_eq!(scratch.capacity(), 0); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let (_d, _file, mapped) = raw_probe_fixture()?; let mut scratch = Vec::new(); // SAFETY: the fixture never modifies the mapped file.
            assert!(unsafe { mapped.raw_fixed_or_decode::<RawProbe>(1, &mut scratch)? }.is_none()); // SAFETY: as above.
            assert!(matches!(unsafe { mapped.raw_fixed_or_decode::<RawProbe>(0, &mut scratch) }.map(|v| v.is_some()), Ok(true))); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/file/mmap_views.rs::file::mmap_views::MmapMatrix::fn:raw_cell_or_decode@7efdf0feb3705b7b",
        valid { #[cfg(feature = "zero-copy")] { let (_d, _file, mapped) = foreign_word_fixture()?; // SAFETY: the fixture never modifies the mapped file.
            let word = unsafe { mapped.raw_cell_or_decode::<ForeignWord>(varlit::MatrixKey::new(1, 0))? }; assert!(word.is_fallback()); assert_eq!(word.value, 9); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let (_d, _file, mapped) = foreign_word_fixture()?; // SAFETY: the fixture never modifies the mapped file.
            assert!(matches!(unsafe { mapped.raw_cell_or_decode::<ForeignWord>(varlit::MatrixKey::new(0, 0)) }, Err(varlit::Error::MatrixNotCommitted))); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/file/mmap_views.rs::file::mmap_views::RawView < '_ , T >::fn:is_fallback@470cc54fecc2eabb",
        valid { #[cfg(feature = "zero-copy")] { let decoded: varlit::RawView<'_, u32> = varlit::RawView::Decoded(7); assert!(decoded.is_fallback()); assert_eq!(*decoded, 7); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let value = 7u32; let raw = varlit::RawView::Raw(&value); assert!(!raw.is_fallback()); assert_eq!(*raw, 7); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/file/mmap_views.rs::file::mmap_views::RawView::variant:Raw@3ac2d34b60997b52",
        valid { #[cfg(feature = "zero-copy")] { let value = 7u32; assert!(matches!(varlit::RawView::Raw(&value), varlit::RawView::Raw(7))); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let decoded: varlit::RawView<'_, u32> = varlit::RawView::Decoded(7); assert!(!matches!(decoded, varlit::RawView::Raw(_))); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/file/mmap_views.rs::file::mmap_views::RawView::variant:Decoded@dd932ae414a069c2",
        valid { #[cfg(feature = "zero-copy")] { let (_d, _file, mapped) = raw_probe_fixture()?; // SAFETY: the fixture never modifies the mapped file.
            let foreign = unsafe { mapped.raw_fixed_or_decode::<ForeignRawProbe>(0, &mut Vec::new())? }; assert!(matches!(foreign, Some(varlit::RawView::Decoded(ForeignRawProbe { x: 3, y: 4 })))); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let value = 7u32; assert!(!matches!(varlit::RawView::Raw(&value), varlit::RawView::Decoded(_))); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/file/mmap_views.rs::file::mmap_views::enum:RawView@4866f029fb7abaa7",
        valid { #[cfg(feature = "zero-copy")] { let value = 7u32; let views = [varlit::RawView::Raw(&value), varlit::RawView::Decoded(7)]; assert!(views.iter().all(|view| **view == 7)); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let value = 7u32; assert_ne!(varlit::RawView::Raw(&value), varlit::RawView::Decoded(7)); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/file.rs::file::export:RawView@6e607d422c333e5c",
        valid { #[cfg(feature = "zero-copy")] { let view: varlit::RawView<'_, u8> = varlit::RawView::Decoded(1); assert!(view.is_fallback()); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let value = 1u8; let view: varlit::RawView<'_, u8> = varlit::RawView::Raw(&value); assert!(!view.is_fallback()); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/lib.rs::::export:RawView@ad5760f85da97ff8",
        valid { #[cfg(feature = "zero-copy")] { let view: varlit::RawView<'_, u8> = varlit::RawView::Decoded(1); assert_eq!(*view, 1); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let value = 2u8; let view: varlit::RawView<'_, u8> = varlit::RawView::Raw(&value); assert_ne!(*view, 1); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/format.rs::format::Endian::const:NATIVE@c7f4a41abe965f4e",
        valid { let host = if cfg!(target_endian = "little") { varlit::Endian::Little } else { varlit::Endian::Big }; assert_eq!(varlit::Endian::NATIVE, host); let directory = private_tempdir::private_tempdir()?; let path = directory.path().join("native.varlit"); let mut spec = ProbeFormat::spec(); spec = spec.with_endian(varlit::Endian::NATIVE); let mut writer = spec.create(&path)?; writer.push(&Probe { value: 19 })?; writer.sync()?; drop(writer); let reader = spec.open_readonly(&path)?; let mut out = [<Probe as varlit::VarlitEmpty>::empty()]; let page = reader.blocks::<Probe>(&mut Vec::new(), &mut out)?; assert_eq!(page.filled, 1); assert_eq!(out, [Probe { value: 19 }]); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let path = directory.path().join("native.varlit"); let mut spec = ProbeFormat::spec(); spec = spec.with_endian(varlit::Endian::NATIVE); let mut writer = spec.create(&path)?; writer.push(&Probe { value: 19 })?; writer.sync()?; drop(writer); let mut other = spec; other = other.with_endian(match varlit::Endian::NATIVE { varlit::Endian::Little => varlit::Endian::Big, _ => varlit::Endian::Little }); assert!(matches!(other.open_readonly(&path), Err(varlit::Error::EndianMismatch { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadValidation::const:FULL@65630b1aec77469e",
        valid { assert_eq!(read_policy_probe(varlit::ReadValidation::FULL, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let result = read_policy_probe(varlit::ReadValidation::FULL, false, true)?; assert!(matches!(result, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadValidation::const:CRC_ONLY@df8c023edf7c9919",
        valid { assert_eq!(read_policy_probe(varlit::ReadValidation::CRC_ONLY, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let result = read_policy_probe(varlit::ReadValidation::CRC_ONLY, false, true)?; assert!(matches!(result, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadValidation::const:STRUCTURE_ONLY@209e08687f0843d8",
        valid { assert_eq!(read_policy_probe(varlit::ReadValidation::STRUCTURE_ONLY, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let result = read_policy_probe(varlit::ReadValidation::STRUCTURE_ONLY, false, true)?; assert!(matches!(result, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadValidation::const:TRUSTED@6311c0c4b06413e8",
        valid { assert_eq!(read_policy_probe(varlit::ReadValidation::TRUSTED, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let result = read_policy_probe(varlit::ReadValidation::TRUSTED, false, true)?; assert!(matches!(result, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::struct:ReadValidation@cbf29ce484222325",
        valid { let policy = varlit::ReadValidation::new(false, false); assert_eq!(read_policy_probe(policy, true, false)??, Probe { value: 127 }); Ok(()) },
        invalid { let policy = varlit::ReadValidation::new(true, true); assert!(matches!(read_policy_probe(policy, true, false)?, Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:ReadValidation@5132be33be37925b",
        valid { let policy = varlit::ReadValidation::new(false, false); assert_eq!(read_policy_probe(policy, true, false)??, Probe { value: 127 }); Ok(()) },
        invalid { let policy = varlit::ReadValidation::new(true, true); assert!(matches!(read_policy_probe(policy, true, false)?, Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadValidation::field:data_crc@cd2fd49bc6b014bd",
        valid { let mut policy = varlit::ReadValidation::FULL; policy.data_crc = false; assert_eq!(read_policy_probe(policy, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let mut policy = varlit::ReadValidation::FULL; policy.data_crc = false; assert!(matches!(read_policy_probe(policy, false, true)?, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadValidation::field:structure@cd2fd49bc6b014bd",
        valid { let mut policy = varlit::ReadValidation::FULL; policy.structure = false; assert_eq!(read_policy_probe(policy, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let mut policy = varlit::ReadValidation::FULL; policy.structure = false; assert!(matches!(read_policy_probe(policy, false, true)?, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadLimits::field:read_validation@55eeb0f6e20f3ad1",
        valid { let mut limits = varlit::ReadLimits::STANDARD; limits.read_validation = Some(varlit::ReadValidation::TRUSTED); assert_eq!(read_policy_probe(limits.read_validation.unwrap(), true, false)??, Probe { value: 127 }); Ok(()) },
        invalid { let mut limits = varlit::ReadLimits::STANDARD; limits.read_validation = Some(varlit::ReadValidation::TRUSTED); assert!(matches!(read_policy_probe(limits.read_validation.unwrap(), false, true)?, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadLimits::fn:with_read_validation@cefa6f5f700ab26f",
        valid { let limits = varlit::ReadLimits::MISSING.with_read_validation(varlit::ReadValidation::CRC_ONLY); assert_eq!(read_policy_probe(limits.read_validation.unwrap(), false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let limits = varlit::ReadLimits::MISSING.with_read_validation(varlit::ReadValidation::CRC_ONLY); assert!(matches!(read_policy_probe(limits.read_validation.unwrap(), true, false)?, Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadLimits::fn:effective_read_validation@b2c35212607618ef",
        valid { let policy = varlit::ReadLimits::MISSING.effective_read_validation(varlit::IntegrityPolicy::None); assert_eq!(policy, varlit::ReadValidation::TRUSTED); assert_eq!(read_policy_probe(policy, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { let policy = varlit::ReadLimits::MISSING.with_read_validation(varlit::ReadValidation::FULL).effective_read_validation(varlit::IntegrityPolicy::None); let spec = ProbeFormat::spec().with_integrity_policy(varlit::IntegrityPolicy::None).with_read_limits(varlit::ReadLimits::STANDARD.with_read_validation(policy)); assert!(matches!(spec.validate(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_block_at@6da421ebaa8eb841",
        valid {
            let (_directory, reader, offset) = probe(false)?;
            let mut out = <Probe as varlit::VarlitEmpty>::empty();
            reader.read_block_at::<Probe>(offset, &mut Vec::new(), &mut out)?;
            assert_eq!(out, Probe { value: 19 });
            Ok(())
        },
        invalid {
            let (_directory, reader, offset) = probe(true)?;
            let mut out = <Probe as varlit::VarlitEmpty>::empty();
            assert!(matches!(reader.read_block_at::<Probe>(offset, &mut Vec::new(), &mut out), Err(varlit::Error::ChecksumMismatch { .. })));
            Ok(())
        }
    ),
    contract!("core/format.rs::format::ReadLimits::const:STANDARD@e4593afea455640b",
        valid {
            // The resident directory and the keyed tails are finite by
            // default: an attacker-sized file cannot grow either without a
            // declared ceiling.
            let standard = varlit::ReadLimits::STANDARD;
            assert_eq!(standard.max_index_bytes, varlit::ReadLimit::Finite(1 << 30));
            assert_eq!(standard.max_keyed_tail_bytes, varlit::ReadLimit::Finite(256 << 20));
            let (directory, _reader, offset) = probe(false)?;
            let reader = ProbeFormat::spec().open_readonly_with_limits(
                directory.path().join("contract.varlit"), varlit::ReadLimits::STANDARD)?;
            assert_eq!(read_probe_at(&reader, offset)?, Probe { value: 19 });
            Ok(())
        },
        invalid {
            let (directory, _reader, offset) = probe(false)?;
            let result = ProbeFormat::spec().open_readonly_with_limits(
                directory.path().join("contract.varlit"),
                varlit::ReadLimits::STANDARD.with_max_record_payload_len(0))
                .and_then(|reader| read_probe_at(&reader, offset));
            assert!(matches!(result, Err(varlit::Error::LimitExceeded { limit: 0, .. })));
            Ok(())
        }
    ),
    contract!("core/scan_control.rs::scan_control::ScanCancellationToken::fn:try_new@d8624e1b9e8ccf6f",
        valid { let token = varlit::ScanCancellationToken::try_new()?; assert!(!token.is_cancelled()); token.cancel(); assert!(token.is_cancelled()); Ok(()) },
        invalid { let result = refusing_allocations(|| varlit::ScanCancellationToken::try_new().map(|token| token.is_cancelled())); assert!(matches!(result, Err(varlit::Error::Io(e)) if e.kind() == std::io::ErrorKind::OutOfMemory)); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:generated_writer_doc@a2ef2fbb91d67c7e", generated "from_inner",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("typed.varlit"); let inner = ChunkFmt::spec().create_writer(&path)?; let mut w: ChunkFmtWriter = ChunkFmtWriter::from_inner(inner)?; w.inner_mut().push_keyed(&ChunkBlob { id: 3, bytes: vec![1, 2, 3] })?; w.inner_mut().sync()?; drop(w); let entries = chunk_entries(&path)?; assert_eq!(entries.len(), 1); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("typed.varlit"); let spec = ChunkFmt::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_record_payload_len(16)); let inner = spec.create_writer(&path)?; let mut w: ChunkFmtWriter = ChunkFmtWriter::from_inner(inner)?; assert!(matches!(w.inner_mut().push_keyed(&ChunkBlob { id: 3, bytes: vec![0; 64] }), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/stream.rs::stream::VarlitStreamReader::fn:spec@d5f4e484d197927a",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("s"); IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?.into_inner().close()?; let reader = varlit::VarlitStreamReader::open(IntoStream::spec(), &path, varlit::StreamOptions::default())?; assert_eq!(reader.spec().magic(), IntoStream::spec().magic()); assert_eq!(reader.spec().computed_schema_hash(), IntoStream::spec().computed_schema_hash()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("s"); let renamed = IntoStream::spec().with_version(2); varlit::VarlitStreamWriter::create(renamed, &path, varlit::StreamOptions::default())?.close()?; let reader = varlit::VarlitStreamReader::open(renamed, &path, varlit::StreamOptions::default())?; assert_ne!(reader.spec().computed_schema_hash(), IntoStream::spec().computed_schema_hash()); Ok(()) }),
    contract!("core/stream.rs::stream::VarlitStreamWriter::fn:spec@d5f4e484d197927a",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("s"); let writer = varlit::VarlitStreamWriter::create(IntoStream::spec(), &path, varlit::StreamOptions::default())?; assert_eq!(writer.spec().magic(), IntoStream::spec().magic()); assert_eq!(writer.spec().computed_schema_hash(), IntoStream::spec().computed_schema_hash()); writer.close()?; Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("s"); let renamed = IntoStream::spec().with_version(2); let writer = varlit::VarlitStreamWriter::create(renamed, &path, varlit::StreamOptions::default())?; assert_ne!(writer.spec().computed_schema_hash(), IntoStream::spec().computed_schema_hash()); writer.close()?; Ok(()) }),
    contract!("macros/modules/format_emit.rs::format_emit::generator:from_inner_spec_check@3cc5a158a4137bf0", generated "from_inner",
        valid { let (_d, layout) = layout_fixture()?; let reader = OwnershipHeaderLayoutReader::from_inner(OwnershipHeader::spec().open_layout_reader(&layout)?)?; assert_eq!(reader.segment_count(), 1); let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("s"); IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?.into_inner().close()?; IntoStreamStreamReader::from_inner(varlit::VarlitStreamReader::open(IntoStream::spec(), &path, varlit::StreamOptions::default())?)?; IntoStreamStreamWriter::from_inner(varlit::VarlitStreamWriter::open(IntoStream::spec(), &path, varlit::StreamOptions::default())?)?.into_inner().close()?; Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("s"); let renamed = IntoStream::spec().with_version(2); varlit::VarlitStreamWriter::create(renamed, &path, varlit::StreamOptions::default())?.close()?; assert!(matches!(IntoStreamStreamReader::from_inner(varlit::VarlitStreamReader::open(renamed, &path, varlit::StreamOptions::default())?), Err(varlit::Error::SchemaHashMismatch { .. }))); assert!(matches!(IntoStreamStreamWriter::from_inner(varlit::VarlitStreamWriter::open(renamed, &path, varlit::StreamOptions::default())?), Err(varlit::Error::SchemaHashMismatch { .. }))); let layout = dir.path().join("renamed.owhd"); let renamed_layout = OwnershipHeader::spec().with_version(2); renamed_layout.create_layout_writer_with_header(&layout, &[varlit::LayoutFieldValue::new("kind", varlit::LayoutValue::U16(1))])?.flush()?; assert!(matches!(OwnershipHeaderLayoutReader::from_inner(renamed_layout.open_layout_reader(&layout)?), Err(varlit::Error::SchemaHashMismatch { .. }))); assert!(matches!(OwnershipHeaderLayoutWriter::from_inner(renamed_layout.open_layout_writer(&layout)?), Err(varlit::Error::SchemaHashMismatch { .. }))); Ok(()) }),
    contract!("macros/modules/format_emit.rs::format_emit::generator:generated_writer_construction_doc@073e51f7785b9d62", generated "from_inner",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("primed.varlit"); { let mut w = OwnershipIndex::spec().create_writer(&path)?; for id in 0..3 { w.push_keyed(&OwnedEntry { id, value: id })?; } w.sync()?; } let inner = OwnershipIndex::spec().open_writer(&path)?; let mut w: OwnershipIndexWriter = OwnershipIndexWriter::from_inner(inner)?; let info = w.inner_mut().push_keyed_info(&OwnedEntry { id: 1, value: 10 })?; assert!(info.prev_same_key_offset.is_some(), "priming must find the key written before open"); w.inner_mut().sync()?; Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("primed.varlit"); { let mut w = OwnershipIndex::spec().create_writer(&path)?; for id in 0..64 { w.push_keyed(&OwnedEntry { id, value: id })?; } w.sync()?; } let spec = OwnershipIndex::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(1)); let inner = spec.open_writer(&path)?; assert!(OwnershipIndexWriter::from_inner(inner).is_err(), "priming must refuse a record over the materialization limit"); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:KeyedChainNotDeclared@7edcc3a549c1fda0",
        valid { let dir = private_tempdir::private_tempdir()?; let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("chainless"))?; assert!(!ProbeFormat::spec().index_policy().keyed_offset_chain()); assert!(matches!(file.push_with_prev_key_info(&Probe { value: 1 }, Some(0)), Err(varlit::Error::KeyedChainNotDeclared { .. }))); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("unlinked"))?; assert!(!matches!(file.push_with_prev_key_info(&Probe { value: 1 }, None), Err(varlit::Error::KeyedChainNotDeclared { .. }))); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:Io@9d96f67946c4be16",
        valid { let dir = private_tempdir::private_tempdir()?; let error = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), dir.path().join("absent")).unwrap_err(); assert!(matches!(&error, varlit::Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound), "{error:?}"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("bounded"); let spec = replaced::ReplacedFormat::spec().with_anchors(varlit::AnchorPolicy::NONE); { let mut writer = spec.create(&path)?; writer.push(&replaced::Text { text: "short".into() })?; writer.sync()?; } let len = std::fs::metadata(&path)?.len(); let mut writer = spec.with_read_limits(spec.read_limits().with_max_file_len(len)).open(&path)?; let error = writer.replace_block(0, &replaced::Text { text: "longer than before".into() }).unwrap_err(); assert!(!matches!(error, varlit::Error::Io(_)), "{error:?}"); assert!(matches!(error, varlit::Error::LimitExceeded { resource: "file length", .. }), "{error:?}"); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:KeyedStorageRequiresPut@5bc555a630a8d4da",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; assert!(matches!(file.push_info(&KeyedValue { id: 9, bytes: vec![] }), Err(varlit::Error::KeyedStorageRequiresPut { block_id: 83 }))); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; assert!(!matches!(file.push_info(&Probe { value: 1 }), Err(varlit::Error::KeyedStorageRequiresPut { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:write_matrix_run_bytes@3ebe471cff19c81a",
        valid { let directory = private_tempdir::private_tempdir()?; let mut file = GridMatrix::spec().create_with_dims(directory.path().join("run"), varlit::MatrixDimensions::from_pairs([("row", 2), ("col", 2)]))?; let mut bytes = Vec::new(); for v in [7u64, 8, 9] { bytes.extend_from_slice(&v.to_le_bytes()); } file.write_matrix_run_bytes::<GridCell>(varlit::MatrixKey::new(0, 1), &bytes)?; let mut out = GridCell { value: 0 }; file.read_matrix_cell(varlit::MatrixKey::new(1, 1), &mut out)?; assert_eq!(out.value, 9); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let mut file = GridMatrix::spec().create_with_dims(directory.path().join("run"), varlit::MatrixDimensions::from_pairs([("row", 2), ("col", 2)]))?; assert!(file.write_matrix_run_bytes::<GridCell>(varlit::MatrixKey::new(1, 1), &[0u8; 16]).is_err()); assert!(matches!(file.write_matrix_run_bytes::<GridCell>(varlit::MatrixKey::new(0, 0), &[0u8; 5]), Err(varlit::Error::MatrixSizeMismatch { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:write_matrix_run_bytes@3ebe471cff19c81a",
        valid { let directory = private_tempdir::private_tempdir()?; let mut writer = GridMatrix::spec().create_writer_with_dims(directory.path().join("run"), varlit::MatrixDimensions::from_pairs([("row", 2), ("col", 2)]))?; let bytes: Vec<u8> = (0..4u64).flat_map(|v| v.to_le_bytes()).collect(); writer.write_matrix_run_bytes::<GridCell>(varlit::MatrixKey::new(0, 0), &bytes)?; writer.sync()?; let mut out = vec![0u8; 32]; writer.read_matrix_run_bytes_into::<GridCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out, bytes); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let mut writer = GridMatrix::spec().create_writer_with_dims(directory.path().join("run"), varlit::MatrixDimensions::from_pairs([("row", 2), ("col", 2)]))?; assert!(writer.write_matrix_run_bytes::<GridCell>(varlit::MatrixKey::new(0, 3), &[0u8; 8]).is_err()); let mut out = GridCell { value: 0 }; assert!(writer.read_matrix_cell(varlit::MatrixKey::new(0, 0), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:range_keyed@0aa52d82b135a065",
        valid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let mut ids = Vec::new(); let n = reader.range_keyed::<KeyedValue, _>(2.., &mut keyed_out(), &mut |v| { ids.push(v.id); Ok(true) })?; assert_eq!((n, ids), (2, vec![2, 3])); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let n = reader.range_keyed::<KeyedValue, _>(4..9, &mut keyed_out(), &mut |_| Ok(true))?; assert_eq!(n, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:range_keyed@0aa52d82b135a065",
        valid { let (_d, path) = keyed_fixture()?; let writer = KeyedStore::open_writer(&path)?.into_inner(); let mut ids = Vec::new(); writer.range_keyed::<KeyedValue, _>(..=2, &mut keyed_out(), &mut |v| { ids.push((v.id, v.bytes.len())); Ok(true) })?; assert_eq!(ids, vec![(1, 10), (2, 20)]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let writer = KeyedStore::open_writer(&path)?.into_inner(); let mut out = keyed_out(); assert!(matches!(writer.range_keyed::<KeyedValue, _>(.., &mut out, &mut |_| Err(varlit::Error::InvalidMatrixLayout)), Err(varlit::Error::InvalidMatrixLayout))); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:range_keyed@0aa52d82b135a065",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut ids = Vec::new(); let n = file.range_keyed::<KeyedValue, _>((std::ops::Bound::Excluded(1), std::ops::Bound::Excluded(3)), &mut keyed_out(), &mut |v| { ids.push(v.id); Ok(true) })?; assert_eq!((n, ids), (1, vec![2])); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path); assert!(file.is_err() || file?.range_keyed::<KeyedValue, _>(.., &mut keyed_out(), &mut |_| Ok(true)).is_err()); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:KeyedBatchOutsideRange@f71265fc3e00d5ba",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 9, bytes: vec![9] })?; assert!(matches!(file.replace_keyed_range::<KeyedValue, _>(1..3, &mut batch), Err(varlit::Error::KeyedBatchOutsideRange { block_id: 83 }))); assert!(file.get_keyed::<KeyedValue>(&2, &mut keyed_out())?); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 2, bytes: vec![2] })?; let result = file.replace_keyed_range::<KeyedValue, _>(1..3, &mut batch); assert!(!matches!(result, Err(varlit::Error::KeyedBatchOutsideRange { .. }))); let report = result?; assert_eq!((report.stored, report.replaced, report.removed), (1, 1, 1)); Ok(()) }
    ),
    contract!("core/file.rs::file::ReplaceReport::field:removed@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 1, bytes: vec![1] })?; batch.push(&KeyedValue { id: 5, bytes: vec![5] })?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(1..6, &mut batch)?; assert_eq!((report.stored, report.replaced, report.removed), (2, 1, 2)); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(10..20, &mut batch)?; assert_eq!(report.removed, 0); assert_eq!(report, varlit::ReplaceReport::default()); Ok(()) }
    ),
    contract!("core/file.rs::file::ReplaceReport::field:replaced@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 1, bytes: vec![1] })?; batch.push(&KeyedValue { id: 5, bytes: vec![5] })?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(1..6, &mut batch)?; assert_eq!((report.stored, report.replaced, report.removed), (2, 1, 2)); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(10..20, &mut batch)?; assert_eq!(report.replaced, 0); assert_eq!(report, varlit::ReplaceReport::default()); Ok(()) }
    ),
    contract!("core/file.rs::file::ReplaceReport::field:stored@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 1, bytes: vec![1] })?; batch.push(&KeyedValue { id: 5, bytes: vec![5] })?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(1..6, &mut batch)?; assert_eq!((report.stored, report.replaced, report.removed), (2, 1, 2)); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(10..20, &mut batch)?; assert_eq!(report.stored, 0); assert_eq!(report, varlit::ReplaceReport::default()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:replace_keyed_range@2d2965994517545a",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = varlit::VarlitWriter::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; let report = writer.replace_keyed_range::<KeyedValue, _>(.., &mut batch)?; assert_eq!(report.removed, 3); assert!(!writer.get_keyed::<KeyedValue>(&1, &mut keyed_out())?); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut writer = varlit::VarlitWriter::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.remove(&0)?; assert!(matches!(writer.replace_keyed_range::<KeyedValue, _>(1.., &mut batch), Err(varlit::Error::KeyedBatchOutsideRange { block_id: 83 }))); assert!(writer.get_keyed::<KeyedValue>(&1, &mut keyed_out())?); Ok(()) }
    ),
    contract!("core/file.rs::file::struct:ReplaceReport@cbf29ce484222325",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 2, bytes: vec![2] })?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(2..=2, &mut batch)?; let copy = report; assert_eq!(copy, report); assert_ne!(report, varlit::ReplaceReport::default()); assert_eq!((copy.stored, copy.replaced, copy.removed), (1, 1, 0)); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(10..20, &mut batch)?; assert_eq!(report.replaced, 0); assert_eq!(report, varlit::ReplaceReport::default()); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:replace_keyed_range@2d2965994517545a",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 2, bytes: vec![9; 2] })?; batch.push(&KeyedValue { id: 4, bytes: vec![4] })?; let report = file.replace_keyed_range::<KeyedValue, _>(2..=4, &mut batch)?; assert_eq!((report.stored, report.replaced, report.removed), (2, 1, 1)); assert!(!file.get_keyed::<KeyedValue>(&3, &mut keyed_out())?); assert!(file.get_keyed::<KeyedValue>(&1, &mut keyed_out())?); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 9, bytes: vec![9] })?; assert!(matches!(file.replace_keyed_range::<KeyedValue, _>(1..3, &mut batch), Err(varlit::Error::KeyedBatchOutsideRange { block_id: 83 }))); assert!(file.get_keyed::<KeyedValue>(&2, &mut keyed_out())?); Ok(()) }
    ),
    contract!("core/lib.rs::::export:ReplaceReport@3e87085bf71a5529",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(.., &mut batch)?; assert_eq!((report.stored, report.replaced, report.removed), (0, 0, 3)); file.sync()?; drop(file); let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; assert_eq!(reader.keyed_storage_stats()?.keys, 0); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; let report: varlit::ReplaceReport = file.replace_keyed_range::<KeyedValue, _>(10..20, &mut batch)?; assert_eq!(report.stored, 0); assert_eq!(report, varlit::ReplaceReport::default()); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:KeyedStorageBusy@5239412353a0013b",
        valid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let mut inner = keyed_out(); let refused = reader.range_keyed::<KeyedValue, _>(.., &mut keyed_out(), &mut |_| { reader.get_keyed::<KeyedValue>(&1, &mut inner)?; Ok(true) }); assert!(matches!(refused, Err(varlit::Error::KeyedStorageBusy))); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert!(!matches!(reader.range_keyed::<KeyedValue, _>(.., &mut out, &mut |_| Ok(true)), Err(varlit::Error::KeyedStorageBusy))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_keyed_value_parts@71021747b58a8277",
        valid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let mut buf = [0u8; 7]; let mut all = Vec::new(); let len = reader.read_keyed_value_parts::<KeyedValue>(&2, 0, &mut buf, &mut |part| { assert_eq!(part.offset, all.len() as u64); all.extend_from_slice(part.bytes); Ok(true) })?; assert_eq!(len, Some(44)); assert_eq!(all.len(), 44); assert_eq!(all[24..], [2u8; 20]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let mut buf = [0u8; 7]; let mut visits = 0; assert_eq!(reader.read_keyed_value_parts::<KeyedValue>(&7, 0, &mut buf, &mut |_| { visits += 1; Ok(true) })?, None); assert_eq!(visits, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_keyed_value_parts@71021747b58a8277",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?.into_inner(); writer.put_keyed(&KeyedValue { id: 2, bytes: vec![9; 5000] })?; let mut buf = [0u8; 512]; let mut tail = Vec::new(); let len = writer.read_keyed_value_parts::<KeyedValue>(&2, 24 + 4000, &mut buf, &mut |part| { tail.extend_from_slice(part.bytes); Ok(true) })?; assert_eq!(len, Some(5024)); assert_eq!(tail, vec![9u8; 1000]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let writer = KeyedStore::open_writer(&path)?.into_inner(); let mut buf = [0u8; 8]; assert!(matches!(writer.read_keyed_value_parts::<KeyedValue>(&3, 0, &mut buf, &mut |_| Err(varlit::Error::InvalidMatrixLayout)), Err(varlit::Error::InvalidMatrixLayout))); let mut visits = 0; assert_eq!(writer.read_keyed_value_parts::<KeyedValue>(&3, 0, &mut buf, &mut |_| { visits += 1; Ok(false) })?, Some(54)); assert_eq!(visits, 1); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:read_keyed_value_parts@01bcfbb148dbb4c3",
        valid { let (_d, path) = keyed_fixture()?; let (len, parts) = keyed_parts(&path, 3, 24, 16)?; assert_eq!(len, Some(54)); assert_eq!(parts.iter().map(|part| part.2.len()).collect::<Vec<_>>(), vec![16, 14]); assert!(parts.iter().all(|part| part.2.iter().all(|byte| *byte == 3))); let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; assert_eq!(file.read_keyed_value_parts::<KeyedValue>(&3, 0, &mut [], &mut |_| Ok(true))?, Some(54)); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let plain = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path); let mut buf = [0u8; 8]; assert!(plain.is_err() || plain?.read_keyed_value_parts::<KeyedValue>(&1, 0, &mut buf, &mut |_| Ok(true)).is_err()); let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut inner = keyed_out(); let busy = file.read_keyed_value_parts::<KeyedValue>(&1, 0, &mut buf, &mut |_| file.get_keyed::<KeyedValue>(&1, &mut inner)); assert!(matches!(busy, Err(varlit::Error::KeyedStorageBusy))); Ok(()) }
    ),
    contract!("core/file.rs::file::export:KeyedValuePart@2a6ade43edbcbb04",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 64]; let mut seen: Option<(u64, u64, usize)> = None; file.read_keyed_value_parts::<KeyedValue>(&1, 0, &mut buf, &mut |part: varlit::KeyedValuePart<'_>| { seen = Some((part.value_len, part.offset, part.bytes.len())); Ok(true) })?; assert_eq!(seen, Some((34, 0, 34))); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 64]; let mut parts = 0; assert_eq!(file.read_keyed_value_parts::<KeyedValue>(&1, 34, &mut buf, &mut |part: varlit::KeyedValuePart<'_>| { let _ = part; parts += 1; Ok(true) })?, Some(34)); assert_eq!(parts, 0); Ok(()) }
    ),
    contract!("core/lib.rs::::export:KeyedValuePart@add8533a6893d757",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 10]; let mut last: Option<(u64, u64, usize)> = None; file.read_keyed_value_parts::<KeyedValue>(&1, 0, &mut buf, &mut |part: varlit::KeyedValuePart<'_>| { last = Some((part.value_len, part.offset, part.bytes.len())); Ok(true) })?; assert_eq!(last, Some((34, 30, 4))); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 10]; let mut parts = 0; assert_eq!(file.read_keyed_value_parts::<KeyedValue>(&9, 0, &mut buf, &mut |part: varlit::KeyedValuePart<'_>| { let _ = part; parts += 1; Ok(true) })?, None); assert_eq!(parts, 0); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::struct:KeyedValuePart@29d14566e2f40aaf",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 20]; let mut copies = Vec::new(); file.read_keyed_value_parts::<KeyedValue>(&2, 4, &mut buf, &mut |part: varlit::KeyedValuePart<'_>| { let copy = part; assert_eq!(copy, part); copies.push(format!("{copy:?}").contains("value_len: 44")); Ok(true) })?; assert_eq!(copies, vec![true, true]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut parts = 0; assert_eq!(file.read_keyed_value_parts::<KeyedValue>(&2, 4, &mut [], &mut |part: varlit::KeyedValuePart<'_>| { let _ = part; parts += 1; Ok(true) })?, Some(44)); assert_eq!(parts, 0); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::KeyedValuePart::field:value_len@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 20]; let mut lens = Vec::new(); let len = file.read_keyed_value_parts::<KeyedValue>(&3, 0, &mut buf, &mut |part| { lens.push(part.value_len); Ok(true) })?; assert_eq!(len, Some(54)); assert_eq!(lens, vec![54, 54, 54]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 20]; let mut lens = Vec::new(); let len = file.read_keyed_value_parts::<KeyedValue>(&4, 0, &mut buf, &mut |part| { lens.push(part.value_len); Ok(true) })?; assert_eq!(len, None); assert!(lens.is_empty()); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::KeyedValuePart::field:offset@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 20]; let mut offsets = Vec::new(); file.read_keyed_value_parts::<KeyedValue>(&3, 5, &mut buf, &mut |part| { offsets.push(part.offset); Ok(true) })?; assert_eq!(offsets, vec![5, 25, 45]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 20]; let mut offsets = Vec::new(); for past in [54, 55, u64::MAX] { let len = file.read_keyed_value_parts::<KeyedValue>(&3, past, &mut buf, &mut |part| { offsets.push(part.offset); Ok(true) })?; assert_eq!(len, Some(54)); } assert!(offsets.is_empty()); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::KeyedValuePart::field:bytes@a5d2865850b4ff8e",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 20]; let mut all = Vec::new(); let mut sizes = Vec::new(); file.read_keyed_value_parts::<KeyedValue>(&3, 0, &mut buf, &mut |part| { sizes.push(part.bytes.len()); all.extend_from_slice(part.bytes); Ok(true) })?; assert_eq!(sizes, vec![20, 20, 14]); assert_eq!(all[16..24], 30u64.to_le_bytes()); assert_eq!(all[24..], [3u8; 30]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut buf = [0u8; 20]; let mut taken = Vec::new(); let len = file.read_keyed_value_parts::<KeyedValue>(&3, 30, &mut buf, &mut |part| { taken.extend_from_slice(part.bytes); Ok(false) })?; assert_eq!(len, Some(54)); assert_eq!(taken, vec![3u8; 20]); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:get_keyed@a5cb07d0c874fcd4",
        valid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&2, &mut out)?); assert_eq!(out.bytes, vec![2u8; 20]); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::open_reader(&path)?.into_inner(); let mut out = keyed_out(); assert!(!reader.get_keyed::<KeyedValue>(&7, &mut out)?); assert_eq!(out, keyed_out()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:get_keyed@a5cb07d0c874fcd4",
        valid { let (_d, path) = keyed_fixture()?; let writer = KeyedStore::open_writer(&path)?.into_inner(); let mut out = keyed_out(); assert!(writer.get_keyed::<KeyedValue>(&3, &mut out)?); assert_eq!(out.bytes.len(), 30); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let writer = KeyedStore::open_writer(&path)?.into_inner(); let mut out = keyed_out(); assert!(!writer.get_keyed::<KeyedValue>(&0, &mut out)?); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:put_keyed@8fee0c0f8e088665",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?.into_inner(); writer.put_keyed(&KeyedValue { id: 2, bytes: vec![9; 3] })?; let mut out = keyed_out(); assert!(writer.get_keyed::<KeyedValue>(&2, &mut out)?); assert_eq!(out.bytes, vec![9u8; 3]); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut writer = ProbeFormat::create_writer(dir.path().join("plain"))?.into_inner(); assert!(matches!(writer.put_keyed(&KeyedValue { id: 1, bytes: vec![] }), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:remove_keyed@f51defbd18bfc542",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?.into_inner(); assert!(writer.remove_keyed::<KeyedValue>(&1)?); assert!(!writer.get_keyed::<KeyedValue>(&1, &mut keyed_out())?); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?.into_inner(); assert!(!writer.remove_keyed::<KeyedValue>(&99)?); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:get_keyed@73b98f77bc9c87ed",
        valid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(file.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(out, KeyedValue { id: 1, bytes: vec![1; 10] }); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let file = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path); assert!(file.is_err() || file?.get_keyed::<KeyedValue>(&1, &mut keyed_out()).is_err()); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:keyed_storage_stats@ec0841772d12ce91",
        valid { let (_d, path) = keyed_fixture()?; let stats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert_eq!(stats.keys, 3); assert!(stats.live_bytes > 60 && stats.live_bytes <= stats.heap_bytes); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; assert!(matches!(file.keyed_storage_stats(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:put_keyed@9d20a00aeffa4b66",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut settled = 0; for round in 0..100u8 { file.put_keyed(&KeyedValue { id: 1, bytes: vec![round; 10] })?; file.sync()?; if round == 49 { settled = std::fs::metadata(&path)?.len(); } } assert!(std::fs::metadata(&path)?.len() <= settled + 65_536, "rewrites reuse the space they free"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; assert!(matches!(file.put_keyed(&KeyedValue { id: 1, bytes: vec![] }), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:remove_keyed@d29cf813a54a44e3",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; assert!(file.remove_keyed::<KeyedValue>(&3)?); file.sync()?; assert_eq!(file.keyed_storage_stats()?.keys, 2); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; assert!(!file.remove_keyed::<KeyedValue>(&4)?); assert_eq!(file.keyed_storage_stats()?.keys, 3); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:put_keyed_many@fe1e6aa13cf16133",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; file.put_keyed_many(&[KeyedValue { id: 1, bytes: vec![7] }, KeyedValue { id: 9, bytes: vec![9; 5000] }, KeyedValue { id: 1, bytes: vec![8] }])?; file.sync()?; let mut out = keyed_out(); assert!(file.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(out.bytes, vec![8]); assert!(file.get_keyed::<KeyedValue>(&9, &mut out)?); assert_eq!(out.bytes, vec![9; 5000]); assert_eq!(file.keyed_storage_stats()?.keys, 4); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; assert!(matches!(file.put_keyed_many(&[KeyedValue { id: 1, bytes: vec![] }]), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:remove_keyed_many@f3cb3791043d0a53",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; assert_eq!(file.remove_keyed_many::<KeyedValue>(&[1, 3, 4])?, 2); file.sync()?; assert_eq!(file.keyed_storage_stats()?.keys, 1); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; assert!(matches!(file.remove_keyed_many::<KeyedValue>(&[1]), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:put_keyed_many@8e3d15ce39299dcc",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?.into_inner(); writer.put_keyed_many(&[KeyedValue { id: 5, bytes: vec![5] }])?; assert!(writer.get_keyed::<KeyedValue>(&5, &mut keyed_out())?); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut writer = varlit::VarlitWriter::create(ProbeFormat::spec(), dir.path().join("plain"))?; assert!(writer.put_keyed_many(&[KeyedValue { id: 1, bytes: vec![] }]).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:remove_keyed_many@0e23a5596a322d8a",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?.into_inner(); assert_eq!(writer.remove_keyed_many::<KeyedValue>(&[2, 2])?, 1); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?.into_inner(); assert_eq!(writer.remove_keyed_many::<KeyedValue>(&[7, 8])?, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::const:MIN_RING_BYTES@91f42273d0aef5a4",
        valid { let dir = private_tempdir::private_tempdir()?; assert!(varlit::VarlitFile::create(KeyedStore::spec().with_ring_bytes(varlit::FormatSpec::MIN_RING_BYTES), dir.path().join("min")).is_ok()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let size = |name: &str, ring: u64| -> varlit::Result<u64> { let path = dir.path().join(name); varlit::VarlitFile::create(KeyedStore::spec().with_ring_bytes(ring), &path)?.close()?; Ok(std::fs::metadata(&path)?.len()) }; assert_eq!(size("under", 1)?, size("min", varlit::FormatSpec::MIN_RING_BYTES)?, "a smaller ring is raised to the minimum"); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::const:MAX_RING_BYTES@29e412bc053af51c",
        valid { assert!(varlit::FormatSpec::MAX_RING_BYTES >= varlit::FormatSpec::MIN_RING_BYTES); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; assert!(varlit::VarlitFile::create(KeyedStore::spec().with_ring_bytes(varlit::FormatSpec::MAX_RING_BYTES + 1), dir.path().join("over")).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::const:DEFAULT_RING_GROWTH_PERCENT@569cd5a81c2d026d",
        valid { assert_eq!(KeyedStore::spec().ring_growth_percent(), varlit::FormatSpec::DEFAULT_RING_GROWTH_PERCENT); assert!((1..=100).contains(&varlit::FormatSpec::DEFAULT_RING_GROWTH_PERCENT)); Ok(()) },
        invalid { assert_ne!(KeyedStore::spec().with_ring_growth_percent(0).ring_growth_percent(), varlit::FormatSpec::DEFAULT_RING_GROWTH_PERCENT); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:ring_growth_percent@a5edd19982ebce8d",
        valid { assert_eq!(KeyedStore::spec().with_ring_growth_percent(25).ring_growth_percent(), 25); Ok(()) },
        invalid { assert_eq!(KeyedStore::spec().with_ring_growth_percent(0).ring_growth_percent(), 0); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_ring_growth_percent@771000a6fbd89861",
        valid { let dir = private_tempdir::private_tempdir()?; let spec = KeyedStore::spec().with_ring_growth_percent(40); let mut file = varlit::VarlitFile::create(spec, dir.path().join("grow"))?; file.put_keyed(&KeyedValue { id: 1, bytes: vec![1; 100] })?; file.sync()?; assert_eq!(spec.ring_growth_percent(), 40); Ok(()) },
        invalid { let spec = KeyedStore::spec().with_ring_growth_percent(101); assert!(matches!(spec.validate(), Err(varlit::Error::InvalidFormatSpec(message)) if message.contains("ring growth")), "a share past the file is refused, not capped"); let dir = private_tempdir::private_tempdir()?; assert!(varlit::VarlitFile::create(spec, dir.path().join("over")).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:checkpoint_bytes@5dadbd112ae6c6b2",
        valid { assert_eq!(KeyedStore::spec().with_checkpoint_bytes(4096).checkpoint_bytes(), Some(4096)); Ok(()) },
        invalid { assert_eq!(KeyedStore::spec().checkpoint_bytes(), None, "unset unless declared"); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_checkpoint_bytes@e6c568a24e4979bd",
        valid { let dir = private_tempdir::private_tempdir()?; let spec = KeyedStore::spec().with_checkpoint_bytes(1); let mut file = varlit::VarlitFile::create(spec, dir.path().join("bounded"))?; file.put_keyed(&KeyedValue { id: 1, bytes: vec![1; 100] })?; file.sync()?; assert_eq!(spec.computed_schema_hash(), KeyedStore::spec().computed_schema_hash()); Ok(()) },
        invalid { let spec = KeyedStore::spec().with_checkpoint_bytes(0); assert!(matches!(spec.validate(), Err(varlit::Error::InvalidFormatSpec(message)) if message.contains("checkpoint bytes"))); let dir = private_tempdir::private_tempdir()?; assert!(varlit::VarlitFile::create(spec, dir.path().join("zero")).is_err()); Ok(()) }
    ),
    // Log regions: an experimental declaration, carried in the spec and its
    // schema hash. A file keeps its log in a region with matrix blocks
    // (`log_region.rs`), with keyed storage alone (`log_region_keyed.rs`)
    // and with neither, on a minimal ring of its own
    // (`log_region_log_only.rs`); without a pinned schema hash it is refused
    // at create and open.
    contract!("core/format.rs::format::enum:LogStorage@cbf29ce484222325",
        valid { assert_eq!(varlit::LogStorage::default(), varlit::LogStorage::Auto); assert_eq!(PlacedStore::spec().log_storage(), varlit::LogStorage::Auto); PlacedStore::spec().validate()?; Ok(()) },
        invalid { let spec = ProbeFormat::spec().with_log_storage(varlit::LogStorage::Region).with_schema_hash(0); assert!(matches!(spec.validate(), Err(varlit::Error::InvalidFormatSpec("a log region requires a pinned schema hash")))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:LogStorage@7704dafac773c443",
        valid { use varlit::LogStorage; assert_eq!(ProbeFormat::spec().log_storage(), LogStorage::Auto); assert!(!ProbeFormat::spec().log_region_by_default()); Ok(()) },
        invalid { use varlit::LogStorage; let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("region"); let spec = ProbeFormat::spec().with_log_storage(LogStorage::Region).with_schema_hash(0); assert!(matches!(varlit::VarlitFile::create(spec, &path), Err(varlit::Error::InvalidFormatSpec("a log region requires a pinned schema hash")))); assert!(!path.exists(), "a refused create leaves no file"); Ok(()) }
    ),
    contract!("core/format.rs::format::LogStorage::variant:Linear@e7a532063ef7b740",
        valid { let spec = PlacedStore::spec().with_log_storage(varlit::LogStorage::Linear); spec.validate()?; assert_eq!(spec.computed_schema_hash(), PlacedStore::spec().computed_schema_hash()); assert!(!spec.schema_debug_dump().contains("log_storage")); Ok(()) },
        invalid { let spec = PlacedStore::spec().with_log_storage(varlit::LogStorage::Region); assert_ne!(spec.computed_schema_hash(), PlacedStore::spec().computed_schema_hash()); let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("region"); varlit::VarlitFile::create(PlacedStore::spec(), &path)?.sync()?; let linear = PlacedStore::spec().with_log_storage(varlit::LogStorage::Linear); let refused = varlit::VarlitFile::open(linear, &path).err(); assert!(matches!(refused, Some(varlit::Error::SchemaHashMismatch { expected, .. }) if expected == linear.schema_hash()), "a declared linear log does not open a region file: {refused:?}"); Ok(()) }
    ),
    contract!("core/format.rs::format::LogStorage::variant:Region@b51270e19988f9bd",
        valid { let spec = PlacedStore::spec().with_log_storage(varlit::LogStorage::Region).with_computed_schema_hash(); assert_eq!(spec.log_storage(), varlit::LogStorage::Region); assert_eq!(spec.schema_hash(), spec.computed_schema_hash()); assert!(spec.schema_debug_dump().contains("log_storage: Region")); GridMatrix::spec().with_log_storage(varlit::LogStorage::Region).with_computed_schema_hash().validate()?; spec.validate()?; let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("region"); let mut file = varlit::VarlitFile::create(spec, &path)?; file.push(&logged_value(1, 7))?; file.sync()?; assert_eq!(varlit::VarlitFile::open_readonly(spec, &path)?.record_count()?, 1); Ok(()) },
        invalid { let unpinned = PlacedStore::spec().with_log_storage(varlit::LogStorage::Region).with_schema_hash(0); assert!(matches!(unpinned.validate(), Err(varlit::Error::InvalidFormatSpec("a log region requires a pinned schema hash")))); Ok(()) }
    ),
    contract!("core/format.rs::format::LogStorage::variant:Auto@db73788b3c975f16",
        valid { let spec = PlacedStore::spec(); assert_eq!(spec.log_storage(), varlit::LogStorage::Auto); assert_eq!(spec.computed_schema_hash(), spec.with_log_storage(varlit::LogStorage::Linear).computed_schema_hash()); let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("auto"); let file = varlit::VarlitFile::create(spec, &path)?; assert_eq!(file.spec().log_storage(), varlit::LogStorage::Region); drop(file); let linear = spec.with_log_storage(varlit::LogStorage::Linear); let old = dir.path().join("linear"); varlit::VarlitFile::create(linear, &old)?.sync()?; assert_eq!(varlit::VarlitFile::open_readonly(spec, &old)?.spec().log_storage(), varlit::LogStorage::Linear); Ok(()) },
        invalid { let unpinned = PlacedStore::spec().with_schema_hash(0); assert_eq!(unpinned.log_storage(), varlit::LogStorage::Auto); let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(unpinned, dir.path().join("unpinned"))?; assert_eq!(file.spec().log_storage(), varlit::LogStorage::Linear); let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("unpinned-log-only"))?; assert_eq!(file.spec().log_storage(), varlit::LogStorage::Linear); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:log_region_by_default@537bebe49386d61c",
        valid { assert!(PlacedStore::spec().log_region_by_default()); let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(PlacedStore::spec(), dir.path().join("default"))?; assert_eq!(file.spec().log_storage(), varlit::LogStorage::Region); Ok(()) },
        invalid { assert!(!ProbeFormat::spec().log_region_by_default(), "unpinned"); assert!(!PlacedStore::spec().with_log_storage(varlit::LogStorage::Linear).log_region_by_default(), "declared linear"); assert!(!PlacedStore::spec().with_log_storage(varlit::LogStorage::Region).with_computed_schema_hash().log_region_by_default(), "declared region"); assert!(!PlacedStore::spec().with_schema_hash(0).log_region_by_default(), "unpinned"); assert!(!PlacedStore::spec().with_schema_hash(7).log_region_by_default(), "literal"); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:__resolved_like@af04c1b4f7e2dad8",
        valid { let spec = PlacedStore::spec(); let dir = private_tempdir::private_tempdir()?; let region = varlit::VarlitFile::create(spec, dir.path().join("region"))?; assert_eq!(spec.__resolved_like(&region.spec()).schema_hash(), region.spec().schema_hash()); assert_eq!(spec.__resolved_like(&region.spec()).log_storage(), varlit::LogStorage::Region); let linear = varlit::VarlitFile::create(spec.with_log_storage(varlit::LogStorage::Linear), dir.path().join("linear"))?; assert_eq!(spec.__resolved_like(&linear.spec()).log_storage(), varlit::LogStorage::Linear); assert_eq!(spec.__resolved_like(&linear.spec()).schema_hash(), linear.spec().schema_hash()); Ok(()) },
        invalid { let declared = PlacedStore::spec().with_log_storage(varlit::LogStorage::Linear); let dir = private_tempdir::private_tempdir()?; let region = varlit::VarlitFile::create(PlacedStore::spec(), dir.path().join("region"))?; let resolved = declared.__resolved_like(&region.spec()); assert_eq!(resolved.log_storage(), varlit::LogStorage::Linear); assert_ne!(resolved.computed_schema_hash(), region.spec().schema_hash()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:log_storage@8679109341be7b95",
        valid { assert_eq!(PlacedStore::spec().log_storage(), varlit::LogStorage::Auto); assert_eq!(GridMatrix::spec().log_storage(), varlit::LogStorage::Auto); assert_eq!(PlacedStore::spec().with_log_storage(varlit::LogStorage::Linear).log_storage(), varlit::LogStorage::Linear); Ok(()) },
        invalid { let declared = PlacedStore::spec().with_log_storage(varlit::LogStorage::Region).with_schema_hash(0); assert_eq!(declared.log_storage(), varlit::LogStorage::Region); assert!(matches!(declared.validate(), Err(varlit::Error::InvalidFormatSpec("a log region requires a pinned schema hash")))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_log_storage@5317f2432f6857ed",
        valid { let spec = PlacedStore::spec().with_log_storage(varlit::LogStorage::Region).with_log_storage(varlit::LogStorage::Linear); assert_eq!(spec.log_storage(), varlit::LogStorage::Linear); let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("linear"); let mut file = varlit::VarlitFile::create(spec, &path)?; assert_eq!(file.spec().log_storage(), varlit::LogStorage::Linear); file.push(&logged_value(1, 7))?; file.sync()?; drop(file); let file = varlit::VarlitFile::open_readonly(spec, &path)?; assert_eq!(file.spec().log_storage(), varlit::LogStorage::Linear); let mut values = Vec::new(); file.decode_blocks_into::<LoggedValue>(&mut values)?; assert_eq!(values, [logged_value(1, 7)]); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("region"); let unpinned = ProbeFormat::spec().with_log_storage(varlit::LogStorage::Region).with_schema_hash(0); assert!(matches!(varlit::VarlitFile::create(unpinned, &path), Err(varlit::Error::InvalidFormatSpec("a log region requires a pinned schema hash")))); assert!(!path.exists()); let spec = PlacedStore::spec().with_log_storage(varlit::LogStorage::Region).with_computed_schema_hash(); let placed = dir.path().join("placed-linear"); varlit::VarlitFile::create(PlacedStore::spec().with_log_storage(varlit::LogStorage::Linear), &placed)?.sync()?; assert!(matches!(varlit::VarlitFile::open(spec, &placed), Err(varlit::Error::SchemaHashMismatch { .. })), "a file of the append log is not opened as a region file"); assert!(matches!(varlit::VarlitFile::open(spec.with_schema_hash(PlacedStore::spec().schema_hash()), &placed), Err(varlit::Error::StorageVersionMismatch { storage: "keyed storage", expected: 10, actual: 9 }))); Ok(()) }
    ),
    // Issue #87: keyed placement per block.
    contract!("core/format.rs::format::enum:KeyedPlacement@cbf29ce484222325",
        valid { assert_eq!(varlit::KeyedPlacement::default(), varlit::KeyedPlacement::Format); let spec = PlacedStore::spec(); spec.validate()?; assert_eq!(spec.block_identity(102).map(|identity| identity.keyed_placement()), Some(varlit::KeyedPlacement::Log)); Ok(()) },
        invalid { let spec = ProbeFormat::spec().with_block_identities(PROBE_LOGGED).with_keyed_storage(varlit::KeyedStorage::IN_PLACE); assert_eq!(PROBE_LOGGED[0].keyed_placement(), varlit::KeyedPlacement::Log); assert!(matches!(spec.validate(), Err(varlit::Error::InvalidFormatSpec("keyed placement declared for a block without a key")))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:KeyedPlacement@70a9cf790df1ff75",
        valid { use varlit::KeyedPlacement; assert_eq!(<RestatedValue as varlit::VarlitBlock>::IDENTITY.keyed_placement(), KeyedPlacement::InPlace); assert_ne!(KeyedPlacement::InPlace, KeyedPlacement::Log); Ok(()) },
        invalid { use varlit::KeyedPlacement; assert_eq!(PROBE_PLACED[0].keyed_placement(), KeyedPlacement::InPlace); assert!(matches!(ProbeFormat::spec().with_block_identities(PROBE_PLACED).with_keyed_storage(varlit::KeyedStorage::IN_PLACE).validate(), Err(varlit::Error::InvalidFormatSpec("keyed placement declared for a block without a key")))); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedPlacement::variant:Format@a3c9339de23c1752",
        valid { assert_eq!(<PlacedValue as varlit::VarlitBlock>::IDENTITY.keyed_placement(), varlit::KeyedPlacement::Format); assert!(PlacedStore::spec().keyed_block_in_place(101)); let following = PlacedStore::spec().with_block_identities(PLACED_FOLLOWING); following.validate()?; assert!(following.keyed_block_in_place(102)); Ok(()) },
        invalid { assert_eq!(<ChunkBlob as varlit::VarlitBlock>::IDENTITY.keyed_placement(), varlit::KeyedPlacement::Format); assert!(!ChunkFmt::spec().keyed_block_in_place(78)); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedPlacement::variant:InPlace@e82212b2191739a1",
        valid { assert_eq!(<RestatedValue as varlit::VarlitBlock>::KEYED_PLACEMENT, varlit::KeyedPlacement::InPlace); let (_d, _path, mut writer) = placed_writer()?; writer.put_restated_value(&RestatedValue { id: 1, bytes: vec![1; 4] })?; writer.sync()?; assert_eq!(writer.keyed_storage_stats()?.keys, 1); Ok(()) },
        invalid { const PLACED: &[varlit::BlockIdentity] = &[<ChunkBlob as varlit::VarlitBlock>::IDENTITY.with_keyed_placement(varlit::KeyedPlacement::InPlace)]; assert!(matches!(ChunkFmt::spec().with_block_identities(PLACED).validate(), Err(varlit::Error::InvalidFormatSpec("a block is placed in keyed storage but the format declares none")))); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedPlacement::variant:Log@24f39319b8853791",
        valid { assert_eq!(<LoggedValue as varlit::VarlitBlock>::KEYED_PLACEMENT, varlit::KeyedPlacement::Log); let (_d, path, mut writer) = placed_writer()?; writer.push_logged_value(&logged_value(1, 1))?; writer.push_logged_value(&logged_value(1, 2))?; writer.sync()?; drop(writer); let reader = PlacedStore::open_reader(&path)?; let mut entries = Vec::new(); reader.inner().block_entries_into::<LoggedValue>(&mut entries)?; assert_eq!(entries.len(), 2); assert_eq!(reader.keyed_storage_stats()?.keys, 0); Ok(()) },
        invalid { assert_eq!(<LoggedValue as varlit::VarlitBlock>::IDENTITY.keyed_placement(), varlit::KeyedPlacement::Log); let (_d, _path, writer) = placed_writer()?; let mut file = writer.into_inner(); assert!(refused_as_logged(file.put_keyed(&logged_value(1, 1)))); assert!(refused_as_logged(file.remove_keyed::<LoggedValue>(&1))); let mut out = <LoggedValue as varlit::VarlitEmpty>::empty(); assert!(refused_as_logged(file.get_keyed::<LoggedValue>(&1, &mut out))); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:keyed_placement@244cbddff44c45e9",
        valid { assert_eq!(<LoggedValue as varlit::VarlitBlock>::IDENTITY.keyed_placement(), varlit::KeyedPlacement::Log); assert_eq!(PLACED_FOLLOWING[1].keyed_placement(), varlit::KeyedPlacement::Format); Ok(()) },
        invalid { let never_placed = varlit::BlockIdentity::new(7, None, true, 9); assert_eq!(never_placed.keyed_placement(), varlit::KeyedPlacement::Format); assert_ne!(never_placed.keyed_placement(), varlit::KeyedPlacement::Log); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:with_keyed_placement@513567a29aa32b03",
        valid { let following = PlacedStore::spec().with_block_identities(PLACED_FOLLOWING); following.validate()?; assert!(following.keyed_block_in_place(102)); assert_ne!(following.computed_schema_hash(), PlacedStore::spec().computed_schema_hash()); let moved = <PlacedValue as varlit::VarlitBlock>::IDENTITY.with_keyed_placement(varlit::KeyedPlacement::Log); assert_eq!(moved.keyed_placement(), varlit::KeyedPlacement::Log); assert_eq!(moved.id(), 101); Ok(()) },
        invalid { let placed = <Probe as varlit::VarlitBlock>::IDENTITY.with_keyed_placement(varlit::KeyedPlacement::Log); assert!(!placed.is_keyed()); for identities in [PROBE_LOGGED, PROBE_PLACED] { assert!(matches!(ProbeFormat::spec().with_block_identities(identities).with_keyed_storage(varlit::KeyedStorage::IN_PLACE).validate(), Err(varlit::Error::InvalidFormatSpec("keyed placement declared for a block without a key")))); } Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:keyed_block_in_place@5b7b73c4d3f3a053",
        valid { let spec = PlacedStore::spec(); assert!(spec.keyed_block_in_place(101)); assert!(!spec.keyed_block_in_place(102)); assert!(spec.keyed_block_in_place(103)); assert!(KeyedStore::spec().keyed_block_in_place(83)); Ok(()) },
        invalid { assert!(!ChunkFmt::spec().keyed_block_in_place(78)); assert!(!ProbeFormat::spec().keyed_block_in_place(1)); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitBlock::const:KEYED_PLACEMENT@3b37dada1c7f4035",
        valid { assert_eq!(<LoggedValue as varlit::VarlitBlock>::KEYED_PLACEMENT, varlit::KeyedPlacement::Log); assert_eq!(<RestatedValue as varlit::VarlitBlock>::KEYED_PLACEMENT, varlit::KeyedPlacement::InPlace); assert_eq!(<LoggedValue as varlit::VarlitBlock>::IDENTITY.keyed_placement(), <LoggedValue as varlit::VarlitBlock>::KEYED_PLACEMENT); Ok(()) },
        invalid { assert_eq!(<Probe as varlit::VarlitBlock>::KEYED_PLACEMENT, varlit::KeyedPlacement::Format); assert_eq!(<PlacedValue as varlit::VarlitBlock>::KEYED_PLACEMENT, varlit::KeyedPlacement::Format); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_keyed_placement_decl@a3a6700dffd19123", generated "push_logged_value",
        valid { let (_d, path, mut writer) = placed_writer()?; writer.put_placed_value(&PlacedValue { id: 1, bytes: vec![7; 5] })?; writer.push_logged_value(&logged_value(1, 1))?; writer.push_logged_value(&logged_value(1, 2))?; writer.sync()?; drop(writer); let reader = PlacedStore::open_reader(&path)?; let newest = reader.logged_values_by_key()?; let mut out = <LoggedValue as varlit::VarlitEmpty>::empty(); assert!(newest.get(&1, &mut out)?); assert_eq!(out, logged_value(1, 2)); assert_eq!(reader.keyed_storage_stats()?.keys, 1); Ok(()) },
        invalid { let (_d, _path, mut writer) = placed_writer()?; writer.push_logged_value(&logged_value(1, 1))?; writer.sync()?; let mut file = writer.into_inner(); let mut out = <LoggedValue as varlit::VarlitEmpty>::empty(); assert!(refused_as_logged(file.get_keyed::<LoggedValue>(&1, &mut out))); assert!(matches!(file.push_info(&PlacedValue { id: 1, bytes: Vec::new() }), Err(varlit::Error::KeyedStorageRequiresPut { block_id: 101 }))); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:with_own_log_region@5821cf0417a5c4d1",
        valid { let spec = OwnStore::spec().with_block_identities(OWN_ALL); spec.validate()?; assert_eq!(spec.own_log_regions(), 3); assert_eq!(spec.log_region_of(201), 1); assert_ne!(spec.computed_schema_hash(), OwnStore::spec().computed_schema_hash()); let back = <OwnFirst as varlit::VarlitBlock>::IDENTITY.with_own_log_region(false); assert!(!back.has_own_log_region()); assert_eq!(back.id(), 202); Ok(()) },
        invalid { let keyed = <PlacedValue as varlit::VarlitBlock>::IDENTITY.with_own_log_region(true); assert!(keyed.is_keyed() && keyed.has_own_log_region()); assert!(matches!(PlacedStore::spec().with_block_identities(OWN_KEYED).validate(), Err(varlit::Error::InvalidFormatSpec("a keyed block cannot have a log region of its own: its history stays in the shared region")))); assert!(matches!(OwnStore::spec().with_log_storage(varlit::LogStorage::Linear).validate(), Err(varlit::Error::InvalidFormatSpec("log_region = own needs a file whose log is a region: schema_hash: computed and no policy a region refuses")))); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:has_own_log_region@8a71a7a4d08d190f",
        valid { assert!(<OwnFirst as varlit::VarlitBlock>::IDENTITY.has_own_log_region()); assert!(OWN_ALL[0].has_own_log_region()); Ok(()) },
        invalid { assert!(!<OwnShared as varlit::VarlitBlock>::IDENTITY.has_own_log_region()); assert!(!varlit::BlockIdentity::new(7, None, false, 9).has_own_log_region()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::const:MAX_OWN_LOG_REGIONS@f8a504d5cf7bff8e",
        valid { assert_eq!(varlit::FormatSpec::MAX_OWN_LOG_REGIONS, 7); assert!(OwnStore::spec().own_log_regions() <= varlit::FormatSpec::MAX_OWN_LOG_REGIONS); Ok(()) },
        invalid { assert_eq!(OWN_TOO_MANY.len(), varlit::FormatSpec::MAX_OWN_LOG_REGIONS + 1); assert!(matches!(OwnStore::spec().with_block_identities(OWN_TOO_MANY).validate(), Err(varlit::Error::InvalidFormatSpec("at most 7 blocks may have a log region of their own")))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:log_region_of@c364cfa5944e2f2a",
        valid { let spec = OwnStore::spec(); assert_eq!(spec.log_region_of(201), 0); assert_eq!(spec.log_region_of(202), 1); assert_eq!(spec.log_region_of(203), 2); Ok(()) },
        invalid { assert_eq!(OwnStore::spec().log_region_of(999), 0); assert_eq!(PlacedStore::spec().log_region_of(101), 0); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:own_log_regions@2dc6f012b7c6aabe",
        valid { assert_eq!(OwnStore::spec().own_log_regions(), 2); assert_eq!(OwnStore::spec().with_block_identities(OWN_ALL).own_log_regions(), 3); Ok(()) },
        invalid { assert_eq!(PlacedStore::spec().own_log_regions(), 0); assert_eq!(ProbeFormat::spec().own_log_regions(), 0); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitBlock::const:OWN_LOG_REGION@d97d598861277b35",
        valid { assert!(<OwnFirst as varlit::VarlitBlock>::OWN_LOG_REGION); assert!(<OwnSecond as varlit::VarlitBlock>::OWN_LOG_REGION); assert_eq!(<OwnFirst as varlit::VarlitBlock>::IDENTITY.has_own_log_region(), <OwnFirst as varlit::VarlitBlock>::OWN_LOG_REGION); Ok(()) },
        invalid { assert!(!<OwnShared as varlit::VarlitBlock>::OWN_LOG_REGION); assert!(!<Probe as varlit::VarlitBlock>::OWN_LOG_REGION); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_log_region_decl@ad39b45527d44254", generated "push_own_first",
        valid { let (_d, path, mut writer) = own_writer()?; for step in 0..3u64 { writer.push_own_first(&OwnFirst { step, bytes: vec![step as u8; 9] })?; writer.push_own_shared(&OwnShared { step })?; writer.push_own_second(&OwnSecond { step })?; writer.sync()?; } drop(writer); let walked = own_walk(&path)?; let order: Vec<u32> = walked.iter().map(|(id, _, _)| *id).collect(); assert_eq!(order, [202, 201, 203, 202, 201, 203, 202, 201, 203]); assert!(walked.windows(2).all(|pair| pair[0].1 < pair[1].1)); Ok(()) },
        invalid { let (_d, path, mut writer) = own_writer()?; writer.push_own_first(&OwnFirst { step: 0, bytes: Vec::new() })?; writer.push_own_shared(&OwnShared { step: 1 })?; writer.sync()?; drop(writer); let walked = own_walk(&path)?; assert_eq!(walked.len(), 2); assert!(walked[0].2 >= 1 << 56, "the own block's record is in region 1"); assert!(walked[1].2 < 1 << 56, "the shared block's record stays in the shared region"); assert!(!<OwnShared as varlit::VarlitBlock>::IDENTITY.has_own_log_region()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:keyed_storage@ee222235656334c8",
        valid { assert_eq!(KeyedStore::spec().keyed_storage(), Some(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(2))); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().keyed_storage(), None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_keyed_storage@e177eedbd102b7cd",
        valid { let spec = ProbeFormat::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE); spec.validate()?; assert_ne!(spec.computed_schema_hash(), ProbeFormat::spec().computed_schema_hash()); Ok(()) },
        invalid { assert!(ProbeFormat::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(6)).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::const:IN_PLACE@ddf841c4eddbe5c9",
        valid { assert_eq!(varlit::KeyedStorage::IN_PLACE.free_space_percent(), 5); assert_eq!(varlit::KeyedStorage::IN_PLACE.change_budget(), 64 << 20); Ok(()) },
        invalid { assert!(ProbeFormat::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(0)).validate().is_err()); assert_ne!(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(1), varlit::KeyedStorage::IN_PLACE); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::fn:with_change_budget@de7d526597711071",
        valid { let dir = private_tempdir::private_tempdir()?; let spec = KeyedStore::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_change_budget(1 << 20)); spec.validate()?; let mut file = varlit::VarlitFile::create(spec, dir.path().join("budget"))?; for id in 0..40u64 { file.put_keyed(&KeyedValue { id, bytes: vec![7; 60_000] })?; } let reader = varlit::VarlitFile::open_readonly(spec, dir.path().join("budget"))?; assert!(reader.keyed_storage_stats()?.keys > 0, "a round past the budget is published before sync"); Ok(()) },
        invalid { assert!(ProbeFormat::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_change_budget((1 << 40) + 1)).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::fn:change_budget@ada66172725723e9",
        valid { assert_eq!(varlit::KeyedStorage::IN_PLACE.change_budget(), 64 << 20); assert_eq!(varlit::KeyedStorage::IN_PLACE.with_change_budget(2 << 20).change_budget(), 2 << 20); Ok(()) },
        invalid { let small = varlit::KeyedStorage::IN_PLACE.with_change_budget(1024); assert_eq!(small.change_budget(), 1024); assert!(ProbeFormat::spec().with_keyed_storage(small).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::const:DEFAULT_BATCH_ORDER@9a6244752445e19b",
        valid { assert_eq!(varlit::KeyedStorage::DEFAULT_BATCH_ORDER, 16_384); assert_eq!(varlit::KeyedStorage::IN_PLACE.batch_order(), varlit::KeyedStorage::DEFAULT_BATCH_ORDER); Ok(()) },
        invalid { assert!(varlit::KeyedStorage::DEFAULT_BATCH_ORDER <= varlit::KeyedStorage::MAX_BATCH_ORDER); assert_ne!(varlit::KeyedStorage::IN_PLACE.with_batch_order(0), varlit::KeyedStorage::IN_PLACE); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::const:MAX_BATCH_ORDER@32206b3499914052",
        valid { assert_eq!(varlit::KeyedStorage::MAX_BATCH_ORDER, 1 << 20); assert!(KeyedStore::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_batch_order(varlit::KeyedStorage::MAX_BATCH_ORDER)).validate().is_ok()); Ok(()) },
        invalid { assert!(matches!(KeyedStore::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_batch_order(varlit::KeyedStorage::MAX_BATCH_ORDER + 1)).validate(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::fn:batch_order@e4293d4e6d0bc92d",
        valid { assert_eq!(varlit::KeyedStorage::IN_PLACE.with_batch_order(7).batch_order(), 7); assert_eq!(varlit::KeyedStorage::IN_PLACE.with_batch_order(0).batch_order(), 0); Ok(()) },
        invalid { let large = varlit::KeyedStorage::IN_PLACE.with_batch_order(u32::MAX); assert_eq!(large.batch_order(), u32::MAX); assert!(KeyedStore::spec().with_keyed_storage(large).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::fn:with_batch_order@3c2423a8c850ef30",
        valid { let dir = private_tempdir::private_tempdir()?; let spec = KeyedStore::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_batch_order(2)); let mut file = varlit::VarlitFile::create(spec, dir.path().join("order"))?; file.put_keyed_many(&[KeyedValue { id: 9, bytes: vec![1] }, KeyedValue { id: 3, bytes: vec![2] }, KeyedValue { id: 9, bytes: vec![3] }, KeyedValue { id: 1, bytes: vec![4] }, KeyedValue { id: 3, bytes: vec![5] }])?; let mut out = keyed_out(); assert!(file.get_keyed::<KeyedValue>(&9, &mut out)?); assert_eq!(out.bytes, vec![3]); assert!(file.get_keyed::<KeyedValue>(&3, &mut out)?); assert_eq!(out.bytes, vec![5]); assert_eq!(file.remove_keyed_many::<KeyedValue>(&[3, 9, 3, 7])?, 2); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let spec = KeyedStore::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_batch_order(varlit::KeyedStorage::MAX_BATCH_ORDER + 1)); assert!(varlit::VarlitFile::create(spec, dir.path().join("order")).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:inject_in_place_write_failure@40090ebe25aa588a",
        valid { #[cfg(feature = "__test-fault-injection")] { let (_d, path) = keyed_fixture()?; { let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; varlit::VarlitFile::inject_in_place_write_failure(Some(0)); let failed = file.put_keyed_many(&[KeyedValue { id: 1, bytes: vec![9; 5000] }]).and_then(|()| file.sync()); varlit::VarlitFile::inject_in_place_write_failure(None); assert!(matches!(failed, Err(varlit::Error::Io(_)))); } let file = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(file.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(out.bytes, vec![1; 10]); } Ok(()) },
        invalid { #[cfg(feature = "__test-fault-injection")] { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; varlit::VarlitFile::inject_in_place_write_failure(None); assert!(file.put_keyed_many(&[KeyedValue { id: 1, bytes: vec![9; 5000] }]).and_then(|()| file.sync()).is_ok()); } Ok(()) }
    ),
    contract!("core/file/matrix_tiles_io.rs::file::matrix_tiles_io::macro:thread_local@1d2e193e548d3ca2", generated "inject_in_place_write_failure",
        valid { #[cfg(feature = "__test-fault-injection")] { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; varlit::VarlitFile::inject_in_place_write_failure(Some(1_000_000)); let stored = file.put_keyed(&KeyedValue { id: 4, bytes: vec![4] }).and_then(|()| file.sync()); varlit::VarlitFile::inject_in_place_write_failure(None); stored?; assert!(file.get_keyed::<KeyedValue>(&4, &mut keyed_out())?); } Ok(()) },
        invalid { #[cfg(feature = "__test-fault-injection")] { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; varlit::VarlitFile::inject_in_place_write_failure(Some(0)); let failed = file.put_keyed(&KeyedValue { id: 4, bytes: vec![4] }).and_then(|()| file.sync()); varlit::VarlitFile::inject_in_place_write_failure(None); assert!(failed.is_err()); } Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:inject_rename_failures@8d19206e7596d1d6",
        valid { #[cfg(feature = "__test-fault-injection")] { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("renamed"); let spec = replaced::ReplacedFormat::spec(); let mut writer = spec.create(&path)?; writer.push(&replaced::Text { text: "short".into() })?; writer.sync()?; let before = std::fs::read(&path)?; varlit::VarlitFile::inject_rename_failures(1); let failed = writer.replace_block(0, &replaced::Text { text: "longer than before".into() }); varlit::VarlitFile::inject_rename_failures(0); assert!(matches!(failed, Err(varlit::Error::Io(ref source)) if source.kind() == std::io::ErrorKind::OutOfMemory)); assert_eq!(std::fs::read(&path)?, before); writer.replace_block(0, &replaced::Text { text: "longer than before".into() })?; assert_ne!(std::fs::read(&path)?, before); } Ok(()) },
        invalid { #[cfg(feature = "__test-fault-injection")] { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("renamed"); let spec = replaced::ReplacedFormat::spec(); let mut writer = spec.create(&path)?; writer.push(&replaced::Text { text: "short".into() })?; writer.sync()?; let before = std::fs::read(&path)?; varlit::VarlitFile::inject_rename_failures(0); writer.replace_block(0, &replaced::Text { text: "longer than before".into() })?; assert_ne!(std::fs::read(&path)?, before); } Ok(()) }
    ),
    contract!("core/file/publication.rs::file::publication::macro:thread_local@69fb28f5087006ec", generated "inject_rename_failures",
        valid { #[cfg(feature = "__test-fault-injection")] { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("renamed"); let spec = replaced::ReplacedFormat::spec(); let mut writer = spec.create(&path)?; writer.push(&replaced::Text { text: "short".into() })?; writer.sync()?; let before = std::fs::read(&path)?; varlit::VarlitFile::inject_rename_failures(0); writer.replace_block(0, &replaced::Text { text: "longer than before".into() })?; assert_ne!(std::fs::read(&path)?, before); } Ok(()) },
        invalid { #[cfg(feature = "__test-fault-injection")] { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("renamed"); let spec = replaced::ReplacedFormat::spec(); let mut writer = spec.create(&path)?; writer.push(&replaced::Text { text: "short".into() })?; writer.sync()?; let before = std::fs::read(&path)?; varlit::VarlitFile::inject_rename_failures(1); let failed = writer.replace_block(0, &replaced::Text { text: "longer than before".into() }); varlit::VarlitFile::inject_rename_failures(0); assert!(matches!(failed, Err(varlit::Error::Io(ref source)) if source.kind() == std::io::ErrorKind::OutOfMemory)); assert_eq!(std::fs::read(&path)?, before); } Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::fn:with_free_space_percent@20e89ce17cfcf759",
        valid { let storage = varlit::KeyedStorage::IN_PLACE.with_free_space_percent(3); assert_eq!(storage.free_space_percent(), 3); ProbeFormat::spec().with_keyed_storage(storage).validate()?; Ok(()) },
        invalid { assert!(ProbeFormat::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(0)).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:index_pages@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.index_pages <= stats.leaf_pages && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:leaf_pages@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:free_region_bytes@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:generation@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:heap_bytes@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:keys@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:live_bytes@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::struct:KeyedStorage@cbf29ce484222325",
        valid { let storage: varlit::KeyedStorage = varlit::KeyedStorage::IN_PLACE; assert!(ProbeFormat::spec().with_keyed_storage(storage).validate().is_ok()); Ok(()) },
        invalid { assert!(ProbeFormat::spec().with_index_policy(varlit::IndexPolicy::KeyedOffsetChain).with_keyed_storage(varlit::KeyedStorage::IN_PLACE).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:height@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&2, &mut out)?); assert!(reader.get_keyed::<KeyedValue>(&3, &mut out)?); let stats = reader.keyed_storage_stats()?; assert_eq!(stats.height, 1); assert!(stats.leaf_pages >= 1); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.height).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:lookups@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&2, &mut out)?); assert!(reader.get_keyed::<KeyedValue>(&3, &mut out)?); let stats = reader.keyed_storage_stats()?; assert_eq!(stats.lookups, 2); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.lookups).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:page_hits@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&2, &mut out)?); assert!(reader.get_keyed::<KeyedValue>(&3, &mut out)?); let stats = reader.keyed_storage_stats()?; assert!(stats.page_hits >= 1 && stats.page_hits + stats.page_loads == 2); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.page_hits).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorageStats::field:page_loads@4d35d3193e8d66f2",
        valid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&2, &mut out)?); assert!(reader.get_keyed::<KeyedValue>(&3, &mut out)?); let stats = reader.keyed_storage_stats()?; assert!(stats.page_loads >= 1 && stats.page_hits + stats.page_loads == 2); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.page_loads).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:barriers@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.barriers > 0 && matrix.barriers > 0); assert_eq!(reader.barriers, 0); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.barriers, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:checkpoints@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.checkpoints > 0); assert_eq!(reader.checkpoints, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.checkpoints, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:frames@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.frames > 0 && matrix.frames > 0); assert_eq!(reader.frames, 0); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.frames, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:in_place_writes@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.in_place_writes > 0); assert_eq!(reader.in_place_writes, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.in_place_writes, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:segments@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.segments > 0); assert_eq!(reader.segments, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.segments, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:keyed_splits@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.keyed_splits > 0); assert_eq!(reader.keyed_splits, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.keyed_splits, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:keyed_shifts@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.keyed_shifts > 0); assert_eq!(reader.keyed_shifts, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.keyed_shifts, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:keyed_merges@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.keyed_merges > 0); assert_eq!(reader.keyed_merges, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.keyed_merges, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:keyed_rounds@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.keyed_rounds > 0); assert_eq!(reader.keyed_rounds, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.keyed_rounds, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:keyed_checkpoints@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert!(keyed.keyed_checkpoints > 0); assert_eq!(reader.keyed_checkpoints, 0); let _ = matrix; Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let reader = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?; let mut out = keyed_out(); assert!(reader.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(reader.storage_stats()?.keyed_checkpoints, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::StorageStats::field:tile_reads@4d35d3193e8d66f2",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert_eq!(reader.tile_reads, 1); assert_eq!(keyed.tile_reads, 0); let _ = matrix; Ok(()) },
        invalid { let (keyed, matrix, reader) = storage_stats_after_work()?; assert_eq!(matrix.tile_reads, 0); let _ = (keyed, reader); Ok(()) }
    ),
    contract!("core/format.rs::format::struct:StorageStats@cbf29ce484222325",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; let stats: varlit::StorageStats = keyed; assert!(stats.frames > 0 && stats.keyed_splits > 0); assert_ne!(reader, varlit::StorageStats::default()); let _ = matrix; Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::StorageStats = file.storage_stats()?; assert_eq!(stats, varlit::StorageStats::default()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:StorageStats@1c44e88f83857874",
        valid { let (keyed, matrix, reader) = storage_stats_after_work()?; let stats: varlit::StorageStats = keyed; assert!(stats.frames > 0 && stats.keyed_splits > 0); assert_ne!(reader, varlit::StorageStats::default()); let _ = matrix; Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::StorageStats = file.storage_stats()?; assert_eq!(stats, varlit::StorageStats::default()); Ok(()) }
    ),
    contract!("core/file/storage_stats.rs::file::storage_stats::VarlitFile::fn:storage_stats@22367430ca5986ab",
        valid { let (_grid, path) = aux_grid_fixture()?; let reader = varlit::VarlitFile::open_readonly(AuxGrid::spec(), &path)?; let mut cell = AuxCell { value: 0 }; reader.read_matrix_cell(varlit::MatrixKey::new(0, 0), &mut cell)?; reader.read_matrix_cell(varlit::MatrixKey::new(0, 0), &mut cell)?; assert_eq!(reader.storage_stats()?.tile_reads, 2); let mut writer = varlit::VarlitFile::open(AuxGrid::spec(), &path)?; writer.put_matrix_cell(varlit::MatrixKey::new(1, 0), &AuxCell { value: 3 })?; writer.sync()?; assert!(writer.storage_stats()?.frames >= 1); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; assert_eq!(file.storage_stats()?, varlit::StorageStats::default()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:storage_stats@11aca80ca6ecfac6",
        valid { let (_grid, path) = aux_grid_fixture()?; let reader = AuxGrid::spec().open_reader(&path)?; let mut cell = AuxCell { value: 0 }; reader.read_matrix_cell(varlit::MatrixKey::new(0, 0), &mut cell)?; assert_eq!(reader.storage_stats()?.tile_reads, 1); assert_eq!(reader.storage_stats()?, reader.file().storage_stats()?); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("plain"); ProbeFormat::spec().create_writer(&path)?.sync()?; let reader = ProbeFormat::spec().open_reader(&path)?; assert_eq!(reader.storage_stats()?, varlit::StorageStats::default()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:storage_stats@11aca80ca6ecfac6",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::spec().open_writer(&path)?; writer.put_keyed(&KeyedValue { id: 9, bytes: vec![9] })?; writer.sync()?; let stats = writer.storage_stats()?; assert!(stats.frames >= 1 && stats.barriers >= 1); assert_eq!(stats.tile_reads, 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let writer = ProbeFormat::spec().create_writer(dir.path().join("plain"))?; assert_eq!(writer.storage_stats()?, varlit::StorageStats::default()); Ok(()) }
    ),
    contract!("core/format.rs::format::struct:KeyedStorageStats@cbf29ce484222325",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:KeyedStorage@c78528c0feb2a047",
        valid { let storage: varlit::KeyedStorage = varlit::KeyedStorage::IN_PLACE.with_free_space_percent(5); assert_eq!(storage, varlit::KeyedStorage::IN_PLACE); Ok(()) },
        invalid { assert_ne!(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(4), varlit::KeyedStorage::IN_PLACE); Ok(()) }
    ),
    contract!("core/lib.rs::::export:KeyedStorageStats@d1e1ece46c094fea",
        valid { let (_d, path) = keyed_fixture()?; let stats: varlit::KeyedStorageStats = varlit::VarlitFile::open_readonly(KeyedStore::spec(), &path)?.keyed_storage_stats()?; assert!(stats.generation >= 1 && stats.leaf_pages >= 1 && stats.free_region_bytes <= stats.heap_bytes && stats.keys == 3 && stats.live_bytes > 0); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let stats: varlit::Result<varlit::KeyedStorageStats> = file.keyed_storage_stats(); assert!(stats.map(|s| s.leaf_pages + s.index_pages + s.free_region_bytes + s.generation + s.heap_bytes + s.keys + s.live_bytes).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:put_keyed_batch@dcd6d024128010c1",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = varlit::VarlitWriter::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 7, bytes: vec![7; 3] })?; batch.remove(&1)?; writer.put_keyed_batch(&mut batch)?; let mut out = keyed_out(); assert!(writer.get_keyed::<KeyedValue>(&7, &mut out)?); assert!(!writer.get_keyed::<KeyedValue>(&1, &mut out)?); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut writer = varlit::VarlitWriter::open(KeyedStore::spec(), &path)?; let other = KeyedStore::spec().with_resource_limits(varlit::ResourceLimits::MISSING.with_max_logical_payload_len(1 << 20)); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(other, Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.remove(&1)?; assert!(matches!(writer.put_keyed_batch(&mut batch), Err(varlit::Error::InvalidFormatSpec(_)))); assert!(writer.get_keyed::<KeyedValue>(&1, &mut keyed_out())?); Ok(()) }
    ),
    contract!("core/file/keyed_access.rs::file::keyed_access::VarlitFile::fn:put_keyed_batch@d07e5aeebec7369a",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 2, bytes: vec![2; 1] })?; batch.remove(&2)?; batch.push(&KeyedValue { id: 9, bytes: vec![9; 2] })?; file.put_keyed_batch(&mut batch)?; assert!(!file.get_keyed::<KeyedValue>(&2, &mut keyed_out())?); let mut out = keyed_out(); assert!(file.get_keyed::<KeyedValue>(&9, &mut out)?); assert_eq!(out.bytes, vec![9; 2]); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), dir.path().join("plain"))?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 2, bytes: vec![2; 1] })?; let refused = file.put_keyed_batch(&mut batch); assert!(matches!(refused, Err(varlit::Error::InvalidFormatSpec("the format declares no keyed storage"))), "{refused:?}"); Ok(()) }
    ),
    contract!("core/file.rs::file::export:KeyedBatch@7285f9b3fbd9d28e",
        valid { let batch: varlit::KeyedBatch<KeyedValue> = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), Vec::with_capacity(2))?; assert_eq!((batch.len(), batch.capacity()), (0, 2)); Ok(()) },
        invalid { let made: varlit::Result<varlit::KeyedBatch<KeyedValue>> = varlit::KeyedBatch::new(ProbeFormat::spec(), Vec::new(), Vec::new()); assert!(matches!(made, Err(varlit::Error::UnregisteredBlock(83)))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:KeyedBatch@2067e3b6d3bef037",
        valid { let batch: varlit::KeyedBatch<KeyedValue> = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), Vec::with_capacity(2))?; assert_eq!((batch.len(), batch.capacity()), (0, 2)); Ok(()) },
        invalid { let made: varlit::Result<varlit::KeyedBatch<KeyedValue>> = varlit::KeyedBatch::new(ProbeFormat::spec(), Vec::new(), Vec::new()); assert!(matches!(made, Err(varlit::Error::UnregisteredBlock(83)))); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::struct:KeyedBatch@253d4ad21b3759f9",
        valid { let batch: varlit::KeyedBatch<KeyedValue> = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), Vec::with_capacity(2))?; assert_eq!((batch.len(), batch.capacity()), (0, 2)); Ok(()) },
        invalid { let made: varlit::Result<varlit::KeyedBatch<KeyedValue>> = varlit::KeyedBatch::new(ProbeFormat::spec(), Vec::new(), Vec::new()); assert!(matches!(made, Err(varlit::Error::UnregisteredBlock(83)))); Ok(()) }
    ),
    contract!("core/file.rs::file::export:KeyedBatchEntry@345ec5aafcfc0cb6",
        valid { let entries: Vec<varlit::KeyedBatchEntry> = Vec::with_capacity(3); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), entries)?; batch.remove(&1)?; let (_, entries) = batch.into_parts(); assert_eq!(entries.capacity(), 3); assert_eq!(varlit::KeyedBatchEntry::default(), varlit::KeyedBatchEntry::default()); Ok(()) },
        invalid { let entries: Vec<varlit::KeyedBatchEntry> = Vec::new(); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), entries)?; assert!(matches!(batch.remove(&1), Err(varlit::Error::LimitExceeded { resource: "keyed batch entries", .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:KeyedBatchEntry@159e39867c09eab1",
        valid { let entries: Vec<varlit::KeyedBatchEntry> = Vec::with_capacity(3); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), entries)?; batch.remove(&1)?; let (_, entries) = batch.into_parts(); assert_eq!(entries.capacity(), 3); assert_eq!(varlit::KeyedBatchEntry::default(), varlit::KeyedBatchEntry::default()); Ok(()) },
        invalid { let entries: Vec<varlit::KeyedBatchEntry> = Vec::new(); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), entries)?; assert!(matches!(batch.remove(&1), Err(varlit::Error::LimitExceeded { resource: "keyed batch entries", .. }))); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::struct:KeyedBatchEntry@cbf29ce484222325",
        valid { let entries: Vec<varlit::KeyedBatchEntry> = Vec::with_capacity(3); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), entries)?; batch.remove(&1)?; let (_, entries) = batch.into_parts(); assert_eq!(entries.capacity(), 3); assert_eq!(varlit::KeyedBatchEntry::default(), varlit::KeyedBatchEntry::default()); Ok(()) },
        invalid { let entries: Vec<varlit::KeyedBatchEntry> = Vec::new(); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), entries)?; assert!(matches!(batch.remove(&1), Err(varlit::Error::LimitExceeded { resource: "keyed batch entries", .. }))); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:bytes_used@39c85c4327ae4cb7",
        valid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; assert_eq!(batch.bytes_used(), (0, 4096)); batch.push(&KeyedValue { id: 1, bytes: vec![1; 5] })?; assert!(batch.bytes_used().0 > 5); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; assert!(batch.push(&KeyedValue { id: 1, bytes: vec![1; 5000] }).is_err()); assert_eq!(batch.bytes_used(), (0, 4096)); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:capacity@bbfdd6551bd7caaf",
        valid { let batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; assert_eq!(batch.capacity(), 4); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(64), Vec::with_capacity(1))?; batch.remove(&1)?; assert!(batch.remove(&2).is_err()); assert_eq!((batch.len(), batch.capacity()), (1, 1)); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:clear@b469b0ccd7ef2899",
        valid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.remove(&1)?; batch.clear(); assert!(batch.is_empty()); assert_eq!(batch.bytes_used(), (0, 4096)); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.clear(); assert_eq!((batch.len(), batch.capacity()), (0, 4)); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:into_parts@923117017c57d4cc",
        valid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 1, bytes: vec![1; 5] })?; let (bytes, entries) = batch.into_parts(); assert_eq!((bytes.len(), bytes.capacity(), entries.len(), entries.capacity()), (0, 4096, 0, 4)); Ok(()) },
        invalid { let batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::new(), Vec::new())?; let (bytes, entries) = batch.into_parts(); assert_eq!(bytes.capacity() + entries.capacity(), 0); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:is_empty@e7e3831b94a3c46d",
        valid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; assert!(batch.is_empty()); batch.remove(&1)?; assert!(!batch.is_empty()); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; assert!(batch.push(&KeyedValue { id: 1, bytes: vec![1; 5000] }).is_err()); assert!(batch.is_empty()); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:len@65247375ae88e3da",
        valid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.remove(&1)?; batch.remove(&1)?; assert_eq!(batch.len(), 2); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; assert!(batch.push(&KeyedValue { id: 1, bytes: vec![1; 5000] }).is_err()); assert_eq!(batch.len(), 0); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:new@b1c84b92dcfb2abd",
        valid { let batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), vec![1, 2, 3], Vec::with_capacity(2))?; assert_eq!(batch.bytes_used().0, 0); assert_eq!(batch.capacity(), 2); Ok(()) },
        invalid { assert!(matches!(varlit::KeyedBatch::<KeyedValue>::new(ProbeFormat::spec(), Vec::new(), Vec::new()), Err(varlit::Error::UnregisteredBlock(83)))); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:push@0151b851fd058ea4",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 1, bytes: vec![1; 4] })?; batch.push(&KeyedValue { id: 1, bytes: vec![1; 6] })?; file.put_keyed_batch(&mut batch)?; let mut out = keyed_out(); assert!(file.get_keyed::<KeyedValue>(&1, &mut out)?); assert_eq!(out.bytes, vec![1; 6]); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 1, bytes: vec![1; 4] })?; assert!(matches!(batch.push(&KeyedValue { id: 2, bytes: vec![2; 5000] }), Err(varlit::Error::LimitExceeded { resource: "keyed batch bytes", .. }))); assert_eq!(batch.len(), 1); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:remove@8cbf203fd068b375",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 3, bytes: vec![3; 4] })?; batch.remove(&3)?; batch.remove(&1)?; file.put_keyed_batch(&mut batch)?; assert!(!file.get_keyed::<KeyedValue>(&3, &mut keyed_out())?); assert!(!file.get_keyed::<KeyedValue>(&1, &mut keyed_out())?); assert!(file.get_keyed::<KeyedValue>(&2, &mut keyed_out())?); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4), Vec::with_capacity(4))?; assert!(matches!(batch.remove(&u64::MAX), Err(varlit::Error::LimitExceeded { resource: "keyed batch bytes", .. }))); assert!(batch.is_empty()); Ok(()) }
    ),
    contract!("core/file/keyed_batch.rs::file::keyed_batch::KeyedBatch < T >::fn:sort@a1c7953f5108c770",
        valid { let (_d, path) = keyed_fixture()?; let mut file = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 3, bytes: vec![3; 2] })?; batch.remove(&3)?; batch.push(&KeyedValue { id: 1, bytes: vec![1; 2] })?; batch.sort(); batch.sort(); assert_eq!(batch.len(), 3); file.put_keyed_batch(&mut batch)?; assert!(!file.get_keyed::<KeyedValue>(&3, &mut keyed_out())?); assert!(file.get_keyed::<KeyedValue>(&1, &mut keyed_out())?); Ok(()) },
        invalid { let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::new(), Vec::new())?; batch.sort(); assert!(batch.is_empty()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:keyed_storage_methods@67e66f5af2034aaa", generated "put_keyed_value",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?; writer.put_keyed_value(&KeyedValue { id: 5, bytes: vec![5] })?; assert!(writer.remove_keyed_value(&1)?); let mut out = keyed_out(); assert!(writer.get_keyed_value(&5, &mut out)?); assert_eq!(out.bytes, vec![5]); let mut buf = [0u8; 7]; let mut tail = Vec::new(); let len = writer.read_keyed_value_value_parts(&3, 0, &mut buf, &mut |part| { tail.extend_from_slice(part.bytes); Ok(true) })?; assert_eq!(len, Some(tail.len() as u64)); assert!(tail.ends_with(&[3u8; 30])); let mut batch = varlit::KeyedBatch::<KeyedValue>::new(KeyedStore::spec(), Vec::with_capacity(4096), Vec::with_capacity(4))?; batch.push(&KeyedValue { id: 6, bytes: vec![6] })?; let report = writer.replace_keyed_value_range(4..7, &mut batch)?; assert_eq!((report.stored, report.replaced, report.removed), (1, 0, 1)); assert!(!writer.get_keyed_value(&5, &mut out)?); writer.sync()?; let reader = KeyedStore::open_reader(&path)?; assert_eq!(reader.read_keyed_value_value_parts(&3, 0, &mut buf, &mut |_| Ok(false))?, len); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::open_writer(&path)?; writer.put_keyed_value(&KeyedValue { id: 6, bytes: vec![] })?; let mut out = keyed_out(); assert!(!writer.get_keyed_value(&5, &mut out)?); assert!(!writer.remove_keyed_value(&5)?); Ok(()) }
    ),
    contract!("macros/modules/format_parse.rs::format_parse::generator:parse_keyed_storage@d78200a9b61f828e", generated "spec",
        valid { let declared = KeyedStore::spec().keyed_storage(); assert_eq!(declared.map(|storage| storage.free_space_percent()), Some(2)); assert_eq!(declared.map(|storage| storage.change_budget()), Some(64 << 20)); let tuned = TunedRing::spec(); assert_eq!(tuned.keyed_storage(), Some(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(3).with_change_budget(4 << 20))); assert_eq!(tuned.ring_growth_percent(), 30); let dir = private_tempdir::private_tempdir()?; let mut writer = TunedRing::create_writer(dir.path().join("tuned"))?; writer.put_tuned_value(&TunedValue { id: 1, bytes: vec![1] })?; writer.sync()?; Ok(()) },
        invalid { assert!(ProbeFormat::spec().keyed_storage().is_none()); assert!(ProbeFormat::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(9)).validate().is_err()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:high_cardinality_api_tokens@1ec28ccfe0560ed5", generated "push_stream_entry",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("generated.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let info = w.push_stream_entry(&StreamEntry { id: 7, value: 70 })?; w.sync()?; drop(w); assert!(info.payload_len > 0); let reader = IntoStream::open_stream_reader(&path, varlit::StreamOptions::default())?.into_inner(); let mut blocks = reader.blocks::<StreamEntry>()?; let mut out = <StreamEntry as varlit::VarlitEmpty>::empty(); assert!(blocks.next_into(&mut out)?); assert_eq!(out, StreamEntry { id: 7, value: 70 }); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("generated.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let info = w.push_stream_entry(&StreamEntry { id: 7, value: 70 })?; w.sync()?; drop(w); let reader = IntoStream::open_stream_reader(&path, varlit::StreamOptions::default())?.into_inner(); flip_byte(&path, info.payload_offset)?; let mut blocks = reader.blocks::<StreamEntry>()?; let mut out = <StreamEntry as varlit::VarlitEmpty>::empty(); assert!(matches!(blocks.next_into(&mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_field_struct_tokens@8d1832ca5406c497", generated "__varlit_layout_values",
        valid { let fields = OwnershipHeaderHeaderLayoutFields { kind: 42 }.__varlit_layout_values()?; assert_eq!(fields.len(), 1); assert_eq!(fields[0].value.to_u16("kind")?, 42); Ok(()) },
        invalid { let fields = OwnershipHeaderHeaderLayoutFields { kind: 42 }; let result = refusing_allocations(|| fields.__varlit_layout_values()); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); assert_eq!(fields.kind, 42); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_field_to_value_tokens@5525b6594eca5be7", generated "__varlit_layout_values",
        valid { let fields = OwnershipHeaderHeaderLayoutFields { kind: 42 }.__varlit_layout_values()?; assert_eq!(fields.len(), 1); assert_eq!(fields[0].value.to_u16("kind")?, 42); Ok(()) },
        invalid { let fields = OwnershipHeaderHeaderLayoutFields { kind: 42 }; let result = refusing_allocations(|| fields.__varlit_layout_values()); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); assert_eq!(fields.kind, 42); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_header_typed_tokens@36dba57ab64007f8", generated "create_layout_writer_with_typed_header",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("header"); let mut writer = OwnershipHeader::create_layout_writer_with_typed_header(&path, OwnershipHeaderHeaderLayoutFields { kind: 42 })?; writer.flush()?; assert_eq!(&std::fs::read(path)?[..6], b"OWHD\x2a\x00"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("header"); let result = refusing_allocations(|| OwnershipHeader::create_layout_writer_with_typed_header(&path, OwnershipHeaderHeaderLayoutFields { kind: 42 })); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); assert!(!path.exists()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_writer_segment_method_tokens@bdc6f788e6ec2649", generated "write_data",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("segment"); let mut writer = OwnershipHeader::create_layout_writer_with_typed_header(&path, OwnershipHeaderHeaderLayoutFields { kind: 42 })?; let info = writer.write_data(OwnershipHeaderDataLayoutWrite { fields: OwnershipHeaderDataLayoutFields { kind: 7 }, footer_fields: OwnershipHeaderDataLayoutFooterFields, metadata: b"", raw: b"data" })?; assert_eq!(info.kind()?, 7); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("segment"); let mut writer = OwnershipHeader::create_layout_writer_with_typed_header(&path, OwnershipHeaderHeaderLayoutFields { kind: 42 })?; writer.flush()?; let before = std::fs::read(&path)?; let result = refusing_allocations(|| writer.write_data(OwnershipHeaderDataLayoutWrite { fields: OwnershipHeaderDataLayoutFields { kind: 7 }, footer_fields: OwnershipHeaderDataLayoutFooterFields, metadata: b"", raw: b"data" })); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); writer.flush()?; assert_eq!(std::fs::read(path)?, before); Ok(()) }
    ),
    contract!("core/fallible.rs::fallible::TryClone::fn:try_clone@4c103a12486804c7",
        valid {
            use varlit::TryClone;
            let value = vec![Some(String::from("fallible"))];
            assert_eq!(value.try_clone()?, value);
            assert_eq!(u64::try_clone_slice(&[1, 2, 3])?, [1, 2, 3]);
            Ok(())
        },
        invalid {
            use varlit::TryClone;
            struct Refuses;
            impl TryClone for Refuses {
                fn try_clone(&self) -> varlit::Result<Self> {
                    Err(varlit::Error::AllocationFailed { resource: "contract clone", requested: 1 })
                }
            }
            assert!(matches!(vec![Refuses].try_clone(), Err(varlit::Error::AllocationFailed { .. })));
            assert!(Refuses::try_clone_slice(&[Refuses]).is_err());
            Ok(())
        }
    ),
    contract!("core/fallible.rs::fallible::TryClone::fn:try_clone_slice@d5101c54b8f22ed5",
        valid {
            use varlit::TryClone;
            let value = vec![Some(String::from("fallible"))];
            assert_eq!(value.try_clone()?, value);
            assert_eq!(u64::try_clone_slice(&[1, 2, 3])?, [1, 2, 3]);
            Ok(())
        },
        invalid {
            use varlit::TryClone;
            struct Refuses;
            impl TryClone for Refuses {
                fn try_clone(&self) -> varlit::Result<Self> {
                    Err(varlit::Error::AllocationFailed { resource: "contract clone", requested: 1 })
                }
            }
            assert!(matches!(vec![Refuses].try_clone(), Err(varlit::Error::AllocationFailed { .. })));
            assert!(Refuses::try_clone_slice(&[Refuses]).is_err());
            Ok(())
        }
    ),
    contract!("core/fallible.rs::fallible::macro:copy_clone@98ecf16d6ba68408", generated "try_clone_slice",
        valid {
            use varlit::TryClone;
            let value = vec![Some(String::from("fallible"))];
            assert_eq!(value.try_clone()?, value);
            assert_eq!(u64::try_clone_slice(&[1, 2, 3])?, [1, 2, 3]);
            Ok(())
        },
        invalid {
            use varlit::TryClone;
            struct Refuses;
            impl TryClone for Refuses {
                fn try_clone(&self) -> varlit::Result<Self> {
                    Err(varlit::Error::AllocationFailed { resource: "contract clone", requested: 1 })
                }
            }
            assert!(matches!(vec![Refuses].try_clone(), Err(varlit::Error::AllocationFailed { .. })));
            assert!(Refuses::try_clone_slice(&[Refuses]).is_err());
            Ok(())
        }
    ),
    contract!("core/fallible.rs::fallible::macro:copy_clone@e451f0eff70d84c4", generated "try_clone_slice",
        valid {
            use varlit::TryClone;
            let value = vec![Some(String::from("fallible"))];
            assert_eq!(value.try_clone()?, value);
            assert_eq!(u64::try_clone_slice(&[1, 2, 3])?, [1, 2, 3]);
            Ok(())
        },
        invalid {
            use varlit::TryClone;
            struct Refuses;
            impl TryClone for Refuses {
                fn try_clone(&self) -> varlit::Result<Self> {
                    Err(varlit::Error::AllocationFailed { resource: "contract clone", requested: 1 })
                }
            }
            assert!(matches!(vec![Refuses].try_clone(), Err(varlit::Error::AllocationFailed { .. })));
            assert!(Refuses::try_clone_slice(&[Refuses]).is_err());
            Ok(())
        }
    ),
    contract!("core/fallible.rs::fallible::trait:TryClone@cbf29ce484222325",
        valid {
            use varlit::TryClone;
            let value = vec![Some(String::from("fallible"))];
            assert_eq!(value.try_clone()?, value);
            assert_eq!(u64::try_clone_slice(&[1, 2, 3])?, [1, 2, 3]);
            Ok(())
        },
        invalid {
            use varlit::TryClone;
            struct Refuses;
            impl TryClone for Refuses {
                fn try_clone(&self) -> varlit::Result<Self> {
                    Err(varlit::Error::AllocationFailed { resource: "contract clone", requested: 1 })
                }
            }
            assert!(matches!(vec![Refuses].try_clone(), Err(varlit::Error::AllocationFailed { .. })));
            assert!(Refuses::try_clone_slice(&[Refuses]).is_err());
            Ok(())
        }
    ),
    contract!("core/lib.rs::::export:TryClone@4aefc82d5057d594",
        valid {
            use varlit::TryClone;
            let value = vec![Some(String::from("fallible"))];
            assert_eq!(value.try_clone()?, value);
            assert_eq!(u64::try_clone_slice(&[1, 2, 3])?, [1, 2, 3]);
            Ok(())
        },
        invalid {
            use varlit::TryClone;
            struct Refuses;
            impl TryClone for Refuses {
                fn try_clone(&self) -> varlit::Result<Self> {
                    Err(varlit::Error::AllocationFailed { resource: "contract clone", requested: 1 })
                }
            }
            assert!(matches!(vec![Refuses].try_clone(), Err(varlit::Error::AllocationFailed { .. })));
            assert!(Refuses::try_clone_slice(&[Refuses]).is_err());
            Ok(())
        }
    ),
    contract!("core/fallible.rs::fallible::fn:try_box_uninit@7c6aee6d6de73bc3",
        valid { let value = Box::write(varlit::__private::try_box_uninit::<u64>()?, 7); assert_eq!(*value, 7); Ok(()) },
        invalid { let result = refusing_allocations(|| varlit::__private::try_box_uninit::<u64>().map(drop)); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:try_box_uninit@64ac39f0c2534352",
        valid { let value = Box::write(varlit::__private::try_box_uninit::<u64>()?, 7); assert_eq!(*value, 7); Ok(()) },
        invalid { let result = refusing_allocations(|| varlit::__private::try_box_uninit::<u64>().map(drop)); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); Ok(()) }
    ),
    contract!("core/fallible.rs::fallible::fn:try_box_with@ddecaa8ec6cd266b",
        valid { let value = varlit::__private::try_box_with(|| Ok(7u64))?; assert_eq!(*value, 7); Ok(()) },
        invalid { let invoked = std::cell::Cell::new(false); let result = refusing_allocations(|| varlit::__private::try_box_with(|| { invoked.set(true); Ok(7u64) })); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); assert!(!invoked.get()); assert!(matches!(varlit::__private::try_box_with::<u64>(|| Err(varlit::Error::InvalidMatrixLayout)), Err(varlit::Error::InvalidMatrixLayout))); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:try_box_with@fc4bc6923acf7767",
        valid { let value = varlit::__private::try_box_with(|| Ok(7u64))?; assert_eq!(*value, 7); Ok(()) },
        invalid { let invoked = std::cell::Cell::new(false); let result = refusing_allocations(|| varlit::__private::try_box_with(|| { invoked.set(true); Ok(7u64) })); assert!(matches!(result, Err(varlit::Error::AllocationFailed { .. }))); assert!(!invoked.get()); assert!(matches!(varlit::__private::try_box_with::<u64>(|| Err(varlit::Error::InvalidMatrixLayout)), Err(varlit::Error::InvalidMatrixLayout))); Ok(()) }
    ),
    contract!("core/fallible.rs::fallible::fn:try_box@36a82d3283743b0b",
        valid { let value = varlit::__private::try_box(7u64)?; assert_eq!(*value, 7); Ok(()) },
        invalid {
            let result = refusing_allocations(|| varlit::__private::try_box(7u64));
            assert!(matches!(result, Err(varlit::Error::AllocationFailed { resource: "boxed value", requested: 8 })));
            Ok(())
        }
    ),
    contract!("core/lib.rs::__private::export:try_box@6b1c40c85e6695fa",
        valid { let value = varlit::__private::try_box(7u64)?; assert_eq!(*value, 7); Ok(()) },
        invalid {
            let result = refusing_allocations(|| varlit::__private::try_box(7u64));
            assert!(matches!(result, Err(varlit::Error::AllocationFailed { resource: "boxed value", requested: 8 })));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::AllocationFailureContext::variant:Appended@3e545469e68cc7aa",
        valid {
            let context = varlit::AllocationFailureContext::Appended { sequence: 7 };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::Appended { sequence: 7 };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::AllocationFailureContext::variant:Committed@45da4a7a68fd6d31",
        valid {
            let context = varlit::AllocationFailureContext::Committed { sequence: 7 };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::Committed { sequence: 7 };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::AllocationFailureContext::variant:ParentSyncPending@1ca51b4e9b780955",
        valid {
            let context = varlit::AllocationFailureContext::ParentSyncPending;
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::ParentSyncPending;
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::AllocationFailureContext::variant:PublishedRebind@cdc4933fe9a8855f",
        valid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::AllocationFailureContext::variant:ReusePublicationUncertain@9d4ea81e875b4593",
        valid {
            let context = varlit::AllocationFailureContext::ReusePublicationUncertain { generation: 7 };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::ReusePublicationUncertain { generation: 7 };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::AllocationFailureContext::variant:ReusePublished@8674705202a61abc",
        valid {
            let context = varlit::AllocationFailureContext::ReusePublished { generation: 7 };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::ReusePublished { generation: 7 };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::Error::variant:ErrorContextAllocationFailed@23755b55305b9bb1",
        valid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::enum:AllocationFailureContext@cbf29ce484222325",
        valid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/lib.rs::::export:AllocationFailureContext@4ccf3b018025dd40",
        valid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = varlit::Error::ErrorContextAllocationFailed { context: context.clone() };
            assert!(matches!(error, varlit::Error::ErrorContextAllocationFailed { context: actual } if actual == context));
            Ok(())
        },
        invalid {
            let context = varlit::AllocationFailureContext::PublishedRebind { sequence: 7, parent_sync_pending: true };
            let error = refusing_allocations(|| varlit::__private::try_box(context)).unwrap_err();
            assert!(matches!(error, varlit::Error::AllocationFailed { .. }));
            assert!(!matches!(error, varlit::Error::ErrorContextAllocationFailed { .. }));
            Ok(())
        }
    ),
    contract!("core/chunks.rs::chunks::ChunkedBytes::fn:decoded_len@b0b7b3a38476cd40",
        valid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            assert_eq!(chunks.decoded_len(), 33);
            Ok(())
        },
        invalid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            let mut bytes = chunks.into_encoded(); bytes[40] ^= 1;
            let damaged = varlit::ChunkedBytes::from_encoded(bytes)?;
            assert_eq!(damaged.decoded_len(), 33); // declaration is not authentication
            assert!(damaged.decode_to_vec_limited(33).is_err());
            Ok(())
        }
    ),
    contract!("core/chunks.rs::chunks::ChunkedBytes::fn:stream_range@6061cb400976e6d8",
        valid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            assert!(chunks.decode_to_vec_limited(8).is_err());
            let mut count = 0;
            chunks.stream_range(7..24, &mut [0; 3], 1024, |at, bytes| {
                assert_eq!(at, 7 + count); assert!(bytes.iter().all(|&b| b == 3));
                count += bytes.len() as u64; Ok(())
            })?;
            assert_eq!(count, 17);
            Ok(())
        },
        invalid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            let mut bytes = chunks.into_encoded(); bytes[40] ^= 1;
            let damaged = varlit::ChunkedBytes::from_encoded(bytes)?;
            assert!(matches!(damaged.stream_range(0..1, &mut [0; 3], 1024, |_, _| Ok(())), Err(varlit::Error::ChunkChecksumMismatch { .. })));
            Ok(())
        }
    ),
    contract!("core/chunks.rs::chunks::ChunkedBytes::fn:decode_into@3762cc05f5b25692",
        valid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            let mut out = Vec::new();
            assert_eq!(chunks.decode_into(&mut out, 33)?, 33);
            assert_eq!(out, [3; 33]);
            Ok(())
        },
        invalid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            let mut out = Vec::new();
            assert!(matches!(chunks.decode_into(&mut out, 32), Err(varlit::Error::DecompressedLengthLimitExceeded { .. })));
            let mut bytes = chunks.into_encoded(); bytes[56] ^= 1; // second chunk's CRC
            let damaged = varlit::ChunkedBytes::from_encoded(bytes)?;
            assert!(matches!(damaged.decode_into(&mut out, 33), Err(varlit::Error::ChunkChecksumMismatch { chunk_index: 1, .. })));
            assert_eq!(out, [3; 16]); // only the verified first chunk
            Ok(())
        }
    ),
    contract!("core/error.rs::error::Error::variant:BufferTooSmall@fd4e892a42401b1a",
        valid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            let result = chunks.stream_range(0..1, &mut [0; 1], 1024, |_, _| Ok(()));
            assert!(!matches!(result, Err(varlit::Error::BufferTooSmall { .. })));
            result?; Ok(())
        },
        invalid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            assert!(matches!(chunks.stream_range(0..1, &mut [], 1024, |_, _| panic!("delivery before buffer refusal")), Err(varlit::Error::BufferTooSmall { required: 1, provided: 0, .. })));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::Error::variant:InvalidChunkedRange@ae2ff6d176b1722e",
        valid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            let result = chunks.stream_range(33..33, &mut [], 0, |_, _| panic!("empty delivery"));
            assert!(!matches!(result, Err(varlit::Error::InvalidChunkedRange { .. })));
            result?; Ok(())
        },
        invalid {
            let chunks = varlit::ChunkedBytes::from_zstd_chunks(&[3; 33], 16, varlit::CompressionLevel::Fast)?;
            assert!(matches!(chunks.stream_range(33..34, &mut [0; 1], 1024, |_, _| panic!("out of bounds delivery")), Err(varlit::Error::InvalidChunkedRange { start: 33, end: 34, len: 33 })));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:open_lazy_or_scan@b67fa4b69671d7fd",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitFile::open_lazy_or_scan(spec, &path);
            assert!(result?.block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitFile::open_lazy_or_scan(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:open_lazy_or_scan_with_report@86dfac747b0f39f9",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitFile::open_lazy_or_scan_with_report(spec, &path);
            let (file, route) = result?; assert_eq!(route, varlit::LazyOpenSource::FullScan); assert!(file.block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitFile::open_lazy_or_scan_with_report(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:open_readonly_lazy_or_scan@a6d84ace33390fb0",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitFile::open_readonly_lazy_or_scan(spec, &path);
            assert!(result?.block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitFile::open_readonly_lazy_or_scan(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:open_readonly_lazy_or_scan_with_report@0197d791d06f9d16",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, &path);
            let (file, route) = result?; assert_eq!(route, varlit::LazyOpenSource::FullScan); assert!(file.block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:open_readonly_scan@d4e1e84b92bcf335",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitFile::open_readonly_scan(spec, &path);
            assert!(result?.block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitFile::open_readonly_scan(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:open_scan@be289bb319408808",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitFile::open_scan(spec, &path);
            assert!(result?.block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitFile::open_scan(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:open_lazy_or_scan@b67fa4b69671d7fd",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitWriter::open_lazy_or_scan(spec, &path);
            assert!(result?.into_inner().block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitWriter::open_lazy_or_scan(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:open_lazy_or_scan_with_report@86dfac747b0f39f9",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitWriter::open_lazy_or_scan_with_report(spec, &path);
            let (file, route) = result?; assert_eq!(route, varlit::LazyOpenSource::FullScan); assert!(file.into_inner().block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitWriter::open_lazy_or_scan_with_report(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:open_scan@be289bb319408808",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            let result = varlit::VarlitWriter::open_scan(spec, &path);
            assert!(result?.into_inner().block_tail_offset(1).is_some());
            Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitWriter::open_scan(spec, path.with_extension("missing")),
                Err(varlit::Error::Io(ref error)) if error.kind() == std::io::ErrorKind::NotFound));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::Error::variant:LazyOpenMetadataUnavailable@540105b595b44cdf",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(true)?;
            let result = varlit::VarlitFile::open_readonly_lazy(spec, &path);
            assert!(!matches!(result, Err(varlit::Error::LazyOpenMetadataUnavailable { .. })));
            result?; Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(false)?;
            assert!(matches!(varlit::VarlitFile::open_readonly_lazy(spec, &path),
                Err(varlit::Error::LazyOpenMetadataUnavailable { metadata: varlit::LazyOpenSource::Digest })));
            Ok(())
        }
    ),
    contract!("core/error.rs::error::Error::variant:LazyOpenVerificationRequiresScan@17c2504a486e68d9",
        valid {
            let (_directory, path, spec) = lazy_open_fixture(true)?;
            let result = varlit::VarlitFile::open_readonly_lazy(spec, &path);
            assert!(!matches!(result, Err(varlit::Error::LazyOpenVerificationRequiresScan)));
            result?; Ok(())
        },
        invalid {
            let (_directory, path, spec) = lazy_open_fixture(true)?;
            let spec = spec.with_read_limits(spec.read_limits().with_integrity_verification(varlit::IntegrityVerification::AtOpen));
            assert!(matches!(varlit::VarlitFile::open_readonly_lazy(spec, &path),
                Err(varlit::Error::LazyOpenVerificationRequiresScan)));
            Ok(())
        }
    ),
    // Decoding into caller-owned values: codec surface.
    contract!("core/codec.rs::codec::Decoder < 'a >::fn:decode_value_into@78a2e7760734eeca",
        valid { let bytes=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut out=vec![1u64;9]; let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); d.decode_value_into(&mut out)?; assert_eq!(out,[7,8]); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut out=Vec::<u64>::new(); let mut d=varlit::Decoder::new_limited(&bytes,varlit::Endian::Little,15); assert!(matches!(d.decode_value_into(&mut out),Err(varlit::Error::LimitExceeded { .. }))); let mut d=varlit::Decoder::new_limited(&[],varlit::Endian::Little,8); let mut replaced=ReplacingCodec; assert!(d.decode_value_into(&mut replaced).is_err()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::Decoder < 'a >::fn:decode_nested_into@9f6b3fafbe037f0b",
        valid { let inner=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut d=varlit::Decoder::new(&[],varlit::Endian::Little); let mut out=vec![1u64;9]; d.decode_nested_into(&inner,&mut out)?; assert_eq!(out,[7,8]); Ok(()) },
        invalid { let inner=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut d=varlit::Decoder::new_limited(&[],varlit::Endian::Little,15); let mut out=Vec::<u64>::new(); assert!(matches!(d.decode_nested_into(&inner,&mut out),Err(varlit::Error::LimitExceeded { .. }))); let mut d=varlit::Decoder::new(&[],varlit::Endian::Little); let mut long=inner.clone(); long.push(0); assert!(matches!(d.decode_nested_into(&long,&mut out),Err(varlit::Error::TrailingBytes { .. }))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::Decoder < 'a >::fn:decode_from_slice_limited_into@8d35b58fb7948b6c",
        valid { let bytes=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut out=vec![1u64;9]; varlit::Decoder::decode_from_slice_limited_into(&bytes,varlit::Endian::Little,16,&mut out)?; assert_eq!(out,[7,8]); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut out=Vec::<u64>::new(); assert!(matches!(varlit::Decoder::decode_from_slice_limited_into(&bytes,varlit::Endian::Little,15,&mut out),Err(varlit::Error::LimitExceeded { limit: 15, .. }))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::Decoder < 'a >::fn:decode_from_slice_accounted_into@b6f649a71a9ca0cb",
        valid { let bytes=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut remaining=1024; let mut out=vec![1u64;9]; varlit::Decoder::decode_from_slice_accounted_into(&bytes,varlit::Endian::Little,&mut remaining,&mut out)?; assert_eq!(out,[7,8]); assert_eq!(remaining,1024-16); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&vec![7u64,8],varlit::Endian::Little)?; let mut remaining=15; let mut out=Vec::<u64>::new(); assert!(matches!(varlit::Decoder::decode_from_slice_accounted_into(&bytes,varlit::Endian::Little,&mut remaining,&mut out),Err(varlit::Error::LimitExceeded { .. }))); assert!(remaining<=15); Ok(()) }
    ),
    contract!("core/codec.rs::codec::VarlitDecode::fn:decode_varlit_into@683fe642c844d98f",
        valid { let bytes=varlit::encode_to_vec(&String::from("abc"),varlit::Endian::Little)?; let mut out=String::from("a stale longer value"); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); <String as varlit::VarlitDecode>::decode_varlit_into(&mut out,&mut d)?; assert_eq!(out,"abc"); assert_eq!(d.remaining(),0); Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&String::from("abc"),varlit::Endian::Little)?; *bytes.last_mut().unwrap()=0xff; let mut out=String::new(); let mut d=varlit::Decoder::new(&bytes,varlit::Endian::Little); assert!(matches!(<String as varlit::VarlitDecode>::decode_varlit_into(&mut out,&mut d),Err(varlit::Error::InvalidUtf8))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::VarlitEmpty::fn:empty@f2d70a92c0ed97d0",
        valid { let mut out=<Probe as varlit::VarlitEmpty>::empty(); assert_eq!(out,Probe{value:0}); varlit::decode_from_slice_into(&varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?,varlit::Endian::Little,&mut out)?; assert_eq!(out,Probe{value:7}); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?; let mut out=<Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(varlit::decode_from_slice_into(&bytes[..bytes.len()-1],varlit::Endian::Little,&mut out),Err(varlit::Error::UnexpectedEof))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::trait:VarlitEmpty@cbf29ce484222325",
        valid { let mut out=<Probe as varlit::VarlitEmpty>::empty(); assert_eq!(out,Probe{value:0}); varlit::decode_from_slice_into(&varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?,varlit::Endian::Little,&mut out)?; assert_eq!(out,Probe{value:7}); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?; let mut out=<Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(varlit::decode_from_slice_into(&bytes[..bytes.len()-1],varlit::Endian::Little,&mut out),Err(varlit::Error::UnexpectedEof))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:VarlitEmpty@4b57d884a6fd10de",
        valid { let mut out=<Probe as varlit::VarlitEmpty>::empty(); assert_eq!(out,Probe{value:0}); varlit::decode_from_slice_into(&varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?,varlit::Endian::Little,&mut out)?; assert_eq!(out,Probe{value:7}); Ok(()) },
        invalid { let bytes=varlit::encode_to_vec(&Probe{value:7},varlit::Endian::Little)?; let mut out=<Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(varlit::decode_from_slice_into(&bytes[..bytes.len()-1],varlit::Endian::Little,&mut out),Err(varlit::Error::UnexpectedEof))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:byteorder_codec@a84a9639deb83691", generated "decode_from_slice_into",
        valid { #[cfg(feature = "zero-copy")] { let value = varlit::zerocopy::byteorder::U32::<varlit::zerocopy::byteorder::LittleEndian>::new(0x0102_0304); let bytes = varlit::encode_to_vec(&value, varlit::Endian::Little)?; assert_eq!(bytes, 0x0102_0304u32.to_le_bytes()); assert_eq!(bytes, varlit::encode_to_vec(&0x0102_0304u32, varlit::Endian::Little)?); let mut out = <varlit::zerocopy::byteorder::U32<varlit::zerocopy::byteorder::LittleEndian> as varlit::VarlitEmpty>::empty(); varlit::decode_from_slice_into(&bytes, varlit::Endian::Little, &mut out)?; assert_eq!(out.get(), 0x0102_0304); assert_eq!(<varlit::zerocopy::byteorder::U32<varlit::zerocopy::byteorder::BigEndian> as varlit::VarlitEncode>::WIRE_TYPE, <u32 as varlit::VarlitEncode>::WIRE_TYPE); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let mut out = <varlit::zerocopy::byteorder::U32<varlit::zerocopy::byteorder::LittleEndian> as varlit::VarlitEmpty>::empty(); assert!(matches!(varlit::decode_from_slice_into(&[1u8, 2, 3], varlit::Endian::Little, &mut out), Err(varlit::Error::UnexpectedEof))); assert_eq!(out.get(), 0); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:byteorder_codec@a9ebff0f453bfc90", generated "decode_from_slice_into",
        valid { #[cfg(feature = "zero-copy")] { let value = varlit::zerocopy::byteorder::F64::<varlit::zerocopy::byteorder::BigEndian>::new(2.5); let bytes = varlit::encode_to_vec(&value, varlit::Endian::Big)?; assert_eq!(bytes, 2.5f64.to_be_bytes()); let mut out = <varlit::zerocopy::byteorder::F64<varlit::zerocopy::byteorder::BigEndian> as varlit::VarlitEmpty>::empty(); varlit::decode_from_slice_into(&bytes, varlit::Endian::Big, &mut out)?; assert_eq!(out.get(), 2.5); let mut signed = <varlit::zerocopy::byteorder::I16<varlit::zerocopy::byteorder::LittleEndian> as varlit::VarlitEmpty>::empty(); varlit::decode_from_slice_into(&(-2i16).to_le_bytes(), varlit::Endian::Little, &mut signed)?; assert_eq!(signed.get(), -2); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "zero-copy")] { let mut out = <varlit::zerocopy::byteorder::F64<varlit::zerocopy::byteorder::BigEndian> as varlit::VarlitEmpty>::empty(); assert!(varlit::decode_from_slice_into(&[0u8; 9], varlit::Endian::Big, &mut out).is_err()); assert!(varlit::decode_from_slice_into(&[0u8; 7], varlit::Endian::Big, &mut out).is_err()); } #[cfg(not(feature = "zero-copy"))] assert!(true); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:empty_zero@c53b949f57373b8b", generated "empty",
        valid { assert_eq!(<u64 as varlit::VarlitEmpty>::empty(),0); assert_eq!(<String as varlit::VarlitEmpty>::empty(),""); assert!(!<bool as varlit::VarlitEmpty>::empty()); let mut out=<u64 as varlit::VarlitEmpty>::empty(); varlit::decode_from_slice_into(&7u64.to_le_bytes(),varlit::Endian::Little,&mut out)?; assert_eq!(out,7); Ok(()) },
        invalid { let mut out=<bool as varlit::VarlitEmpty>::empty(); assert!(varlit::decode_from_slice_into(&[2u8],varlit::Endian::Little,&mut out).is_err()); let mut out=<u64 as varlit::VarlitEmpty>::empty(); assert!(matches!(varlit::decode_from_slice_into(&[7u8;7],varlit::Endian::Little,&mut out),Err(varlit::Error::UnexpectedEof))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::macro:empty_zero@c9d1905d6a340899", generated "empty",
        valid { assert_eq!(<i32 as varlit::VarlitEmpty>::empty(),0); assert_eq!(<f64 as varlit::VarlitEmpty>::empty(),0.0); assert_eq!(<() as varlit::VarlitEmpty>::empty(),()); let mut out=<String as varlit::VarlitEmpty>::empty(); varlit::decode_from_slice_into(&varlit::encode_to_vec(&String::from("x"),varlit::Endian::Little)?,varlit::Endian::Little,&mut out)?; assert_eq!(out,"x"); Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&String::from("x"),varlit::Endian::Little)?; *bytes.last_mut().unwrap()=0xff; let mut out=<String as varlit::VarlitEmpty>::empty(); assert!(matches!(varlit::decode_from_slice_into(&bytes,varlit::Endian::Little,&mut out),Err(varlit::Error::InvalidUtf8))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::VarlitEncode::fn:__varlit_encode_slice@af18c0ae6b18a6cb",
        valid { let mut e=varlit::Encoder::new(varlit::Endian::Little); <u16 as varlit::VarlitEncode>::__varlit_encode_slice(&[1,0x0203],&mut e)?; assert_eq!(e.into_inner(),[1,0,3,2]); let mut e=varlit::Encoder::new(varlit::Endian::Big); <u16 as varlit::VarlitEncode>::__varlit_encode_slice(&[1,0x0203],&mut e)?; assert_eq!(e.into_inner(),[0,1,2,3]); Ok(()) },
        invalid { let mut e=varlit::Encoder::new(varlit::Endian::Little); assert!(matches!(<RefusingEncode as varlit::VarlitEncode>::__varlit_encode_slice(&[RefusingEncode],&mut e),Err(varlit::Error::InvalidCanonicalEncoding(_)))); assert!(e.into_inner().is_empty()); Ok(()) }
    ),
    contract!("core/codec.rs::codec::fn:decode_from_slice_into@82f903a674bd08be",
        valid { let value=vec![String::from("a"),String::from("bc")]; let bytes=varlit::encode_to_vec(&value,varlit::Endian::Big)?; let mut out=vec![String::from("stale");4]; varlit::decode_from_slice_into(&bytes,varlit::Endian::Big,&mut out)?; assert_eq!(out,value); Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&String::from("abc"),varlit::Endian::Little)?; bytes.push(0); let mut out=String::new(); assert!(matches!(varlit::decode_from_slice_into(&bytes,varlit::Endian::Little,&mut out),Err(varlit::Error::TrailingBytes { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:decode_from_slice_into@cf2a7f5c7baac916",
        valid { let value=vec![String::from("a"),String::from("bc")]; let bytes=varlit::encode_to_vec(&value,varlit::Endian::Big)?; let mut out=vec![String::from("stale");4]; varlit::decode_from_slice_into(&bytes,varlit::Endian::Big,&mut out)?; assert_eq!(out,value); Ok(()) },
        invalid { let mut bytes=varlit::encode_to_vec(&String::from("abc"),varlit::Endian::Little)?; bytes.push(0); let mut out=String::new(); assert!(matches!(varlit::decode_from_slice_into(&bytes,varlit::Endian::Little,&mut out),Err(varlit::Error::TrailingBytes { .. }))); Ok(()) }
    ),
    contract!("core/codec.rs::codec::fn:encode_field_in_place@47e59c96bef055a0",
        valid { let value=vec![1u16,2]; let mut staged=varlit::Encoder::new(varlit::Endian::Little); let payload=staged.encode_nested_to_vec(&value)?; varlit::__core::write_field(&mut staged,3,<Vec<u16> as varlit::VarlitEncode>::WIRE_TYPE,&payload)?; let mut direct=varlit::Encoder::new(varlit::Endian::Little); varlit::__private::encode_field_in_place(&mut direct,3,&value)?; assert_eq!(direct.into_inner(),staged.into_inner()); Ok(()) },
        invalid { let mut e=varlit::Encoder::new(varlit::Endian::Little); assert!(matches!(varlit::__private::encode_field_in_place(&mut e,0,&7u64),Err(varlit::Error::InvalidCanonicalEncoding(_)))); assert!(e.into_inner().is_empty()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:encode_field_in_place@a56502a69550b5c1",
        valid { let value=vec![1u16,2]; let mut staged=varlit::Encoder::new(varlit::Endian::Little); let payload=staged.encode_nested_to_vec(&value)?; varlit::__core::write_field(&mut staged,3,<Vec<u16> as varlit::VarlitEncode>::WIRE_TYPE,&payload)?; let mut direct=varlit::Encoder::new(varlit::Endian::Little); varlit::__private::encode_field_in_place(&mut direct,3,&value)?; assert_eq!(direct.into_inner(),staged.into_inner()); Ok(()) },
        invalid { let mut e=varlit::Encoder::new(varlit::Endian::Little); assert!(matches!(varlit::__private::encode_field_in_place(&mut e,0,&7u64),Err(varlit::Error::InvalidCanonicalEncoding(_)))); assert!(e.into_inner().is_empty()); Ok(()) }
    ),
    // Decoding into caller-owned values: collections and streams.
    contract!("core/collections.rs::collections::BlockVec < T >::fn:get@c84dea65ea52461c",
        valid { let (_directory, reader, _offset) = probe(false)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(blocks.get(0, &mut out)?); assert_eq!(out, Probe { value: 19 }); assert!(!blocks.get(1, &mut out)?); assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(true)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(blocks.get(0, &mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/collections.rs::collections::BlockVec < T >::fn:get_into@ff6c17469d86c610",
        valid { let (_directory, reader, _offset) = probe(false)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let (mut payload, mut out) = (Vec::new(), <Probe as varlit::VarlitEmpty>::empty()); assert!(blocks.get_into(0, &mut payload, &mut out)?); assert_eq!(out, Probe { value: 19 }); assert!(!blocks.get_into(1, &mut payload, &mut out)?); assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(true)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let (mut payload, mut out) = (Vec::new(), <Probe as varlit::VarlitEmpty>::empty()); assert!(matches!(blocks.get_into(0, &mut payload, &mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/collections.rs::collections::BlockVec < T >::fn:cursor@36d86d7d49fea490",
        valid { let (_directory, reader, _offset) = probe(false)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(cursor.next_into(&mut out)?); assert_eq!(out, Probe { value: 19 }); assert!(!cursor.next_into(&mut out)?); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(true)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(cursor.next_into(&mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/collections.rs::collections::BlockCursor < '_ , T >::fn:next_into@3543e49de9ffc7d2",
        valid { let (_directory, reader, _offset) = probe(false)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(cursor.next_into(&mut out)?); assert_eq!(out, Probe { value: 19 }); assert!(!cursor.next_into(&mut out)?); assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(true)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(cursor.next_into(&mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/collections.rs::collections::struct:BlockCursor@4866f029fb7abaa7",
        valid { let (_directory, reader, _offset) = probe(false)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor: varlit::BlockCursor<'_, Probe> = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(cursor.next_into(&mut out)?); assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(true)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor: varlit::BlockCursor<'_, Probe> = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(cursor.next_into(&mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:BlockCursor@9ee06a732cea7753",
        valid { let (_directory, reader, _offset) = probe(false)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor: varlit::BlockCursor<'_, Probe> = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(cursor.next_into(&mut out)?); assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(true)?; let entries = crate::pages::all_entries!(reader); let blocks = reader.with_directory(&entries)?.blocks::<Probe>()?; let mut cursor: varlit::BlockCursor<'_, Probe> = blocks.cursor(); let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(matches!(cursor.next_into(&mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/collections.rs::collections::KeyedBlockVec < K , T >::fn:get@f0d838e8727d3d62",
        valid { let (_directory, keyed) = keyed_probe(false)?; let mut out = <KeyedProbe as varlit::VarlitEmpty>::empty(); assert!(keyed.get(&7, &mut out)?); assert_eq!(out, KeyedProbe { id: 7, body: "seven".into() }); assert!(!keyed.get(&8, &mut out)?); assert_eq!(out.id, 7); Ok(()) },
        invalid { let (_directory, keyed) = keyed_probe(true)?; let mut out = <KeyedProbe as varlit::VarlitEmpty>::empty(); assert!(matches!(keyed.get(&7, &mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/stream.rs::stream::StreamingBlocks < T >::fn:next_into@3543e49de9ffc7d2",
        valid { let (_directory, reader) = stream_fixture(false)?; let reader = reader.into_inner(); let mut blocks = reader.blocks::<StreamEntry>()?; let mut out = <StreamEntry as varlit::VarlitEmpty>::empty(); assert!(blocks.next_into(&mut out)?); assert_eq!(out, StreamEntry { id: 7, value: 70 }); assert!(!blocks.next_into(&mut out)?); assert_eq!(out.value, 70); Ok(()) },
        invalid { let (_directory, reader) = stream_fixture(true)?; let reader = reader.into_inner(); let mut blocks = reader.blocks::<StreamEntry>()?; let mut out = <StreamEntry as varlit::VarlitEmpty>::empty(); assert!(matches!(blocks.next_into(&mut out), Err(varlit::Error::ChecksumMismatch { .. }))); assert!(!blocks.next_into(&mut out)?); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:decode_block_into@74051333b12869e1",
        valid { let (_directory, reader, offset) = probe(false)?; let entry = reader.record_entry_at(offset)?; let mut out = <Probe as varlit::VarlitEmpty>::empty(); reader.decode_block_into(&entry, &mut Vec::new(), &mut out)?; assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, offset) = probe(false)?; let entry = varlit::RecordIndexEntry::EMPTY; let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(reader.decode_block_into(&entry, &mut Vec::new(), &mut out).is_err()); let (_damaged, reader, offset) = probe(true)?; let entry = reader.record_entry_at(offset)?; assert!(matches!(reader.decode_block_into(&entry, &mut Vec::new(), &mut out), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::DirectoryRead < '_ , D >::fn:decode_block_into@74051333b12869e1",
        valid { let (_directory, reader, _offset) = probe(false)?; let mut entries = Vec::new(); reader.index_entries_into(&mut entries)?; let view = reader.with_directory(&entries)?; let mut out = <Probe as varlit::VarlitEmpty>::empty(); view.decode_block_into(&entries[0], &mut Vec::new(), &mut out)?; assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(false)?; let mut entries = Vec::new(); reader.index_entries_into(&mut entries)?; let view = reader.with_directory(&entries)?; let forged = varlit::RecordIndexEntry::EMPTY; let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(view.decode_block_into(&forged, &mut Vec::new(), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:decode_block_into@74051333b12869e1",
        valid { let (directory, _file, _offset) = probe(false)?; let reader = ProbeFormat::spec().open_reader(directory.path().join("contract.varlit"))?; let mut entries = Vec::new(); reader.index_entries_into(&mut entries)?; let mut out = <Probe as varlit::VarlitEmpty>::empty(); reader.decode_block_into(&entries[0], &mut Vec::new(), &mut out)?; assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; let reader = ProbeFormat::spec().open_reader(directory.path().join("contract.varlit"))?; let mut entries = Vec::new(); reader.index_entries_into(&mut entries)?; let forged = varlit::RecordIndexEntry::EMPTY; let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(reader.decode_block_into(&forged, &mut Vec::new(), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:decode_block_into@74051333b12869e1",
        valid { let directory = private_tempdir::private_tempdir()?; let mut writer = ProbeFormat::spec().create_writer(directory.path().join("writer.varlit"))?; writer.push(&Probe { value: 23 })?; let mut entries = Vec::new(); writer.index_entries_into(&mut entries)?; let mut out = <Probe as varlit::VarlitEmpty>::empty(); writer.decode_block_into(&entries[0], &mut Vec::new(), &mut out)?; assert_eq!(out, Probe { value: 23 }); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let mut writer = ProbeFormat::spec().create_writer(directory.path().join("writer.varlit"))?; writer.push(&Probe { value: 23 })?; let mut entries = Vec::new(); writer.index_entries_into(&mut entries)?; let forged = varlit::RecordIndexEntry::EMPTY; let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(writer.decode_block_into(&forged, &mut Vec::new(), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/file/mmap_views.rs::file::mmap_views::MmapPayloads::fn:decode_block_into@74051333b12869e1",
        valid { let (_directory, reader, offset) = probe(false)?; let entry = reader.record_entry_at(offset)?; // SAFETY: the contract owns the file and does not modify it while mapped.
            let map = unsafe { reader.mmap_payloads()? }; let mut out = <Probe as varlit::VarlitEmpty>::empty(); map.decode_block_into(&entry, &mut Vec::new(), &mut out)?; assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (_directory, reader, offset) = probe(false)?; let entry = varlit::RecordIndexEntry::EMPTY; // SAFETY: the contract owns the file and does not modify it while mapped.
            let map = unsafe { reader.mmap_payloads()? }; let mut out = <Probe as varlit::VarlitEmpty>::empty(); assert!(map.decode_block_into(&entry, &mut Vec::new(), &mut out).is_err()); Ok(()) }
    ),
    // Mapping a range of records.
    contract!("core/file.rs::file::VarlitFile::fn:mmap_payload_range@b95d73919576f4a4",
        valid { let (_directory, file, offset) = probe(false)?; let entry = file.record_entry_at(offset)?; // SAFETY: the contract owns the file and does not modify it while mapped.
            let map = unsafe { file.mmap_payload_range(0..1)? }; let mut out = <Probe as varlit::VarlitEmpty>::empty(); map.decode_block_into(&entry, &mut Vec::new(), &mut out)?; assert_eq!(out, Probe { value: 19 }); // SAFETY: as above.
            let empty = unsafe { file.mmap_payload_range(1..1)? }; assert!(empty.is_empty()); assert!(matches!(empty.payload_window(&entry), Err(varlit::Error::MmapEntryNotInSnapshot))); Ok(()) },
        invalid { let (_directory, file, _offset) = probe(false)?; // SAFETY: nothing is mapped for a refused range.
            assert!(matches!(unsafe { file.mmap_payload_range(0..2) }, Err(varlit::Error::MmapRecordRangeOutOfBounds { start: 0, end: 2, records: 1 }))); let (_damaged, file, offset) = probe(true)?; let entry = file.record_entry_at(offset)?; // SAFETY: the contract owns the file and does not modify it while mapped.
            let map = unsafe { file.mmap_payload_range(0..1)? }; assert!(matches!(map.payload_window(&entry), Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:mmap_payload_range@b95d73919576f4a4",
        valid { let (directory, _file, _offset) = probe(false)?; let reader = ProbeFormat::spec().open_reader(directory.path().join("contract.varlit"))?; // SAFETY: the contract owns the file and does not modify it while mapped.
            let map = unsafe { reader.mmap_payload_range(0..1)? }; let mut out = <Probe as varlit::VarlitEmpty>::empty(); map.decode_block_into(&map.index_entries()[0].clone(), &mut Vec::new(), &mut out)?; assert_eq!(out, Probe { value: 19 }); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; let reader = ProbeFormat::spec().open_reader(directory.path().join("contract.varlit"))?; // SAFETY: nothing is mapped for a refused range.
            assert!(matches!(unsafe { reader.mmap_payload_range(1..3) }, Err(varlit::Error::MmapRecordRangeOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:MmapRecordRangeOutOfBounds@8376ae248452f5ad",
        valid { let (_directory, file, _offset) = probe(false)?; // SAFETY: the contract owns the file and does not modify it while mapped.
            let fits = unsafe { file.mmap_payload_range(0..1) }; assert!(!matches!(fits, Err(varlit::Error::MmapRecordRangeOutOfBounds { .. }))); assert_eq!(fits?.len(), 1); Ok(()) },
        invalid { let (_directory, file, _offset) = probe(false)?; // SAFETY: nothing is mapped for a refused range.
            let error = unsafe { file.mmap_payload_range(0..5) }.unwrap_err(); assert!(matches!(error, varlit::Error::MmapRecordRangeOutOfBounds { start: 0, end: 5, records: 1 })); assert!(error.to_string().contains("0..5")); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:record_count@a4d70077dd9c37f9",
        valid { let (_directory, file, _offset) = probe(false)?; assert_eq!(file.record_count()?, 1); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; let path = directory.path().join("contract.varlit"); let file = varlit::VarlitFile::open_readonly_without_directory(ProbeFormat::spec(), &path, &mut Vec::new())?; assert_eq!(file.record_count()?, 1); { let mut writer = ProbeFormat::spec().open(&path)?; writer.push(&Probe { value: 7 })?; writer.flush()?; } assert_eq!(file.record_count()?, 1); assert_ne!(file.record_count()?, ProbeFormat::spec().open_readonly(&path)?.record_count()?); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:record_count@a4d70077dd9c37f9",
        valid { let (directory, _file, _offset) = probe(false)?; let reader = ProbeFormat::spec().open_reader(directory.path().join("contract.varlit"))?; assert_eq!(reader.record_count()?, 1); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; let path = directory.path().join("contract.varlit"); let reader = varlit::VarlitReader::open_without_directory(ProbeFormat::spec(), &path, &mut Vec::new())?; assert_eq!(reader.record_count()?, 1); { let mut writer = ProbeFormat::spec().open(&path)?; writer.push(&Probe { value: 7 })?; writer.flush()?; } assert_eq!(reader.record_count()?, 1); assert_ne!(reader.record_count()?, ProbeFormat::spec().open_readonly(&path)?.record_count()?); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_header_block@7d069e615ec8e885",
        valid { let (_directory, path) = slots_fixture()?; let file = IntoSlots::spec().open_readonly(&path)?; let mut out = <SlotMark as varlit::VarlitEmpty>::empty(); assert!(file.read_header_block::<SlotMark>(&mut out)?); assert_eq!(out, SlotMark { at: 5 }); Ok(()) },
        invalid { let (_directory, path) = slots_fixture()?; let file = IntoSlots::spec().open_readonly(&path)?; let mut out = <SlotOther as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_header_block::<SlotOther>(&mut out), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_header_block@7d069e615ec8e885",
        valid { let (_directory, path) = slots_fixture()?; let reader = IntoSlots::spec().open_reader(&path)?; let mut out = <SlotMark as varlit::VarlitEmpty>::empty(); assert!(reader.read_header_block::<SlotMark>(&mut out)?); assert_eq!(out, SlotMark { at: 5 }); Ok(()) },
        invalid { let (_directory, path) = slots_fixture()?; let reader = IntoSlots::spec().open_reader(&path)?; let mut out = <SlotOther as varlit::VarlitEmpty>::empty(); assert!(matches!(reader.read_header_block::<SlotOther>(&mut out), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_header_block@7d069e615ec8e885",
        valid { let (_directory, path) = slots_fixture()?; let writer = IntoSlots::spec().open_writer(&path)?; let mut out = <SlotMark as varlit::VarlitEmpty>::empty(); assert!(writer.read_header_block::<SlotMark>(&mut out)?); assert_eq!(out, SlotMark { at: 5 }); Ok(()) },
        invalid { let (_directory, path) = slots_fixture()?; let writer = IntoSlots::spec().open_writer(&path)?; let mut out = <SlotOther as varlit::VarlitEmpty>::empty(); assert!(matches!(writer.read_header_block::<SlotOther>(&mut out), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:typed_api_tokens@1981c3916a74b1fd", generated "read_header_block",
        valid { let directory = private_tempdir::private_tempdir()?; let mut writer = IntoSlots::create_writer(directory.path().join("typed.varlit"))?; let mut out = <SlotMark as varlit::VarlitEmpty>::empty(); assert!(!writer.read_header_block::<SlotMark>(&mut out)?); writer.write_header_block(&SlotMark { at: 9 })?; assert!(writer.read_header_block::<SlotMark>(&mut out)?); assert_eq!(out, SlotMark { at: 9 }); writer.checkpoint()?; assert!(writer.read_header_block::<SlotMark>(&mut out)?, "a checkpoint of a file without a ring only syncs"); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let writer = IntoSlots::create_writer(directory.path().join("typed.varlit"))?; let mut out = <SlotOther as varlit::VarlitEmpty>::empty(); assert!(matches!(writer.read_header_block::<SlotOther>(&mut out), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:push_batch@a882b032cb82f978",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; let single = dir.path().join("single"); { let mut one = varlit::VarlitFile::create(ProbeFormat::spec(), &single)?; for value in 0..40u64 { one.push_info(&Probe { value })?; } one.flush()?; } let values: Vec<Probe> = (0..40u64).map(|value| Probe { value }).collect(); let mut buffer = [0u8; 100]; let info = w.push_batch::<Probe, _>(&values, &mut buffer).map_err(|error| error.source)?; assert_eq!((info.records, info.first_sequence, info.last_sequence), (40, Some(0), Some(39))); assert!(info.write_calls < 40, "a buffer of several records is one write"); w.flush()?; assert_eq!(std::fs::read(&path)?, std::fs::read(&single)?, "a batch writes the bytes single pushes write"); let empty = w.push_batch::<Probe, _>(&values, &mut []).map_err(|error| error.source)?; assert_eq!((empty.records, empty.write_calls), (40, 40), "an empty buffer is one write per record, not a refusal"); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut w = varlit::VarlitFile::open(KeyedStore::spec(), &path)?; let mut buffer = [0u8; 256]; let error = w.push_batch::<KeyedValue, _>(&[KeyedValue { id: 9, bytes: vec![] }], &mut buffer).unwrap_err(); assert!(matches!(error.source, varlit::Error::KeyedStorageRequiresPut { block_id: 83 })); assert_eq!(error.written.records, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:lend_batch_buffer@d17fdacee6b8e0bb",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; let buffer = Vec::with_capacity(4096); let (pointer, capacity) = (buffer.as_ptr(), buffer.capacity()); assert!(w.lend_batch_buffer(buffer).is_none()); let values: Vec<Probe> = (0..40u64).map(|value| Probe { value }).collect(); w.push_iter::<Probe, _>(&values, varlit::BatchOptions::default()).map_err(|error| error.source)?; let second = w.lend_batch_buffer(Vec::with_capacity(64)).expect("the buffer lent before comes back"); assert_eq!((second.as_ptr(), second.capacity(), second.len()), (pointer, capacity, capacity), "the same allocation, never grown"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; assert!(w.lend_batch_buffer(Vec::new()).is_none()); let info = w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default()).map_err(|error| error.source)?; assert_eq!((info.records, info.write_calls), (1, 1), "a lent buffer without capacity is not grown: one write per record"); assert_eq!(w.take_batch_buffer().expect("lent").capacity(), 0); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:take_batch_buffer@b622cd7fce0f1aa2",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; let buffer = vec![0u8; 512]; let pointer = buffer.as_ptr(); w.lend_batch_buffer(buffer); let back = w.take_batch_buffer().expect("the lent buffer"); assert_eq!((back.as_ptr(), back.capacity()), (pointer, 512)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; assert!(w.take_batch_buffer().is_none(), "nothing lent, nothing held"); w.lend_batch_buffer(vec![0u8; 64]); assert!(w.take_batch_buffer().is_some()); assert!(w.take_batch_buffer().is_none(), "taken once"); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:push_iter@add42c30e9062f30",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; let single = dir.path().join("single"); { let mut one = varlit::VarlitFile::create(ProbeFormat::spec(), &single)?; for value in 0..40u64 { one.push_info(&Probe { value })?; } one.flush()?; } let values: Vec<Probe> = (0..40u64).map(|value| Probe { value }).collect(); w.lend_batch_buffer(vec![0u8; 4096]); let info = w.push_iter::<Probe, _>(&values, varlit::BatchOptions::default().with_max_records(7)).map_err(|error| error.source)?; assert_eq!((info.records, info.write_calls), (40, 6), "max_records only splits the batch into more writes"); w.flush()?; assert_eq!(std::fs::read(&path)?, std::fs::read(&single)?); assert!(w.take_batch_buffer().is_some(), "the buffer is back after the push"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; let error = w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default()).unwrap_err(); assert!(matches!(error.source, varlit::Error::BatchBufferNotLent)); assert_eq!(error.written.records, 0); w.lend_batch_buffer(vec![0u8; 64]); let error = w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default().with_max_bytes(0)).unwrap_err(); assert!(matches!(error.source, varlit::Error::InvalidBatchOptions { field: "max_bytes" })); assert!(w.take_batch_buffer().is_some(), "the buffer is back after a refused push"); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:push_batch@a882b032cb82f978",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; let single = dir.path().join("single"); { let mut one = varlit::VarlitFile::create(ProbeFormat::spec(), &single)?; for value in 0..40u64 { one.push_info(&Probe { value })?; } one.flush()?; } let values: Vec<Probe> = (0..40u64).map(|value| Probe { value }).collect(); let mut buffer = [0u8; 100]; let info = w.push_batch::<Probe, _>(&values, &mut buffer).map_err(|error| error.source)?; assert_eq!((info.records, info.first_sequence, info.last_sequence), (40, Some(0), Some(39))); assert!(info.write_calls < 40, "a buffer of several records is one write"); w.flush()?; assert_eq!(std::fs::read(&path)?, std::fs::read(&single)?, "a batch writes the bytes single pushes write"); let empty = w.push_batch::<Probe, _>(&values, &mut []).map_err(|error| error.source)?; assert_eq!((empty.records, empty.write_calls), (40, 40), "an empty buffer is one write per record, not a refusal"); Ok(()) },
        invalid { let (_d, path) = keyed_fixture()?; let mut w = varlit::VarlitWriter::open(KeyedStore::spec(), &path)?; let mut buffer = [0u8; 256]; let error = w.push_batch::<KeyedValue, _>(&[KeyedValue { id: 9, bytes: vec![] }], &mut buffer).unwrap_err(); assert!(matches!(error.source, varlit::Error::KeyedStorageRequiresPut { block_id: 83 })); assert_eq!(error.written.records, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:lend_batch_buffer@03827259c29ca325",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; let buffer = Vec::with_capacity(4096); let (pointer, capacity) = (buffer.as_ptr(), buffer.capacity()); assert!(w.lend_batch_buffer(buffer).is_none()); let values: Vec<Probe> = (0..40u64).map(|value| Probe { value }).collect(); w.push_iter::<Probe, _>(&values, varlit::BatchOptions::default()).map_err(|error| error.source)?; let second = w.lend_batch_buffer(Vec::with_capacity(64)).expect("the buffer lent before comes back"); assert_eq!((second.as_ptr(), second.capacity(), second.len()), (pointer, capacity, capacity), "the same allocation, never grown"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; assert!(w.lend_batch_buffer(Vec::new()).is_none()); let info = w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default()).map_err(|error| error.source)?; assert_eq!((info.records, info.write_calls), (1, 1), "a lent buffer without capacity is not grown: one write per record"); assert_eq!(w.take_batch_buffer().expect("lent").capacity(), 0); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:take_batch_buffer@b622cd7fce0f1aa2",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; let buffer = vec![0u8; 512]; let pointer = buffer.as_ptr(); w.lend_batch_buffer(buffer); let back = w.take_batch_buffer().expect("the lent buffer"); assert_eq!((back.as_ptr(), back.capacity()), (pointer, 512)); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; assert!(w.take_batch_buffer().is_none(), "nothing lent, nothing held"); w.lend_batch_buffer(vec![0u8; 64]); assert!(w.take_batch_buffer().is_some()); assert!(w.take_batch_buffer().is_none(), "taken once"); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:push_iter@add42c30e9062f30",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; let single = dir.path().join("single"); { let mut one = varlit::VarlitFile::create(ProbeFormat::spec(), &single)?; for value in 0..40u64 { one.push_info(&Probe { value })?; } one.flush()?; } let values: Vec<Probe> = (0..40u64).map(|value| Probe { value }).collect(); w.lend_batch_buffer(vec![0u8; 4096]); let info = w.push_iter::<Probe, _>(&values, varlit::BatchOptions::default().with_max_records(7)).map_err(|error| error.source)?; assert_eq!((info.records, info.write_calls), (40, 6), "max_records only splits the batch into more writes"); w.flush()?; assert_eq!(std::fs::read(&path)?, std::fs::read(&single)?); assert!(w.take_batch_buffer().is_some(), "the buffer is back after the push"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; let error = w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default()).unwrap_err(); assert!(matches!(error.source, varlit::Error::BatchBufferNotLent)); assert_eq!(error.written.records, 0); w.lend_batch_buffer(vec![0u8; 64]); let error = w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default().with_max_bytes(0)).unwrap_err(); assert!(matches!(error.source, varlit::Error::InvalidBatchOptions { field: "max_bytes" })); assert!(w.take_batch_buffer().is_some(), "the buffer is back after a refused push"); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:BatchBufferNotLent@0b189e8250f3aa5b",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; let error = w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default()).unwrap_err(); assert!(matches!(error.source, varlit::Error::BatchBufferNotLent)); assert_eq!(error.written.records, 0, "nothing is appended without a lent buffer"); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("batch"); let mut w = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; w.lend_batch_buffer(Vec::new()); assert!(!matches!(w.push_iter::<Probe, _>(&[Probe { value: 1 }], varlit::BatchOptions::default()), Err(varlit::BatchAppendError { source: varlit::Error::BatchBufferNotLent, .. })), "an empty lent buffer is a buffer"); let mut buffer = [0u8; 0]; assert!(w.push_batch::<Probe, _>(&[Probe { value: 2 }], &mut buffer).is_ok(), "the explicit form never asks for a lent one"); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:writer_batch_methods@8d9ff1ddf5256d60", generated "push_stream_entries_in",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("typed"); let mut writer = IntoStream::create_writer(&path)?; let values: Vec<StreamEntry> = (0..40u64).map(|id| StreamEntry { id, value: id }).collect(); let mut buffer = [0u8; 300]; let info = writer.push_stream_entries_in(&values, &mut buffer).map_err(|error| error.source)?; assert_eq!(info.records, 40); assert!(info.write_calls < 40); writer.lend_batch_buffer(vec![0u8; 300]); let lent = writer.push_stream_entries(&values, varlit::BatchOptions::default()).map_err(|error| error.source)?; assert_eq!(lent.records, 40); assert_eq!(lent.first_sequence, info.last_sequence.map(|last| last + 1)); assert_eq!(writer.take_batch_buffer().map(|buffer| buffer.len()), Some(300)); writer.flush()?; let reader = IntoStream::open_reader(&path)?.into_inner(); assert_eq!(reader.record_count()?, 80); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut writer = IntoStream::create_writer(dir.path().join("typed"))?; let error = writer.push_stream_entries(&[StreamEntry { id: 1, value: 1 }], varlit::BatchOptions::default()).unwrap_err(); assert!(matches!(error.source, varlit::Error::BatchBufferNotLent)); let mut buffer = [0u8; 300]; let none = writer.push_stream_entries_in(std::iter::empty::<&StreamEntry>(), &mut buffer).map_err(|error| error.source)?; assert_eq!((none.records, none.write_calls, none.first_sequence), (0, 0, None), "an empty batch writes nothing"); let mut chained = OwnershipIndex::create_writer(dir.path().join("chained"))?; let error = chained.inner_mut().push_batch::<OwnedEntry, _>(&[OwnedEntry { id: 1, value: 1 }], &mut buffer).unwrap_err(); assert!(matches!(error.source, varlit::Error::KeyedChainRequiresKeyedApi { .. }), "a keyed block of a keyed-chain format has no generated batch method and the handle refuses it"); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:checkpoint@f00e450c4a1d979b",
        valid { let (_directory, path) = grid_fixture()?; let mut file = varlit::VarlitFile::open(GridMatrix::spec(), &path)?; file.put_matrix_cell(varlit::MatrixKey::new(1, 1), &GridCell { value: 41 })?; let before = file.storage_stats()?; file.checkpoint()?; let after = file.storage_stats()?; assert_eq!(after.checkpoints, before.checkpoints + 1, "the staged cell is published, then put in place"); file.checkpoint()?; assert_eq!(file.storage_stats()?.checkpoints, after.checkpoints, "an empty ring has nothing to put in place"); drop(file); let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 1), &mut out)?; assert_eq!(out.value, 41); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let before = std::fs::read(&path)?; let mut file = varlit::VarlitFile::open_readonly(GridMatrix::spec(), &path)?; assert!(matches!(file.checkpoint(), Err(varlit::Error::Io(error)) if error.kind() == std::io::ErrorKind::PermissionDenied), "a read-only handle cannot checkpoint"); drop(file); assert_eq!(std::fs::read(&path)?, before, "the refusal writes nothing"); Ok(()) }),
    contract!("core/file.rs::file::VarlitWriter::fn:checkpoint@f00e450c4a1d979b",
        valid { let (_directory, path) = grid_fixture()?; let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; writer.put_matrix_cell(varlit::MatrixKey::new(0, 1), &GridCell { value: 7 })?; let before = writer.file().storage_stats()?; writer.checkpoint()?; assert_eq!(writer.file().storage_stats()?.checkpoints, before.checkpoints + 1); writer.close()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 1), &mut out)?; assert_eq!(out.value, 7); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let path = directory.path().join("plain"); let mut writer = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; writer.push(&Probe { value: 3 })?; writer.checkpoint()?; assert_eq!(writer.file().storage_stats()?.checkpoints, 0, "a file without a ring only syncs"); drop(writer); assert_eq!(varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?.record_count()?, 1, "the sync made the record durable"); Ok(()) }),
    contract!("core/file.rs::file::VarlitFile::fn:close@e9a3f06bdcf29e15",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("closed"); let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; file.push_info(&Probe { value: 1 })?; file.close()?; let again = varlit::VarlitFile::open(ProbeFormat::spec(), &path)?; assert_eq!(again.record_count()?, 1); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("readonly"); { let mut file = varlit::VarlitFile::create(ProbeFormat::spec(), &path)?; file.push_info(&Probe { value: 1 })?; file.sync()?; } let before = std::fs::read(&path)?; let reader = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; reader.close()?; assert_eq!(std::fs::read(&path)?, before, "closing a read-only handle writes nothing"); Ok(()) }),
    contract!("core/file.rs::file::VarlitWriter::fn:close@d668274547dd23a7",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("closed"); let mut writer = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; writer.push(&Probe { value: 1 })?; assert!(writer.close().is_ok()); let again = varlit::VarlitWriter::open(ProbeFormat::spec(), &path)?; drop(again); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("held"); let writer = varlit::VarlitWriter::create(ProbeFormat::spec(), &path)?; assert!(matches!(varlit::VarlitWriter::open(ProbeFormat::spec(), &path), Err(varlit::Error::WriterLockHeld(_))), "the lock is held until close"); writer.close()?; Ok(()) }),
    contract!("core/stream.rs::stream::VarlitStreamWriter::fn:close@e9a3f06bdcf29e15",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("stream"); let mut writer = varlit::VarlitStreamWriter::create(ProbeFormat::spec(), &path, varlit::StreamOptions::default())?; writer.push_info(&Probe { value: 7 })?; writer.close()?; let reader = varlit::VarlitStreamReader::open(ProbeFormat::spec(), &path, varlit::StreamOptions::default())?; let mut cursor = reader.blocks::<Probe>()?; let mut out = Probe { value: 0 }; assert!(cursor.next_into(&mut out)?); assert_eq!(out.value, 7); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("held"); let writer = varlit::VarlitStreamWriter::create(ProbeFormat::spec(), &path, varlit::StreamOptions::default())?; assert!(varlit::VarlitStreamWriter::open(ProbeFormat::spec(), &path, varlit::StreamOptions::default()).is_err(), "the lock is held until close"); writer.close()?; Ok(()) }),
    contract!("macros/modules/format_emit.rs::format_emit::generator:matrix_writer_methods@1df950ab13ef1378", generated "put_grid_cell",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = GridMatrix::open_writer(&path)?; writer.put_grid_cell(GridCellKey { row: 1, col: 1 }, &GridCell { value: 22 })?; writer.put_grid_cell_run(GridCellKey { row: 0, col: 1 }, &[GridCell { value: 31 }, GridCell { value: 32 }])?; writer.sync()?; assert!(writer.put_grid_cell_run(GridCellKey { row: 1, col: 1 }, &[GridCell { value: 1 }, GridCell { value: 2 }]).is_err(), "a run past the keyspace is refused"); writer.put_grid_cell(GridCellKey { row: 1, col: 1 }, &GridCell { value: 22 })?; writer.sync()?; assert!(matches!(writer.put_grid_cell_region(varlit::MatrixRegion::new(0..2, 1..3), &[GridCell { value: 1 }, GridCell { value: 2 }, GridCell { value: 3 }, GridCell { value: 4 }]), Err(varlit::Error::MatrixKeyOutOfBounds { .. })), "a region past the keyspace is refused"); writer.put_grid_cell_region(varlit::MatrixRegion::row(0, 0..1), &[GridCell { value: 51 }])?; writer.sync()?; } let mut reader = GridMatrix::spec().open_reader(&path)?; reader.follow()?; { let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out.value, 51, "the region wrote and committed its cell"); } let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 1), &mut out)?; assert_eq!(out.value, 22, "put wrote and committed the cell"); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out)?; assert_eq!(out.value, 32, "the run crossed into the next row"); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = GridMatrix::open_writer(&path)?; assert!(writer.put_grid_cell(GridCellKey { row: 9, col: 9 }, &GridCell { value: 1 }).is_err(), "a key outside the dimensions is refused"); Ok(()) }),
    contract!("macros/modules/format_parse.rs::format_parse::generator:validate_matrix_format@d8f9856f1a6353b3", generated "spec",
        valid { let spec = ShapedMatrix::spec(); assert_ne!(spec.matrix_blocks()[0].dimensions, spec.matrix_blocks()[1].dimensions, "blocks name dimensions of their own"); let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("shaped"); let mut writer = ShapedMatrix::create_writer_with_dims(&path, ShapedMatrixDims { item: 100, one: 1, group: 3 })?; writer.put_shaped_item(ShapedItemKey { item: 99, one: 0 }, &ShapedItem { value: 9 })?; writer.put_shaped_start(ShapedStartKey { group: 2, one: 0 }, &ShapedStart { at: 4 })?; writer.sync()?; Ok(()) },
        invalid { assert!(GridMatrix::spec().matrix_blocks().iter().all(|block| block.dimensions == ["row", "col"]), "blocks naming the same dimensions share their extents"); let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("shaped"); let mut writer = ShapedMatrix::create_writer_with_dims(&path, ShapedMatrixDims { item: 100, one: 1, group: 3 })?; assert!(matches!(writer.put_shaped_start(ShapedStartKey { group: 3, one: 0 }, &ShapedStart { at: 1 }), Err(varlit::Error::MatrixKeyOutOfBounds { .. })), "a key past the small block's own extent is refused"); Ok(()) }),
    contract!("core/file.rs::file::VarlitFile::fn:put_matrix_run@3d9a2626a7d4318e",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = GridMatrix::spec().open(&path)?; writer.put_matrix_run(varlit::MatrixKey::new(0, 1), &[GridCell { value: 31 }, GridCell { value: 32 }, GridCell { value: 33 }])?; writer.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); for (key, value) in [((0, 1), 31), ((1, 0), 32), ((1, 1), 33), ((0, 0), 11)] { reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(key.0, key.1), &mut out)?; assert_eq!(out.value, value); } Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = GridMatrix::spec().open(&path)?; assert!(writer.put_matrix_run(varlit::MatrixKey::new(1, 0), &[GridCell { value: 1 }, GridCell { value: 2 }, GridCell { value: 3 }]).is_err(), "a run past the keyspace is refused"); let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out).is_err(), "and stages none of its cells"); Ok(()) }),
    contract!("core/file.rs::file::VarlitFile::fn:put_matrix_cells@c3e3f6ae8ef6d942",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = GridMatrix::spec().open(&path)?; let keys = [varlit::MatrixKey::new(1, 1), varlit::MatrixKey::new(0, 1), varlit::MatrixKey::new(1, 0), varlit::MatrixKey::new(1, 1)]; writer.put_matrix_cells(&keys, &[GridCell { value: 41 }, GridCell { value: 42 }, GridCell { value: 43 }, GridCell { value: 44 }])?; writer.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); for (key, value) in [((0, 1), 42), ((1, 0), 43), ((1, 1), 44), ((0, 0), 11)] { reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(key.0, key.1), &mut out)?; assert_eq!(out.value, value, "the last value given for a key stays"); } Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = GridMatrix::spec().open(&path)?; let keys = [varlit::MatrixKey::new(1, 0), varlit::MatrixKey::new(9, 9)]; assert!(writer.put_matrix_cells(&keys, &[GridCell { value: 1 }, GridCell { value: 2 }]).is_err(), "a key outside the dimensions is refused"); assert!(matches!(writer.put_matrix_cells(&keys[..1], &[GridCell { value: 1 }, GridCell { value: 2 }]), Err(varlit::Error::MatrixSizeMismatch { .. }))); let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out).is_err(), "and nothing was staged"); Ok(()) }),
    contract!("core/file.rs::file::VarlitWriter::fn:put_matrix_run@3d9a2626a7d4318e",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; writer.put_matrix_run(varlit::MatrixKey::new(0, 1), &[GridCell { value: 31 }, GridCell { value: 32 }, GridCell { value: 33 }])?; writer.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); for (key, value) in [((0, 1), 31), ((1, 0), 32), ((1, 1), 33), ((0, 0), 11)] { reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(key.0, key.1), &mut out)?; assert_eq!(out.value, value); } Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; assert!(writer.put_matrix_run(varlit::MatrixKey::new(1, 0), &[GridCell { value: 1 }, GridCell { value: 2 }, GridCell { value: 3 }]).is_err(), "a run past the keyspace is refused"); let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out).is_err(), "and stages none of its cells"); Ok(()) }),
    contract!("core/file.rs::file::VarlitWriter::fn:put_matrix_cells@c3e3f6ae8ef6d942",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; let keys = [varlit::MatrixKey::new(1, 1), varlit::MatrixKey::new(0, 1), varlit::MatrixKey::new(1, 0), varlit::MatrixKey::new(1, 1)]; writer.put_matrix_cells(&keys, &[GridCell { value: 41 }, GridCell { value: 42 }, GridCell { value: 43 }, GridCell { value: 44 }])?; writer.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); for (key, value) in [((0, 1), 42), ((1, 0), 43), ((1, 1), 44), ((0, 0), 11)] { reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(key.0, key.1), &mut out)?; assert_eq!(out.value, value, "the last value given for a key stays"); } Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; let keys = [varlit::MatrixKey::new(1, 0), varlit::MatrixKey::new(9, 9)]; assert!(writer.put_matrix_cells(&keys, &[GridCell { value: 1 }, GridCell { value: 2 }]).is_err(), "a key outside the dimensions is refused"); assert!(matches!(writer.put_matrix_cells(&keys[..1], &[GridCell { value: 1 }, GridCell { value: 2 }]), Err(varlit::Error::MatrixSizeMismatch { .. }))); let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out).is_err(), "and nothing was staged"); Ok(()) }),
    contract!("core/file.rs::file::VarlitFile::fn:put_matrix_region@7d8213f5b2592c8c",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = GridMatrix::spec().open(&path)?; writer.put_matrix_region(varlit::MatrixRegion::new(0..2, 1..2), &[GridCell { value: 61 }, GridCell { value: 62 }])?; writer.put_matrix_region(varlit::MatrixRegion::row(1, 0..1), &[GridCell { value: 63 }])?; writer.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); for (key, value) in [((0, 1), 61), ((1, 1), 62), ((1, 0), 63), ((0, 0), 11)] { reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(key.0, key.1), &mut out)?; assert_eq!(out.value, value, "the region's values go row-major"); } Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = GridMatrix::spec().open(&path)?; assert!(matches!(writer.put_matrix_region(varlit::MatrixRegion::new(1..3, 0..2), &[GridCell { value: 1 }, GridCell { value: 2 }, GridCell { value: 3 }, GridCell { value: 4 }]), Err(varlit::Error::MatrixKeyOutOfBounds { .. })), "a region past the keyspace is refused"); assert!(matches!(writer.put_matrix_region(varlit::MatrixRegion::new(1..2, 0..2), &[GridCell { value: 1 }]), Err(varlit::Error::MatrixSizeMismatch { expected: 2, actual: 1 })), "the values must fill the region"); let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out).is_err(), "and nothing was staged"); Ok(()) }),
    contract!("core/file.rs::file::VarlitWriter::fn:put_matrix_region@7d8213f5b2592c8c",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; writer.put_matrix_region(varlit::MatrixRegion::new(0..2, 1..2), &[GridCell { value: 61 }, GridCell { value: 62 }])?; writer.put_matrix_region(varlit::MatrixRegion::row(1, 0..1), &[GridCell { value: 63 }])?; writer.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); for (key, value) in [((0, 1), 61), ((1, 1), 62), ((1, 0), 63), ((0, 0), 11)] { reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(key.0, key.1), &mut out)?; assert_eq!(out.value, value, "the region's values go row-major"); } Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; assert!(matches!(writer.put_matrix_region(varlit::MatrixRegion::new(1..3, 0..2), &[GridCell { value: 1 }, GridCell { value: 2 }, GridCell { value: 3 }, GridCell { value: 4 }]), Err(varlit::Error::MatrixKeyOutOfBounds { .. })), "a region past the keyspace is refused"); assert!(matches!(writer.put_matrix_region(varlit::MatrixRegion::new(1..2, 0..2), &[GridCell { value: 1 }]), Err(varlit::Error::MatrixSizeMismatch { expected: 2, actual: 1 })), "the values must fill the region"); let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out).is_err(), "and nothing was staged"); Ok(()) }),
    contract!("core/file.rs::file::VarlitFile::fn:put_matrix_cell@3c5eb596f77d437f",
        valid { let (_directory, path) = grid_fixture()?; { let mut file = GridMatrix::spec().open(&path)?; file.put_matrix_cell(varlit::MatrixKey::new(0, 0), &GridCell { value: 12 })?; file.put_matrix_cell(varlit::MatrixKey::new(1, 0), &GridCell { value: 5 })?; file.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out.value, 12, "an update of a committed cell is visible"); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 0), &mut out)?; assert_eq!(out.value, 5, "a new cell is written and committed"); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut file = GridMatrix::spec().open(&path)?; assert!(file.put_matrix_cell(varlit::MatrixKey::new(9, 9), &GridCell { value: 1 }).is_err(), "a key outside the dimensions is refused"); Ok(()) }),
    contract!("core/file.rs::file::VarlitWriter::fn:put_matrix_cell@3c5eb596f77d437f",
        valid { let (_directory, path) = grid_fixture()?; { let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; writer.put_matrix_cell(varlit::MatrixKey::new(1, 1), &GridCell { value: 7 })?; writer.sync()?; } let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(1, 1), &mut out)?; assert_eq!(out.value, 7); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut writer = varlit::VarlitWriter::open(GridMatrix::spec(), &path)?; assert!(writer.put_matrix_cell(varlit::MatrixKey::new(9, 9), &GridCell { value: 1 }).is_err(), "a key outside the dimensions is refused"); Ok(()) }),
    contract!("core/error.rs::error::Error::variant:SnapshotExpired@c1c35a8d1fede8f9",
        valid { let (_directory, path) = grid_fixture()?; let spec = GridMatrix::spec().with_ring_bytes(80 * 1024); let _ = spec; let error = varlit::Error::SnapshotExpired { snapshot: 1, checkpointed: 2 }; assert!(error.to_string().contains("follow")); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut reader = GridMatrix::spec().open_reader(&path)?; reader.follow()?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(!matches!(reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 0), &mut out), Err(varlit::Error::SnapshotExpired { .. }))); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:FileRecreated@02c1bf2e3ba9cf66",
        valid { let (_directory, path) = grid_fixture()?; let mut reader = GridMatrix::spec().open_reader(&path)?; reader.follow()?; let mut writer = GridMatrix::create_writer_with_dims(&path, GridMatrixDims { row: 2, col: 2 })?; writer.sync()?; assert!(!reader.is_current()?); assert!(matches!(reader.follow(), Err(varlit::Error::FileRecreated))); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let mut reader = GridMatrix::spec().open_reader(&path)?; let mut writer = GridMatrix::spec().open_writer(&path)?; writer.put_matrix_cell(varlit::MatrixKey::new(1, 1), &GridCell { value: 5 })?; writer.sync()?; assert!(reader.is_current()?); assert!(!matches!(reader.follow(), Err(varlit::Error::FileRecreated)), "a file its writer went on writing is the same file"); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:StorageVersionMismatch@2672d21ee85e5b73",
        valid { let error = varlit::Error::StorageVersionMismatch { storage: "matrix", expected: 3, actual: 4 }; let text = error.to_string(); assert!(text.contains("matrix") && text.contains('3') && text.contains('4')); assert_eq!(varlit::classify_error(&error), varlit::classify_error(&varlit::Error::FormatVersionMismatch { expected: 3, actual: 4 })); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; assert!(!matches!(GridMatrix::spec().open_reader(&path).map(drop), Err(varlit::Error::StorageVersionMismatch { .. })), "a file of this build's layout version opens"); Ok(()) }
    ),
    contract!("core/file.rs::file::const:MATRIX_TILE_BLOCK_ID@b881bce266fa8769",
        valid { let (_directory, path) = grid_fixture()?; let file = GridMatrix::spec().open_readonly(&path)?; let mut out = vec![varlit::RecordIndexEntry::EMPTY; 4]; let page = file.index_entries(&mut out)?; assert!(page.filled > 0); assert_eq!(out[0].block_id(), varlit::__private::MATRIX_TILE_BLOCK_ID); Ok(()) },
        invalid { assert_ne!(varlit::__private::MATRIX_TILE_BLOCK_ID, varlit::__private::MATRIX_CHUNK_BLOCK_ID); assert!(varlit::__private::MATRIX_TILE_BLOCK_ID >= 0xFFFF_FF00); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:MATRIX_TILE_BLOCK_ID@97efcbbc54ffcb18",
        valid { assert_eq!(varlit::__private::MATRIX_TILE_BLOCK_ID, 0xFFFF_FFF3); Ok(()) },
        invalid { assert_ne!(varlit::__private::MATRIX_TILE_BLOCK_ID, varlit::__private::INDEX_BLOCK_ID); Ok(()) }
    ),
    contract!("core/file/scan.rs::file::scan::macro:thread_local@30d8e54fefd68dbd", generated "records_framed",
        valid {
            #[cfg(feature = "__test-fault-injection")]
            {
                let before = varlit::VarlitFile::records_framed();
                let (_directory, path) = grid_fixture()?;
                let _file = GridMatrix::spec().open_readonly(&path)?;
                assert!(varlit::VarlitFile::records_framed() > before);
            }
            #[cfg(not(feature = "__test-fault-injection"))]
            assert!(true);
            Ok(())
        },
        invalid {
            #[cfg(feature = "__test-fault-injection")]
            {
                let before = varlit::VarlitFile::records_framed();
                assert_eq!(varlit::VarlitFile::records_framed(), before);
            }
            #[cfg(not(feature = "__test-fault-injection"))]
            assert!(true);
            Ok(())
        }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:ring_bytes@15d6d6d66f259b66",
        valid { assert_eq!(GridMatrix::spec().with_ring_bytes(80 * 1024).ring_bytes(), Some(80 * 1024)); assert_eq!(KeyedStore::spec().with_ring_bytes(1 << 20).ring_bytes(), Some(1 << 20)); Ok(()) },
        invalid { assert_eq!(GridMatrix::spec().ring_bytes(), None); assert_eq!(KeyedStore::spec().ring_bytes(), None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_ring_bytes@f349802c043a5e01",
        valid { let directory = private_tempdir::private_tempdir()?; let spec = GridMatrix::spec().with_ring_bytes(80 * 1024); let mut writer = spec.create_writer_with_dims(directory.path().join("ring"), varlit::MatrixDimensions::from_pairs([("row", 2), ("col", 2)]))?; writer.write_matrix_cell(varlit::MatrixKey::new(0, 0), &GridCell { value: 3 })?; writer.commit_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 0))?; writer.sync()?; assert!(std::fs::metadata(directory.path().join("ring"))?.len() > 80 * 1024); let keyed = directory.path().join("keyed"); let mut file = varlit::VarlitFile::create(KeyedStore::spec().with_ring_bytes(1 << 20), &keyed)?; file.put_keyed(&KeyedValue { id: 1, bytes: vec![1] })?; file.sync()?; assert!(std::fs::metadata(&keyed)?.len() < 2 << 20, "the keyed ring is the declared one, not the 2 MiB default"); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let spec = GridMatrix::spec().with_ring_bytes(1 << 40).with_read_limits(GridMatrix::spec().read_limits().with_max_record_payload_len(1 << 20)); assert!(spec.create_writer_with_dims(directory.path().join("ring"), varlit::MatrixDimensions::from_pairs([("row", 2), ("col", 2)])).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::MatrixBlockDescriptor::field:tile@c050a6f49669bcf3",
        valid { let block = GridMatrix::spec().matrix_blocks()[0]; assert_eq!(block.tile, <GridCell as varlit::VarlitMatrixBlock>::TILE); Ok(()) },
        invalid { let mut block = GridMatrix::spec().matrix_blocks()[0]; block.tile = [0, 0]; assert_eq!(block.effective_tile(), varlit::__private::matrix_default_tile(block.slot_stride)); Ok(()) }
    ),
    contract!("core/format.rs::format::MatrixBlockDescriptor::fn:effective_tile@d71091fed53bd8ec",
        valid { let mut block = GridMatrix::spec().matrix_blocks()[0]; block.tile = [2, 16]; assert_eq!(block.effective_tile(), [2, 16]); Ok(()) },
        invalid { let mut block = GridMatrix::spec().matrix_blocks()[0]; block.tile = [0, 0]; assert_eq!(block.effective_tile(), varlit::__private::matrix_default_tile(8)); Ok(()) }
    ),
    contract!("core/format.rs::format::const:MATRIX_DEFAULT_TILE_BYTES@b9a2af4bbecf07a5",
        valid { let [rows, cols] = varlit::__private::matrix_default_tile(8); assert!(rows * cols * 12 <= varlit::__private::MATRIX_DEFAULT_TILE_BYTES); Ok(()) },
        invalid { let [rows, cols] = varlit::__private::matrix_default_tile(8); assert!(2 * rows * cols * 12 > varlit::__private::MATRIX_DEFAULT_TILE_BYTES); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:MATRIX_DEFAULT_TILE_BYTES@b98a4590a375ba4f",
        valid { assert_eq!(varlit::__private::MATRIX_DEFAULT_TILE_BYTES, 64 * 1024); Ok(()) },
        invalid { assert_ne!(varlit::__private::MATRIX_DEFAULT_TILE_BYTES, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::const:MATRIX_MAX_TILE_BYTES@3758a23cbceb72d3",
        valid { assert_eq!(varlit::MATRIX_MAX_TILE_BYTES, 64 << 20); Ok(()) },
        invalid { let spec = GridMatrix::spec(); let mut block = spec.matrix_blocks()[0]; block.tile = [1 << 10, 1 << 10]; block.slot_stride = 4096; static BLOCKS: std::sync::OnceLock<[varlit::MatrixBlockDescriptor; 1]> = std::sync::OnceLock::new(); let blocks: &'static [varlit::MatrixBlockDescriptor] = BLOCKS.get_or_init(|| [block]); assert!(block.tile[0] * block.tile[1] * (block.slot_stride + 4) > varlit::MATRIX_MAX_TILE_BYTES); assert!(spec.with_matrix_spec(spec.matrix_dimensions(), spec.matrix_commits(), blocks).validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:MATRIX_MAX_TILE_BYTES@a26404714d801561",
        valid { assert!(varlit::MATRIX_MAX_TILE_BYTES >= varlit::__private::MATRIX_DEFAULT_TILE_BYTES); Ok(()) },
        invalid { assert_ne!(varlit::MATRIX_MAX_TILE_BYTES, 0); Ok(()) }
    ),
    contract!("core/format.rs::format::const:MATRIX_MAX_TILE_CELLS@0e019ae78f1f5728",
        valid { assert_eq!(varlit::MATRIX_MAX_TILE_CELLS, 1 << 20); Ok(()) },
        invalid { let [rows, cols] = varlit::__private::matrix_default_tile(1); assert!(rows * cols <= varlit::MATRIX_MAX_TILE_CELLS); Ok(()) }
    ),
    contract!("core/lib.rs::::export:MATRIX_MAX_TILE_CELLS@bf6f68e4d7f4aad3",
        valid { assert!(varlit::MATRIX_MAX_TILE_CELLS > 0); Ok(()) },
        invalid { assert_ne!(varlit::MATRIX_MAX_TILE_CELLS, u64::MAX); Ok(()) }
    ),
    contract!("core/format.rs::format::fn:matrix_default_tile@0ae457ac2f48df49",
        valid { assert_eq!(varlit::__private::matrix_default_tile(1024), [4, 8]); assert_eq!(varlit::__private::matrix_default_tile(4), [64, 128]); Ok(()) },
        invalid { assert_eq!(varlit::__private::matrix_default_tile(1 << 20), [1, 1]); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:matrix_default_tile@917729019e7439bb",
        valid { assert_eq!(varlit::__private::matrix_default_tile(8), <GridCell as varlit::VarlitMatrixBlock>::TILE); Ok(()) },
        invalid { assert_ne!(varlit::__private::matrix_default_tile(8), [0, 0]); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitMatrixBlock::const:TILE@3ef62d55ffd757ff",
        valid { assert_eq!(<GridCell as varlit::VarlitMatrixBlock>::TILE, varlit::__private::matrix_default_tile(8)); Ok(()) },
        invalid { assert_ne!(<GridCell as varlit::VarlitMatrixBlock>::TILE, [0, 0]); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:inline_block_tokens@189781c1da695851", generated "write_grid_cell",
        valid { let directory = private_tempdir::private_tempdir()?; let mut writer = GridMatrix::create_writer_with_dims(directory.path().join("g"), GridMatrixDims { row: 2, col: 2 })?; writer.write_grid_cell(GridCellKey { row: 1, col: 1 }, &GridCell { value: 5 })?; writer.commit_grid_cell(GridCellKey { row: 1, col: 1 })?; assert_eq!(writer.grid_cell_status(GridCellKey { row: 1, col: 1 })?, varlit::MatrixCellStatus::Committed); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let mut writer = GridMatrix::create_writer_with_dims(directory.path().join("g"), GridMatrixDims { row: 2, col: 2 })?; assert!(matches!(writer.write_grid_cell(GridCellKey { row: 2, col: 0 }, &GridCell { value: 5 }), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadLimits::macro:read_limit_setters@679cbfe7582ca30b", generated "with_max_mmap_len",
        valid { let limits = varlit::ReadLimits::STANDARD.with_max_mmap_len(4096); assert_eq!(limits.max_mmap_len, varlit::ReadLimit::Finite(4096)); assert_eq!(limits.max_records, varlit::ReadLimits::STANDARD.max_records); Ok(()) },
        invalid { let limits = varlit::ReadLimits::STANDARD.with_max_mmap_len(0); assert_ne!(limits.max_mmap_len, varlit::ReadLimits::STANDARD.max_mmap_len); assert_eq!(limits.max_records, varlit::ReadLimits::STANDARD.max_records); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:read_limits_tokens@529e60dba7c08cba", generated "spec",
        valid { let limits = GridMatrix::spec().read_limits(); assert_eq!(limits.max_mmap_len, varlit::ReadLimits::MISSING.max_mmap_len); assert_eq!(limits, varlit::ReadLimits::MISSING); Ok(()) },
        invalid { let limits = GridMatrix::spec().read_limits().with_max_records(0); assert_ne!(limits, GridMatrix::spec().read_limits()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:matrix_spec_tokens@383f344053ea4f0e", generated "spec",
        valid { let spec = GridMatrix::spec(); assert_eq!(spec.matrix_blocks()[0].effective_tile(), <GridCell as varlit::VarlitMatrixBlock>::TILE); spec.validate()?; Ok(()) },
        invalid { let spec = GridMatrix::spec(); assert_eq!(spec.matrix_blocks().len(), 1); assert!(spec.with_growing_matrix_dimension("no-such-dimension", 4).validate().is_err()); Ok(()) }
    ),
    contract!("macros/modules/format_parse.rs::format_parse::generator:parse_inline_block@aa9dcfb4701e29a4", generated "spec",
        valid { assert_eq!(GridMatrix::spec().matrix_blocks()[0].category, "data"); Ok(()) },
        invalid { assert_ne!(GridMatrix::spec().matrix_blocks()[0].tile, [0, 0]); Ok(()) }
    ),
    contract!("core/matrix_bulk.rs::file::matrix_bulk::VarlitFile::fn:read_matrix_region_into@4da15e3526589c4b",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 4]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?; assert_eq!(page.filled, 4); assert_eq!(out[3].value, 12); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 4]; assert!(matches!(handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/matrix_bulk.rs::file::matrix_bulk::VarlitFile::fn:read_matrix_region_from@c481feaf33f56499",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 1]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?; let page = handle.read_matrix_region_from::<GridCell>(page.next.expect("one more"), &mut out)?; assert_eq!((page.filled, page.next), (1, None)); assert_eq!(out[0].value, 12); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 1]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(0, 0..2), &mut out)?; assert!(matches!(handle.read_matrix_region_from::<GridCell>(page.next.expect("one more"), &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/matrix_bulk.rs::file::matrix_bulk::VarlitFile::fn:read_matrix_region_bytes_into@bdafe560b173747a",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = [0u8; 16]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(1, 0..2), &mut out)?; assert_eq!(page.filled, 2); assert_eq!(u64::from_le_bytes(out[8..].try_into().unwrap()), 12); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = [0u8; 7]; assert!(handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(1, 0..2), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/matrix_bulk.rs::file::matrix_bulk::VarlitFile::fn:read_matrix_region_bytes_from@4a865dcde776b98c",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = [0u8; 8]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(0, 0..2), &mut out)?; let page = handle.read_matrix_region_bytes_from::<GridCell>(page.next.expect("one more"), &mut out)?; assert_eq!(page.filled, 1); assert_eq!(u64::from_le_bytes(out), 11); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = [0u8; 8]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(0, 0..2), &mut out)?; let mut short = [0u8; 3]; assert!(handle.read_matrix_region_bytes_from::<GridCell>(page.next.expect("one more"), &mut short).is_err()); Ok(()) }
    ),
    contract!("core/matrix_bulk.rs::file::matrix_bulk::VarlitFile::fn:read_matrix_cells_into@8dfe438a869a865c",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 3]; handle.read_matrix_cells_into::<GridCell>(&[varlit::MatrixKey::new(1, 1), varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out)?; assert_eq!((out[0].value, out[1].value, out[2].value), (12, 1, 12)); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 2]; assert!(matches!(handle.read_matrix_cells_into::<GridCell>(&[varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/matrix_bulk.rs::file::matrix_bulk::VarlitFile::fn:read_matrix_cells_bytes_into@d762fe311ef72bc1",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = [0u8; 16]; handle.read_matrix_cells_bytes_into::<GridCell>(&[varlit::MatrixKey::new(1, 0), varlit::MatrixKey::new(0, 1)], &mut out)?; assert_eq!(u64::from_le_bytes(out[..8].try_into()?), 11); assert_eq!(u64::from_le_bytes(out[8..].try_into()?), 2); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_readonly(&path)?; let mut out = [0u8; 8]; assert!(matches!(handle.read_matrix_cells_bytes_into::<GridCell>(&[varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out), Err(varlit::Error::MatrixSizeMismatch { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_cells_into@8dfe438a869a865c",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 3]; handle.read_matrix_cells_into::<GridCell>(&[varlit::MatrixKey::new(1, 1), varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out)?; assert_eq!((out[0].value, out[1].value, out[2].value), (12, 1, 12)); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 2]; assert!(matches!(handle.read_matrix_cells_into::<GridCell>(&[varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_cells_bytes_into@d762fe311ef72bc1",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 16]; handle.read_matrix_cells_bytes_into::<GridCell>(&[varlit::MatrixKey::new(1, 0), varlit::MatrixKey::new(0, 1)], &mut out)?; assert_eq!(u64::from_le_bytes(out[..8].try_into()?), 11); assert_eq!(u64::from_le_bytes(out[8..].try_into()?), 2); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; assert!(matches!(handle.read_matrix_cells_bytes_into::<GridCell>(&[varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out), Err(varlit::Error::MatrixSizeMismatch { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_cells_into@8dfe438a869a865c",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 3]; handle.read_matrix_cells_into::<GridCell>(&[varlit::MatrixKey::new(1, 1), varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out)?; assert_eq!((out[0].value, out[1].value, out[2].value), (12, 1, 12)); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 2]; assert!(matches!(handle.read_matrix_cells_into::<GridCell>(&[varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_cells_bytes_into@d762fe311ef72bc1",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = [0u8; 16]; handle.read_matrix_cells_bytes_into::<GridCell>(&[varlit::MatrixKey::new(1, 0), varlit::MatrixKey::new(0, 1)], &mut out)?; assert_eq!(u64::from_le_bytes(out[..8].try_into()?), 11); assert_eq!(u64::from_le_bytes(out[8..].try_into()?), 2); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = [0u8; 8]; assert!(matches!(handle.read_matrix_cells_bytes_into::<GridCell>(&[varlit::MatrixKey::new(0, 0), varlit::MatrixKey::new(1, 1)], &mut out), Err(varlit::Error::MatrixSizeMismatch { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:is_chunked@4bce4029df21c02e",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; assert!(entries[0].is_chunked()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; assert!(!entries[1].is_chunked()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:decode_field@d5ee0e20ba2e2979",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert_eq!(h.decode_field::<u64>(&e, view.id)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert!(matches!(h.decode_field::<String>(&e, view.id), Err(varlit::Error::WireTypeMismatch { .. }))); assert!(h.decode_field::<Vec<u8>>(&e, view.bytes).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_record_from@2f15527b6011740f",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; let page = h.read_record_from(page.next.expect("more"), &mut out)?; assert_eq!(page.filled, 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert!(matches!(h.read_record_from(page.next.expect("more"), &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_record_into@884eefd26c76923f",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert_eq!(page.filled, 4096); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); assert!(matches!(h.read_record_into(&e, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_span_into@b70f6ce39bf190ae",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let mut out = vec![0u8; 1000]; let page = h.read_span_into(&e, view.bytes.data()?, &mut out)?; assert_eq!(page.filled, 1000); assert_eq!(out[999], (999 % 251) as u8); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert!(matches!(h.read_span_into(&e, view.bytes, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:view_block@4650df2a0bb91c7c",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let view: ChunkBlobView = h.view_block::<ChunkBlob>(&e)?; assert_eq!(h.decode_field::<u64>(&e, view.id)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let wrong = varlit::RecordIndexEntry::EMPTY; assert!(h.view_block::<ChunkBlob>(&wrong).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:decode_field@d5ee0e20ba2e2979",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert_eq!(h.decode_field::<u64>(&e, view.id)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert!(matches!(h.decode_field::<String>(&e, view.id), Err(varlit::Error::WireTypeMismatch { .. }))); assert!(h.decode_field::<Vec<u8>>(&e, view.bytes).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_record_from@2f15527b6011740f",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; let page = h.read_record_from(page.next.expect("more"), &mut out)?; assert_eq!(page.filled, 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert!(matches!(h.read_record_from(page.next.expect("more"), &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_record_into@884eefd26c76923f",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert_eq!(page.filled, 4096); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); assert!(matches!(h.read_record_into(&e, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_span_into@b70f6ce39bf190ae",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let mut out = vec![0u8; 1000]; let page = h.read_span_into(&e, view.bytes.data()?, &mut out)?; assert_eq!(page.filled, 1000); assert_eq!(out[999], (999 % 251) as u8); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert!(matches!(h.read_span_into(&e, view.bytes, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:view_block@4650df2a0bb91c7c",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let view: ChunkBlobView = h.view_block::<ChunkBlob>(&e)?; assert_eq!(h.decode_field::<u64>(&e, view.id)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_writer(&path)?; let e = entries[0].clone(); let wrong = varlit::RecordIndexEntry::EMPTY; assert!(h.view_block::<ChunkBlob>(&wrong).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:FIELD_INLINE@fdc86922091ac192",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.id.len() as usize <= varlit::__private::FIELD_INLINE && view.id.inline_bytes().is_some()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.bytes.len() as usize > varlit::__private::FIELD_INLINE && view.bytes.inline_bytes().is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:FieldSpan@ceb6c48bf51dc57e",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let span: varlit::FieldSpan = view.id; assert_eq!(h.decode_field::<u64>(&e, span)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let span: varlit::FieldSpan = view.bytes; assert!(h.decode_field::<u64>(&e, span).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:FieldWalk@66de5867d4edeaaf",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let id = view.id; let bytes = view.bytes; let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; let w: varlit::__private::FieldWalk<'_> = &mut walk; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(w)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let id = view.id; let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(1, id) }; let w: varlit::__private::FieldWalk<'_> = &mut walk; assert!(<ChunkBlob as varlit::VarlitView>::view_from_fields(w).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:RecordCursor@e8b43d67da8633b0",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert_eq!(cursor.offset(), 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert!(matches!(h.read_record_from(cursor, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); assert_eq!(cursor.offset(), 4096); Ok(()) }
    ),
    contract!("core/file.rs::file::export:RecordPage@422233ae43e3fe39",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page: varlit::RecordPage = h.read_record_into(&e, &mut out)?; assert_eq!(page.filled, 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let s = entries[1].clone(); let page: varlit::RecordPage = h.read_record_into(&s, &mut out)?; assert!(page.filled < 4096); assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:VarlitView@77de35f0a56fcdb5",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let again: <ChunkBlob as varlit::VarlitView>::View = h.view_block::<ChunkBlob>(&e)?; assert_eq!(again, view); let (id, bytes) = (view.id, view.bytes); let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut walk = |_visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { Ok(()) }; let refused: varlit::Result<<ChunkBlob as varlit::VarlitView>::View> = <ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk); assert!(matches!(refused, Err(varlit::Error::MissingField { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::export:view_set@9b4a65a3eb812b94",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut slot = None; varlit::__private::view_set(&mut slot, view.id)?; assert_eq!(slot, Some(view.id)); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut slot = Some(view.id); assert!(varlit::__private::view_set(&mut slot, view.id).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::export:view_wire_mismatch@946433594595f7e6",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(matches!(varlit::__private::view_wire_mismatch("id", varlit::WireType::U64, varlit::WireType::Bytes), varlit::Error::WireTypeMismatch { field: "id", .. })); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let made = varlit::__private::view_wire_mismatch("field", varlit::WireType::String, varlit::WireType::U64); let got = h.decode_field::<String>(&e, view.id).expect_err("refused"); assert_eq!(got.to_string(), made.to_string()); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::RecordCursor::fn:end@21d37496e7dbbeb4",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert_eq!(cursor.end(), u64::MAX); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let view = h.view_block::<ChunkBlob>(&e)?; let data = view.bytes.data()?; let cursor = h.read_span_into(&e, data, &mut out)?.next.expect("more"); assert_eq!(cursor.end(), data.offset() + data.len()); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::RecordCursor::fn:offset@eeb5edcd950f95fa",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert_eq!(cursor.offset(), 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert!(matches!(h.read_record_from(cursor, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); assert_eq!(cursor.offset(), 4096); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::RecordCursor::fn:record_offset@be378c80bd931ee8",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert_eq!(cursor.record_offset(), e.record_offset()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let cursor = h.read_span_into(&e, view.bytes.data()?, &mut out)?.next.expect("more"); assert_ne!(cursor.record_offset(), s.record_offset()); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::RecordPage::field:end@4d35d3193e8d66f2",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert!(page.end > 200_000); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let view = h.view_block::<ChunkBlob>(&e)?; let page = h.read_span_into(&e, view.id, &mut out)?; assert_eq!(page.end, view.id.offset() + view.id.len()); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::RecordPage::field:filled@d978be71270b16c1",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page: varlit::RecordPage = h.read_record_into(&e, &mut out)?; assert_eq!(page.filled, 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let s = entries[1].clone(); let page: varlit::RecordPage = h.read_record_into(&s, &mut out)?; assert!(page.filled < 4096); assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::RecordPage::field:next@cc5364f0b6d8a819",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let s = entries[1].clone(); let page = h.read_record_into(&s, &mut out)?; assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::VarlitFile::fn:read_record_from@2f15527b6011740f",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; let page = h.read_record_from(page.next.expect("more"), &mut out)?; assert_eq!(page.filled, 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert!(matches!(h.read_record_from(page.next.expect("more"), &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::VarlitFile::fn:read_record_into@884eefd26c76923f",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page = h.read_record_into(&e, &mut out)?; assert_eq!(page.filled, 4096); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); assert!(matches!(h.read_record_into(&e, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::struct:RecordCursor@cbf29ce484222325",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert_eq!(cursor.offset(), 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert!(matches!(h.read_record_from(cursor, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); assert_eq!(cursor.offset(), 4096); Ok(()) }
    ),
    contract!("core/file/record_read.rs::file::record_read::struct:RecordPage@cbf29ce484222325",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page: varlit::RecordPage = h.read_record_into(&e, &mut out)?; assert_eq!(page.filled, 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let s = entries[1].clone(); let page: varlit::RecordPage = h.read_record_into(&s, &mut out)?; assert!(page.filled < 4096); assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::FieldSpan::fn:data@667e96fcaefbfeec",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert_eq!(view.bytes.data()?.len(), 200_000); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.id.data().is_err()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::FieldSpan::fn:inline_bytes@576d43629dcdecd4",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert_eq!(view.id.inline_bytes(), Some(&1u64.to_le_bytes()[..])); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.bytes.inline_bytes().is_none()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::FieldSpan::fn:is_empty@2db41bc361487a64",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(short.bytes.data()?.is_empty()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(!view.bytes.data()?.is_empty()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::FieldSpan::fn:len@0f492946bc24be78",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert_eq!(view.id.len(), 8); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert_eq!(view.bytes.len(), 200_008); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::FieldSpan::fn:offset@2aa8e0d8f7cb616c",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.bytes.offset() > view.id.offset()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert_eq!(view.bytes.data()?.offset(), view.bytes.offset() + 8); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::FieldSpan::fn:wire_type@cec14d111df8ea19",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert_eq!(view.id.wire_type(), varlit::WireType::U64); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert_eq!(view.bytes.wire_type(), varlit::WireType::Bytes); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::VarlitFile::fn:decode_field@d5ee0e20ba2e2979",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert_eq!(h.decode_field::<u64>(&e, view.id)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert!(matches!(h.decode_field::<String>(&e, view.id), Err(varlit::Error::WireTypeMismatch { .. }))); assert!(h.decode_field::<Vec<u8>>(&e, view.bytes).is_err()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::VarlitFile::fn:read_span_into@7ac6f8c73d15a26d",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let mut out = vec![0u8; 1000]; let page = h.read_span_into(&e, view.bytes.data()?, &mut out)?; assert_eq!(page.filled, 1000); assert_eq!(out[999], (999 % 251) as u8); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let view = h.view_block::<ChunkBlob>(&e)?; assert!(matches!(h.read_span_into(&e, view.bytes, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::VarlitFile::fn:view_block@4650df2a0bb91c7c",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let view: ChunkBlobView = h.view_block::<ChunkBlob>(&e)?; assert_eq!(h.decode_field::<u64>(&e, view.id)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_readonly(&path)?; let e = entries[0].clone(); let wrong = varlit::RecordIndexEntry::EMPTY; assert!(h.view_block::<ChunkBlob>(&wrong).is_err()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::VarlitView::fn:view_from_fields@c3920b0384088ef1",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let again: <ChunkBlob as varlit::VarlitView>::View = h.view_block::<ChunkBlob>(&e)?; assert_eq!(again, view); let (id, bytes) = (view.id, view.bytes); let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut walk = |_visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { Ok(()) }; let refused: varlit::Result<<ChunkBlob as varlit::VarlitView>::View> = <ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk); assert!(matches!(refused, Err(varlit::Error::MissingField { .. }))); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::VarlitView::type:View@fd2fbe088eee5ef7",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let again: <ChunkBlob as varlit::VarlitView>::View = h.view_block::<ChunkBlob>(&e)?; assert_eq!(again, view); let (id, bytes) = (view.id, view.bytes); let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut walk = |_visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { Ok(()) }; let refused: varlit::Result<<ChunkBlob as varlit::VarlitView>::View> = <ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk); assert!(matches!(refused, Err(varlit::Error::MissingField { .. }))); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::const:FIELD_INLINE@90ada0a7acd81e58",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.id.len() as usize <= varlit::__private::FIELD_INLINE && view.id.inline_bytes().is_some()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.bytes.len() as usize > varlit::__private::FIELD_INLINE && view.bytes.inline_bytes().is_none()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::fn:view_set@5bce7c591d3cb2c4",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut slot = None; varlit::__private::view_set(&mut slot, view.id)?; assert_eq!(slot, Some(view.id)); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut slot = Some(view.id); assert!(varlit::__private::view_set(&mut slot, view.id).is_err()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::fn:view_wire_mismatch@d99af80b447d0bb3",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(matches!(varlit::__private::view_wire_mismatch("id", varlit::WireType::U64, varlit::WireType::Bytes), varlit::Error::WireTypeMismatch { field: "id", .. })); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let made = varlit::__private::view_wire_mismatch("field", varlit::WireType::String, varlit::WireType::U64); let got = h.decode_field::<String>(&e, view.id).expect_err("refused"); assert_eq!(got.to_string(), made.to_string()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::struct:FieldSpan@cbf29ce484222325",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let span: varlit::FieldSpan = view.id; assert_eq!(h.decode_field::<u64>(&e, span)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let span: varlit::FieldSpan = view.bytes; assert!(h.decode_field::<u64>(&e, span).is_err()); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::trait:VarlitView@cbf29ce484222325",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let again: <ChunkBlob as varlit::VarlitView>::View = h.view_block::<ChunkBlob>(&e)?; assert_eq!(again, view); let (id, bytes) = (view.id, view.bytes); let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut walk = |_visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { Ok(()) }; let refused: varlit::Result<<ChunkBlob as varlit::VarlitView>::View> = <ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk); assert!(matches!(refused, Err(varlit::Error::MissingField { .. }))); Ok(()) }
    ),
    contract!("core/file/record_view.rs::file::record_view::type:FieldWalk@e84110449fdafe05",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let id = view.id; let bytes = view.bytes; let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; let w: varlit::__private::FieldWalk<'_> = &mut walk; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(w)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let id = view.id; let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(1, id) }; let w: varlit::__private::FieldWalk<'_> = &mut walk; assert!(<ChunkBlob as varlit::VarlitView>::view_from_fields(w).is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:FIELD_INLINE@4ae7fbb01f4ca52c",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.id.len() as usize <= varlit::__private::FIELD_INLINE && view.id.inline_bytes().is_some()); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(view.bytes.len() as usize > varlit::__private::FIELD_INLINE && view.bytes.inline_bytes().is_none()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:FieldSpan@7f1b462764053117",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let span: varlit::FieldSpan = view.id; assert_eq!(h.decode_field::<u64>(&e, span)?, 1); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let span: varlit::FieldSpan = view.bytes; assert!(h.decode_field::<u64>(&e, span).is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:FieldWalk@d98282ccad7857a1",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let id = view.id; let bytes = view.bytes; let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; let w: varlit::__private::FieldWalk<'_> = &mut walk; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(w)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let id = view.id; let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(1, id) }; let w: varlit::__private::FieldWalk<'_> = &mut walk; assert!(<ChunkBlob as varlit::VarlitView>::view_from_fields(w).is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:RecordCursor@cd539acc0915f4da",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert_eq!(cursor.offset(), 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let cursor: varlit::RecordCursor = h.read_record_into(&e, &mut out)?.next.expect("more"); assert!(matches!(h.read_record_from(cursor, &mut []), Err(varlit::Error::BufferTooSmall { .. }))); assert_eq!(cursor.offset(), 4096); Ok(()) }
    ),
    contract!("core/lib.rs::::export:RecordPage@1403639b9b072173",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let page: varlit::RecordPage = h.read_record_into(&e, &mut out)?; assert_eq!(page.filled, 4096); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let mut out = vec![0u8; 4096]; let s = entries[1].clone(); let page: varlit::RecordPage = h.read_record_into(&s, &mut out)?; assert!(page.filled < 4096); assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:VarlitView@63b03dd6a50f9fa2",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let again: <ChunkBlob as varlit::VarlitView>::View = h.view_block::<ChunkBlob>(&e)?; assert_eq!(again, view); let (id, bytes) = (view.id, view.bytes); let mut walk = |visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { visit(1, id)?; visit(2, bytes) }; assert_eq!(<ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk)?, view); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut walk = |_visit: &mut dyn FnMut(u32, varlit::FieldSpan) -> varlit::Result<()>| -> varlit::Result<()> { Ok(()) }; let refused: varlit::Result<<ChunkBlob as varlit::VarlitView>::View> = <ChunkBlob as varlit::VarlitView>::view_from_fields(&mut walk); assert!(matches!(refused, Err(varlit::Error::MissingField { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:view_set@68f87b2a2b898756",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut slot = None; varlit::__private::view_set(&mut slot, view.id)?; assert_eq!(slot, Some(view.id)); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let mut slot = Some(view.id); assert!(varlit::__private::view_set(&mut slot, view.id).is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:view_wire_mismatch@eb4534ae847665b0",
        valid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; assert!(matches!(varlit::__private::view_wire_mismatch("id", varlit::WireType::U64, varlit::WireType::Bytes), varlit::Error::WireTypeMismatch { field: "id", .. })); Ok(()) },
        invalid { let (_d, path) = chunk_fixture()?; let entries = chunk_entries(&path)?; let h = ChunkFmt::spec().open_reader(&path)?; let e = entries[0].clone(); let s = entries[1].clone(); let view = h.view_block::<ChunkBlob>(&e)?; let short = h.view_block::<ChunkBlob>(&s)?; let made = varlit::__private::view_wire_mismatch("field", varlit::WireType::String, varlit::WireType::U64); let got = h.decode_field::<String>(&e, view.id).expect_err("refused"); assert_eq!(got.to_string(), made.to_string()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_region_into@4da15e3526589c4b",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 4]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?; assert_eq!(page.filled, 4); assert_eq!(out[3].value, 12); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 4]; assert!(matches!(handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_region_from@c481feaf33f56499",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 1]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?; let page = handle.read_matrix_region_from::<GridCell>(page.next.expect("one more"), &mut out)?; assert_eq!((page.filled, page.next), (1, None)); assert_eq!(out[0].value, 12); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 1]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(0, 0..2), &mut out)?; assert!(matches!(handle.read_matrix_region_from::<GridCell>(page.next.expect("one more"), &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_region_bytes_into@bdafe560b173747a",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 16]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(1, 0..2), &mut out)?; assert_eq!(page.filled, 2); assert_eq!(u64::from_le_bytes(out[8..].try_into().unwrap()), 12); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 7]; assert!(handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(1, 0..2), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_region_bytes_from@4a865dcde776b98c",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(0, 0..2), &mut out)?; let page = handle.read_matrix_region_bytes_from::<GridCell>(page.next.expect("one more"), &mut out)?; assert_eq!(page.filled, 1); assert_eq!(u64::from_le_bytes(out), 11); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(0, 0..2), &mut out)?; let mut short = [0u8; 3]; assert!(handle.read_matrix_region_bytes_from::<GridCell>(page.next.expect("one more"), &mut short).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_region_into@4da15e3526589c4b",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 4]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?; assert_eq!(page.filled, 4); assert_eq!(out[3].value, 12); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 4]; assert!(matches!(handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_region_from@c481feaf33f56499",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 1]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?; let page = handle.read_matrix_region_from::<GridCell>(page.next.expect("one more"), &mut out)?; assert_eq!((page.filled, page.next), (1, None)); assert_eq!(out[0].value, 12); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 1]; let page = handle.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(0, 0..2), &mut out)?; assert!(matches!(handle.read_matrix_region_from::<GridCell>(page.next.expect("one more"), &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_region_bytes_into@bdafe560b173747a",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = [0u8; 16]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(1, 0..2), &mut out)?; assert_eq!(page.filled, 2); assert_eq!(u64::from_le_bytes(out[8..].try_into().unwrap()), 12); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = [0u8; 7]; assert!(handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(1, 0..2), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_region_bytes_from@4a865dcde776b98c",
        valid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = [0u8; 8]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(0, 0..2), &mut out)?; let page = handle.read_matrix_region_bytes_from::<GridCell>(page.next.expect("one more"), &mut out)?; assert_eq!(page.filled, 1); assert_eq!(u64::from_le_bytes(out), 11); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let handle = GridMatrix::spec().open_writer(&path)?; let mut out = [0u8; 8]; let page = handle.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::column(0, 0..2), &mut out)?; let mut short = [0u8; 3]; assert!(handle.read_matrix_region_bytes_from::<GridCell>(page.next.expect("one more"), &mut short).is_err()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::struct:MatrixRegion@cbf29ce484222325",
        valid { let region: varlit::MatrixRegion = varlit::MatrixRegion::new(1..3, 2..5); assert_eq!(region.cells(), Some(6)); Ok(()) },
        invalid { let region: varlit::MatrixRegion = varlit::MatrixRegion::new(3..3, 0..1); assert!(region.is_empty()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:MatrixRegion@350f1d5f47059edf",
        valid { assert_eq!(varlit::MatrixRegion::row(2, 0..4).cells(), Some(4)); Ok(()) },
        invalid { assert_eq!(varlit::MatrixRegion::new(0..0, 0..9).cells(), Some(0)); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::field:row_start@4d35d3193e8d66f2",
        valid { assert_eq!(varlit::MatrixRegion::new(1..3, 2..5).row_start, 1); Ok(()) },
        invalid { assert_ne!(varlit::MatrixRegion::column(4, 0..2).row_start, 4); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::field:row_end@4d35d3193e8d66f2",
        valid { assert_eq!(varlit::MatrixRegion::new(1..3, 2..5).row_end, 3); Ok(()) },
        invalid { assert_eq!(varlit::MatrixRegion::row(7, 0..1).row_end, 8); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::field:col_start@4d35d3193e8d66f2",
        valid { assert_eq!(varlit::MatrixRegion::new(1..3, 2..5).col_start, 2); Ok(()) },
        invalid { assert_ne!(varlit::MatrixRegion::row(4, 0..2).col_start, 4); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::field:col_end@4d35d3193e8d66f2",
        valid { assert_eq!(varlit::MatrixRegion::new(1..3, 2..5).col_end, 5); Ok(()) },
        invalid { assert_eq!(varlit::MatrixRegion::column(7, 0..1).col_end, 8); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::fn:new@373d177e82b24490",
        valid { let region = varlit::MatrixRegion::new(1..3, 2..5); assert!(region.contains(varlit::MatrixKey::new(2, 4))); Ok(()) },
        invalid { let region = varlit::MatrixRegion::new(1..3, 2..5); assert!(!region.contains(varlit::MatrixKey::new(3, 4))); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::fn:row@0880e25407281221",
        valid { assert_eq!(varlit::MatrixRegion::row(4, 1..3), varlit::MatrixRegion::new(4..5, 1..3)); Ok(()) },
        invalid { assert!(varlit::MatrixRegion::row(4, 3..3).is_empty()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::fn:column@ec52338497b1c667",
        valid { assert_eq!(varlit::MatrixRegion::column(4, 1..3), varlit::MatrixRegion::new(1..3, 4..5)); Ok(()) },
        invalid { assert!(varlit::MatrixRegion::column(4, 3..1).is_empty()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::fn:is_empty@2db41bc361487a64",
        valid { assert!(!varlit::MatrixRegion::new(0..1, 0..1).is_empty()); Ok(()) },
        invalid { assert!(varlit::MatrixRegion::new(0..1, 1..1).is_empty()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::fn:contains@82d4a926cc60385e",
        valid { assert!(varlit::MatrixRegion::new(0..2, 0..2).contains(varlit::MatrixKey::new(1, 1))); Ok(()) },
        invalid { assert!(!varlit::MatrixRegion::new(0..2, 0..2).contains(varlit::MatrixKey::new(1, 2))); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::fn:cells@b2111673dbaca2d3",
        valid { assert_eq!(varlit::MatrixRegion::new(0..3, 0..4).cells(), Some(12)); Ok(()) },
        invalid { assert_eq!(varlit::MatrixRegion::new(0..u64::MAX, 0..u64::MAX).cells(), None); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixRegion::fn:first@3bae251c3b893b1c",
        valid { assert_eq!(varlit::MatrixRegion::new(3..4, 5..6).first(), varlit::MatrixKey::new(3, 5)); Ok(()) },
        invalid { assert_ne!(varlit::MatrixRegion::new(3..4, 5..6).first(), varlit::MatrixKey::new(0, 0)); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::struct:MatrixCursor@cbf29ce484222325",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 1]; let cursor: varlit::MatrixCursor = reader.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(0, 0..2), &mut out)?.next.expect("one more"); assert_eq!(cursor.next_key(), varlit::MatrixKey::new(0, 1)); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = vec![<GridCell as varlit::VarlitEmpty>::empty(); 2]; let next: Option<varlit::MatrixCursor> = reader.read_matrix_region_into::<GridCell>(varlit::MatrixRegion::row(0, 0..2), &mut out)?.next; assert!(next.is_none()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:MatrixCursor@5028a4937a026b65",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let cursor: Option<varlit::MatrixCursor> = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(0, 0..2), &mut out)?.next; assert!(cursor.is_some()); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 16]; let cursor: Option<varlit::MatrixCursor> = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(0, 0..2), &mut out)?.next; assert!(cursor.is_none()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixCursor::fn:next_key@18ebeabf320e997f",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let cursor = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?.next.expect("more"); assert_eq!(cursor.next_key(), varlit::MatrixKey::new(0, 1)); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 16]; let cursor = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?.next.expect("more"); assert_ne!(cursor.next_key(), varlit::MatrixKey::new(0, 1)); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixCursor::fn:region@842e78e33c7c4223",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let region = varlit::MatrixRegion::new(0..2, 0..2); let cursor = reader.read_matrix_region_bytes_into::<GridCell>(region, &mut out)?.next.expect("more"); assert_eq!(cursor.region(), region); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let cursor = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?.next.expect("more"); assert_ne!(cursor.region(), varlit::MatrixRegion::row(0, 0..2)); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::struct:MatrixPage@cbf29ce484222325",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 32]; let page: varlit::MatrixPage = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?; assert_eq!(page.filled, 4); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 0]; let page: varlit::MatrixPage = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::new(0..2, 0..2), &mut out)?; assert_eq!(page.filled, 0); Ok(()) }
    ),
    contract!("core/lib.rs::::export:MatrixPage@be2a572cf08275fc",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let page: varlit::MatrixPage = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(1, 1..2), &mut out)?; assert!(page.next.is_none()); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; let page: varlit::MatrixPage = reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?; assert!(page.next.is_some()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixPage::field:filled@d978be71270b16c1",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 16]; assert_eq!(reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?.filled, 2); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; assert_ne!(reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?.filled, 2); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixPage::field:next@942956136eb7d815",
        valid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 8]; assert!(reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?.next.is_some()); Ok(()) },
        invalid { let (_directory, path) = full_grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = [0u8; 16]; assert!(reader.read_matrix_region_bytes_into::<GridCell>(varlit::MatrixRegion::row(1, 0..2), &mut out)?.next.is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_matrix_cell@b1223a9f317f6615",
        valid { let (_directory, path) = grid_fixture()?; let file = GridMatrix::spec().open_readonly(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); file.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out, GridCell { value: 11 }); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let file = GridMatrix::spec().open_readonly(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(5, 0), &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_cell@b1223a9f317f6615",
        valid { let (_directory, path) = grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out, GridCell { value: 11 }); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let reader = GridMatrix::spec().open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(matches!(reader.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(5, 0), &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_cell@b1223a9f317f6615",
        valid { let (_directory, path) = grid_fixture()?; let writer = GridMatrix::spec().open_writer(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out, GridCell { value: 11 }); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let writer = GridMatrix::spec().open_writer(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(matches!(writer.read_matrix_cell::<GridCell>(varlit::MatrixKey::new(5, 0), &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:matrix_reader_methods@f8eef4f5c4e48605", generated "grid_cell",
        valid { let (_directory, path) = grid_fixture()?; let reader = GridMatrix::open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); reader.grid_cell(GridCellKey { row: 0, col: 0 }, &mut out)?; assert_eq!(out, GridCell { value: 11 }); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let reader = GridMatrix::open_reader(&path)?; let mut out = <GridCell as varlit::VarlitEmpty>::empty(); assert!(matches!(reader.grid_cell(GridCellKey { row: 5, col: 0 }, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/experimental_matrix.rs::experimental_matrix::MatrixReader::fn:get@260ec515078f92a6",
        valid {
            // The module exists only under this feature; the gate runs with --all-features.
            #[cfg(feature = "experimental-matrix-reuse")]
            {
                use varlit::experimental_matrix::{MatrixOptions, MatrixWriter};
                let directory = private_tempdir::private_tempdir()?;
                let dims = || varlit::MatrixDimensions::from_pairs([("row", 4), ("col", 3)]);
                let options = MatrixOptions { reuse: true, rows_per_chunk: 4, ..MatrixOptions::default() };
                let mut writer = MatrixWriter::create(GridMatrix::spec().with_growing_matrix_dimension("row", 4), directory.path().join("reuse"), dims(), options)?;
                writer.put(varlit::MatrixKey::new(1, 2), &GridCell { value: 11 })?;
                writer.sync()?;
                let reader = writer.reader()?;
                let mut out = <GridCell as varlit::VarlitEmpty>::empty();
                reader.get::<GridCell>(varlit::MatrixKey::new(1, 2), &mut out)?;
                assert_eq!(out, GridCell { value: 11 });
            }
            Ok(())
        },
        invalid {
            #[cfg(feature = "experimental-matrix-reuse")]
            {
                use varlit::experimental_matrix::{MatrixOptions, MatrixWriter};
                let directory = private_tempdir::private_tempdir()?;
                let dims = || varlit::MatrixDimensions::from_pairs([("row", 4), ("col", 3)]);
                let options = MatrixOptions { reuse: true, rows_per_chunk: 4, ..MatrixOptions::default() };
                let mut writer = MatrixWriter::create(GridMatrix::spec().with_growing_matrix_dimension("row", 4), directory.path().join("reuse"), dims(), options)?;
                writer.put(varlit::MatrixKey::new(1, 2), &GridCell { value: 11 })?;
                writer.sync()?;
                let reader = writer.reader()?;
                let mut out = <GridCell as varlit::VarlitEmpty>::empty();
                assert!(reader.get::<GridCell>(varlit::MatrixKey::new(0, 9), &mut out).is_err());
            }
            Ok(())
        }
    ),
    // Single-barrier durable commits.
    contract!("core/format.rs::format::TransactionMarkerMode::variant:OnFlushSingleBarrier@5e8ea34cee9765a5",
        valid { let mode = varlit::TransactionMarkerMode::OnFlushSingleBarrier; let spec = BarrierProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(mode)); assert!(spec.commit_policy().marker_on_flush()); assert_eq!(single_barrier_probe(spec, false)?, [1, 2]); Ok(()) },
        invalid { let mode = varlit::TransactionMarkerMode::OnFlushSingleBarrier; let spec = BarrierProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(mode)); assert_eq!(single_barrier_probe(spec, true)?, [1]); let weak = spec.with_integrity_policy(varlit::IntegrityPolicy::Crc32); assert!(matches!(single_barrier_probe(weak, false).unwrap_err().downcast::<varlit::Error>().map(|e| *e), Ok(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/format.rs::format::TransactionMarkerMode::variant:ExplicitSingleBarrier@12dbc5c0f735e778",
        valid { let mode = varlit::TransactionMarkerMode::ExplicitSingleBarrier; let spec = BarrierProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(mode)); assert!(!spec.commit_policy().marker_on_flush()); assert_eq!(single_barrier_probe(spec, false)?, [1, 2]); Ok(()) },
        invalid { let mode = varlit::TransactionMarkerMode::ExplicitSingleBarrier; let spec = BarrierProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(mode)); assert_eq!(single_barrier_probe(spec, true)?, [1]); let weak = spec.with_integrity_policy(varlit::IntegrityPolicy::Crc32); assert!(matches!(single_barrier_probe(weak, false).unwrap_err().downcast::<varlit::Error>().map(|e| *e), Ok(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/format.rs::format::CommitPolicy::fn:single_barrier@1ee9aa2e9b5e0fb8",
        valid { let policy = varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::ExplicitSingleBarrier); assert!(policy.single_barrier()); assert!(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlushSingleBarrier).single_barrier()); assert_eq!(single_barrier_probe(BarrierProbe::spec().with_commit_policy(policy), false)?, [1, 2]); Ok(()) },
        invalid { for policy in [varlit::CommitPolicy::None, varlit::CommitPolicy::RecordFooter, varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlush), varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::Explicit)] { assert!(!policy.single_barrier()); } let weak = BarrierProbe::spec().with_integrity_policy(varlit::IntegrityPolicy::Crc32); assert!(weak.commit_policy().single_barrier()); assert!(matches!(single_barrier_probe(weak, false).unwrap_err().downcast::<varlit::Error>().map(|e| *e), Ok(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    // Linked commits.
    contract!("core/format.rs::format::TransactionMarkerMode::variant:OnFlushLinked@da74b25067e8afcf",
        valid { let spec = LinkedProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlushLinked)); assert!(spec.commit_policy().marker_on_flush() && spec.commit_policy().linked()); assert_eq!(linked_probe(spec)?, [1, 2]); Ok(()) },
        invalid { let spec = LinkedProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlushLinked)); assert!(linked_refused(spec)); Ok(()) }
    ),
    contract!("core/format.rs::format::TransactionMarkerMode::variant:ExplicitLinked@ab2f5a5813b135e4",
        valid { let spec = LinkedProbe::spec(); assert_eq!(spec.commit_policy(), varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::ExplicitLinked)); assert!(!spec.commit_policy().marker_on_flush()); assert_eq!(linked_probe(spec)?, [1, 2]); Ok(()) },
        invalid { let spec = LinkedProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::ExplicitLinked)); assert!(linked_refused(spec)); Ok(()) }
    ),
    contract!("core/format.rs::format::CommitPolicy::fn:linked@78a3c11cc69c92af",
        valid { assert!(LinkedProbe::spec().commit_policy().linked()); assert!(!LinkedProbe::spec().commit_policy().requires_record_footer()); Ok(()) },
        invalid { for policy in [varlit::CommitPolicy::None, varlit::CommitPolicy::RecordFooter, varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlush), varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::ExplicitSingleBarrier)] { assert!(!policy.linked()); } Ok(()) }
    ),
    contract!("core/format.rs::format::const:LINKED_COMMIT_BOUND@ba16d9f27cd1f304",
        valid { assert_eq!(varlit::LINKED_COMMIT_BOUND, 4 << 20); assert_eq!(linked_probe(LinkedProbe::spec())?, [1, 2]); Ok(()) },
        invalid { assert!(varlit::AnchorPolicy::DEFAULT.spacing().is_some_and(|(spacing, _)| varlit::LINKED_COMMIT_BOUND <= spacing)); assert!(linked_refused(LinkedProbe::spec())); Ok(()) }
    ),
    contract!("core/lib.rs::::export:LINKED_COMMIT_BOUND@4a5566b7b2e0345c",
        valid { assert_eq!(varlit::LINKED_COMMIT_BOUND, varlit_core::LINKED_COMMIT_BOUND); assert_eq!(linked_probe(LinkedProbe::spec())?, [1, 2]); Ok(()) },
        invalid { assert!(varlit::LINKED_COMMIT_BOUND > 0); assert!(linked_refused(LinkedProbe::spec())); Ok(()) }
    ),
    contract!("core/format.rs::format::enum:TransactionLimit@cbf29ce484222325",
        valid { assert_eq!(LimitProbe::spec().transaction_limit(), varlit::TransactionLimit::Bytes(4096)); let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Split { auto_commits, .. } if auto_commits > 0)); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { assert!(limit_refused(LimitProbe::spec(), varlit::TransactionLimit::Bytes(16))); Ok(()) }
    ),
    contract!("core/format.rs::format::TransactionLimit::variant:Bytes@729c199e53fd1550",
        valid { assert_eq!(varlit::TransactionLimit::Bytes(4096).bytes(), Some(4096)); let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Split { auto_commits, .. } if auto_commits > 0)); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { assert!(limit_refused(LimitProbe::spec(), varlit::TransactionLimit::Bytes(varlit::TransactionLimit::MIN_BYTES - 1))); Ok(()) }
    ),
    contract!("core/format.rs::format::TransactionLimit::variant:Unbounded@2ec2f34386026d8b",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec().with_transaction_limit(varlit::TransactionLimit::Unbounded), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_probe(LimitProbe::spec().with_transaction_limit(varlit::TransactionLimit::Unbounded), 1000, |f| f.sync())?; assert_eq!(outcome, varlit::CommitOutcome::NotCommitted); assert!(kept.is_empty()); Ok(()) }
    ),
    contract!("core/format.rs::format::TransactionLimit::const:DEFAULT@9bf943fe12274d1a",
        valid { assert_eq!(LinkedProbe::spec().transaction_limit(), varlit::TransactionLimit::DEFAULT); assert_eq!(varlit::TransactionLimit::DEFAULT.bytes(), Some(varlit::LINKED_COMMIT_BOUND)); let (outcome, _) = limit_probe(LimitProbe::spec().with_transaction_limit(varlit::TransactionLimit::DEFAULT), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); Ok(()) },
        invalid { assert_ne!(varlit::TransactionLimit::DEFAULT, varlit::TransactionLimit::Unbounded); assert!(LinkedProbe::spec().with_transaction_limit(varlit::TransactionLimit::DEFAULT).validate().is_ok()); assert!(limit_refused(LinkedProbe::spec(), varlit::TransactionLimit::Bytes(0))); Ok(()) }
    ),
    contract!("core/format.rs::format::TransactionLimit::const:MIN_BYTES@b211f07f5cb26cbf",
        valid { assert_eq!(varlit::TransactionLimit::MIN_BYTES, 4096); assert!(!limit_refused(LimitProbe::spec(), varlit::TransactionLimit::Bytes(varlit::TransactionLimit::MIN_BYTES))); Ok(()) },
        invalid { assert!(limit_refused(LimitProbe::spec(), varlit::TransactionLimit::Bytes(varlit::TransactionLimit::MIN_BYTES - 1))); Ok(()) }
    ),
    contract!("core/format.rs::format::TransactionLimit::fn:bytes@247e7ff5bd40eadb",
        valid { assert_eq!(varlit::TransactionLimit::Bytes(8192).bytes(), Some(8192)); assert_eq!(LimitProbe::spec().transaction_limit().bytes(), Some(4096)); Ok(()) },
        invalid { assert_eq!(varlit::TransactionLimit::Unbounded.bytes(), None); Ok(()) }
    ),
    contract!("core/format.rs::format::enum:CommitOutcome@cbf29ce484222325",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 10, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(kept, (0..10).collect::<Vec<_>>()); let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Split { auto_commits, .. } if auto_commits > 0)); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 10, |f| f.sync())?; assert_eq!(outcome, varlit::CommitOutcome::NotCommitted); assert!(kept.is_empty()); Ok(()) }
    ),
    contract!("core/format.rs::format::CommitOutcome::variant:Committed@73087188ede2aec7",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 10, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(kept, (0..10).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, _) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(!matches!(outcome, varlit::CommitOutcome::Committed(_))); Ok(()) }
    ),
    contract!("core/format.rs::format::CommitOutcome::variant:Split@b02dd3c84bbe0b5f",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Split { auto_commits, .. } if auto_commits > 0)); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.commit_durable())?; assert!(!matches!(outcome, varlit::CommitOutcome::Split { .. })); Ok(()) }
    ),
    contract!("core/format.rs::format::CommitOutcome::variant:NotCommitted@a69b246b61cd9e40",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 10, |f| f.sync())?; assert_eq!(outcome, varlit::CommitOutcome::NotCommitted); assert!(kept.is_empty()); Ok(()) },
        invalid { let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.commit())?; assert_ne!(outcome, varlit::CommitOutcome::NotCommitted); Ok(()) }
    ),
    contract!("core/format.rs::format::CommitOutcome::fn:info@0b7b77aa4ac43a12",
        valid { let (outcome, _) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; let info = outcome.info().ok_or("a commit names its marker")?; assert!(info.sequence >= 1000); Ok(()) },
        invalid { let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.sync())?; assert!(outcome.info().is_none()); Ok(()) }
    ),
    contract!("core/format.rs::format::CommitOutcome::fn:auto_commits@05bf2507c3e21b95",
        valid { let (outcome, _) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(outcome.auto_commits() > 0); Ok(()) },
        invalid { let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.commit_durable())?; assert_eq!(outcome.auto_commits(), 0); let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.sync())?; assert_eq!(outcome.auto_commits(), 0); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:transaction_limit@2d8c35108e5a629e",
        valid { assert_eq!(LimitProbe::spec().transaction_limit(), varlit::TransactionLimit::Bytes(4096)); assert_eq!(LinkedProbe::spec().transaction_limit(), varlit::TransactionLimit::DEFAULT); let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Split { auto_commits, .. } if auto_commits > 0)); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { assert_ne!(LimitProbe::spec().transaction_limit(), varlit::TransactionLimit::Unbounded); assert!(limit_refused(LimitProbe::spec(), varlit::TransactionLimit::Bytes(1))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_transaction_limit@ee7c3d7d265c101f",
        valid { let spec = LinkedProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::Explicit)).with_transaction_limit(varlit::TransactionLimit::Bytes(4096)); assert_eq!(spec.transaction_limit(), varlit::TransactionLimit::Bytes(4096)); let (outcome, kept) = limit_probe(spec, 1000, |f| f.commit_durable())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { assert!(matches!(LinkedProbe::spec().with_transaction_limit(varlit::TransactionLimit::Bytes(4095)).validate(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:transaction_limit@a77b089147bd3fec",
        valid { let spec = probe_builder().index_policy(LimitProbe::spec().index_policy()).recovery_policy(LimitProbe::spec().recovery_policy()).commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::Explicit)).transaction_limit(varlit::TransactionLimit::Bytes(4096)).build()?; assert_eq!(spec.transaction_limit(), varlit::TransactionLimit::Bytes(4096)); let (outcome, kept) = limit_probe(spec, 1000, |f| f.commit_durable())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { assert!(matches!(probe_builder().transaction_limit(varlit::TransactionLimit::Bytes(100)).build(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:TransactionLimit@6c930ab1f9fe9bef",
        valid { let limit: varlit_core::TransactionLimit = varlit::TransactionLimit::Bytes(4096); assert_eq!(LimitProbe::spec().transaction_limit(), limit); let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Split { auto_commits, .. } if auto_commits > 0)); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { assert!(limit_refused(LimitProbe::spec(), varlit_core::TransactionLimit::Bytes(8))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:CommitOutcome@6a66e529aa5fb0d7",
        valid { let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.commit_durable())?; let core: varlit_core::CommitOutcome = outcome; assert!(core.info().is_some()); Ok(()) },
        invalid { let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.sync())?; assert_eq!(outcome, varlit_core::CommitOutcome::NotCommitted); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:commit@87700993d29b4295",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_probe(LimitProbe::spec().with_transaction_limit(varlit::TransactionLimit::Unbounded), 1000, |f| f.commit())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(outcome.auto_commits(), 0); assert_eq!(kept.len(), 1000); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:commit_durable@69e0c8b0c5576fe9",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); let (outcome, _) = limit_probe(LimitProbe::spec(), 10, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); Ok(()) },
        invalid { let (outcome, kept) = limit_probe(LimitProbe::spec().with_transaction_limit(varlit::TransactionLimit::Unbounded), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(outcome.auto_commits(), 0); assert_eq!(kept.len(), 1000); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:flush@5bcbbe135775cb04",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlush)), 1000, |f| f.flush())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 10, |f| f.flush())?; assert_eq!(outcome, varlit::CommitOutcome::NotCommitted); assert!(kept.is_empty()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:sync@e0773fbebcb7999f",
        valid { let (outcome, kept) = limit_probe(LimitProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlushLinked)), 10, |f| f.sync())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(kept, (0..10).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_probe(LimitProbe::spec(), 10, |f| f.sync())?; assert_eq!(outcome, varlit::CommitOutcome::NotCommitted); assert!(kept.is_empty()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:commit@87700993d29b4295",
        valid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec(), 1000, |f| f.commit())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec().with_transaction_limit(varlit::TransactionLimit::Unbounded), 1000, |f| f.commit())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(outcome.auto_commits(), 0); assert_eq!(kept.len(), 1000); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:commit_durable@69e0c8b0c5576fe9",
        valid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec(), 1000, |f| f.commit_durable())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); let (outcome, _) = limit_writer_probe(LimitProbe::spec(), 10, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); Ok(()) },
        invalid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec().with_transaction_limit(varlit::TransactionLimit::Unbounded), 1000, |f| f.commit_durable())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(outcome.auto_commits(), 0); assert_eq!(kept.len(), 1000); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:flush@5bcbbe135775cb04",
        valid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlush)), 1000, |f| f.flush())?; assert!(outcome.auto_commits() > 0); assert_eq!(kept, (0..1000).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec(), 10, |f| f.flush())?; assert_eq!(outcome, varlit::CommitOutcome::NotCommitted); assert!(kept.is_empty()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:sync@e0773fbebcb7999f",
        valid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlushLinked)), 10, |f| f.sync())?; assert!(matches!(outcome, varlit::CommitOutcome::Committed(_))); assert_eq!(kept, (0..10).collect::<Vec<_>>()); Ok(()) },
        invalid { let (outcome, kept) = limit_writer_probe(LimitProbe::spec(), 10, |f| f.sync())?; assert_eq!(outcome, varlit::CommitOutcome::NotCommitted); assert!(kept.is_empty()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:commit_tokens@9a2056f77060c49d", generated "spec",
        valid { let spec = BarrierProbe::spec(); assert_eq!(spec.commit_policy(), varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::ExplicitSingleBarrier)); assert_eq!(single_barrier_probe(spec, false)?, [1, 2]); Ok(()) },
        invalid { let weak = WeakBarrierProbe::spec(); assert_eq!(weak.commit_policy(), varlit::CommitPolicy::TransactionMarker(varlit::TransactionMarkerMode::OnFlushSingleBarrier)); assert!(matches!(single_barrier_probe(weak, false).unwrap_err().downcast::<varlit::Error>().map(|e| *e), Ok(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("macros/modules/format_parse.rs::format_parse::generator:parse_commit_choice@5bf085874b762b23", generated "spec",
        valid { let spec = BarrierProbe::spec(); assert!(spec.commit_policy().single_barrier()); assert!(!spec.commit_policy().marker_on_flush()); assert_eq!(single_barrier_probe(spec, false)?, [1, 2]); Ok(()) },
        invalid { let weak = WeakBarrierProbe::spec(); assert!(weak.commit_policy().single_barrier()); assert!(weak.commit_policy().marker_on_flush()); assert!(matches!(single_barrier_probe(weak, false).unwrap_err().downcast::<varlit::Error>().map(|e| *e), Ok(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/scalable_fault.rs::scalable_fault::const:REQUIRED_POINTS@7f40c93c289b4842",
        valid {
            // The module exists only under this feature; the gate runs with --all-features.
            #[cfg(feature = "__test-fault-injection")]
            {
                let points = varlit::__core::scalable_fault::REQUIRED_POINTS;
                assert!(points.contains(&"sync.native_sync"));
                assert_eq!(points.iter().collect::<BTreeSet<_>>().len(), points.len());
            }
            Ok(())
        },
        invalid {
            #[cfg(feature = "__test-fault-injection")]
            {
                // The sidecar's checkpoint points left with the sidecar.
                let points = varlit::__core::scalable_fault::REQUIRED_POINTS;
                assert!(!points.contains(&"checkpoint.head_copy"));
                assert!(!points.contains(&"checkpoint.data_sync"));
                assert!(!varlit::__core::scalable_fault::MATRIX_REUSE_POINTS.contains(&"checkpoint.data_sync"));
            }
            Ok(())
        }
    ),
    contract!("core/sync_marker.rs::sync_marker::const:SYNC_BLOCK_ID@b743b3c893debb89",
        valid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("marker.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; w.push_stream_entry(&StreamEntry { id: 1, value: 1 })?; w.sync()?; let r = IntoStream::open_stream_reader(&path, varlit::StreamOptions::default())?; let ids: Vec<u32> = r.events()?.map(|e| e.map(|e| e.block_id)).collect::<varlit::Result<_>>()?; assert_eq!(ids.last(), Some(&varlit::__private::SYNC_BLOCK_ID)); drop(w); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("marker.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; w.push_stream_entry(&StreamEntry { id: 1, value: 1 })?; w.flush()?; let r = IntoStream::open_stream_reader(&path, varlit::StreamOptions::default())?; let ids: Vec<u32> = r.events()?.map(|e| e.map(|e| e.block_id)).collect::<varlit::Result<_>>()?; assert!(!ids.contains(&varlit::__private::SYNC_BLOCK_ID)); assert!(!ids.contains(&75)); drop(w); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:SYNC_BLOCK_ID@fc5da22fdfcbdb77",
        valid { const { assert!(varlit::__private::SYNC_BLOCK_ID >= 0xFFFF_FF00) }; let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("marker.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; w.push_stream_entry(&StreamEntry { id: 1, value: 1 })?; w.sync()?; let r = IntoStream::open_stream_reader(&path, varlit::StreamOptions::default())?; assert!(r.events()?.any(|e| e.is_ok_and(|e| e.block_id == varlit::__private::SYNC_BLOCK_ID))); drop(w); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("plain.varlit"); let mut f = QualificationProbe::create(&path)?; f.push(&Probe { value: 1 })?; f.sync()?; drop(f); let f = QualificationProbe::open_readonly(&path)?; let entries = crate::pages::all_entries!(f); assert!(!entries.iter().any(|e| e.block_id() == varlit::__private::SYNC_BLOCK_ID)); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:record_map_from@db621a5c990f1f13",
        valid { let (_d, path, start, end) = resume_probe()?; let f = varlit::VarlitFile::open_readonly_lazy(ResumeProbe::spec(), &path)?; let mut buffer = Vec::new(); let mut map = f.record_map_from(&mut buffer, start)?; map.fill()?; assert_eq!(map.resume_offset(), end); Ok(()) },
        invalid { let (_d, path, _start, end) = resume_probe()?; let f = varlit::VarlitFile::open_readonly_lazy(ResumeProbe::spec(), &path)?; let mut buffer = Vec::new(); assert!(f.record_map_from(&mut buffer, end + 1).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:record_map_from@db621a5c990f1f13",
        valid { let (_d, path, start, end) = resume_probe()?; let r = ResumeProbe::spec().open_reader(&path)?; let mut buffer = Vec::new(); let mut map = r.record_map_from(&mut buffer, start)?; map.fill()?; assert_eq!(map.resume_offset(), end); Ok(()) },
        invalid { let (_d, path, start, _end) = resume_probe()?; let r = ResumeProbe::spec().open_reader(&path)?; let mut buffer = Vec::new(); assert!(r.record_map_from(&mut buffer, start - 1).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:record_map_from@db621a5c990f1f13",
        valid { let (_d, path, start, end) = resume_probe()?; let w = ResumeProbe::spec().open_writer(&path)?; let mut buffer = Vec::new(); let mut map = w.record_map_from(&mut buffer, start)?; map.fill()?; assert_eq!(map.resume_offset(), end); Ok(()) },
        invalid { let (_d, path, _start, end) = resume_probe()?; let w = ResumeProbe::spec().open_writer(&path)?; let mut buffer = Vec::new(); assert!(w.record_map_from(&mut buffer, end + 1).is_err()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::Anchor::field:k@4d35d3193e8d66f2",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); assert_eq!(a.k, 1); assert_eq!(file.anchor(2)?.unwrap().k, 2); Ok(()) },
        invalid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let past = file.anchor_layout().unwrap().anchors_before(u64::MAX / 2); assert!(file.anchor(past)?.map(|a| a.k).is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::Anchor::field:logical@4d35d3193e8d66f2",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); assert_eq!(Some(a.logical), file.anchor_layout().unwrap().anchor_logical(1)); Ok(()) },
        invalid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let _file = ProbeFormat::spec().open_readonly(&path)?; damage_anchor(&path, 1)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor(1)?.map(|a| a.logical).is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::Anchor::field:record_end@4d35d3193e8d66f2",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); assert!(a.logical < a.record_end); let e = crate::pages::all_entries!(file).iter().find(|e| e.record_offset() == a.record_start).cloned().unwrap(); assert!(e.payload_offset() + e.payload_len() <= a.record_end); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor(1)?.map(|a| a.record_end).is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::Anchor::field:record_start@4d35d3193e8d66f2",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); assert!(a.record_start <= a.logical); assert!(crate::pages::all_entries!(file).iter().any(|e| e.record_offset() == a.record_start)); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor(1)?.map(|a| a.record_start).is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::Anchor::field:sequence@4d35d3193e8d66f2",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); let e = crate::pages::all_entries!(file).iter().find(|e| e.record_offset() == a.record_start).cloned().unwrap(); assert_eq!(e.sequence(), a.sequence); Ok(()) },
        invalid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let _file = ProbeFormat::spec().open_readonly(&path)?; damage_anchor(&path, 1)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor(1)?.map(|a| a.sequence).is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:anchor_logical@de2a075cc78f3660",
        valid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.anchor_logical(1), Some(100 + 8192)); assert_eq!(l.anchor_logical(2), Some(100 + 8192 + 8192 - 256)); Ok(()) },
        invalid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.anchor_logical(0), None); assert_eq!(l.anchor_logical(u64::MAX), None); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:anchor_physical@691475448f9c147c",
        valid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.anchor_physical(1), Some(100 + 8192)); assert_eq!(l.anchor_physical(3), Some(100 + 3 * 8192)); Ok(()) },
        invalid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.anchor_physical(0), None); assert_eq!(l.anchor_physical(u64::MAX), None); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:anchors_before@08b298d8c970b962",
        valid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; let first = l.anchor_logical(1).unwrap(); assert_eq!(l.anchors_before(first + 1), 1); assert_eq!(l.anchors_before(l.anchor_logical(5).unwrap() + 1), 5); Ok(()) },
        invalid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.anchors_before(0), 0); assert_eq!(l.anchors_before(l.anchor_logical(1).unwrap()), 0); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:block@117dee6ffe3aa276",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert_eq!(file.anchor_layout().unwrap().block(), 8192); Ok(()) },
        invalid { assert!(varlit::AnchorLayout::new(0, 256, 256).map(|l| l.block()).is_err()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:hole@44b59bbbaea5b15d",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert_eq!(file.anchor_layout().unwrap().hole(), 256); Ok(()) },
        invalid { assert!(varlit::AnchorLayout::new(0, 8192, 32).map(|l| l.hole()).is_err()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:logical_len@88cbf278b022703f",
        valid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.logical_len(100 + 8192 + 256 + 10), 100 + 8192 + 10); assert_eq!(l.logical_len(50), 50); Ok(()) },
        invalid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.logical_len(100 + 8192 + 100), 100 + 8192); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:new@d0b8b2826fc0933c",
        valid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!((l.start(), l.block(), l.hole()), (100, 8192, 256)); Ok(()) },
        invalid { assert!(matches!(varlit::AnchorLayout::new(0, 300, 200), Err(varlit::Error::InvalidFormatSpec(_)))); assert!(varlit::AnchorLayout::new(0, 8192, 63).is_err()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:physical@0e8187266f25807e",
        valid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.physical(50), Some(50)); assert_eq!(l.physical(100 + 8192), Some(100 + 8192 + 256)); Ok(()) },
        invalid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.physical(u64::MAX), None); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:physical_end@d033ab84519d462e",
        valid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.physical_end(100 + 8192), Some(100 + 8192)); assert_eq!(l.physical_end(100 + 8192 + 1), Some(100 + 8192 + 256 + 1)); Ok(()) },
        invalid { let l = varlit::AnchorLayout::new(100, 8192, 256)?; assert_eq!(l.physical_end(u64::MAX), None); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorLayout::fn:start@8edeeff79f3dcb2b",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let l = file.anchor_layout().unwrap(); assert!(l.start() > 0); assert_eq!(l.anchor_physical(1), Some(l.start() + l.block())); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor_layout().map(|l| l.start()).is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorPolicy::const:DEFAULT@15807fa821590e4f",
        valid { assert_eq!(varlit::AnchorPolicy::DEFAULT.spacing(), Some((4 << 20, 4096))); assert_eq!(ProbeFormat::spec().effective_anchors(), varlit::AnchorPolicy::DEFAULT); Ok(()) },
        invalid { assert!(varlit::AnchorPolicy::DEFAULT.is_anchored()); assert_ne!(varlit::AnchorPolicy::DEFAULT, varlit::AnchorPolicy::NONE); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorPolicy::const:NONE@78d95eadedf6c3f2",
        valid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor_layout().is_none()); assert!(!varlit::AnchorPolicy::NONE.is_anchored()); Ok(()) },
        invalid { assert_eq!(varlit::AnchorPolicy::NONE.spacing(), None); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorPolicy::fn:every@ee8f8a5aaa42af84",
        valid { assert_eq!(varlit::AnchorPolicy::every(13, true).spacing(), Some((8192, 256))); assert_eq!(varlit::AnchorPolicy::every(20, false).spacing(), Some((1 << 20, 4096))); Ok(()) },
        invalid { assert!(varlit::AnchorPolicy::every(12, false).validate().is_err()); assert!(varlit::AnchorPolicy::every(63, false).validate().is_err()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorPolicy::fn:is_anchored@754dbb54430469bb",
        valid { assert!(SMALL_ANCHORS.is_anchored()); Ok(()) },
        invalid { assert!(!varlit::AnchorPolicy::NONE.is_anchored()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorPolicy::fn:spacing@fe9d7d83d9fad873",
        valid { assert_eq!(SMALL_ANCHORS.spacing(), Some((8192, 256))); Ok(()) },
        invalid { assert_eq!(varlit::AnchorPolicy::NONE.spacing(), None); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::AnchorPolicy::fn:validate@31c51d8c81855d4e",
        valid { assert_eq!(SMALL_ANCHORS.validate()?, SMALL_ANCHORS); assert!(varlit::AnchorPolicy::NONE.validate().is_ok()); Ok(()) },
        invalid { assert!(matches!(varlit::AnchorPolicy::every(12, false).validate(), Err(varlit::Error::InvalidFormatSpec(_)))); let d = private_tempdir::private_tempdir()?; assert!(ProbeFormat::spec().with_anchors(varlit::AnchorPolicy::every(63, false)).create(d.path().join("bad")).is_err()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::struct:Anchor@cbf29ce484222325",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); let a: varlit::Anchor = a; assert_eq!(a.k, 1); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a: Option<varlit::Anchor> = file.anchor(1)?; assert!(a.is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::struct:AnchorLayout@cbf29ce484222325",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let l: varlit::AnchorLayout = file.anchor_layout().unwrap(); assert_eq!(l.block(), 8192); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; let l: Option<varlit::AnchorLayout> = file.anchor_layout(); assert!(l.is_none()); Ok(()) }
    ),
    contract!("core/anchor.rs::anchor::struct:AnchorPolicy@cbf29ce484222325",
        valid { let p: varlit::AnchorPolicy = ProbeFormat::spec().effective_anchors(); assert!(p.is_anchored()); Ok(()) },
        invalid { let p: varlit::AnchorPolicy = varlit::AnchorPolicy::every(12, false); assert!(p.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:Anchor@01f5cf9e18b1bde3",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); let a: varlit::Anchor = a; assert!(a.record_start <= a.logical); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a: Option<varlit::Anchor> = file.anchor(1)?; assert!(a.is_none()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:AnchorLayout@6f2cda96913ad0a9",
        valid { let l: varlit::AnchorLayout = varlit::AnchorLayout::new(0, 8192, 256)?; assert_eq!(l.hole(), 256); Ok(()) },
        invalid { let l: varlit::Result<varlit::AnchorLayout> = varlit::AnchorLayout::new(0, 100, 64); assert!(l.is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:AnchorPolicy@0fa98147337a8645",
        valid { let p: varlit::AnchorPolicy = varlit::AnchorPolicy::DEFAULT; assert!(p.is_anchored()); Ok(()) },
        invalid { let p: varlit::AnchorPolicy = varlit::AnchorPolicy::NONE; assert!(!p.is_anchored()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:effective_anchors@4f2b04e202a245e6",
        valid { assert_eq!(ProbeFormat::spec().with_anchors(SMALL_ANCHORS).effective_anchors(), SMALL_ANCHORS); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().with_anchors(varlit::AnchorPolicy::NONE).effective_anchors(), varlit::AnchorPolicy::NONE); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_anchors@61a2928b117b660b",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert_eq!(ProbeFormat::spec().with_anchors(SMALL_ANCHORS).effective_anchors(), SMALL_ANCHORS); assert_eq!(file.anchor_layout().unwrap().block(), 8192); Ok(()) },
        invalid { let d = private_tempdir::private_tempdir()?; assert!(matches!(ProbeFormat::spec().with_anchors(varlit::AnchorPolicy::every(12, false)).create(d.path().join("bad")), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:anchor@54bf9838287ea892",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let a = file.anchor(1)?.expect("an intact anchor"); assert!(a.record_start <= a.logical && a.logical < a.record_end); Ok(()) },
        invalid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let _file = ProbeFormat::spec().open_readonly(&path)?; damage_anchor(&path, 1)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor(1)?.is_none()); assert!(file.anchor(0)?.is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:anchor_layout@bb110be404740daa",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert_eq!(file.anchor_layout().map(|l| (l.block(), l.hole())), Some((8192, 256))); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor_layout().is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:seek_sequence@88571b7aa6e03a73",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let from = file.seek_sequence(1_500)?; let mut buffer = Vec::new(); let mut map = file.record_map_from(&mut buffer, from)?; let first = map.advance()?.unwrap(); assert!(first.sequence() <= 1_500 && first.sequence() > 0); Ok(()) },
        invalid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(file.anchor(1)?.is_some()); damage_all_anchors(&path)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(matches!(file.seek_sequence(1_999), Err(varlit::Error::InvalidCanonicalEncoding(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:anchor@54bf9838287ea892",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let reader = ProbeFormat::spec().open_reader(&path)?; let a = reader.anchor(1)?.unwrap(); assert_eq!(Some(a), file.anchor(1)?); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let _file = ProbeFormat::spec().open_readonly(&path)?; let reader = ProbeFormat::spec().open_reader(&path)?; assert!(reader.anchor(1)?.is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:anchor_layout@bb110be404740daa",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let reader = ProbeFormat::spec().open_reader(&path)?; assert_eq!(reader.anchor_layout(), file.anchor_layout()); assert!(reader.anchor_layout().is_some()); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let _file = ProbeFormat::spec().open_readonly(&path)?; let reader = ProbeFormat::spec().open_reader(&path)?; assert!(reader.anchor_layout().is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:seek_sequence@88571b7aa6e03a73",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let reader = ProbeFormat::spec().open_reader(&path)?; assert_eq!(reader.seek_sequence(1_500)?, file.seek_sequence(1_500)?); assert!(reader.seek_sequence(1_500)? > reader.seek_sequence(0)?); Ok(()) },
        invalid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let _file = ProbeFormat::spec().open_readonly(&path)?; damage_all_anchors(&path)?; let reader = ProbeFormat::spec().open_reader(&path)?; assert!(reader.seek_sequence(1_999).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:anchor@54bf9838287ea892",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let writer = ProbeFormat::spec().open_writer(&path)?; assert_eq!(writer.anchor(1)?, file.anchor(1)?); assert!(writer.anchor(1)?.is_some()); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let _file = ProbeFormat::spec().open_readonly(&path)?; let writer = ProbeFormat::spec().open_writer(&path)?; assert!(writer.anchor(1)?.is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:anchor_layout@bb110be404740daa",
        valid { let d = private_tempdir::private_tempdir()?; let writer = ProbeFormat::spec().with_anchors(SMALL_ANCHORS).create_writer(d.path().join("w"))?; assert_eq!(writer.anchor_layout().map(|l| l.block()), Some(8192)); Ok(()) },
        invalid { let (_d, path) = anchored_probe(varlit::AnchorPolicy::NONE, 200)?; let _file = ProbeFormat::spec().open_readonly(&path)?; let writer = ProbeFormat::spec().with_anchors(SMALL_ANCHORS).open_writer(&path)?; assert!(writer.anchor_layout().is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:seek_sequence@88571b7aa6e03a73",
        valid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let file = ProbeFormat::spec().open_readonly(&path)?; let writer = ProbeFormat::spec().open_writer(&path)?; assert_eq!(writer.seek_sequence(1_500)?, file.seek_sequence(1_500)?); Ok(()) },
        invalid { let (_d, path) = anchored_probe(SMALL_ANCHORS, 2_000)?; let _file = ProbeFormat::spec().open_readonly(&path)?; damage_all_anchors(&path)?; let writer = ProbeFormat::spec().open_writer(&path)?; assert!(writer.seek_sequence(1_999).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:take_header_region_writes@e6db8c2392065419",
        valid { #[cfg(feature = "__test-fault-injection")] { let d = private_tempdir::private_tempdir()?; let _ = varlit::VarlitFile::take_header_region_writes(); { let mut w = TailProbe::create(d.path().join("t"))?; w.push(&Probe { value: 1 })?; w.flush()?; } assert!(varlit::VarlitFile::take_header_region_writes() >= 1); assert_eq!(varlit::VarlitFile::take_header_region_writes(), 0); } Ok(()) },
        invalid { #[cfg(feature = "__test-fault-injection")] { let d = private_tempdir::private_tempdir()?; let _ = varlit::VarlitFile::take_header_region_writes(); { let mut w = ProbeFormat::create(d.path().join("p"))?; for value in 0..100 { w.push(&Probe { value })?; } w.flush()?; } assert_eq!(varlit::VarlitFile::take_header_region_writes(), 0); } Ok(()) }
    ),
    contract!("core/file/record_file.rs::file::record_file::macro:thread_local@6dda689fe20cb010", generated "take_header_region_writes",
        valid { #[cfg(feature = "__test-fault-injection")] { let d = private_tempdir::private_tempdir()?; let _ = varlit::VarlitFile::take_header_region_writes(); { let mut w = TailProbe::create(d.path().join("t"))?; w.push(&Probe { value: 1 })?; w.flush()?; } assert!(varlit::VarlitFile::take_header_region_writes() >= 1); } Ok(()) },
        invalid { #[cfg(feature = "__test-fault-injection")] { let d = private_tempdir::private_tempdir()?; let _ = varlit::VarlitFile::take_header_region_writes(); { let mut w = ProbeFormat::create(d.path().join("p"))?; w.push(&Probe { value: 1 })?; w.flush()?; } assert_eq!(varlit::VarlitFile::take_header_region_writes(), 0); } Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:index_entries@ae1f38692dde64d3",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page = file.index_entries(&mut buf)?; assert_eq!(page.filled, 7); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; assert!(matches!(file.index_entries(&mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:index_entries_from@58ec573972cf248d",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let mut page = file.index_entries(&mut buf)?; let mut total = page.filled; let mut probes = buf[..page.filled].iter().filter(|e| e.block_id() == <Probe as varlit::VarlitBlock>::ID).count(); while let Some(next) = page.next { page = file.index_entries_from(next, &mut buf)?; total += page.filled; probes += buf[..page.filled].iter().filter(|e| e.block_id() == <Probe as varlit::VarlitBlock>::ID).count(); } assert!(total >= 20); assert_eq!(probes, 20); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let far = foreign_cursor()?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; assert!(matches!(file.index_entries_from(far, &mut buf), Err(varlit::Error::InvalidFollowCursor(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:blocks@0bc920bb4f105377",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut out: Vec<Probe> = (0..7).map(|_| <Probe as varlit::VarlitEmpty>::empty()).collect(); let page = file.blocks::<Probe>(&mut Vec::new(), &mut out)?; assert_eq!(page.filled, 7); assert_eq!(out[3], Probe { value: 3 }); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut out: [Probe; 0] = []; assert!(matches!(file.blocks::<Probe>(&mut Vec::new(), &mut out), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:blocks_from@9e94b153177022d7",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut out: Vec<Probe> = (0..7).map(|_| <Probe as varlit::VarlitEmpty>::empty()).collect(); let mut payload = Vec::new(); let mut page = file.blocks::<Probe>(&mut payload, &mut out)?; let mut values: Vec<u64> = out[..page.filled].iter().map(|p| p.value).collect(); while let Some(next) = page.next { page = file.blocks_from::<Probe>(next, &mut payload, &mut out)?; values.extend(out[..page.filled].iter().map(|p| p.value)); } assert_eq!(values, (0..20).collect::<Vec<_>>()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let far = foreign_cursor()?; let mut out: Vec<Probe> = (0..7).map(|_| <Probe as varlit::VarlitEmpty>::empty()).collect(); assert!(matches!(file.blocks_from::<Probe>(far, &mut Vec::new(), &mut out), Err(varlit::Error::InvalidFollowCursor(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:index_entries@ae1f38692dde64d3",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page = file.index_entries(&mut buf)?; assert_eq!(page.filled, 7); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; assert!(matches!(file.index_entries(&mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:index_entries_from@58ec573972cf248d",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let mut page = file.index_entries(&mut buf)?; let mut total = page.filled; let mut probes = buf[..page.filled].iter().filter(|e| e.block_id() == <Probe as varlit::VarlitBlock>::ID).count(); while let Some(next) = page.next { page = file.index_entries_from(next, &mut buf)?; total += page.filled; probes += buf[..page.filled].iter().filter(|e| e.block_id() == <Probe as varlit::VarlitBlock>::ID).count(); } assert!(total >= 20); assert_eq!(probes, 20); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; let far = foreign_cursor()?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; assert!(matches!(file.index_entries_from(far, &mut buf), Err(varlit::Error::InvalidFollowCursor(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:blocks@0bc920bb4f105377",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; let mut out: Vec<Probe> = (0..7).map(|_| <Probe as varlit::VarlitEmpty>::empty()).collect(); let page = file.blocks::<Probe>(&mut Vec::new(), &mut out)?; assert_eq!(page.filled, 7); assert_eq!(out[3], Probe { value: 3 }); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; let mut out: [Probe; 0] = []; assert!(matches!(file.blocks::<Probe>(&mut Vec::new(), &mut out), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:blocks_from@9e94b153177022d7",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; let mut out: Vec<Probe> = (0..7).map(|_| <Probe as varlit::VarlitEmpty>::empty()).collect(); let mut payload = Vec::new(); let mut page = file.blocks::<Probe>(&mut payload, &mut out)?; let mut values: Vec<u64> = out[..page.filled].iter().map(|p| p.value).collect(); while let Some(next) = page.next { page = file.blocks_from::<Probe>(next, &mut payload, &mut out)?; values.extend(out[..page.filled].iter().map(|p| p.value)); } assert_eq!(values, (0..20).collect::<Vec<_>>()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_reader(&path)?; let far = foreign_cursor()?; let mut out: Vec<Probe> = (0..7).map(|_| <Probe as varlit::VarlitEmpty>::empty()).collect(); assert!(matches!(file.blocks_from::<Probe>(far, &mut Vec::new(), &mut out), Err(varlit::Error::InvalidFollowCursor(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:index_entries@ae1f38692dde64d3",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_writer(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page = file.index_entries(&mut buf)?; assert_eq!(page.filled, 7); assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_writer(&path)?; assert!(matches!(file.index_entries(&mut []), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:index_entries_from@58ec573972cf248d",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_writer(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let mut page = file.index_entries(&mut buf)?; let mut total = page.filled; let mut probes = buf[..page.filled].iter().filter(|e| e.block_id() == <Probe as varlit::VarlitBlock>::ID).count(); while let Some(next) = page.next { page = file.index_entries_from(next, &mut buf)?; total += page.filled; probes += buf[..page.filled].iter().filter(|e| e.block_id() == <Probe as varlit::VarlitBlock>::ID).count(); } assert!(total >= 20); assert_eq!(probes, 20); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_writer(&path)?; let far = foreign_cursor()?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; assert!(matches!(file.index_entries_from(far, &mut buf), Err(varlit::Error::InvalidFollowCursor(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::Page::field:filled@d978be71270b16c1",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page: varlit::Page = file.index_entries(&mut buf)?; assert_eq!(page.filled, 7); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 4096]; let page = file.index_entries(&mut buf)?; assert!(page.filled < 4096); assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::Page::field:next@32063ebaab08af5f",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page: varlit::Page = file.index_entries(&mut buf)?; assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 4096]; let page: varlit::Page = file.index_entries(&mut buf)?; assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/file.rs::file::PageCursor::fn:offset@eeb5edcd950f95fa",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page = file.index_entries(&mut buf)?; let next = page.next.unwrap(); let following = file.index_entries_from(next, &mut buf)?; assert!(following.filled > 0); assert_eq!(buf[0].record_offset(), next.offset()); let mut scratch = Vec::new(); let mut map = file.record_map_from(&mut scratch, next.offset())?; assert!(map.advance()?.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let far = foreign_cursor()?; assert!(file.record_map_from(&mut Vec::new(), far.offset()).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::struct:Page@cbf29ce484222325",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page: varlit::Page = file.index_entries(&mut buf)?; assert_eq!(page.filled, 7); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let page: varlit::Result<varlit::Page> = file.index_entries(&mut []); assert!(page.is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::struct:PageCursor@cbf29ce484222325",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page: varlit::Page = file.index_entries(&mut buf)?; let next: varlit::PageCursor = page.next.unwrap(); assert!(file.index_entries_from(next, &mut buf)?.filled > 0); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let far: varlit::PageCursor = foreign_cursor()?; assert!(file.index_entries_from(far, &mut buf_of(7)).is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:Page@7171dd646821ceda",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page: varlit::Page = file.index_entries(&mut buf)?; assert!(page.next.is_some()); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 4096]; let page: varlit::Page = file.index_entries(&mut buf)?; assert!(page.next.is_none()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:PageCursor@dcbd7132087d2ce8",
        valid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut buf = vec![varlit::RecordIndexEntry::EMPTY; 7]; let page: varlit::Page = file.index_entries(&mut buf)?; let next: varlit::PageCursor = page.next.unwrap(); assert!(next.offset() > 0); Ok(()) },
        invalid { let (_d, path) = paged_probe(20)?; let file = ProbeFormat::spec().open_readonly(&path)?; let far: varlit::PageCursor = foreign_cursor()?; assert!(file.index_entries_from(far, &mut buf_of(7)).is_err()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:reader_block_methods@96abecc8d4b53126", generated "tallies_page",
        valid { let (_d, path) = paged_dsl(20)?; let reader = PagedDsl::open_reader(&path)?; let mut out: Vec<Tally> = (0..7).map(|_| <Tally as varlit::VarlitEmpty>::empty()).collect(); let mut payload = Vec::new(); let page = reader.tallies_page(&mut payload, &mut out)?; assert_eq!(page.filled, 7); let page = reader.tallies_page_from(page.next.unwrap(), &mut payload, &mut out)?; assert_eq!(out[0], Tally { value: 7 }); assert!(page.filled > 0); Ok(()) },
        invalid { let (_d, path) = paged_dsl(20)?; let reader = PagedDsl::open_reader(&path)?; let mut empty: [Tally; 0] = []; assert!(matches!(reader.tallies_page(&mut Vec::new(), &mut empty), Err(varlit::Error::BufferTooSmall { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:SnapshotStatus@9d1303c28496b2c1",
        valid { let (status, _): (varlit::SnapshotStatus, u64) = stream_lag(2)?; assert_eq!(status.records_behind, 4); Ok(()) },
        invalid { let (status, _): (varlit::SnapshotStatus, u64) = stream_lag(0)?; let status: varlit::SnapshotStatus = status; assert_eq!((status.records_behind, status.bytes_behind), (0, 0)); Ok(()) }
    ),
    contract!("core/stream.rs::stream::struct:SnapshotStatus@cbf29ce484222325",
        valid { let (status, held) = stream_lag(1)?; let status: varlit::SnapshotStatus = status; assert_eq!((status.committed_len, status.records_behind), (held, 2)); assert!(status.bytes_behind > 0); Ok(()) },
        invalid { let (status, held) = stream_lag(0)?; let status: varlit::SnapshotStatus = status; assert_eq!((status.committed_len, status.records_behind, status.bytes_behind), (held, 0, 0)); Ok(()) }
    ),
    contract!("core/stream.rs::stream::SnapshotStatus::field:committed_len@4d35d3193e8d66f2",
        valid { let (status, held) = stream_lag(3)?; assert_eq!(status.committed_len, held); Ok(()) },
        invalid { let (lagging, _) = stream_lag(3)?; let (current, _) = stream_lag(0)?; assert_eq!(lagging.committed_len, current.committed_len, "lag is reported beside the held end, never folded into it"); Ok(()) }
    ),
    contract!("core/stream.rs::stream::SnapshotStatus::field:records_behind@4d35d3193e8d66f2",
        valid { let (status, _) = stream_lag(3)?; assert_eq!(status.records_behind, 6, "each sync adds its entry and its marker"); Ok(()) },
        invalid { let (status, _) = stream_lag(0)?; assert_eq!(status.records_behind, 0, "an unsynced entry is not behind"); Ok(()) }
    ),
    contract!("core/stream.rs::stream::SnapshotStatus::field:bytes_behind@4d35d3193e8d66f2",
        valid { let (one, _) = stream_lag(1)?; let (two, _) = stream_lag(2)?; assert!(one.bytes_behind > 0 && two.bytes_behind == 2 * one.bytes_behind); Ok(()) },
        invalid { let (status, _) = stream_lag(0)?; assert_eq!(status.bytes_behind, 0); Ok(()) }
    ),
    contract!("core/scalable_fault.rs::scalable_fault::const:REPLACE_POINTS@23647c06ed4bd3ef",
        valid {
            #[cfg(feature = "__test-fault-injection")]
            {
                let points = varlit::__core::scalable_fault::REPLACE_POINTS;
                assert_eq!(points, ["replace.atomic"]);
            }
            Ok(())
        },
        invalid {
            #[cfg(feature = "__test-fault-injection")]
            {
                // No stream scenario reaches it, so the stream crash matrix
                // must not require it.
                let points = varlit::__core::scalable_fault::REPLACE_POINTS;
                assert!(points.iter().all(|point| !varlit::__core::scalable_fault::REQUIRED_POINTS.contains(point)));
            }
            Ok(())
        }
    ),
    contract!("core/stream.rs::stream::macro:thread_local@d0bd4d1f626ec35c", generated "inject_append_rollback_failures",
        valid { #[cfg(feature = "__test-fault-injection")] { let d = private_tempdir::private_tempdir()?; let mut w = IntoStream::create_stream_writer(d.path().join("s"), varlit::StreamOptions::default())?; varlit::VarlitStreamWriter::inject_append_rollback_failures(1); let failed = w.push_stream_entry(&StreamEntry { id: 1, value: 1 }); varlit::VarlitStreamWriter::inject_append_rollback_failures(0); assert!(matches!(failed, Err(varlit::Error::WriteRollbackFailed { .. }))); assert!(matches!(w.push_stream_entry(&StreamEntry { id: 2, value: 2 }), Err(varlit::Error::WriterPoisoned(_)))); } Ok(()) },
        invalid { #[cfg(feature = "__test-fault-injection")] { let d = private_tempdir::private_tempdir()?; let mut w = IntoStream::create_stream_writer(d.path().join("s"), varlit::StreamOptions::default())?; varlit::VarlitStreamWriter::inject_append_rollback_failures(0); assert!(w.push_stream_entry(&StreamEntry { id: 1, value: 1 }).is_ok()); w.sync()?; } Ok(()) }
    ),
    contract!("core/lib.rs::::export:DeviceFlush@220fe79e3e4df634",
        valid { let flush: varlit::DeviceFlush = varlit::DeviceFlush::Os; assert_eq!(flushed_probe(flush)?, 3); Ok(()) },
        invalid { let flush: varlit::DeviceFlush = varlit::DeviceFlush::default(); assert_ne!(flush, varlit::DeviceFlush::Os, "the default must flush the drive cache"); Ok(()) }
    ),
    contract!("core/durability.rs::durability::enum:DeviceFlush@cbf29ce484222325",
        valid { for flush in [varlit::DeviceFlush::Full, varlit::DeviceFlush::Os] { assert_eq!(flushed_probe(flush)?, 3); } Ok(()) },
        invalid { let spec = ProbeFormat::spec(); assert_eq!(spec.computed_schema_hash(), spec.with_device_flush(varlit::DeviceFlush::Os).computed_schema_hash(), "DeviceFlush is runtime policy, never part of the schema"); Ok(()) }
    ),
    contract!("core/durability.rs::durability::DeviceFlush::variant:Full@b0e97584dc715a5c",
        valid { assert_eq!(varlit::DeviceFlush::default(), varlit::DeviceFlush::Full); assert_eq!(flushed_probe(varlit::DeviceFlush::Full)?, 3); Ok(()) },
        invalid { assert_ne!(varlit::DeviceFlush::Full, varlit::DeviceFlush::Os); Ok(()) }
    ),
    contract!("core/durability.rs::durability::DeviceFlush::variant:Os@091d5507b5b33037",
        valid { assert_eq!(flushed_probe(varlit::DeviceFlush::Os)?, 3); Ok(()) },
        invalid { assert_ne!(ProbeFormat::spec().device_flush(), varlit::DeviceFlush::Os, "a format chooses Os only by declaring it"); Ok(()) }
    ),
    contract!("core/durability.rs::durability::DeviceFlush::fn:differs_on_this_platform@bb39fb6f03796f08",
        valid { assert_eq!(varlit::DeviceFlush::differs_on_this_platform(), cfg!(any(target_os = "macos", target_os = "ios"))); Ok(()) },
        invalid { if !cfg!(any(target_os = "macos", target_os = "ios")) { assert!(!varlit::DeviceFlush::differs_on_this_platform()); } Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:device_flush@87353f822d00fbe2",
        valid { let spec = ProbeFormat::spec().with_device_flush(varlit::DeviceFlush::Os); assert_eq!(spec.device_flush(), varlit::DeviceFlush::Os); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().device_flush(), varlit::DeviceFlush::Full); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_device_flush@73b8e8c73557cd7c",
        valid { let spec = ProbeFormat::spec().with_device_flush(varlit::DeviceFlush::Os); assert_eq!(spec.device_flush(), varlit::DeviceFlush::Os); assert_eq!(flushed_probe(varlit::DeviceFlush::Os)?, 3); Ok(()) },
        invalid { let spec = ProbeFormat::spec().with_device_flush(varlit::DeviceFlush::Os).with_device_flush(varlit::DeviceFlush::Full); assert_eq!(spec.device_flush(), varlit::DeviceFlush::Full, "the last setting wins"); Ok(()) }
    ),
    contract!("core/file.rs::file::FileMatrixDurabilityBarrier::fn:with_device_flush@0335b12f1f65ad09",
        valid { use varlit::MatrixDurabilityBarrier; let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("barrier"); std::fs::write(&path, b"cells")?; let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&path)?; let mut barrier = varlit::FileMatrixDurabilityBarrier::with_device_flush(varlit::DeviceFlush::Os); barrier.sync_matrix_data(&mut file)?; barrier.sync_matrix_commit(&mut file)?; assert_eq!(std::fs::read(&path)?, b"cells"); Ok(()) },
        invalid { let os = varlit::FileMatrixDurabilityBarrier::with_device_flush(varlit::DeviceFlush::Os); let full = varlit::FileMatrixDurabilityBarrier::default(); assert_ne!(format!("{os:?}"), format!("{full:?}"), "the default barrier flushes the drive cache"); Ok(()) }
    ),
    contract!("core/file/record_fields.rs::file::record_fields::FieldsCodec < T >::fn:new@b327443ac7b08f53",
        valid { let codec = varlit::__core::__private::FieldsCodec::<WalkRow>::new(|_, _| Ok(())); assert!(<WalkRow as varlit::VarlitBlock>::__VARLIT_FIELDS.is_some()); let _ = codec; Ok(()) },
        invalid { let codec = varlit::__core::__private::FieldsCodec::<WalkWrong>::new(|_, _| Err(varlit::Error::UnexpectedEof)); assert!(<WalkWrong as varlit::VarlitBlock>::__VARLIT_FIELDS.is_some()); let _ = codec; Ok(()) }
    ),
    contract!("core/format.rs::format::BlockDescriptor::fn:new@b4c9c42d806aed16",
        valid { let b = varlit::BlockDescriptor::new(9, "B", 2, varlit::BlockKind::Fixed, &[]); assert_eq!((b.id, b.name, b.version, b.kind), (9, "B", 2, varlit::BlockKind::Fixed)); dup_block_spec(const { &[varlit::BlockDescriptor::new(1, "A", 1, varlit::BlockKind::Fixed, &[])] }).validate()?; Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(1, "A", 1, varlit::BlockKind::Fixed, &[]), varlit::BlockDescriptor::new(1, "B", 1, varlit::BlockKind::Fixed, &[])] }); assert!(matches!(spec.validate(), Err(varlit::Error::InvalidFormatSpec("duplicate block id")))); Ok(()) }
    ),
    contract!("core/format.rs::format::FieldDescriptor::fn:new@12ac684f79f19811",
        valid { let f = varlit::FieldDescriptor::new(3, "x", varlit::WireType::U32, varlit::FieldPresence::Required); assert_eq!((f.id, f.name, f.wire_type), (3, "x", varlit::WireType::U32)); Ok(()) },
        invalid { let f = varlit::FieldDescriptor::new(4, "y", varlit::WireType::Bytes, varlit::FieldPresence::Required); assert_ne!((f.id, f.wire_type), (3, varlit::WireType::U32)); Ok(()) }
    ),
    contract!("core/format.rs::format::FileHeaderDescriptor::fn:new@22bd5d564d3cadba",
        valid { let d = varlit::FileHeaderDescriptor::new("H", &[]); assert_eq!((d.name, d.fields.len()), ("H", 0)); Ok(()) },
        invalid { let d = varlit::FileHeaderDescriptor::new("H", &[]); let other = varlit::FileHeaderDescriptor::new("G", &[]); assert_ne!(other.name, d.name); Ok(()) }
    ),
    contract!("core/format.rs::format::FooterDescriptor::fn:new@22bd5d564d3cadba",
        valid { let d = varlit::FooterDescriptor::new("F", &[]); assert_eq!((d.name, d.fields.len()), ("F", 0)); Ok(()) },
        invalid { let d = varlit::FooterDescriptor::new("F", &[]); let other = varlit::FooterDescriptor::new("E", &[]); assert_ne!(other.name, d.name); Ok(()) }
    ),
    contract!("core/format.rs::format::LeadInDescriptor::fn:new@22bd5d564d3cadba",
        valid { let d = varlit::LeadInDescriptor::new("L", &[]); assert_eq!((d.name, d.fields.len()), ("L", 0)); Ok(()) },
        invalid { let d = varlit::LeadInDescriptor::new("L", &[]); let other = varlit::LeadInDescriptor::new("K", &[]); assert_ne!(other.name, d.name); Ok(()) }
    ),
    contract!("core/format.rs::format::MatrixAuxDescriptor::fn:new@b8de205694cad0d6",
        valid { let d = varlit::MatrixAuxDescriptor::new("aux", 8); assert_eq!((d.name, d.byte_len), ("aux", 8)); Ok(()) },
        invalid { let d = varlit::MatrixAuxDescriptor::new("aux", 8); let other = varlit::MatrixAuxDescriptor::new("aux", 16); assert_ne!(other.byte_len, d.byte_len); Ok(()) }
    ),
    contract!("core/format.rs::format::MatrixDimensionDescriptor::fn:new@b17377394397294b",
        valid { let d = varlit::MatrixDimensionDescriptor::new("row"); assert_eq!(d.name, "row"); Ok(()) },
        invalid { let d = varlit::MatrixDimensionDescriptor::new("row"); let other = varlit::MatrixDimensionDescriptor::new("col"); assert_ne!(other.name, d.name); Ok(()) }
    ),
    contract!("core/format.rs::format::MatrixCommitDescriptor::fn:new@13279365f05e2a29",
        valid { let d = varlit::MatrixCommitDescriptor::new("data", varlit::MatrixCommitKind::Cell); assert_eq!((d.name, d.kind), ("data", varlit::MatrixCommitKind::Cell)); Ok(()) },
        invalid { let d = varlit::MatrixCommitDescriptor::new("data", varlit::MatrixCommitKind::Cell); let other = varlit::MatrixCommitDescriptor::new("data", varlit::MatrixCommitKind::Single); assert_ne!(other.kind, d.kind); Ok(()) }
    ),
    contract!("core/format.rs::format::struct:BlockIdentity@cbf29ce484222325",
        valid { let spec = ProbeFormat::spec(); let identity: varlit::BlockIdentity = <Probe as varlit::VarlitBlock>::IDENTITY; assert_eq!(spec.block_identity(1), Some(identity)); Ok(()) },
        invalid { static STRAY: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(999, None, false, 0)]; let stray: varlit::BlockIdentity = STRAY[0]; assert_eq!(stray.id(), 999); assert!(matches!(ProbeFormat::spec().with_block_identities(STRAY).validate(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:BlockIdentity@c5cdcc2b34302a13",
        valid { let identity: varlit::BlockIdentity = <Probe as varlit::VarlitBlock>::IDENTITY; assert_eq!(ProbeFormat::spec().block_identities(), &[identity][..]); Ok(()) },
        invalid { static STRAY: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(999, None, false, 0)]; assert!(ProbeFormat::spec().with_block_identities(STRAY).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:new@68b1d48e3ace75cf",
        valid { let built = varlit::BlockIdentity::new(1, <Probe as varlit::VarlitBlock>::ENDIAN, <Probe as varlit::VarlitBlock>::IS_KEYED, <Probe as varlit::VarlitBlock>::SCHEMA_FINGERPRINT); assert_eq!(built, <Probe as varlit::VarlitBlock>::IDENTITY); Ok(()) },
        invalid { static STRAY: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(999, None, false, 0)]; assert!(matches!(ProbeFormat::spec().with_block_identities(STRAY).validate(), Err(varlit::Error::InvalidFormatSpec(_)))); let built = varlit::BlockIdentity::new(1, None, false, 0); assert_ne!(built, <Probe as varlit::VarlitBlock>::IDENTITY); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:id@9beca0d42b8b6909",
        valid { assert_eq!(<Probe as varlit::VarlitBlock>::IDENTITY.id(), 1); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().block_identity(varlit::BlockIdentity::new(2, None, false, 0).id()), None); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:endian@f5b336edf705edfb",
        valid { assert_eq!(<Probe as varlit::VarlitBlock>::IDENTITY.endian(), <Probe as varlit::VarlitBlock>::ENDIAN); assert_eq!(varlit::BlockIdentity::new(1, Some(varlit::Endian::Big), false, 0).endian(), Some(varlit::Endian::Big)); Ok(()) },
        invalid { let spec = ProbeFormat::spec(); let mut base = spec; base = base.with_schema_hash(0); static BIG: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(1, Some(varlit::Endian::Big), false, 0)]; static NONE: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(1, None, false, 0)]; assert_ne!(BIG[0].endian(), NONE[0].endian()); assert_ne!(base.with_block_identities(BIG).computed_schema_hash(), base.with_block_identities(NONE).computed_schema_hash()); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:is_keyed@54677dc27def8ac5",
        valid { assert_eq!(<Probe as varlit::VarlitBlock>::IDENTITY.is_keyed(), <Probe as varlit::VarlitBlock>::IS_KEYED); assert!(!<Probe as varlit::VarlitBlock>::IDENTITY.is_keyed()); Ok(()) },
        invalid { static KEYED: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(1, None, true, 0)]; static PLAIN: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(1, None, false, 0)]; assert!(KEYED[0].is_keyed()); assert_ne!(ProbeFormat::spec().with_block_identities(KEYED).computed_schema_hash(), ProbeFormat::spec().with_block_identities(PLAIN).computed_schema_hash()); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:fingerprint@3224d45962e29fd3",
        valid { assert_eq!(<Probe as varlit::VarlitBlock>::IDENTITY.fingerprint(), <Probe as varlit::VarlitBlock>::SCHEMA_FINGERPRINT); Ok(()) },
        invalid { static WRONG: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(1, <Probe as varlit::VarlitBlock>::ENDIAN, false, 0xBAD)]; assert_ne!(WRONG[0].fingerprint(), <Probe as varlit::VarlitBlock>::SCHEMA_FINGERPRINT); let dir = private_tempdir::private_tempdir()?; let spec = ProbeFormat::spec().with_block_identities(WRONG); let pushed = spec.create(dir.path().join("wrong")).and_then(|mut file| file.push(&Probe { value: 1 })); assert!(pushed.is_err(), "a typed push must refuse an identity whose fingerprint is not the type's"); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:block_identities@2e949c0199294910",
        valid { assert_eq!(ProbeFormat::spec().block_identities(), &[<Probe as varlit::VarlitBlock>::IDENTITY][..]); Ok(()) },
        invalid { let spec = ProbeFormat::spec(); let bare = spec.with_block_identities(&[]); assert!(bare.block_identities().is_empty()); assert_ne!(bare.computed_schema_hash(), spec.computed_schema_hash()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:block_identity@7de1314ee23c209a",
        valid { assert_eq!(ProbeFormat::spec().block_identity(1), Some(<Probe as varlit::VarlitBlock>::IDENTITY)); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().block_identity(999), None); assert_eq!(ProbeFormat::spec().with_block_identities(&[]).block_identity(1), None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_block_identities@7b2c162149454389",
        valid { static IDS: &[varlit::BlockIdentity] = &[<Probe as varlit::VarlitBlock>::IDENTITY]; let spec = ProbeFormat::spec(); assert_eq!(spec.with_block_identities(&[]).with_block_identities(IDS).computed_schema_hash(), spec.computed_schema_hash()); assert_eq!(QualificationProbe::spec().schema_hash(), QualificationProbe::spec().with_block_identities(&[]).with_block_identities(QualificationProbe::spec().block_identities()).computed_schema_hash()); Ok(()) },
        invalid { static STRAY: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(999, None, false, 0)]; assert!(matches!(ProbeFormat::spec().with_block_identities(STRAY).validate(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:ring_bytes@4a26577e3732d3f6",
        valid { let spec = keyed_builder().keyed_storage(varlit::KeyedStorage::IN_PLACE).ring_bytes(1 << 20).build()?; assert_eq!(spec.ring_bytes(), Some(1 << 20)); assert_eq!(probe_builder().build()?.ring_bytes(), None); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let spec = keyed_builder().keyed_storage(varlit::KeyedStorage::IN_PLACE).ring_bytes(varlit::FormatSpec::MAX_RING_BYTES + 1).build(); assert!(spec.map_or(true, |spec| varlit::VarlitFile::create(spec, directory.path().join("over")).is_err()), "a ring past the format's bound is refused"); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:ring_growth_percent@5a5e79fe00737e3e",
        valid { let spec = keyed_builder().keyed_storage(varlit::KeyedStorage::IN_PLACE).ring_growth_percent(40).build()?; assert_eq!(spec.ring_growth_percent(), 40); assert_eq!(probe_builder().build()?.ring_growth_percent(), varlit::FormatSpec::DEFAULT_RING_GROWTH_PERCENT); Ok(()) },
        invalid { assert!(matches!(keyed_builder().keyed_storage(varlit::KeyedStorage::IN_PLACE).ring_growth_percent(101).build(), Err(varlit::Error::InvalidFormatSpec(message)) if message.contains("ring growth"))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:checkpoint_bytes@98d2da5a9ac38f42",
        valid { let spec = keyed_builder().keyed_storage(varlit::KeyedStorage::IN_PLACE).checkpoint_bytes(1 << 20).build()?; assert_eq!(spec.checkpoint_bytes(), Some(1 << 20)); assert_eq!(probe_builder().build()?.checkpoint_bytes(), None); Ok(()) },
        invalid { assert!(matches!(keyed_builder().keyed_storage(varlit::KeyedStorage::IN_PLACE).checkpoint_bytes(0).build(), Err(varlit::Error::InvalidFormatSpec(message)) if message.contains("checkpoint bytes"))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:keyed_storage@635d75afd40e24ce",
        valid { let storage = varlit::KeyedStorage::IN_PLACE.with_free_space_percent(2); let spec = keyed_builder().keyed_storage(storage).build()?; assert_eq!(spec.keyed_storage(), Some(storage)); assert_eq!(spec.computed_schema_hash(), KeyedStore::spec().computed_schema_hash()); Ok(()) },
        invalid { assert!(matches!(keyed_builder().keyed_storage(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(9)).build(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:anchors@d70251dbe31727e6",
        valid { let spec = probe_builder().anchors(SMALL_ANCHORS).build()?; assert_eq!(spec.effective_anchors(), SMALL_ANCHORS); assert_eq!(probe_builder().build()?.effective_anchors(), varlit::AnchorPolicy::DEFAULT); Ok(()) },
        invalid { let d = private_tempdir::private_tempdir()?; let spec = probe_builder().anchors(varlit::AnchorPolicy::every(12, false)).build(); assert!(spec.map_or(true, |spec| matches!(spec.create(d.path().join("bad")), Err(varlit::Error::InvalidFormatSpec(_))))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:device_flush@13d0b155b283809f",
        valid { let spec = probe_builder().device_flush(varlit::DeviceFlush::Os).build()?; assert_eq!(spec.device_flush(), varlit::DeviceFlush::Os); Ok(()) },
        invalid { let spec = probe_builder().device_flush(varlit::DeviceFlush::Os).device_flush(varlit::DeviceFlush::Full).build()?; assert_eq!(spec.device_flush(), varlit::DeviceFlush::Full, "the last setting wins"); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:keyed_storage_stats@ec0841772d12ce91",
        valid { let (_d, path) = keyed_fixture()?; let reader = KeyedStore::spec().open_reader(&path)?; let stats = reader.keyed_storage_stats()?; assert_eq!(stats.keys, 3); assert_eq!(stats, reader.file().keyed_storage_stats()?); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let path = dir.path().join("plain"); ProbeFormat::spec().create_writer(&path)?.sync()?; let reader = ProbeFormat::spec().open_reader(&path)?; assert!(matches!(reader.keyed_storage_stats(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:keyed_storage_stats@ec0841772d12ce91",
        valid { let (_d, path) = keyed_fixture()?; let mut writer = KeyedStore::spec().open_writer(&path)?; writer.put_keyed(&KeyedValue { id: 9, bytes: vec![9] })?; writer.sync()?; assert_eq!(writer.keyed_storage_stats()?.keys, 4); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let writer = ProbeFormat::spec().create_writer(dir.path().join("plain"))?; assert!(matches!(writer.keyed_storage_stats(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:matrix_cell_payload_into@6d1da4fea8448e23",
        valid { let (_d, path) = aux_grid_fixture()?; let file = AuxGrid::spec().open_readonly(&path)?; let mut out = vec![0xee; 32]; file.matrix_cell_payload_into::<AuxCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out, 11u64.to_le_bytes()); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let file = AuxGrid::spec().open_readonly(&path)?; let mut out = Vec::new(); assert!(matches!(file.matrix_cell_payload_into::<AuxCell>(varlit::MatrixKey::new(1, 1), &mut out), Err(varlit::Error::MatrixNotCommitted))); let limited = varlit::VarlitFile::open_readonly(AuxGrid::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(4)), &path)?; assert!(matches!(limited.matrix_cell_payload_into::<AuxCell>(varlit::MatrixKey::new(0, 0), &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:matrix_cell_payload_into@6d1da4fea8448e23",
        valid { let (_d, path) = aux_grid_fixture()?; let reader = AuxGrid::spec().open_reader(&path)?; let mut out = vec![0xee; 32]; reader.matrix_cell_payload_into::<AuxCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out, 11u64.to_le_bytes()); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let reader = AuxGrid::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(4)).open_reader(&path)?; let mut out = Vec::new(); assert!(matches!(reader.matrix_cell_payload_into::<AuxCell>(varlit::MatrixKey::new(0, 0), &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:matrix_cell_payload_into@6d1da4fea8448e23",
        valid { let (_d, path) = aux_grid_fixture()?; let writer = AuxGrid::spec().open_writer(&path)?; let mut out = vec![0xee; 32]; writer.matrix_cell_payload_into::<AuxCell>(varlit::MatrixKey::new(0, 0), &mut out)?; assert_eq!(out, 11u64.to_le_bytes()); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let writer = AuxGrid::spec().open_writer(&path)?; let mut out = Vec::new(); assert!(matches!(writer.matrix_cell_payload_into::<AuxCell>(varlit::MatrixKey::new(0, 1), &mut out), Err(varlit::Error::MatrixNotCommitted))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_matrix_aux_into@37bc608e2bdabc7a",
        valid { let (_d, path) = aux_grid_fixture()?; let file = AuxGrid::spec().open_readonly(&path)?; let mut out = vec![0xee; 32]; file.read_matrix_aux_into("notes", 2, 3, &mut out)?; assert_eq!(out, [3, 4, 5]); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let file = AuxGrid::spec().open_readonly(&path)?; let mut out = Vec::new(); assert!(matches!(file.read_matrix_aux_into("notes", 6, 4, &mut out), Err(varlit::Error::MatrixAuxOutOfBounds { .. }))); let limited = varlit::VarlitFile::open_readonly(AuxGrid::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(2)), &path)?; assert!(matches!(limited.read_matrix_aux_into("notes", 0, 3, &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_aux_into@37bc608e2bdabc7a",
        valid { let (_d, path) = aux_grid_fixture()?; let reader = AuxGrid::spec().open_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_matrix_aux_into("notes", 0, 8, &mut out)?; assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8]); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let reader = AuxGrid::spec().open_reader(&path)?; let mut out = Vec::new(); assert!(matches!(reader.read_matrix_aux_into("missing", 0, 1, &mut out), Err(varlit::Error::MatrixAuxMissing(_)))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_aux_into@37bc608e2bdabc7a",
        valid { let (_d, path) = aux_grid_fixture()?; let mut writer = AuxGrid::spec().open_writer(&path)?; writer.write_matrix_aux("notes", 0, &[9])?; let mut out = vec![0xee; 32]; writer.read_matrix_aux_into("notes", 0, 2, &mut out)?; assert_eq!(out, [9, 2]); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let writer = AuxGrid::spec().open_writer(&path)?; let mut out = Vec::new(); assert!(matches!(writer.read_matrix_aux_into("notes", 8, 1, &mut out), Err(varlit::Error::MatrixAuxOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::DirectoryRead < '_ , D >::fn:metadata_into@1dc2647135e225ab",
        valid { let (_d, path) = metadata_fixture()?; let file = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let entries = crate::pages::all_entries!(file); let read = file.with_directory(&entries)?; let mut out = vec![0xee; 32]; assert!(read.metadata_into("owner", &mut out)?); assert_eq!(out, b"new"); assert_eq!(Some(out), read.metadata("owner")?); Ok(()) },
        invalid { let (_d, path) = metadata_fixture()?; let file = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let entries = crate::pages::all_entries!(file); let read = file.with_directory(&entries)?; let mut out = vec![0xee; 4]; assert!(!read.metadata_into("missing", &mut out)?); assert!(out.is_empty()); let limited = varlit::VarlitFile::open_readonly(ProbeFormat::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(4)), &path)?; let entries = crate::pages::all_entries!(limited); assert!(matches!(limited.with_directory(&entries)?.metadata_into("owner", &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:metadata_into@1dc2647135e225ab",
        valid { let (_d, path) = metadata_fixture()?; let file = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let mut out = vec![0xee; 32]; assert!(file.metadata_into("owner", &mut out)?); assert_eq!(out, b"new"); assert_eq!(Some(out), file.metadata("owner")?); Ok(()) },
        invalid { let (_d, path) = metadata_fixture()?; let file = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let mut out = vec![0xee; 4]; assert!(!file.metadata_into("missing", &mut out)?); assert!(out.is_empty()); let limited = varlit::VarlitFile::open_readonly(ProbeFormat::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(4)), &path)?; assert!(matches!(limited.metadata_into("owner", &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:metadata_into@1dc2647135e225ab",
        valid { let (_d, path) = metadata_fixture()?; let reader = ProbeFormat::spec().open_reader(&path)?; let mut out = vec![0xee; 32]; assert!(reader.metadata_into("owner", &mut out)?); assert_eq!(out, b"new"); Ok(()) },
        invalid { let (_d, path) = metadata_fixture()?; let reader = ProbeFormat::spec().with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(4)).open_reader(&path)?; let mut out = Vec::new(); assert!(matches!(reader.metadata_into("owner", &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/layout.rs::layout::LayoutReader::fn:read_metadata_into@45f1aaebdb158e7b",
        valid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_metadata_into(0, &mut out)?; assert_eq!(out, b"meta"); Ok(()) },
        invalid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader_with_limits(&path, varlit::ReadLimits::missing().with_max_record_payload_len(3))?; let mut out = Vec::new(); assert!(matches!(reader.read_metadata_into(0, &mut out), Err(varlit::Error::LimitExceeded { .. }))); assert!(reader.read_metadata_into(1, &mut out).is_err()); Ok(()) }
    ),
    contract!("core/layout.rs::layout::LayoutReader::fn:read_metadata_range_into@bf44c733f3081bd1",
        valid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_metadata_range_into(0, 1, 2, &mut out)?; assert_eq!(out, b"et"); Ok(()) },
        invalid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader(&path)?; let mut out = Vec::new(); assert!(reader.read_metadata_range_into(0, 3, 2, &mut out).is_err()); let limited = OwnershipHeader::spec().open_layout_reader_with_limits(&path, varlit::ReadLimits::missing().with_max_record_payload_len(1))?; assert!(matches!(limited.read_metadata_range_into(0, 0, 2, &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/layout.rs::layout::LayoutReader::fn:read_raw_into@67b20b2ef0f21870",
        valid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_raw_into(0, &mut out)?; assert_eq!(out, b"data"); Ok(()) },
        invalid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader_with_limits(&path, varlit::ReadLimits::missing().with_max_record_payload_len(3))?; let mut out = Vec::new(); assert!(matches!(reader.read_raw_into(0, &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/layout.rs::layout::LayoutReader::fn:read_raw_range_into@9cbb7ac090e38714",
        valid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_raw_range_into(0, 2, 2, &mut out)?; assert_eq!(out, b"ta"); Ok(()) },
        invalid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::spec().open_layout_reader(&path)?; let mut out = Vec::new(); assert!(reader.read_raw_range_into(0, 3, 2, &mut out).is_err()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_reader_segment_methods_tokens@70674b1d9c0dcef2", generated "read_data_metadata_into",
        valid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::open_layout_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_data_metadata_into(0, &mut out)?; assert_eq!(out, b"meta"); reader.read_data_raw_into(0, &mut out)?; assert_eq!(out, b"data"); reader.read_data_raw_range_into(0, 1, 2, &mut out)?; assert_eq!(out, b"at"); reader.read_data_metadata_range_into(0, 0, 1, &mut out)?; assert_eq!(out, b"m"); Ok(()) },
        invalid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::open_layout_reader(&path)?; let mut out = Vec::new(); assert!(reader.read_data_metadata_into(1, &mut out).is_err()); assert!(reader.read_data_raw_range_into(0, 3, 2, &mut out).is_err()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_typed_api_tokens@27f9300e139f187d", generated "read_raw_into",
        valid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::open_layout_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_raw_into(0, &mut out)?; assert_eq!(out, b"data"); reader.read_metadata_into(0, &mut out)?; assert_eq!(out, b"meta"); reader.read_raw_range_into(0, 0, 1, &mut out)?; assert_eq!(out, b"d"); reader.read_metadata_range_into(0, 3, 1, &mut out)?; assert_eq!(out, b"a"); Ok(()) },
        invalid { let (_d, path) = layout_fixture()?; let reader = OwnershipHeader::open_layout_reader_with_limits(&path, varlit::ReadLimits::missing().with_max_record_payload_len(3))?; let mut out = Vec::new(); assert!(matches!(reader.read_raw_into(0, &mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:matrix_reader_aux_methods@b9ead5373fa98bb2", generated "read_notes_aux_into",
        valid { let (_d, path) = aux_grid_fixture()?; let reader = AuxGrid::open_reader(&path)?; let mut out = vec![0xee; 32]; reader.read_notes_aux_into(1, 2, &mut out)?; assert_eq!(out, [2, 3]); assert_eq!(reader.notes_aux_len()?, 8); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let reader = AuxGrid::open_reader(&path)?; let mut out = Vec::new(); assert!(matches!(reader.read_notes_aux_into(7, 2, &mut out), Err(varlit::Error::MatrixAuxOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:matrix_writer_aux_methods@9cac4e5b3b6e1a88", generated "read_notes_aux_into",
        valid { let (_d, path) = aux_grid_fixture()?; let mut writer = AuxGrid::open_writer(&path)?; writer.write_notes_aux(7, &[0])?; let mut out = vec![0xee; 32]; writer.read_notes_aux_into(6, 2, &mut out)?; assert_eq!(out, [7, 0]); Ok(()) },
        invalid { let (_d, path) = aux_grid_fixture()?; let writer = AuxGrid::open_writer(&path)?; let mut out = Vec::new(); assert!(matches!(writer.read_notes_aux_into(8, 1, &mut out), Err(varlit::Error::MatrixAuxOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpecBuilder::fn:block_identities@b4a0329ee9d21848",
        valid { let spec = ProbeFormat::spec(); let rebuilt = varlit::FormatSpec::builder().magic(spec.magic()).version(spec.version()).endian(spec.endian()).integrity_policy(spec.integrity_policy()).blocks(spec.blocks()).block_identities(spec.block_identities()).build()?; assert_eq!(rebuilt.block_identities(), spec.block_identities()); assert_eq!(rebuilt.block_identity(1), Some(<Probe as varlit::VarlitBlock>::IDENTITY)); Ok(()) },
        invalid { static STRAY: &[varlit::BlockIdentity] = &[varlit::BlockIdentity::new(999, None, false, 0)]; let spec = ProbeFormat::spec(); let built = varlit::FormatSpec::builder().magic(spec.magic()).version(spec.version()).blocks(spec.blocks()).block_identities(STRAY).build(); assert!(built.is_err()); Ok(()) }
    ),
    // #196: the identity also records whether the block puts a variable block
    // in a positional slot, which picks a new file's container marker.
    contract!("core/traits.rs::traits::VarlitBlock::const:IDENTITY@1d98bdd6ae384ed3",
        valid { let identity = <Probe as varlit::VarlitBlock>::IDENTITY; assert_eq!((identity.id(), identity.is_keyed(), identity.fingerprint()), (1, false, <Probe as varlit::VarlitBlock>::SCHEMA_FINGERPRINT)); let tail = <positional::TailItem as varlit::VarlitBlock>::IDENTITY; assert_eq!((tail.id(), tail.fingerprint()), (67, <positional::TailItem as varlit::VarlitBlock>::SCHEMA_FINGERPRINT)); assert_eq!(&positional::created_marker(positional::Legacy::spec(), 4)?, b"VARVF1"); Ok(()) },
        invalid { assert_ne!(<Probe as varlit::VarlitBlock>::IDENTITY, <OwnedEntry as varlit::VarlitBlock>::IDENTITY); assert!(<OwnedEntry as varlit::VarlitBlock>::IDENTITY.is_keyed()); assert!(!<positional::Holder as varlit::VarlitBlock>::IDENTITY.is_keyed()); assert_eq!(&positional::created_marker(positional::Plain::spec(), 4)?, b"VARVE1"); Ok(()) }
    ),
    contract!("core/format.rs::format::ReadValidation::fn:new@32aefa8508c4d9ac",
        valid { assert_eq!(varlit::ReadValidation::new(true, true), varlit::ReadValidation::FULL); assert_eq!(read_policy_probe(varlit::ReadValidation::new(false, false), true, false)??, Probe { value: 127 }); Ok(()) },
        invalid { assert!(matches!(read_policy_probe(varlit::ReadValidation::new(true, false), true, false)?, Err(varlit::Error::ChecksumMismatch { .. }))); assert_ne!(varlit::ReadValidation::new(true, false), varlit::ReadValidation::TRUSTED); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockCompressionDescriptor::fn:new@1cf20f594a10e429",
        valid { let d = varlit::BlockCompressionDescriptor::new(5, varlit::VariableCompression::zstd(varlit::CompressionHeaderMode::RecordExplicit)); assert_eq!(d.block_id, 5); assert_eq!(d.compression.header_mode, varlit::CompressionHeaderMode::RecordExplicit); Ok(()) },
        invalid { let spec = ProbeFormat::spec().with_block_compression(const { &[varlit::BlockCompressionDescriptor::new(1, varlit::VariableCompression::zstd(varlit::CompressionHeaderMode::RecordExplicit))] }); assert!(spec.validate().is_err(), "a fixed block cannot be compressed"); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockResidencyDescriptor::fn:new@5d6445f46c5795f9",
        valid { let d = varlit::BlockResidencyDescriptor::new(1, false); assert_eq!((d.block_id, d.resident), (1, false)); Ok(()) },
        invalid { let spec = ProbeFormat::spec().with_block_residency(const { &[varlit::BlockResidencyDescriptor::new(999, false)] }); assert!(matches!(spec.validate(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/layout.rs::layout::LayoutSegmentInfo::fn:new@b17377394397294b",
        valid { let mut info = varlit::LayoutSegmentInfo::new("Data"); info.raw_offset = 8; info.raw_len = 4; assert_eq!((info.name, info.raw_offset, info.raw_len), ("Data", 8, 4)); assert!(info.fields.is_empty()); Ok(()) },
        invalid { let info = varlit::LayoutSegmentInfo::new("Data"); assert_eq!(info.field("missing"), None); assert_eq!(info.segment_end, 0); Ok(()) }
    ),
    contract!("core/layout.rs::layout::LayoutTailInfo::fn:new@d1d8fac15d4fff67",
        valid { let tail = varlit::LayoutTailInfo::new(40, 64, varlit::LayoutTailKind::InvalidSegmentBounds); let status = varlit::AdapterTailStatus::new(tail, Some(56), None); assert_eq!(status.available_len, 24); Ok(()) },
        invalid { let tail = varlit::LayoutTailInfo::new(64, 40, varlit::LayoutTailKind::TruncatedHeader); assert!(tail.offset > tail.file_len); let status = varlit::AdapterTailStatus::new(tail, None, None); assert_eq!(status.available_len, 0); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixCommitEvent::fn:new@c64fed41a994602e",
        valid { let event = varlit::MatrixCommitEvent::new(7, "cells", varlit::MatrixKey::new(3, 5), 4096, 4); assert_eq!((event.block_id, event.category, event.key, event.slot_offset, event.slot_len), (7, "cells", varlit::MatrixKey::new(3, 5), 4096, 4)); Ok(()) },
        invalid { let event = varlit::MatrixCommitEvent::new(7, "cells", varlit::MatrixKey::new(3, 5), 4096, 4); assert_ne!(event, varlit::MatrixCommitEvent::new(7, "cells", varlit::MatrixKey::new(3, 6), 4096, 4)); Ok(()) }
    ),
    contract!("core/format.rs::format::MatrixBlockDescriptor::fn:new@3e7f88621fd019ee",
        valid { let d = varlit::MatrixBlockDescriptor::new(1, ["row", "col"], "data", 8, [4, 8]); assert_eq!((d.block_id, d.slot_stride, d.tile), (1, 8, [4, 8])); Ok(()) },
        invalid { let d = varlit::MatrixBlockDescriptor::new(1, ["row", "col"], "data", 8, [4, 8]); let other = varlit::MatrixBlockDescriptor::new(1, ["row", "col"], "data", 8, [0, 0]); assert_ne!(other.tile, d.tile); Ok(()) }
    ),
    contract!("core/format.rs::format::LayoutFinalize::fn:new@18165aa88d1aa4bb",
        valid { let d = varlit::LayoutFinalize::new(varlit::LayoutAnchor::SegmentEnd, varlit::LayoutAnchor::AfterLeadIn); assert_eq!((d.target, d.relative_to), (varlit::LayoutAnchor::SegmentEnd, varlit::LayoutAnchor::AfterLeadIn)); Ok(()) },
        invalid { let d = varlit::LayoutFinalize::new(varlit::LayoutAnchor::SegmentEnd, varlit::LayoutAnchor::AfterLeadIn); let other = varlit::LayoutFinalize::new(varlit::LayoutAnchor::RawRegionStart, varlit::LayoutAnchor::AfterLeadIn); assert_ne!(other.target, d.target); Ok(()) }
    ),
    contract!("core/layout.rs::layout::LayoutFieldValue::fn:new@f7e3196b03a481f3",
        valid { let d = varlit::LayoutFieldValue::new("kind", varlit::LayoutValue::U16(42)); assert_eq!((d.name, d.value.to_u16("kind")?), ("kind", 42)); Ok(()) },
        invalid { let d = varlit::LayoutFieldValue::new("kind", varlit::LayoutValue::U16(42)); let other = varlit::LayoutFieldValue::new("kind", varlit::LayoutValue::U32(42)); assert_ne!(other.value, d.value); Ok(()) }
    ),
    contract!("core/format.rs::format::MetadataDescriptor::fn:new@66ff0f2d6ad50890",
        valid { let d = varlit::MetadataDescriptor::new("M", varlit::LayoutBytesSource::Caller); assert_eq!(d.name, "M"); Ok(()) },
        invalid { let d = varlit::MetadataDescriptor::new("N", varlit::LayoutBytesSource::Caller); assert_ne!(d.name, "M"); Ok(()) }
    ),
    contract!("core/format.rs::format::RawRegionDescriptor::fn:new@66ff0f2d6ad50890",
        valid { let d = varlit::RawRegionDescriptor::new("M", varlit::LayoutBytesSource::Caller); assert_eq!(d.name, "M"); Ok(()) },
        invalid { let d = varlit::RawRegionDescriptor::new("N", varlit::LayoutBytesSource::Caller); assert_ne!(d.name, "M"); Ok(()) }
    ),
    contract!("core/format.rs::format::LayoutFieldDescriptor::fn:new@2db2d918812d5b01",
        valid { let d = varlit::LayoutFieldDescriptor::new("kind", varlit::LayoutFieldType::U16, varlit::LayoutFieldSource::Caller, None); assert_eq!((d.name, d.endian), ("kind", None)); Ok(()) },
        invalid { let d = varlit::LayoutFieldDescriptor::new("kind", varlit::LayoutFieldType::U16, varlit::LayoutFieldSource::Caller, Some(varlit::Endian::Big)); assert_eq!(d.endian, Some(varlit::Endian::Big)); Ok(()) }
    ),
    contract!("core/format.rs::format::LayoutPartDescriptor::fn:new@990555f3fc1ccc38",
        valid { let spec = OwnershipHeader::spec(); let layout = spec.layout(); let first = layout.parts[0]; let rebuilt = varlit::LayoutPartDescriptor::new(first.name, first.kind); assert_eq!(rebuilt, first); Ok(()) },
        invalid { let spec = OwnershipHeader::spec(); let layout = spec.layout(); let rebuilt = varlit::LayoutPartDescriptor::new("Other", layout.parts[0].kind); assert_ne!(rebuilt, layout.parts[0]); Ok(()) }
    ),
    contract!("core/format.rs::format::LayoutSpec::fn:new@f07b9bb8b58ba7cb",
        valid { let layout = OwnershipHeader::spec().layout(); let rebuilt = varlit::LayoutSpec::new(layout.preset, layout.parts); assert_eq!(rebuilt, layout); Ok(()) },
        invalid { let layout = OwnershipHeader::spec().layout(); let empty = varlit::LayoutSpec::new(layout.preset, &[]); assert_ne!(empty, layout); Ok(()) }
    ),
    contract!("core/format.rs::format::SegmentDescriptor::fn:new@cb6570c864b4bcb1",
        valid { let layout = OwnershipHeader::spec().layout(); let varlit::LayoutPartKind::Segment(seg) = layout.parts[1].kind else { panic!("segment") }; let rebuilt = varlit::SegmentDescriptor::new(seg.name, seg.repeat, seg.lead_in, seg.metadata, seg.raw_region, seg.footer); assert_eq!(rebuilt, seg); Ok(()) },
        invalid { let layout = OwnershipHeader::spec().layout(); let varlit::LayoutPartKind::Segment(seg) = layout.parts[1].kind else { panic!("segment") }; let rebuilt = varlit::SegmentDescriptor::new("Other", seg.repeat, seg.lead_in, seg.metadata, seg.raw_region, seg.footer); assert_ne!(rebuilt, seg); Ok(()) }
    ),
    contract!("core/format.rs::format::VariableCompression::fn:new@dcfe6e830385c252",
        valid { let z = varlit::VariableCompression::zstd(varlit::CompressionHeaderMode::RecordExplicit); let rebuilt = varlit::VariableCompression::new(z.algorithm, z.level, z.header_mode, z.min_uncompressed_len, z.only_if_smaller, z.max_uncompressed_len); assert_eq!(rebuilt, z); Ok(()) },
        invalid { let z = varlit::VariableCompression::zstd(varlit::CompressionHeaderMode::RecordExplicit); let other = varlit::VariableCompression::new(z.algorithm, z.level, varlit::CompressionHeaderMode::FileExplicit, z.min_uncompressed_len, z.only_if_smaller, z.max_uncompressed_len); assert_ne!(other, z); Ok(()) }
    ),
    contract!("core/layout.rs::layout::SegmentWrite < 'a >::fn:new@d8676347ab74b12a",
        valid { let w = varlit::SegmentWrite::new("Data", &[], &[], b"m", b"r"); assert_eq!((w.name, w.metadata, w.raw), ("Data", &b"m"[..], &b"r"[..])); Ok(()) },
        invalid { let w = varlit::SegmentWrite::new("Data", &[], &[], b"", b""); assert!(w.metadata.is_empty() && w.raw.is_empty()); Ok(()) }
    ),
    contract!("core/layout.rs::layout::SegmentWriteStream < 'a , M , R >::fn:new@5341864fffd15dcd",
        valid { let w = varlit::SegmentWriteStream::new("Data", &[], &[], 1u8, 2u8); assert_eq!((w.name, w.write_metadata, w.write_raw), ("Data", 1, 2)); Ok(()) },
        invalid { let w = varlit::SegmentWriteStream::new("Other", &[], &[], 0u8, 0u8); assert_ne!(w.name, "Data"); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_schema_hash@1f50c74a63e5388a",
        valid { let spec = WalkFmt::spec(); let computed = spec.computed_schema_hash(); assert_eq!(spec.with_schema_hash(computed).schema_hash(), computed); assert_eq!(spec.with_schema_hash(0).schema_hash(), 0); Ok(()) },
        invalid { let (_d, path) = walk_fixture()?; let wrong = WalkFmt::spec().with_schema_hash(0xDEAD_BEEF); assert!(matches!(wrong.open_reader(&path), Err(varlit::Error::SchemaHashMismatch { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:COMMIT_BLOCK_ID@3b86faeaecf40a75",
        valid { let id = varlit::__private::COMMIT_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::COMMIT_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:CREATION_NONCE_BLOCK_ID@4275f6fc9826f09d",
        valid { let id = varlit::__private::CREATION_NONCE_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::CREATION_NONCE_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:INDEX_BLOCK_ID@9b60e4addd10302a",
        valid { let id = varlit::__private::INDEX_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::INDEX_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:MANIFEST_BLOCK_ID@b5f7f478573b56f5",
        valid { let id = varlit::__private::MANIFEST_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::MANIFEST_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:MATRIX_CHUNK_BLOCK_ID@eb84fa6e9be1bd33",
        valid { let id = varlit::__private::MATRIX_CHUNK_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::MATRIX_CHUNK_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:METADATA_BLOCK_ID@1d1ac8d8b0a27825",
        valid { let id = varlit::__private::METADATA_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::METADATA_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:OPEN_DIGEST_BLOCK_ID@cdb1f751b04e932d",
        valid { let id = varlit::__private::OPEN_DIGEST_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::OPEN_DIGEST_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:OP_BLOCK_ID@db2eb6924b02ff93",
        valid { let id = varlit::__private::OP_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::OP_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:SEGMENT_BLOCK_ID@7db8d0f9507efed1",
        valid { let id = varlit::__private::SEGMENT_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::SEGMENT_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:TOMBSTONE_BLOCK_ID@0f888d413c0bbb3b",
        valid { let id = varlit::__private::TOMBSTONE_BLOCK_ID; assert!(id >= 0xFFFF_0000, "internal ids sit at the top of the id space"); Ok(()) },
        invalid { let spec = dup_block_spec(const { &[varlit::BlockDescriptor::new(varlit::__private::TOMBSTONE_BLOCK_ID, "Reserved", 1, varlit::BlockKind::Fixed, &[])] }); assert!(spec.validate().is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:RECORD_MUTABLE_FLAG_DEAD@8576ae91c28fd7ba",
        valid { let flag = varlit::__private::RECORD_MUTABLE_FLAG_DEAD; assert_eq!(flag.count_ones(), 1); Ok(()) },
        invalid { let flag = varlit::__private::RECORD_MUTABLE_FLAG_DEAD; assert_ne!(flag, 0); Ok(()) }
    ),
    contract!("core/scan_control.rs::scan_control::ScanOptions < 'a >::fn:with_cancellation@93430124e00a31c2",
        valid { let token = varlit::ScanCancellationToken::new(); let o = varlit::ScanOptions::default().with_cancellation(&token); assert!(o.cancellation.is_some()); Ok(()) },
        invalid { let token = varlit::ScanCancellationToken::new(); token.cancel(); let (_d, reader) = stream_fixture(false)?; let o = varlit::ScanOptions::default().with_cancellation(&token); assert!(matches!(reader.verify_all_with_progress(o, |_| {}), Err(varlit::Error::ScanCancelled { .. }))); Ok(()) }
    ),
    contract!("core/scan_control.rs::scan_control::ScanOptions < 'a >::fn:with_progress@b94e901de33153a9",
        valid { let p = varlit::ScanProgressOptions::default().with_every_records(None); let o = varlit::ScanOptions::default().with_progress(p); assert_eq!(o.progress, p); Ok(()) },
        invalid { let o = varlit::ScanOptions::default().with_progress(varlit::ScanProgressOptions::default()); assert_eq!(o.progress, varlit::ScanProgressOptions::default()); Ok(()) }
    ),
    contract!("core/scan_control.rs::scan_control::ScanProgressOptions::fn:with_every_bytes@6f9fd9d7e744cc5a",
        valid { let o = varlit::ScanProgressOptions::default().with_every_bytes(std::num::NonZeroU64::new(7)); assert_eq!(o.every_bytes.map(|v| v.get()), Some(7)); Ok(()) },
        invalid { let o = varlit::ScanProgressOptions::default().with_every_bytes(None); assert_eq!(o.every_bytes, None); Ok(()) }
    ),
    contract!("core/scan_control.rs::scan_control::ScanProgressOptions::fn:with_every_records@ce4ff36afa0e244e",
        valid { let o = varlit::ScanProgressOptions::default().with_every_records(std::num::NonZeroU64::new(5)); assert_eq!(o.every_records.map(|v| v.get()), Some(5)); Ok(()) },
        invalid { let o = varlit::ScanProgressOptions::default().with_every_records(None); assert_eq!(o.every_records, None); Ok(()) }
    ),
    contract!("core/stream.rs::stream::BatchOptions::fn:new@dc2b0696a6bc24a5",
        valid { let d = private_tempdir::private_tempdir()?; let path = d.path().join("b.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let r = w.push_stream_entries([StreamEntry { id: 1, value: 2 }], varlit::BatchOptions::new(4, 4096)); assert!(r.is_ok()); Ok(()) },
        invalid { let d = private_tempdir::private_tempdir()?; let path = d.path().join("b.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let r = w.push_stream_entries([StreamEntry { id: 1, value: 2 }], varlit::BatchOptions::new(0, 4096)); assert!(matches!(r, Err(e) if matches!(e.source, varlit::Error::InvalidBatchOptions { field: "max_records" }))); Ok(()) }
    ),
    contract!("core/stream.rs::stream::BatchOptions::fn:with_max_bytes@61d90fe1225b47b5",
        valid { let d = private_tempdir::private_tempdir()?; let path = d.path().join("b.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let r = w.push_stream_entries([StreamEntry { id: 1, value: 2 }], varlit::BatchOptions::default().with_max_bytes(4096)); assert!(r.is_ok()); Ok(()) },
        invalid { let d = private_tempdir::private_tempdir()?; let path = d.path().join("b.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let r = w.push_stream_entries([StreamEntry { id: 1, value: 2 }], varlit::BatchOptions::default().with_max_bytes(0)); assert!(matches!(r, Err(e) if matches!(e.source, varlit::Error::InvalidBatchOptions { field: "max_bytes" }))); Ok(()) }
    ),
    contract!("core/stream.rs::stream::BatchOptions::fn:with_max_records@1071a0da5e147b91",
        valid { let d = private_tempdir::private_tempdir()?; let path = d.path().join("b.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let r = w.push_stream_entries([StreamEntry { id: 1, value: 2 }], varlit::BatchOptions::default().with_max_records(1)); assert!(r.is_ok()); Ok(()) },
        invalid { let d = private_tempdir::private_tempdir()?; let path = d.path().join("b.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; let r = w.push_stream_entries([StreamEntry { id: 1, value: 2 }], varlit::BatchOptions::default().with_max_records(0)); assert!(matches!(r, Err(e) if matches!(e.source, varlit::Error::InvalidBatchOptions { field: "max_records" }))); Ok(()) }
    ),
    contract!("core/stream.rs::stream::StreamOptions::fn:with_limits@ef189f2053b37609",
        valid { let o = varlit::StreamOptions::default().with_limits(varlit::ResourceLimits::MISSING); assert_eq!(o, varlit::StreamOptions::default()); Ok(()) },
        invalid { let d = private_tempdir::private_tempdir()?; let path = d.path().join("l.varlit"); let mut w = IntoStream::create_stream_writer(&path, varlit::StreamOptions::default())?; w.push_stream_entry(&StreamEntry { id: 1, value: 2 })?; w.sync()?; drop(w); let tight = varlit::StreamOptions::default().with_limits(varlit::ResourceLimits::MISSING.with_max_logical_payload_len(1)); let reader = IntoStream::open_stream_reader(&path, tight)?; let mut cursor = reader.stream_entries_cursor()?; let mut out = <StreamEntry as varlit::VarlitEmpty>::empty(); assert!(matches!(cursor.next_into(&mut out), Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("feature/varlit-core/__test-fault-injection@09612b07b5ecb5a5",
        valid { let token = varlit::ScanCancellationToken::new(); assert!(!token.is_cancelled()); Ok(()) },
        invalid { let token = varlit::ScanCancellationToken::new(); token.cancel(); assert!(token.is_cancelled()); Ok(()) }
    ),
    contract!("feature/varlit/__test-fault-injection@3ac83889dbe23245",
        valid { let token = varlit::ScanCancellationToken::new(); assert!(!token.is_cancelled()); Ok(()) },
        invalid { let token = varlit::ScanCancellationToken::new(); token.cancel(); assert!(token.is_cancelled()); Ok(()) }
    ),
    // Deprecated and empty since 0.14.0: stored CRCs are created and checked
    // in every build, so the contract is the check itself.
    contract!("feature/varlit/integrity@09612b07b5ecb5a5",
        valid { assert_eq!(read_policy_probe(varlit::ReadValidation::FULL, false, false)??, Probe { value: 19 }); Ok(()) },
        invalid { assert!(matches!(read_policy_probe(varlit::ReadValidation::FULL, true, false)?, Err(varlit::Error::ChecksumMismatch { .. }))); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:compression_tokens@26705288e297f8c6", generated "spec",
        valid { let spec = CompressedVc::spec(); assert!(matches!(spec.compression_policy(), varlit::CompressionPolicy::VariableBlocks(c) if c.algorithm == varlit::CompressionAlgorithm::Zstd)); spec.validate()?; Ok(()) },
        invalid { let spec = CompressedVc::spec(); assert_ne!(spec.computed_schema_hash(), spec.with_compression_policy(varlit::CompressionPolicy::None).computed_schema_hash()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_field_source_tokens@bd76bffcbed2d8bb", generated "spec",
        valid { let spec = OwnershipHeader::spec(); let layout = spec.layout(); assert_eq!(layout.parts.len(), 2); spec.validate()?; Ok(()) },
        invalid { let spec = OwnershipHeader::spec(); assert_eq!(spec.layout().preset, varlit::LayoutPreset::None); let native = spec.with_layout(varlit::LayoutSpec::new(varlit::LayoutPreset::VarlitNative, &[])); assert_ne!(native.layout(), spec.layout()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_field_tokens@f1e02682c39f8fb1", generated "spec",
        valid { let spec = OwnershipHeader::spec(); let layout = spec.layout(); assert_eq!(layout.parts.len(), 2); spec.validate()?; Ok(()) },
        invalid { let spec = OwnershipHeader::spec(); assert_eq!(spec.layout().preset, varlit::LayoutPreset::None); let native = spec.with_layout(varlit::LayoutSpec::new(varlit::LayoutPreset::VarlitNative, &[])); assert_ne!(native.layout(), spec.layout()); Ok(()) }
    ),
    contract!("macros/modules/format_emit.rs::format_emit::generator:layout_tokens@b52e6153b9e2df64", generated "spec",
        valid { let spec = OwnershipHeader::spec(); let layout = spec.layout(); assert_eq!(layout.parts.len(), 2); spec.validate()?; Ok(()) },
        invalid { let spec = OwnershipHeader::spec(); assert_eq!(spec.layout().preset, varlit::LayoutPreset::None); let native = spec.with_layout(varlit::LayoutSpec::new(varlit::LayoutPreset::VarlitNative, &[])); assert_ne!(native.layout(), spec.layout()); Ok(()) }
    ),
    // Getters of the formerly public `FormatSpec`, `IndexPolicy`,
    // `KeyedStorage`, `RecordIndexEntry` and `MatrixKey` fields.
    contract!("core/format.rs::format::FormatSpec::fn:magic@76a8cecb1aed111b",
        valid { assert_eq!(ProbeFormat::spec().magic(), b"VCONTRACT"); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; assert_ne!(KeyedStore::spec().magic(), ProbeFormat::spec().magic()); assert!(KeyedStore::spec().open_readonly(directory.path().join("contract.varlit")).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:version@d70f1428f7ff97da",
        valid { assert_eq!(ProbeFormat::spec().version(), 1); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; let newer = ProbeFormat::spec().with_version(2); assert_ne!(newer.version(), ProbeFormat::spec().version()); assert!(newer.open_readonly(directory.path().join("contract.varlit")).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_version@403e064233121937",
        valid { let directory = private_tempdir::private_tempdir()?; let spec = ProbeFormat::spec().with_version(3); assert_eq!(spec.version(), 3); let path = directory.path().join("v3"); let mut writer = spec.create(&path)?; writer.push(&Probe { value: 3 })?; writer.sync()?; drop(writer); assert_eq!(spec.open_readonly(&path)?.blocks::<Probe>(&mut Vec::new(), &mut [<Probe as varlit::VarlitEmpty>::empty()])?.filled, 1); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; assert!(ProbeFormat::spec().with_version(2).open_readonly(directory.path().join("contract.varlit")).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:endian@32ddef461a132784",
        valid { assert_eq!(ProbeFormat::spec().endian(), varlit::Endian::Little); Ok(()) },
        invalid { assert_ne!(ProbeFormat::spec().with_endian(varlit::Endian::Big).endian(), ProbeFormat::spec().endian()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_endian@c8454be1f35eb1d2",
        valid { let directory = private_tempdir::private_tempdir()?; let spec = ProbeFormat::spec().with_endian(varlit::Endian::Big); assert_eq!(spec.endian(), varlit::Endian::Big); let path = directory.path().join("big"); let mut writer = spec.create(&path)?; writer.push(&Probe { value: 5 })?; writer.sync()?; drop(writer); let mut out = [<Probe as varlit::VarlitEmpty>::empty()]; assert_eq!(spec.open_readonly(&path)?.blocks::<Probe>(&mut Vec::new(), &mut out)?.filled, 1); assert_eq!(out, [Probe { value: 5 }]); Ok(()) },
        invalid { let (directory, _file, _offset) = probe(false)?; assert!(matches!(ProbeFormat::spec().with_endian(varlit::Endian::Big).open_readonly(directory.path().join("contract.varlit")), Err(varlit::Error::EndianMismatch { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:schema_hash@94836250ff564a9b",
        valid { let spec = KeyedStore::spec(); assert_eq!(spec.schema_hash(), spec.computed_schema_hash()); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().schema_hash(), 0); let pinned = KeyedStore::spec().with_schema_hash(1); assert_ne!(pinned.schema_hash(), pinned.computed_schema_hash()); let (_directory, path) = keyed_fixture()?; assert!(pinned.open_readonly(&path).is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:extension@7acd66b2158fc960",
        valid { assert_eq!(ProbeFormat::spec().with_extension(Some("vct")).extension(), Some("vct")); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().extension(), None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:index_policy@3880f087541a8dc7",
        valid { assert!(OwnershipIndex::spec().index_policy().keyed_offset_chain()); Ok(()) },
        invalid { assert!(!ProbeFormat::spec().index_policy().keyed_offset_chain()); assert_ne!(ProbeFormat::spec().index_policy(), OwnershipIndex::spec().index_policy()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:commit_policy@1fbd28299622d1f9",
        valid { assert_eq!(ProbeFormat::spec().with_commit_policy(varlit::CommitPolicy::RecordFooter).commit_policy(), varlit::CommitPolicy::RecordFooter); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().commit_policy(), varlit::CommitPolicy::None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:integrity_policy@9dff5d523e06ee61",
        valid { assert_eq!(KeyedStore::spec().integrity_policy(), varlit::IntegrityPolicy::Crc32); assert_eq!(ProbeFormat::spec().integrity_policy(), varlit::IntegrityPolicy::Crc32WithHeader); Ok(()) },
        invalid { assert_eq!(GridMatrix::spec().integrity_policy(), varlit::IntegrityPolicy::None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:liveness_policy@262d708c63ae4369",
        valid { assert_eq!(ProbeFormat::spec().with_liveness_policy(varlit::LivenessPolicy::FooterFlags).liveness_policy(), varlit::LivenessPolicy::FooterFlags); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().liveness_policy(), varlit::LivenessPolicy::None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:header_slots@077dae555e14e453",
        valid { assert!(IntoSlots::spec().header_slots().permits(77)); Ok(()) },
        invalid { assert!(!IntoSlots::spec().header_slots().permits(78)); assert!(!ProbeFormat::spec().header_slots().permits(77)); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:recovery_policy@f6747e6252edce91",
        valid { assert_eq!(ProbeFormat::spec().with_recovery_policy(varlit::RecoveryPolicy::TruncateTail).recovery_policy(), varlit::RecoveryPolicy::TruncateTail); Ok(()) },
        invalid { assert_ne!(ProbeFormat::spec().with_recovery_policy(varlit::RecoveryPolicy::Strict).recovery_policy(), varlit::RecoveryPolicy::TruncateTail); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:manifest_policy@ac89c6b5ea260f75",
        valid { assert_eq!(ProbeFormat::spec().with_manifest_policy(varlit::ManifestPolicy::Embedded).manifest_policy(), varlit::ManifestPolicy::Embedded); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().with_manifest_policy(varlit::ManifestPolicy::None).manifest_policy(), varlit::ManifestPolicy::None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:compression_policy@172087a6705f7103",
        valid { assert!(matches!(CompressedVc::spec().compression_policy(), varlit::CompressionPolicy::VariableBlocks(_))); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().compression_policy(), varlit::CompressionPolicy::None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:block_compression@54677390b85bb11d",
        valid { let varlit::CompressionPolicy::VariableBlocks(zstd) = CompressedVc::spec().compression_policy() else { return Err("compressed fixture".into()) }; static DECLARED: std::sync::OnceLock<[varlit::BlockCompressionDescriptor; 1]> = std::sync::OnceLock::new(); let declared: &'static [varlit::BlockCompressionDescriptor] = DECLARED.get_or_init(|| [varlit::BlockCompressionDescriptor::new(91, zstd)]); assert_eq!(CompressedVc::spec().with_block_compression(declared).block_compression().len(), 1); Ok(()) },
        invalid { assert!(ProbeFormat::spec().block_compression().is_empty()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:block_residency@1cfbe13c8d27629d",
        valid { static OFF: &[varlit::BlockResidencyDescriptor] = &[varlit::BlockResidencyDescriptor::new(1, false)]; let spec = ProbeFormat::spec().with_block_residency(OFF); assert!(!spec.block_residency()[0].resident); assert!(!spec.block_is_resident(1)); Ok(()) },
        invalid { assert!(ProbeFormat::spec().block_residency().is_empty()); assert!(ProbeFormat::spec().block_is_resident(1)); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:blocks@69813510c04435a7",
        valid { assert_eq!(ProbeFormat::spec().blocks().iter().map(|block| block.id).collect::<Vec<_>>(), [<Probe as varlit::VarlitBlock>::ID]); Ok(()) },
        invalid { assert!(ProbeFormat::spec().blocks().iter().all(|block| block.id != 83)); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:matrix_dimensions@b077b260edd6d428",
        valid { assert_eq!(GridMatrix::spec().matrix_dimensions().len(), 2); Ok(()) },
        invalid { assert!(ProbeFormat::spec().matrix_dimensions().is_empty()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:matrix_commits@9c0142cc67fe0726",
        valid { assert_eq!(GridMatrix::spec().matrix_commits().len(), 1); Ok(()) },
        invalid { assert!(ProbeFormat::spec().matrix_commits().is_empty()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:matrix_blocks@89c2cc3839663da8",
        valid { assert_eq!(GridMatrix::spec().matrix_blocks().len(), 1); assert!(GridMatrix::spec().has_matrix_blocks()); Ok(()) },
        invalid { assert!(ProbeFormat::spec().matrix_blocks().is_empty()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:matrix_aux@e656238fd3d7b8dd",
        valid { static AUX: &[varlit::MatrixAuxDescriptor] = &[varlit::MatrixAuxDescriptor::new("notes", 64)]; assert_eq!(GridMatrix::spec().with_matrix_aux(AUX).matrix_aux().len(), 1); Ok(()) },
        invalid { assert!(GridMatrix::spec().matrix_aux().is_empty()); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:growing_matrix@5f2bcfb8dc06984c",
        valid { let growing = GridMatrix::spec().with_growing_matrix_dimension("row", 4).growing_matrix(); assert_eq!(growing.map(|dimension| (dimension.name, dimension.rows_per_chunk)), Some(("row", 4))); Ok(()) },
        invalid { assert!(GridMatrix::spec().growing_matrix().is_none()); assert_eq!(GridMatrix::spec().growing_rows_per_chunk(), None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:layout@ebf0e7183f1fe32d",
        valid { assert_eq!(OwnershipHeader::spec().layout().parts.len(), 2); Ok(()) },
        invalid { assert_ne!(ProbeFormat::spec().layout(), OwnershipHeader::spec().layout()); assert_eq!(OwnershipHeader::spec().layout().preset, varlit::LayoutPreset::None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:read_limits@f298afb426d50899",
        valid { let limits = varlit::ReadLimits::missing().with_max_record_payload_len(4096); let spec = ProbeFormat::spec().with_read_limits(limits); assert_ne!(spec.read_limits(), ProbeFormat::spec().read_limits()); assert_eq!(spec.with_read_limits(limits).read_limits(), spec.read_limits()); Ok(()) },
        invalid { let (directory, _file, offset) = probe(false)?; let tight = ProbeFormat::spec().with_read_limits(varlit::ReadLimits::missing().with_max_record_payload_len(1)); assert_ne!(tight.read_limits(), ProbeFormat::spec().read_limits()); let read = tight.open_readonly(directory.path().join("contract.varlit")).and_then(|file| { let entry = file.record_entry_at(offset)?; file.read_payload_into(&entry, &mut Vec::new()) }); assert!(matches!(read, Err(varlit::Error::LimitExceeded { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::IndexPolicy::fn:scan_on_open@ca8ebc93b4551460",
        valid { assert!(varlit::IndexPolicy::ScanOnOpen.scan_on_open()); assert!(varlit::IndexPolicy::new(false, false, false, false).with_block_offset_chain(true).scan_on_open()); Ok(()) },
        invalid { assert!(!varlit::IndexPolicy::new(false, false, false, false).scan_on_open()); Ok(()) }
    ),
    contract!("core/format.rs::format::IndexPolicy::fn:checkpoint_on_flush@179e3a0bda622d81",
        valid { assert!(varlit::IndexPolicy::CheckpointOnFlush.checkpoint_on_flush()); assert!(varlit::IndexPolicy::ScanOnOpen.with_checkpoint_on_flush(true).checkpoint_on_flush()); Ok(()) },
        invalid { assert!(!varlit::IndexPolicy::ScanOnOpen.checkpoint_on_flush()); Ok(()) }
    ),
    contract!("core/format.rs::format::IndexPolicy::fn:block_offset_chain@1c290b1f4d8a8df5",
        valid { assert!(varlit::IndexPolicy::BlockOffsetChain.block_offset_chain()); assert!(varlit::IndexPolicy::ScanOnOpen.with_keyed_offset_chain(true).block_offset_chain()); Ok(()) },
        invalid { assert!(!varlit::IndexPolicy::ScanOnOpen.block_offset_chain()); let unchained = varlit::IndexPolicy::ScanOnOpen.with_header_tails(true).with_block_offset_chain(false); assert!(!unchained.block_offset_chain()); assert!(ProbeFormat::spec().with_index_policy(unchained).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::IndexPolicy::fn:keyed_offset_chain@6744d97a658fa0b6",
        valid { assert!(varlit::IndexPolicy::KeyedOffsetChain.keyed_offset_chain()); Ok(()) },
        invalid { assert!(!varlit::IndexPolicy::BlockOffsetChain.keyed_offset_chain()); Ok(()) }
    ),
    contract!("core/format.rs::format::IndexPolicy::fn:segment_on_flush@5de363de8f0fe63a",
        valid { let policy = varlit::IndexPolicy::SegmentOnFlush; assert!(policy.segment_on_flush() && policy.block_offset_chain()); Ok(()) },
        invalid { assert!(!varlit::IndexPolicy::BlockOffsetChain.segment_on_flush()); Ok(()) }
    ),
    contract!("core/format.rs::format::IndexPolicy::fn:open_digest_on_flush@d93397419798f61e",
        valid { let policy = varlit::IndexPolicy::ScanOnOpen.with_open_digest_on_flush(true); assert!(policy.open_digest_on_flush() && policy.block_offset_chain()); Ok(()) },
        invalid { let unchained = varlit::IndexPolicy::ScanOnOpen.with_open_digest_on_flush(true).with_block_offset_chain(false); assert!(unchained.open_digest_on_flush()); assert!(ProbeFormat::spec().with_index_policy(unchained).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::IndexPolicy::fn:header_tails@c5d8095910aee897",
        valid { let policy = varlit::IndexPolicy::ScanOnOpen.with_header_tails(true); assert!(policy.header_tails() && policy.block_offset_chain()); Ok(()) },
        invalid { assert!(!varlit::IndexPolicy::KeyedOffsetChain.header_tails()); let both = varlit::IndexPolicy::BlockOffsetChain.with_header_tails(true).with_open_digest_on_flush(true); assert!(both.header_tails()); assert!(ProbeFormat::spec().with_index_policy(both).validate().is_err()); Ok(()) }
    ),
    contract!("core/format.rs::format::KeyedStorage::fn:free_space_percent@6e36ae3e7e04be35",
        valid { assert_eq!(varlit::KeyedStorage::IN_PLACE.with_free_space_percent(3).free_space_percent(), 3); assert_eq!(KeyedStore::spec().keyed_storage().map(|storage| storage.free_space_percent()), Some(2)); Ok(()) },
        invalid { let loose = varlit::KeyedStorage::IN_PLACE.with_free_space_percent(6); assert_eq!(loose.free_space_percent(), 6); assert!(ProbeFormat::spec().with_keyed_storage(loose).validate().is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::const:EMPTY@6b19ded07e1e915b",
        valid { let (_directory, reader, _offset) = probe(false)?; let mut page = vec![varlit::RecordIndexEntry::EMPTY; 4]; let filled = reader.index_entries(&mut page)?.filled; assert!(filled >= 1); assert!(page[..filled].iter().all(|entry| *entry != varlit::RecordIndexEntry::EMPTY)); Ok(()) },
        invalid { let (_directory, reader, _offset) = probe(false)?; let empty = varlit::RecordIndexEntry::EMPTY; assert_eq!((empty.block_id(), empty.record_offset()), (0, 0)); assert!(reader.decode_block_into(&empty, &mut Vec::new(), &mut <Probe as varlit::VarlitEmpty>::empty()).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:block_id@4d8da545148de003",
        valid { let (_directory, reader, offset) = probe(false)?; assert_eq!(reader.record_entry_at(offset)?.block_id(), <Probe as varlit::VarlitBlock>::ID); Ok(()) },
        invalid { assert_ne!(varlit::RecordIndexEntry::EMPTY.block_id(), <Probe as varlit::VarlitBlock>::ID); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:block_version@79fb091081157c90",
        valid { let (_directory, reader, offset) = probe(false)?; assert_eq!(reader.record_entry_at(offset)?.block_version(), <Probe as varlit::VarlitBlock>::VERSION); Ok(()) },
        invalid { assert_ne!(varlit::RecordIndexEntry::EMPTY.block_version(), <Probe as varlit::VarlitBlock>::VERSION); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:sequence@739beb713448b0ea",
        valid { let (_d, path) = paged_probe(3)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut entries = Vec::new(); file.index_entries_into(&mut entries)?; let probes: Vec<u64> = entries.iter().filter(|entry| entry.block_id() == <Probe as varlit::VarlitBlock>::ID).map(|entry| entry.sequence()).collect(); assert_eq!(probes.len(), 3); assert!(probes.windows(2).all(|pair| pair[0] < pair[1])); Ok(()) },
        invalid { let (_d, path) = paged_probe(2)?; let file = ProbeFormat::spec().open_readonly(&path)?; let mut entries = Vec::new(); file.index_entries_into(&mut entries)?; assert_ne!(entries[0].sequence(), entries[1].sequence()); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:record_offset@1b532e1275a6552e",
        valid { let (_directory, reader, offset) = probe(false)?; assert_eq!(reader.record_entry_at(offset)?.record_offset(), offset); Ok(()) },
        invalid { let (_directory, reader, offset) = probe(false)?; let entry = reader.record_entry_at(offset)?; assert!(reader.record_entry_at(entry.record_offset() + 1).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:payload_offset@7308f778bd8a1527",
        valid { let (_directory, reader, offset) = probe(false)?; let entry = reader.record_entry_at(offset)?; assert!(entry.payload_offset() > entry.record_offset()); Ok(()) },
        invalid { let (_directory, reader, offset) = probe(false)?; let entry = reader.record_entry_at(offset)?; assert!(reader.record_entry_at(entry.payload_offset()).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:payload_len@e3d8a4b8298a2005",
        valid { let (_directory, reader, offset) = probe(false)?; let entry = reader.record_entry_at(offset)?; let mut payload = Vec::new(); reader.read_payload_into(&entry, &mut payload)?; assert_eq!(payload.len() as u64, entry.payload_len()); Ok(()) },
        invalid { let (_directory, reader, offset) = probe(false)?; assert_ne!(reader.record_entry_at(offset)?.payload_len(), varlit::RecordIndexEntry::EMPTY.payload_len()); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:footer_offset@ffbf33095aedf835",
        valid { let (_directory, path, spec) = lazy_open_fixture(false)?; let file = spec.open_readonly(&path)?; let mut entries = Vec::new(); file.index_entries_into(&mut entries)?; assert!(entries.iter().any(|entry| entry.footer_offset() == Some(entry.payload_offset() + entry.payload_len()))); Ok(()) },
        invalid { let (_directory, reader, offset) = probe(false)?; assert_eq!(reader.record_entry_at(offset)?.footer_offset(), None); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:prev_same_block_offset@ae7e623bb0a0c4d0",
        valid { let directory = private_tempdir::private_tempdir()?; let spec = ProbeFormat::spec().with_index_policy(varlit::IndexPolicy::BlockOffsetChain).with_commit_policy(varlit::CommitPolicy::RecordFooter); let mut file = spec.create(directory.path().join("chain"))?; let first = file.push_info(&Probe { value: 1 })?.record_offset; let second = file.push_info(&Probe { value: 2 })?.record_offset; assert_eq!(file.record_entry_at(second)?.prev_same_block_offset(), Some(first)); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let spec = ProbeFormat::spec().with_index_policy(varlit::IndexPolicy::BlockOffsetChain).with_commit_policy(varlit::CommitPolicy::RecordFooter); let mut file = spec.create(directory.path().join("chain"))?; let first = file.push_info(&Probe { value: 1 })?.record_offset; assert_eq!(file.record_entry_at(first)?.prev_same_block_offset(), None); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:prev_same_key_offset@65ff319a16a2911a",
        valid { let directory = private_tempdir::private_tempdir()?; let mut file = OwnershipIndex::spec().create(directory.path().join("keys"))?; let first = file.push_keyed_info(&OwnedEntry { id: 1, value: 1 })?.record_offset; let second = file.push_keyed_info(&OwnedEntry { id: 1, value: 2 })?.record_offset; assert_eq!(file.record_entry_at(second)?.prev_same_key_offset(), Some(first)); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let mut file = OwnershipIndex::spec().create(directory.path().join("keys"))?; file.push_keyed(&OwnedEntry { id: 1, value: 1 })?; let other = file.push_keyed_info(&OwnedEntry { id: 2, value: 2 })?.record_offset; assert_eq!(file.record_entry_at(other)?.prev_same_key_offset(), None); Ok(()) }
    ),
    contract!("core/file.rs::file::RecordIndexEntry::fn:is_committed@db88b50c381bc281",
        valid { let (_directory, reader, offset) = probe(false)?; assert!(reader.record_entry_at(offset)?.is_committed()); let mut entries = Vec::new(); reader.index_entries_into(&mut entries)?; assert!(entries.iter().all(|entry| entry.is_committed())); Ok(()) },
        invalid { assert!(!varlit::RecordIndexEntry::EMPTY.is_committed()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixKey::fn:row@217747682763fde3",
        valid { assert_eq!(varlit::MatrixKey::new(3, 5).row(), 3); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let reader = GridMatrix::spec().open_readonly(&path)?; let outside = varlit::MatrixKey::new(1 << 20, 0); assert_eq!(outside.row(), 1 << 20); assert!(reader.matrix_cell_status::<GridCell>(outside).is_err()); Ok(()) }
    ),
    contract!("core/matrix.rs::matrix::MatrixKey::fn:col@d26868a557d37bad",
        valid { assert_eq!(varlit::MatrixKey::new(3, 5).col(), 5); Ok(()) },
        invalid { let (_directory, path) = grid_fixture()?; let reader = GridMatrix::spec().open_readonly(&path)?; let outside = varlit::MatrixKey::new(0, 1 << 20); assert_eq!(outside.col(), 1 << 20); assert!(reader.matrix_cell_status::<GridCell>(outside).is_err()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:set_publication_window_hook@45ea102606b16fb0",
        valid {
            #[cfg(feature = "__test-fault-injection")]
            {
                varlit::VarlitFile::set_publication_window_hook(Some(count_published_windows));
                let seen = published_windows_of_one_replacement();
                varlit::VarlitFile::set_publication_window_hook(None);
                assert_eq!(seen?, 1, "an armed hook runs once per published replacement");
            }
            #[cfg(not(feature = "__test-fault-injection"))]
            assert!(true);
            Ok(())
        },
        invalid {
            #[cfg(feature = "__test-fault-injection")]
            {
                varlit::VarlitFile::set_publication_window_hook(Some(count_published_windows));
                varlit::VarlitFile::set_publication_window_hook(None);
                assert_eq!(published_windows_of_one_replacement()?, 0, "a cleared hook does not run");
            }
            #[cfg(not(feature = "__test-fault-injection"))]
            assert!(true);
            Ok(())
        }
    ),
    contract!("core/file/publication.rs::file::publication::macro:thread_local@14235427f07224ac", generated "set_publication_window_hook",
        valid {
            #[cfg(feature = "__test-fault-injection")]
            {
                varlit::VarlitFile::set_publication_window_hook(Some(count_published_windows));
                let seen = published_windows_of_one_replacement();
                varlit::VarlitFile::set_publication_window_hook(None);
                assert_eq!(seen?, 1, "the hook armed on this thread runs on this thread");
            }
            #[cfg(not(feature = "__test-fault-injection"))]
            assert!(true);
            Ok(())
        },
        invalid {
            #[cfg(feature = "__test-fault-injection")]
            {
                varlit::VarlitFile::set_publication_window_hook(Some(count_published_windows));
                let elsewhere = std::thread::spawn(|| published_windows_of_one_replacement().map_err(|error| error.to_string())).join();
                varlit::VarlitFile::set_publication_window_hook(None);
                assert_eq!(elsewhere.expect("the other thread ran")?, 0, "a hook armed on one thread does not run on another");
            }
            #[cfg(not(feature = "__test-fault-injection"))]
            assert!(true);
            Ok(())
        }
    ),
    contract!("core/chain.rs::chain::ChainHash::fn:finish@3412172cd5d6d6a0",
        valid { let mut h = Fnv::default(); h.reset(); h.update(b"abc"); let a = h.finish(); h.reset(); h.update(b"abc"); assert_eq!(h.finish(), a); Ok(()) },
        invalid { let mut h = Fnv::default(); h.reset(); h.update(b"abc"); let a = h.finish(); h.reset(); h.update(b"abd"); assert_ne!(h.finish(), a); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHash::fn:function_id@9a36751c49e8cc00",
        valid { let h: &dyn varlit::ChainHash = &Fnv::default(); assert_eq!(h.function_id(), ChainProbe::spec().hash_chain().map(|c| c.function_id()).unwrap_or(0)); Ok(()) },
        invalid { let h: &dyn varlit::ChainHash = &OtherHash::default(); assert_ne!(h.function_id(), 200); let dir = private_tempdir::private_tempdir()?; let mut f = varlit::VarlitFile::create(ChainProbe::spec(), dir.path().join("c"))?; assert!(matches!(f.set_chain_hash(Box::new(OtherHash::default())), Err(varlit::Error::ChainHashRequired { function: 200 }))); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHash::fn:keyed@fa4e47abda09f2c7",
        valid { assert!(!varlit::ChainHash::keyed(&Fnv::default())); Ok(()) },
        invalid { assert!(varlit::ChainHash::keyed(&OtherHash::default())); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHash::fn:reset@8890351b19b85737",
        valid { let mut h = Fnv::default(); h.reset(); h.update(b"x"); let a = h.finish(); h.reset(); h.update(b"x"); assert_eq!(h.finish(), a); Ok(()) },
        invalid { let mut h = Fnv::default(); h.reset(); h.update(b"x"); let a = h.finish(); h.update(b"x"); assert_ne!(h.finish(), a, "without reset the digest carries on"); h.reset(); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHash::fn:update@7fa252c206ae8695",
        valid { let mut h = Fnv::default(); h.reset(); h.update(b"ab"); let a = h.finish(); h.reset(); h.update(b"a"); h.update(b"b"); assert_eq!(h.finish(), a); Ok(()) },
        invalid { let mut h = Fnv::default(); h.reset(); h.update(b"ab"); let a = h.finish(); h.reset(); h.update(b"ba"); assert_ne!(h.finish(), a); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHead::const:ENCODED_LEN@ff3183d94884c743",
        valid { let (_d, _p, heads) = chain_fixture()?; assert_eq!(heads[0].to_bytes().len(), varlit::ChainHead::ENCODED_LEN); Ok(()) },
        invalid { assert!(varlit::ChainHead::from_bytes(&[0u8; varlit::ChainHead::ENCODED_LEN]).is_err()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHead::fn:digest@8ef7ede32da5c4e8",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.chain_head()?.map(|h| *h.digest()), Some(*heads[1].digest())); Ok(()) },
        invalid { let (_d, _p, heads) = chain_fixture()?; assert_ne!(heads[0].digest(), heads[1].digest()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHead::fn:from_bytes@a0f0005a83266997",
        valid { let (_d, _p, heads) = chain_fixture()?; assert_eq!(varlit::ChainHead::from_bytes(&heads[0].to_bytes())?, heads[0]); Ok(()) },
        invalid { let (_d, _p, heads) = chain_fixture()?; let mut bytes = heads[0].to_bytes(); bytes[4] = 2; assert!(matches!(varlit::ChainHead::from_bytes(&bytes), Err(varlit::Error::InvalidCanonicalEncoding(_)))); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHead::fn:function_id@f48a2d192fee2dc7",
        valid { let (_d, _p, heads) = chain_fixture()?; assert_eq!(heads[0].function_id(), 200); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[0].to_bytes(); bytes[5] = 201; let other = varlit::ChainHead::from_bytes(&bytes)?; assert_eq!(other.function_id(), 201); let r = chain_file(&path, false)?; assert_eq!(chain_mismatch(r.verify_chain(Some(other), None)), Some(varlit::ChainMismatchKind::Function)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHead::fn:position@5dda11153c0b960c",
        valid { let (_d, _p, heads) = chain_fixture()?; assert!(heads[0].position() < heads[1].position()); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[1].to_bytes(); bytes[8..16].copy_from_slice(&u64::MAX.to_le_bytes()); let past = varlit::ChainHead::from_bytes(&bytes)?; assert_eq!(past.position(), u64::MAX); let r = chain_file(&path, false)?; assert_eq!(chain_mismatch(r.verify_chain(Some(past), None)), Some(varlit::ChainMismatchKind::Truncated)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainHead::fn:to_bytes@9fca3a137e4b16a0",
        valid { let (_d, _p, heads) = chain_fixture()?; let bytes = heads[1].to_bytes(); assert_eq!(&bytes[..4], b"VHCH"); assert_eq!(bytes[5], 200); Ok(()) },
        invalid { let (_d, _p, heads) = chain_fixture()?; assert_ne!(heads[0].to_bytes(), heads[1].to_bytes()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainMismatchKind::variant:Expected@a71f10bfe8f2e3b9",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert!(r.verify_chain(None, Some(heads[1])).is_ok()); assert_ne!(chain_mismatch(r.verify_chain(None, Some(heads[1]))), Some(varlit::ChainMismatchKind::Expected)); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[1].to_bytes(); bytes[47] ^= 1; let forged = varlit::ChainHead::from_bytes(&bytes)?; let r = chain_file(&path, false)?; assert_eq!(chain_mismatch(r.verify_chain(None, Some(forged))), Some(varlit::ChainMismatchKind::Expected)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainMismatchKind::variant:Function@07da69ddbc0d4c69",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_ne!(chain_mismatch(r.verify_chain(Some(heads[0]), None)), Some(varlit::ChainMismatchKind::Function)); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[0].to_bytes(); bytes[5] = 201; let r = chain_file(&path, false)?; assert_eq!(chain_mismatch(r.verify_chain(Some(varlit::ChainHead::from_bytes(&bytes)?), None)), Some(varlit::ChainMismatchKind::Function)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainMismatchKind::variant:Head@351c13d86108cce3",
        valid { let (_d, path, _heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_ne!(chain_mismatch(r.verify_chain(None, None)), Some(varlit::ChainMismatchKind::Head)); Ok(()) },
        invalid { let (_d, path, _heads) = chain_fixture()?; let entry = { let r = chain_file(&path, false)?; let mut entries = Vec::new(); r.block_entries_into::<ChainTick>(&mut entries)?; entries[0].clone() }; flip_byte(&path, entry.payload_offset() + entry.payload_len() - 1)?; let r = chain_file(&path, false)?; assert_eq!(chain_mismatch(r.verify_chain(None, None)), Some(varlit::ChainMismatchKind::Head)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainMismatchKind::variant:Structure@0c33193c5b0c8726",
        valid { let kind = varlit::ChainMismatchKind::Structure; assert_ne!(kind, varlit::ChainMismatchKind::Head); assert!(format!("{kind:?}").contains("Structure")); Ok(()) },
        invalid { let (_d, path, _heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_ne!(chain_mismatch(r.verify_chain(None, None)), Some(varlit::ChainMismatchKind::Structure)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainMismatchKind::variant:Truncated@61598aa314dfcc49",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_ne!(chain_mismatch(r.verify_chain(Some(heads[1]), None)), Some(varlit::ChainMismatchKind::Truncated)); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[1].to_bytes(); bytes[8..16].copy_from_slice(&u64::MAX.to_le_bytes()); let r = chain_file(&path, false)?; assert_eq!(chain_mismatch(r.verify_chain(Some(varlit::ChainHead::from_bytes(&bytes)?), None)), Some(varlit::ChainMismatchKind::Truncated)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainMismatchKind::variant:Unlinked@20d2a0b83010b823",
        valid { let kind = varlit::ChainMismatchKind::Unlinked; assert_ne!(kind, varlit::ChainMismatchKind::Head); assert!(format!("{kind:?}").contains("Unlinked")); Ok(()) },
        invalid { let (_d, path, _heads) = chain_fixture()?; let mut w = chain_file(&path, false)?; w.push(&ChainTick { step: 3 })?; let report = w.verify_chain(None, None)?; assert_eq!(report.pending_records, 1); assert_ne!(chain_mismatch(w.verify_chain(None, None)), Some(varlit::ChainMismatchKind::Unlinked)); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainReport::field:compared_external_head@cd2fd49bc6b014bd",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert!(r.verify_chain(None, Some(heads[1]))?.compared_external_head); Ok(()) },
        invalid { let (_d, path, _heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert!(!r.verify_chain(None, None)?.compared_external_head); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainReport::field:head@bec735c3e900ffe1",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.verify_chain(None, None)?.head, Some(heads[1])); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_ne!(r.verify_chain(None, None)?.head, Some(heads[0])); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainReport::field:links@4d35d3193e8d66f2",
        valid { let (_d, path, _heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.verify_chain(None, None)?.links, 2); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.verify_chain(Some(heads[1]), None)?.links, 0); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainReport::field:pending_records@4d35d3193e8d66f2",
        valid { let (_d, path, _heads) = chain_fixture()?; let mut w = chain_file(&path, false)?; w.push(&ChainTick { step: 3 })?; assert_eq!(w.verify_chain(None, None)?.pending_records, 1); Ok(()) },
        invalid { let (_d, path, _heads) = chain_fixture()?; let mut w = chain_file(&path, false)?; w.push(&ChainNoise { step: 3 })?; assert_eq!(w.verify_chain(None, None)?.pending_records, 0, "an opted-out block is not chained"); Ok(()) }
    ),
    contract!("core/chain.rs::chain::ChainReport::field:records@4d35d3193e8d66f2",
        valid { let (_d, path, _heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.verify_chain(None, None)?.records, 2); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.verify_chain(Some(heads[1]), None)?.records, 0); Ok(()) }
    ),
    contract!("core/chain.rs::chain::HashChain::const:HMAC_SHA256@2e69a6a8b4f85fd0",
        valid { assert_eq!(varlit::HashChain::HMAC_SHA256.function_id(), varlit::CHAIN_FUNCTION_HMAC_SHA256); Ok(()) },
        invalid { assert!(!varlit::HashChain::HMAC_SHA256.is_builtin()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::HashChain::const:SHA256@2052ac1ff1a05bec",
        valid { assert!(varlit::HashChain::SHA256.is_builtin()); Ok(()) },
        invalid { assert_ne!(varlit::HashChain::SHA256, varlit::HashChain::HMAC_SHA256); Ok(()) }
    ),
    contract!("core/chain.rs::chain::HashChain::fn:custom@1947de433de689b2",
        valid { assert_eq!(ChainProbe::spec().hash_chain(), Some(varlit::HashChain::custom(200))); assert!(ChainProbe::spec().with_hash_chain(varlit::HashChain::custom(200)).validate().is_ok()); Ok(()) },
        invalid { assert!(ChainProbe::spec().with_hash_chain(varlit::HashChain::custom(5)).validate().is_err()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::HashChain::fn:function_id@343d8eb810d1d7e1",
        valid { assert_eq!(varlit::HashChain::custom(200).function_id(), 200); Ok(()) },
        invalid { assert_ne!(varlit::HashChain::SHA256.function_id(), varlit::HashChain::HMAC_SHA256.function_id()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::HashChain::fn:is_builtin@3ee1192f073184dc",
        valid { assert!(varlit::HashChain::SHA256.is_builtin()); Ok(()) },
        invalid { assert!(!varlit::HashChain::custom(200).is_builtin()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::HmacSha256Chain::fn:new@893e3482331364d1",
        valid { #[cfg(feature = "hash-chain")] { let mut h = varlit::HmacSha256Chain::new(&[7; 32]); assert!(varlit::ChainHash::keyed(&h)); h.update(b"m"); let a = h.finish(); let mut g = varlit::HmacSha256Chain::new(&[7; 32]); g.update(b"m"); assert_eq!(g.finish(), a); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "hash-chain")] { let mut h = varlit::HmacSha256Chain::new(&[7; 32]); h.update(b"m"); let a = h.finish(); let mut g = varlit::HmacSha256Chain::new(&[8; 32]); g.update(b"m"); assert_ne!(g.finish(), a, "another key gives another digest"); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) }
    ),
    contract!("core/chain.rs::chain::Sha256Chain::fn:new@9c611aa90d6bee79",
        valid { #[cfg(feature = "hash-chain")] { let mut h = varlit::Sha256Chain::new(); h.update(b"abc"); assert_eq!(h.finish()[..4], [0xba, 0x78, 0x16, 0xbf]); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "hash-chain")] { let mut h = varlit::Sha256Chain::new(); h.update(b"abd"); assert_ne!(h.finish()[..4], [0xba, 0x78, 0x16, 0xbf]); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) }
    ),
    contract!("core/chain.rs::chain::const:CHAIN_DIGEST_LEN@b1e5a5da4dab3bf4",
        valid { let (_d, _p, heads) = chain_fixture()?; assert_eq!(heads[0].digest().len(), varlit::CHAIN_DIGEST_LEN); Ok(()) },
        invalid { assert_ne!(varlit::CHAIN_DIGEST_LEN, varlit::ChainHead::ENCODED_LEN); Ok(()) }
    ),
    contract!("core/chain.rs::chain::const:CHAIN_FUNCTION_CUSTOM_FIRST@8a2c16dbdc4ec46e",
        valid { assert!(ChainProbe::spec().with_hash_chain(varlit::HashChain::custom(varlit::CHAIN_FUNCTION_CUSTOM_FIRST)).validate().is_ok()); Ok(()) },
        invalid { assert!(ChainProbe::spec().with_hash_chain(varlit::HashChain::custom(varlit::CHAIN_FUNCTION_CUSTOM_FIRST - 1)).validate().is_err()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::const:CHAIN_FUNCTION_HMAC_SHA256@5e753237cd6a88b6",
        valid { assert_eq!(varlit::HashChain::HMAC_SHA256.function_id(), varlit::CHAIN_FUNCTION_HMAC_SHA256); Ok(()) },
        invalid { assert_ne!(varlit::CHAIN_FUNCTION_HMAC_SHA256, varlit::CHAIN_FUNCTION_SHA256); Ok(()) }
    ),
    contract!("core/chain.rs::chain::const:CHAIN_FUNCTION_SHA256@db81301958d245ef",
        valid { assert_eq!(varlit::HashChain::SHA256.function_id(), varlit::CHAIN_FUNCTION_SHA256); Ok(()) },
        invalid { assert_ne!(varlit::HashChain::custom(200).function_id(), varlit::CHAIN_FUNCTION_SHA256); Ok(()) }
    ),
    contract!("core/chain.rs::chain::const:CHAIN_LINK_BLOCK_ID@95756dddef592a68",
        valid { assert!(varlit::__private::CHAIN_LINK_BLOCK_ID >= 0xFFFF_FF00); assert!(!ChainProbe::spec().block_in_hash_chain(varlit::__private::CHAIN_LINK_BLOCK_ID)); Ok(()) },
        invalid { assert_ne!(varlit::__private::CHAIN_LINK_BLOCK_ID, varlit::__private::TOMBSTONE_BLOCK_ID); Ok(()) }
    ),
    contract!("core/chain.rs::chain::enum:ChainMismatchKind@cbf29ce484222325",
        valid { let kind: varlit::ChainMismatchKind = varlit::ChainMismatchKind::Head; assert_eq!(kind, varlit::ChainMismatchKind::Head); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[1].to_bytes(); bytes[47] ^= 1; let r = chain_file(&path, false)?; let kind: Option<varlit::ChainMismatchKind> = chain_mismatch(r.verify_chain(None, Some(varlit::ChainHead::from_bytes(&bytes)?))); assert!(kind.is_some()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::struct:ChainHead@cbf29ce484222325",
        valid { let (_d, _p, heads) = chain_fixture()?; let head: varlit::ChainHead = heads[0]; assert_eq!(head.function_id(), 200); Ok(()) },
        invalid { let head: varlit::Result<varlit::ChainHead> = varlit::ChainHead::from_bytes(&[1u8; 48]); assert!(head.is_err()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::struct:ChainReport@cbf29ce484222325",
        valid { let (_d, path, _h) = chain_fixture()?; let r = chain_file(&path, false)?; let report: varlit::ChainReport = r.verify_chain(None, None)?; assert_eq!(report.links, 2); Ok(()) },
        invalid { let (_d, path, _h) = chain_fixture()?; let r = varlit::VarlitFile::open(ChainProbe::spec(), &path)?; let report: varlit::Result<varlit::ChainReport> = r.verify_chain(None, None); assert!(report.is_err()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::struct:HashChain@cbf29ce484222325",
        valid { let chain: varlit::HashChain = varlit::HashChain::custom(200); assert_eq!(ChainProbe::spec().hash_chain(), Some(chain)); Ok(()) },
        invalid { let chain: Option<varlit::HashChain> = ProbeFormat::spec().hash_chain(); assert!(chain.is_none()); Ok(()) }
    ),
    contract!("core/chain.rs::chain::struct:HmacSha256Chain@cbf29ce484222325",
        valid { #[cfg(feature = "hash-chain")] { let h: varlit::HmacSha256Chain = varlit::HmacSha256Chain::new(&[1; 32]); assert!(!format!("{h:?}").contains("1, 1")); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "hash-chain")] { let h: varlit::HmacSha256Chain = varlit::HmacSha256Chain::new(&[1; 32]); assert_ne!(varlit::ChainHash::function_id(&h), 200); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) }
    ),
    contract!("core/chain.rs::chain::struct:Sha256Chain@cbf29ce484222325",
        valid { #[cfg(feature = "hash-chain")] { let h: varlit::Sha256Chain = varlit::Sha256Chain::default(); assert_eq!(varlit::ChainHash::function_id(&h), varlit::CHAIN_FUNCTION_SHA256); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "hash-chain")] { let h: varlit::Sha256Chain = varlit::Sha256Chain::default(); assert!(!varlit::ChainHash::keyed(&h)); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) }
    ),
    contract!("core/chain.rs::chain::trait:ChainHash@cbf29ce484222325",
        valid { let dir = private_tempdir::private_tempdir()?; let mut f = varlit::VarlitFile::create(ChainProbe::spec(), dir.path().join("c"))?; let h: Box<dyn varlit::ChainHash> = Box::new(Fnv::default()); f.set_chain_hash(h)?; f.push(&ChainTick { step: 1 })?; f.commit()?; assert!(f.chain_head()?.is_some()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let mut f = varlit::VarlitFile::create(ChainProbe::spec(), dir.path().join("c"))?; let h: Box<dyn varlit::ChainHash> = Box::new(OtherHash::default()); assert!(f.set_chain_hash(h).is_err()); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:ChainHashRequired@47bdd202aced21be",
        valid { let (_d, path, _h) = chain_fixture()?; let r = chain_file(&path, false)?; assert!(!matches!(r.verify_chain(None, None), Err(varlit::Error::ChainHashRequired { .. }))); Ok(()) },
        invalid { let (_d, path, _h) = chain_fixture()?; let r = varlit::VarlitFile::open(ChainProbe::spec(), &path)?; assert!(matches!(r.verify_chain(None, None), Err(varlit::Error::ChainHashRequired { function: 200 }))); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:ChainMismatch@5ce734007c943f66",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert!(!matches!(r.verify_chain(None, Some(heads[1])), Err(varlit::Error::ChainMismatch { .. }))); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[1].to_bytes(); bytes[47] ^= 1; let r = chain_file(&path, false)?; assert!(matches!(r.verify_chain(None, Some(varlit::ChainHead::from_bytes(&bytes)?)), Err(varlit::Error::ChainMismatch { kind: varlit::ChainMismatchKind::Expected, .. }))); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:HashChainFeatureDisabled@160fa0c70088039c",
        valid { let error = varlit::Error::HashChainFeatureDisabled; assert!(!error.to_string().is_empty()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let result = varlit::VarlitFile::create(ChainProbe::spec().with_hash_chain(varlit::HashChain::SHA256), dir.path().join("s")); #[cfg(feature = "hash-chain")] assert!(!matches!(result, Err(varlit::Error::HashChainFeatureDisabled))); #[cfg(not(feature = "hash-chain"))] assert!(matches!(result, Err(varlit::Error::HashChainFeatureDisabled))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:convert_from_stream@e295d7de74f1784f",
        valid { let (_d, source, out) = stream_probe()?; let report = varlit::VarlitFile::convert_from_stream(ProbeFormat::spec(), &source, ProbeMarked::spec(), &out, &mut Vec::new())?; assert_eq!(report.records, 3); assert_eq!(probe_values(ProbeMarked::spec(), &out)?, [0, 1, 2]); Ok(()) },
        invalid { let (_d, source, out) = stream_probe()?; let report = varlit::VarlitFile::convert_from_stream(ProbeFormat::spec(), &source, IntoStream::spec(), &out, &mut Vec::new()); assert!(matches!(report, Err(varlit::Error::InvalidFormatSpec(_))), "a target without the source's blocks"); assert!(!out.exists()); Ok(()) }
    ),
    contract!("core/file.rs::file::struct:ConvertReport@cbf29ce484222325",
        valid { let report: varlit::ConvertReport = { let (_d, source, out) = stream_probe()?; varlit::VarlitFile::convert_from_stream(ProbeFormat::spec(), &source, ProbeMarked::spec(), &out, &mut Vec::new())? }; assert_eq!((report.records, report.tombstones), (3, 0)); Ok(()) },
        invalid { let report = varlit::ConvertReport::default(); assert_eq!((report.records, report.tombstones, report.skipped), (0, 0, 0)); Ok(()) }
    ),
    contract!("core/file.rs::file::ConvertReport::field:records@4d35d3193e8d66f2",
        valid { assert_eq!({ let (_d, source, out) = stream_probe()?; varlit::VarlitFile::convert_from_stream(ProbeFormat::spec(), &source, ProbeMarked::spec(), &out, &mut Vec::new())? }.records, 3); Ok(()) },
        invalid { assert_eq!(varlit::ConvertReport::default().records, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::ConvertReport::field:tombstones@4d35d3193e8d66f2",
        valid { assert_eq!({ let (_d, source, out) = stream_probe()?; varlit::VarlitFile::convert_from_stream(ProbeFormat::spec(), &source, ProbeMarked::spec(), &out, &mut Vec::new())? }.tombstones, 0, "the probe stream deletes nothing"); Ok(()) },
        invalid { assert_eq!(varlit::ConvertReport::default().tombstones, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::ConvertReport::field:skipped@4d35d3193e8d66f2",
        valid { assert!({ let (_d, source, out) = stream_probe()?; varlit::VarlitFile::convert_from_stream(ProbeFormat::spec(), &source, ProbeMarked::spec(), &out, &mut Vec::new())? }.skipped >= 2, "the nonce and the sync marker"); Ok(()) },
        invalid { assert_eq!(varlit::ConvertReport::default().skipped, 0); Ok(()) }
    ),
    contract!("core/lib.rs::::export:ConvertReport@5ba2d962a15ccaee",
        valid { let report: varlit::ConvertReport = { let (_d, source, out) = stream_probe()?; varlit::VarlitFile::convert_from_stream(ProbeFormat::spec(), &source, ProbeMarked::spec(), &out, &mut Vec::new())? }; assert_eq!(report.records, 3); Ok(()) },
        invalid { let report: varlit::ConvertReport = Default::default(); assert_eq!(report.records, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::Page::field:resume@2e00094f7b598764",
        valid { let (_d, path, mut w) = follow_probe(3)?; let mut r = ProbeFormat::spec().open_reader(&path)?; let mut out: [Probe; 8] = std::array::from_fn(|_| Probe { value: 0 }); let page = r.blocks::<Probe>(&mut Vec::new(), &mut out)?; assert_eq!(page.resume.offset(), r.committed_len()); w.push(&Probe { value: 9 })?; w.flush()?; w.sync()?; r.follow()?; let next = r.blocks_from::<Probe>(page.resume, &mut Vec::new(), &mut out)?; assert_eq!((next.filled, out[0].value), (1, 9)); Ok(()) },
        invalid { let (_d, path, _w) = follow_probe(3)?; let r = ProbeFormat::spec().open_reader(&path)?; let mut out: [Probe; 1] = std::array::from_fn(|_| Probe { value: 0 }); let page = r.blocks::<Probe>(&mut Vec::new(), &mut out)?; assert_eq!(Some(page.resume), page.next); assert!(page.resume.offset() < r.committed_len()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:committed_len@699c3e86be876670",
        valid { let (_d, path, mut w) = follow_probe(2)?; let mut r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let before = r.committed_len(); w.push(&Probe { value: 5 })?; w.flush()?; w.sync()?; assert!(r.follow()? > 0); assert!(r.committed_len() > before); Ok(()) },
        invalid { let (_d, path, mut w) = follow_probe(2)?; let r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let before = r.committed_len(); w.push(&Probe { value: 5 })?; w.flush()?; w.sync()?; assert_eq!(r.committed_len(), before, "nothing is visible before a follow"); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:snapshot_status@aaa2b0c785578368",
        valid { let (_d, path, mut w) = follow_probe(2)?; let mut r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; w.push(&Probe { value: 5 })?; w.flush()?; w.sync()?; let s = r.snapshot_status()?; assert_eq!(s.records_behind, 1); assert_eq!(r.follow()?, s.bytes_behind); Ok(()) },
        invalid { let (_d, path, _w) = follow_probe(2)?; let mut r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let s = r.snapshot_status()?; assert_eq!((s.records_behind, s.bytes_behind), (0, 0)); assert_eq!(s.committed_len, r.committed_len()); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:verify_all_with_progress@1674feb526f2e1c0",
        valid { let (_d, path, _w) = follow_probe(4)?; let r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let mut last = None; let n = r.verify_all_with_progress(varlit::ScanOptions::default(), |p| last = Some(p))?; assert_eq!(n, 4); assert_eq!(last.map(|p| p.phase), Some(varlit::ScanProgressPhase::Complete)); Ok(()) },
        invalid { let (_d, path, _w) = follow_probe(4)?; let r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let token = varlit::ScanCancellationToken::new(); token.cancel(); assert!(matches!(r.verify_all_with_progress(varlit::ScanOptions::default().with_cancellation(&token), |_| {}), Err(varlit::Error::ScanCancelled { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:committed_len@699c3e86be876670",
        valid { let (_d, path, mut w) = follow_probe(2)?; let mut r = ProbeFormat::spec().open_reader(&path)?; let before = r.committed_len(); w.push(&Probe { value: 5 })?; w.flush()?; w.sync()?; r.follow()?; assert!(r.committed_len() > before); Ok(()) },
        invalid { let (_d, path, mut w) = follow_probe(2)?; let r = ProbeFormat::spec().open_reader(&path)?; let before = r.committed_len(); w.push(&Probe { value: 5 })?; w.flush()?; w.sync()?; assert_eq!(r.committed_len(), before); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:snapshot_status@aaa2b0c785578368",
        valid { let (_d, path, mut w) = follow_probe(2)?; let mut r = ProbeFormat::spec().open_reader(&path)?; w.push(&Probe { value: 5 })?; w.push(&Probe { value: 6 })?; w.flush()?; w.sync()?; let s = r.snapshot_status()?; assert_eq!(s.records_behind, 2); assert_eq!(r.follow()?, s.bytes_behind); Ok(()) },
        invalid { let (_d, path, _w) = follow_probe(2)?; let mut r = ProbeFormat::spec().open_reader(&path)?; let s = r.snapshot_status()?; assert_eq!(s.records_behind, 0); assert_eq!(r.follow()?, 0); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:verify_all_with_progress@6dcf163102458f06",
        valid { let (_d, path, _w) = follow_probe(4)?; let r = ProbeFormat::spec().open_reader(&path)?; let mut reports = 0; let n = r.verify_all_with_progress(varlit::ScanOptions::default(), |_| reports += 1)?; assert_eq!(n, r.verify_all()?); assert!(reports >= 2); Ok(()) },
        invalid { let (_d, path, _w) = follow_probe(4)?; let r = ProbeFormat::spec().open_reader(&path)?; let token = varlit::ScanCancellationToken::new(); token.cancel(); assert!(matches!(r.verify_all_with_progress(varlit::ScanOptions::default().with_cancellation(&token), |_| {}), Err(varlit::Error::ScanCancelled { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::const:CHAIN_LINK_BLOCK_ID@7efc3bd5f7be4c55",
        valid { assert_eq!(varlit::__private::CHAIN_LINK_BLOCK_ID, 0xFFFF_FFF2); Ok(()) },
        invalid { assert!(!ChainProbe::spec().block_in_hash_chain(varlit::__private::CHAIN_LINK_BLOCK_ID)); Ok(()) }
    ),
    contract!("core/file/chain_io.rs::file::chain_io::VarlitFile::fn:chain_head@19cf8e93c3862914",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.chain_head()?, Some(heads[1])); Ok(()) },
        invalid { let (_d, path, _w) = follow_probe(1)?; let r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; assert!(matches!(r.chain_head(), Err(varlit::Error::InvalidFormatSpec(_)))); Ok(()) }
    ),
    contract!("core/file/chain_io.rs::file::chain_io::VarlitFile::fn:set_chain_hash@f22d8839dcf581f1",
        valid { let (_d, path, _h) = chain_fixture()?; let mut r = varlit::VarlitFile::open(ChainProbe::spec(), &path)?; r.set_chain_hash(Box::new(Fnv::default()))?; assert_eq!(r.verify_chain(None, None)?.links, 2); Ok(()) },
        invalid { let (_d, path, _h) = chain_fixture()?; let mut r = varlit::VarlitFile::open(ChainProbe::spec(), &path)?; assert!(matches!(r.set_chain_hash(Box::new(OtherHash::default())), Err(varlit::Error::ChainHashRequired { function: 200 }))); Ok(()) }
    ),
    contract!("core/file/chain_io.rs::file::chain_io::VarlitFile::fn:verify_chain@d147f4f46b344537",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert_eq!(r.verify_chain(Some(heads[0]), Some(heads[1]))?.links, 1); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; assert!(r.verify_chain(Some(heads[1]), Some(heads[0])).is_err()); Ok(()) }
    ),
    contract!("core/file/chain_io.rs::file::chain_io::VarlitFile::fn:verify_chain_with@4968ec6198476052",
        valid { let (_d, path, heads) = chain_fixture()?; let r = varlit::VarlitFile::open(ChainProbe::spec(), &path)?; assert_eq!(r.verify_chain_with(&mut Fnv::default(), None, Some(heads[1]))?.links, 2); Ok(()) },
        invalid { let (_d, path, _h) = chain_fixture()?; let r = varlit::VarlitFile::open(ChainProbe::spec(), &path)?; assert!(matches!(r.verify_chain_with(&mut OtherHash::default(), None, None), Err(varlit::Error::ChainHashRequired { .. }))); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:in_hash_chain@9c9ba3dbb9bc0494",
        valid { assert!(<ChainTick as varlit::VarlitBlock>::IDENTITY.in_hash_chain()); Ok(()) },
        invalid { assert!(!<ChainNoise as varlit::VarlitBlock>::IDENTITY.in_hash_chain()); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:with_hash_chain_member@9da4438772be606a",
        valid { assert!(<ChainNoise as varlit::VarlitBlock>::IDENTITY.with_hash_chain_member(true).in_hash_chain()); Ok(()) },
        invalid { assert!(!<ChainTick as varlit::VarlitBlock>::IDENTITY.with_hash_chain_member(false).in_hash_chain()); Ok(()) }
    ),
    contract!("core/format.rs::format::BlockIdentity::fn:without_hash_chain@bc77654e4ee2b927",
        valid { assert!(!<ChainTick as varlit::VarlitBlock>::IDENTITY.without_hash_chain().in_hash_chain()); Ok(()) },
        invalid { assert_eq!(<ChainNoise as varlit::VarlitBlock>::IDENTITY.without_hash_chain(), <ChainNoise as varlit::VarlitBlock>::IDENTITY); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:block_in_hash_chain@7a14ee2d32f99e9a",
        valid { assert!(ChainProbe::spec().block_in_hash_chain(1)); Ok(()) },
        invalid { assert!(!ChainProbe::spec().block_in_hash_chain(2)); assert!(!ProbeFormat::spec().block_in_hash_chain(1)); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:hash_chain@afbb63b5dfd4d751",
        valid { assert_eq!(ChainProbe::spec().hash_chain(), Some(varlit::HashChain::custom(200))); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().hash_chain(), None); Ok(()) }
    ),
    contract!("core/format.rs::format::FormatSpec::fn:with_hash_chain@8f18a67db5fb4030",
        valid { assert!(ChainProbe::spec().with_hash_chain(varlit::HashChain::custom(201)).validate().is_ok()); Ok(()) },
        invalid { assert!(ProbeFormat::spec().with_hash_chain(varlit::HashChain::custom(201)).validate().is_err(), "a chain needs commit points"); Ok(()) }
    ),
    contract!("core/lib.rs::__private::export:CHAIN_LINK_BLOCK_ID@495ba99c66d57ca4",
        valid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; let mut entries = Vec::new(); r.index_entries_into(&mut entries)?; assert!(entries.iter().any(|e| e.block_id() == varlit::__private::CHAIN_LINK_BLOCK_ID && e.record_offset() == heads[1].position())); Ok(()) },
        invalid { let (_d, path, _w) = follow_probe(2)?; let r = varlit::VarlitFile::open_readonly(ProbeFormat::spec(), &path)?; let mut entries = Vec::new(); r.index_entries_into(&mut entries)?; assert!(!entries.iter().any(|e| e.block_id() == varlit::__private::CHAIN_LINK_BLOCK_ID)); Ok(()) }
    ),
    contract!("core/lib.rs::::export:CHAIN_DIGEST_LEN@20958217891fa39e",
        valid { assert_eq!(varlit::CHAIN_DIGEST_LEN, 32); Ok(()) },
        invalid { assert_ne!(varlit::CHAIN_DIGEST_LEN, 0); Ok(()) }
    ),
    contract!("core/lib.rs::::export:CHAIN_FUNCTION_CUSTOM_FIRST@57ede328073c58d9",
        valid { assert_eq!(varlit::CHAIN_FUNCTION_CUSTOM_FIRST, 128); Ok(()) },
        invalid { assert!(varlit::CHAIN_FUNCTION_CUSTOM_FIRST > varlit::CHAIN_FUNCTION_HMAC_SHA256); Ok(()) }
    ),
    contract!("core/lib.rs::::export:CHAIN_FUNCTION_HMAC_SHA256@e05963c0fb235b86",
        valid { assert_eq!(varlit::CHAIN_FUNCTION_HMAC_SHA256, 2); Ok(()) },
        invalid { assert_ne!(varlit::CHAIN_FUNCTION_HMAC_SHA256, varlit::CHAIN_FUNCTION_CUSTOM_FIRST); Ok(()) }
    ),
    contract!("core/lib.rs::::export:CHAIN_FUNCTION_SHA256@307e1d1fb42c56b4",
        valid { assert_eq!(varlit::CHAIN_FUNCTION_SHA256, 1); Ok(()) },
        invalid { assert_ne!(varlit::CHAIN_FUNCTION_SHA256, varlit::CHAIN_FUNCTION_HMAC_SHA256); Ok(()) }
    ),
    contract!("core/lib.rs::::export:ChainHash@943c692ea2fdf64d",
        valid { let h: &dyn varlit::ChainHash = &Fnv::default(); assert_eq!(h.function_id(), 200); Ok(()) },
        invalid { let h: &dyn varlit::ChainHash = &OtherHash::default(); assert!(h.keyed()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:ChainHead@b7f8fd2eb78aad4f",
        valid { let (_d, _p, heads) = chain_fixture()?; let head: varlit::ChainHead = heads[1]; assert_eq!(head.function_id(), 200); Ok(()) },
        invalid { let head: varlit::Result<varlit::ChainHead> = varlit::ChainHead::from_bytes(&[0; 48]); assert!(head.is_err()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:ChainMismatchKind@20ae64fbb8dca153",
        valid { let kind: varlit::ChainMismatchKind = varlit::ChainMismatchKind::Expected; assert_ne!(kind, varlit::ChainMismatchKind::Head); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let mut bytes = heads[1].to_bytes(); bytes[47] ^= 1; let r = chain_file(&path, false)?; let kind: Option<varlit::ChainMismatchKind> = chain_mismatch(r.verify_chain(None, Some(varlit::ChainHead::from_bytes(&bytes)?))); assert_eq!(kind, Some(varlit::ChainMismatchKind::Expected)); Ok(()) }
    ),
    contract!("core/lib.rs::::export:ChainReport@91b6bfb194ba058f",
        valid { let (_d, path, _h) = chain_fixture()?; let r = chain_file(&path, false)?; let report: varlit::ChainReport = r.verify_chain(None, None)?; assert_eq!(report.records, 2); Ok(()) },
        invalid { let (_d, path, heads) = chain_fixture()?; let r = chain_file(&path, false)?; let report: varlit::ChainReport = r.verify_chain(Some(heads[1]), None)?; assert_eq!(report.links, 0); Ok(()) }
    ),
    contract!("core/lib.rs::::export:HashChain@f141a5125d8cf571",
        valid { let chain: varlit::HashChain = varlit::HashChain::SHA256; assert!(chain.is_builtin()); Ok(()) },
        invalid { let chain: varlit::HashChain = varlit::HashChain::custom(200); assert!(!chain.is_builtin()); Ok(()) }
    ),
    contract!("core/lib.rs::::export:HmacSha256Chain@b5a3a7edb5aaf39d",
        valid { #[cfg(feature = "hash-chain")] { let h = varlit::HmacSha256Chain::new(&[3; 32]); assert!(varlit::ChainHash::keyed(&h)); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "hash-chain")] { let h = varlit::HmacSha256Chain::new(&[3; 32]); assert_ne!(varlit::ChainHash::function_id(&h), varlit::CHAIN_FUNCTION_SHA256); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) }
    ),
    contract!("core/lib.rs::::export:Sha256Chain@366dc48aae604b54",
        valid { #[cfg(feature = "hash-chain")] { let h = varlit::Sha256Chain::new(); assert_eq!(varlit::ChainHash::function_id(&h), 1); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) },
        invalid { #[cfg(feature = "hash-chain")] { let h = varlit::Sha256Chain::new(); assert!(!varlit::ChainHash::keyed(&h)); } #[cfg(not(feature = "hash-chain"))] assert!(true); Ok(()) }
    ),
    contract!("core/traits.rs::traits::VarlitBlock::const:HASH_CHAIN@28810a7a0d924080",
        valid { assert!(<ChainTick as varlit::VarlitBlock>::HASH_CHAIN); Ok(()) },
        invalid { assert!(!<ChainNoise as varlit::VarlitBlock>::HASH_CHAIN); Ok(()) }
    ),
    contract!("feature/varlit-core/hash-chain@1276e8c88ec7c61c",
        valid { #[cfg(feature = "hash-chain")] { let mut h = varlit::Sha256Chain::new(); h.update(b"abc"); assert_eq!(h.finish()[0], 0xba); } #[cfg(not(feature = "hash-chain"))] assert!(varlit::HashChain::SHA256.is_builtin()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let made = varlit::VarlitFile::create(ChainProbe::spec().with_hash_chain(varlit::HashChain::SHA256), dir.path().join("s")); #[cfg(feature = "hash-chain")] assert!(made.is_ok()); #[cfg(not(feature = "hash-chain"))] assert!(made.is_err()); Ok(()) }
    ),
    contract!("feature/varlit/hash-chain@d3256fd57c896abe",
        valid { #[cfg(feature = "hash-chain")] { let mut h = varlit::Sha256Chain::new(); h.update(b""); assert_eq!(h.finish()[0], 0xe3); } #[cfg(not(feature = "hash-chain"))] assert!(varlit::HashChain::SHA256.is_builtin()); Ok(()) },
        invalid { let dir = private_tempdir::private_tempdir()?; let made = varlit::VarlitFile::create(ChainProbe::spec().with_hash_chain(varlit::HashChain::HMAC_SHA256), dir.path().join("h")); #[cfg(feature = "hash-chain")] { let mut f = made?; assert!(f.push(&ChainTick { step: 1 }).is_ok() || f.commit().is_err()); } #[cfg(not(feature = "hash-chain"))] assert!(matches!(made, Err(varlit::Error::HashChainFeatureDisabled))); Ok(()) }
    ),
    contract!("macros/modules/block_decl.rs::block_decl::generator:parse_hash_chain_member_decl@dc8583505a537c34", generated "in_hash_chain",
        valid { assert!(<ChainTick as varlit::VarlitBlock>::IDENTITY.in_hash_chain()); Ok(()) },
        invalid { assert!(!<ChainNoise as varlit::VarlitBlock>::IDENTITY.in_hash_chain()); Ok(()) }
    ),
    contract!("macros/modules/format_parse.rs::format_parse::generator:parse_hash_chain_decl@9d842bf378fce3af", generated "hash_chain",
        valid { assert_eq!(ChainProbe::spec().hash_chain(), Some(varlit::HashChain::custom(200))); Ok(()) },
        invalid { assert_eq!(ProbeFormat::spec().hash_chain(), None); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:DanglingReference@91f7d90502e83ef5",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); let stale = varlit::RecordRef::<RefEvent>::from_parts(events[2].offset(), events[2].sequence() + 1); assert!(matches!(file.read_record_ref(&stale, &mut Vec::new(), &mut out), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); file.read_record_ref(&events[2], &mut Vec::new(), &mut out)?; assert!(!matches!(file.read_record_ref(&events[2], &mut Vec::new(), &mut out), Err(varlit::Error::DanglingReference { .. }))); assert_eq!(out.step, 2); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:InvalidReference@2f28465823364fd0",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert!(matches!(varlit::RecordRange::new(events[3], events[1]), Err(varlit::Error::InvalidReference(_)))); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range = varlit::RecordRange::new(events[1], events[3]); assert!(!matches!(range, Err(varlit::Error::InvalidReference(_)))); assert_eq!(range?.first(), events[1]); Ok(()) }
    ),
    contract!("core/error.rs::error::Error::variant:ReferenceTypeMismatch@a2bdb68fd1e86fd6",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); let wrong = varlit::RecordRef::<RefEvent>::from_parts(note.offset(), note.sequence()); assert!(matches!(file.read_record_ref(&wrong, &mut Vec::new(), &mut out), Err(varlit::Error::ReferenceTypeMismatch { expected: 92, found: 93 }))); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let mut got = <RefNote as varlit::VarlitEmpty>::empty(); let result = file.read_record_ref(&note, &mut Vec::new(), &mut got); assert!(!matches!(result, Err(varlit::Error::ReferenceTypeMismatch { .. }))); result?; assert_eq!(got.step, 1); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_record_ref@0fd5309fbda54091",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); file.read_record_ref(&events[4], &mut Vec::new(), &mut out)?; assert_eq!(out.step, 4); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_record_ref(&varlit::RecordRef::null(), &mut Vec::new(), &mut out), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_record_range@64f5c5c9a3f2bddd",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range = varlit::RecordRange::new(events[0], events[4])?; assert_eq!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out))?, vec![0, 1, 2, 3, 4]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range = varlit::RecordRange::new(events[0], varlit::RecordRef::from_parts(events[4].offset(), 0))?; assert!(matches!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out)), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_key_ref@d9f0afca6a27dd6c",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(2), &mut index)?; assert_eq!(index.name, 2); assert_eq!(index.peer, varlit::KeyRef::new(1)); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(9), &mut index), Err(varlit::Error::DanglingReference { block_id: 91 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitFile::fn:read_matrix_ref@8ad009fb422dfca4",
        valid { let (_d, path) = ref_grid_fixture()?; let file = varlit::VarlitFile::open(RefGrid::spec(), &path)?; let mut out = ref_cells(); let page = file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::new(1..3, 0..2)), None, &mut out)?; assert_eq!(page.filled, 4); assert_eq!(out[..4].iter().map(|cell| cell.value).collect::<Vec<_>>(), vec![10, 11, 20, 21]); Ok(()) },
        invalid { let (_d, path) = ref_grid_fixture()?; let file = varlit::VarlitFile::open(RefGrid::spec(), &path)?; let mut out = ref_cells(); assert!(matches!(file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::new(3..5, 0..2)), None, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_record_ref@0fd5309fbda54091",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_reader(&path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); file.read_record_ref(&events[4], &mut Vec::new(), &mut out)?; assert_eq!(out.step, 4); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_reader(&path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_record_ref(&varlit::RecordRef::null(), &mut Vec::new(), &mut out), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_record_range@64f5c5c9a3f2bddd",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_reader(&path)?; let range = varlit::RecordRange::new(events[0], events[4])?; assert_eq!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out))?, vec![0, 1, 2, 3, 4]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_reader(&path)?; let range = varlit::RecordRange::new(events[0], varlit::RecordRef::from_parts(events[4].offset(), 0))?; assert!(matches!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out)), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_key_ref@d9f0afca6a27dd6c",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_reader(&path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(2), &mut index)?; assert_eq!(index.name, 2); assert_eq!(index.peer, varlit::KeyRef::new(1)); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_reader(&path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(9), &mut index), Err(varlit::Error::DanglingReference { block_id: 91 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitReader::fn:read_matrix_ref@8ad009fb422dfca4",
        valid { let (_d, path) = ref_grid_fixture()?; let file = RefGrid::spec().open_reader(&path)?; let mut out = ref_cells(); let page = file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::new(1..3, 0..2)), None, &mut out)?; assert_eq!(page.filled, 4); assert_eq!(out[..4].iter().map(|cell| cell.value).collect::<Vec<_>>(), vec![10, 11, 20, 21]); Ok(()) },
        invalid { let (_d, path) = ref_grid_fixture()?; let file = RefGrid::spec().open_reader(&path)?; let mut out = ref_cells(); assert!(matches!(file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::new(3..5, 0..2)), None, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_record_ref@0fd5309fbda54091",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_writer(&path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); file.read_record_ref(&events[4], &mut Vec::new(), &mut out)?; assert_eq!(out.step, 4); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_writer(&path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_record_ref(&varlit::RecordRef::null(), &mut Vec::new(), &mut out), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_record_range@64f5c5c9a3f2bddd",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_writer(&path)?; let range = varlit::RecordRange::new(events[0], events[4])?; assert_eq!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out))?, vec![0, 1, 2, 3, 4]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_writer(&path)?; let range = varlit::RecordRange::new(events[0], varlit::RecordRef::from_parts(events[4].offset(), 0))?; assert!(matches!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out)), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_key_ref@d9f0afca6a27dd6c",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_writer(&path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(2), &mut index)?; assert_eq!(index.name, 2); assert_eq!(index.peer, varlit::KeyRef::new(1)); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = RefStore::spec().open_writer(&path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(9), &mut index), Err(varlit::Error::DanglingReference { block_id: 91 }))); Ok(()) }
    ),
    contract!("core/file.rs::file::VarlitWriter::fn:read_matrix_ref@8ad009fb422dfca4",
        valid { let (_d, path) = ref_grid_fixture()?; let file = RefGrid::spec().open_writer(&path)?; let mut out = ref_cells(); let page = file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::new(1..3, 0..2)), None, &mut out)?; assert_eq!(page.filled, 4); assert_eq!(out[..4].iter().map(|cell| cell.value).collect::<Vec<_>>(), vec![10, 11, 20, 21]); Ok(()) },
        invalid { let (_d, path) = ref_grid_fixture()?; let file = RefGrid::spec().open_writer(&path)?; let mut out = ref_cells(); assert!(matches!(file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::new(3..5, 0..2)), None, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:KeyRef@f3e4b3d2b2bdc655",
        valid { let key: varlit::KeyRef<RefIndex> = varlit::KeyRef::new(7); assert_eq!(*key.key(), 7); assert_ne!(<varlit::KeyRef<RefIndex> as varlit::VarlitEncode>::SCHEMA_ID, 0); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(7), &mut index), Err(varlit::Error::DanglingReference { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:MatrixRef@08313f316387d4c5",
        valid { let cells: varlit::MatrixRef<RefCell> = varlit::MatrixRef::new(varlit::MatrixRegion::row(0, 0..2)); assert_eq!(cells.region().cells(), Some(2)); assert_ne!(<varlit::MatrixRef<RefCell> as varlit::VarlitEncode>::SCHEMA_ID, 0); Ok(()) },
        invalid { let (_d, path) = ref_grid_fixture()?; let file = varlit::VarlitFile::open(RefGrid::spec(), &path)?; let mut out = ref_cells(); assert!(matches!(file.read_matrix_ref(&<varlit::MatrixRef<RefCell> as varlit::VarlitEmpty>::empty(), None, &mut out), Err(varlit::Error::MatrixKeyOutOfBounds { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:RecordRange@a10b11575a7d37b5",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range: varlit::RecordRange<RefEvent> = varlit::RecordRange::new(events[1], events[2])?; assert_eq!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out))?, vec![1, 2]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range = <varlit::RecordRange<RefEvent> as varlit::VarlitEmpty>::empty(); assert!(matches!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out)), Err(varlit::Error::DanglingReference { .. }))); Ok(()) }
    ),
    contract!("core/lib.rs::::export:RecordRef@619f0ee2505c011d",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); let first: varlit::RecordRef<RefEvent> = events[0]; file.read_record_ref(&first, &mut Vec::new(), &mut out)?; assert_eq!(out.step, 0); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); let empty = <varlit::RecordRef<RefEvent> as varlit::VarlitEmpty>::empty(); assert!(empty.is_null()); assert!(file.read_record_ref(&empty, &mut Vec::new(), &mut out).is_err()); Ok(()) }
    ),
    contract!("core/references.rs::references::KeyRef < T >::fn:key@3d4a28ec638ec8a2",
        valid { let key = varlit::KeyRef::<RefIndex>::new(4); assert_eq!(*key.key(), 4); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); let key = varlit::KeyRef::<RefIndex>::new(4); assert_eq!(*key.key(), 4); assert!(file.read_key_ref(&key, &mut index).is_err()); Ok(()) }
    ),
    contract!("core/references.rs::references::KeyRef < T >::fn:new@451714cb062197f6",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(1), &mut index)?; assert_eq!(index.first, events[1]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(0), &mut index), Err(varlit::Error::DanglingReference { block_id: 91 }))); Ok(()) }
    ),
    contract!("core/references.rs::references::MatrixRef < T >::fn:new@cf976335217a0d1f",
        valid { let (_d, path) = ref_grid_fixture()?; let file = varlit::VarlitFile::open(RefGrid::spec(), &path)?; let mut out = ref_cells(); let page = file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::column(1, 0..4)), None, &mut out)?; assert_eq!(out[..page.filled].iter().map(|cell| cell.value).collect::<Vec<_>>(), vec![1, 11, 21, 31]); Ok(()) },
        invalid { let (_d, path) = ref_grid_fixture()?; let file = varlit::VarlitFile::open(RefGrid::spec(), &path)?; let mut out = ref_cells(); assert!(file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::column(2, 0..4)), None, &mut out).is_err()); Ok(()) }
    ),
    contract!("core/references.rs::references::MatrixRef < T >::fn:region@842e78e33c7c4223",
        valid { let region = varlit::MatrixRegion::new(0..2, 0..1); assert_eq!(varlit::MatrixRef::<RefCell>::new(region).region(), region); Ok(()) },
        invalid { let region = varlit::MatrixRegion::new(2..2, 0..1); assert!(varlit::MatrixRef::<RefCell>::new(region).region().is_empty()); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRange < T >::fn:first@be466b6b02849104",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert_eq!(varlit::RecordRange::new(events[1], events[3])?.first(), events[1]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert_ne!(varlit::RecordRange::new(events[1], events[3])?.first(), events[3]); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRange < T >::fn:last@077fed8e865990fa",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert_eq!(varlit::RecordRange::new(events[1], events[3])?.last(), events[3]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert!(<varlit::RecordRange<RefEvent> as varlit::VarlitEmpty>::empty().last().is_null()); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRange < T >::fn:new@295c4cf89dbf29c0",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range = varlit::RecordRange::new(events[2], events[4])?; assert_eq!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out))?, vec![2, 3, 4]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert!(matches!(varlit::RecordRange::new(events[2], varlit::RecordRef::null()), Err(varlit::Error::InvalidReference(_)))); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRange < T >::fn:single@102392611cfde5fd",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range = varlit::RecordRange::single(events[3]); assert_eq!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out))?, vec![3]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let range = varlit::RecordRange::single(varlit::RecordRef::<RefEvent>::from_parts(note.offset(), note.sequence())); assert!(matches!(ref_range_steps(|from, payload, out| file.read_record_range(&range, from, payload, out)), Err(varlit::Error::ReferenceTypeMismatch { expected: 92, found: 93 }))); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRef < T >::fn:from_append@8d36b72bc9bac02d",
        valid { let directory = private_tempdir::private_tempdir()?; let path = directory.path().join("append.varlit"); let mut writer = RefStore::create_writer(&path)?; let info = writer.push_ref_event(&RefEvent { step: 8 })?; let reference = varlit::RecordRef::<RefEvent>::from_append(&info); writer.sync()?; let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); writer.inner().read_record_ref(&reference, &mut Vec::new(), &mut out)?; assert_eq!(out.step, 8); Ok(()) },
        invalid { let directory = private_tempdir::private_tempdir()?; let path = directory.path().join("append.varlit"); let mut writer = RefStore::create_writer(&path)?; let info = writer.push_ref_note(&RefNote { step: 8 })?; let reference = varlit::RecordRef::<RefEvent>::from_append(&info); writer.sync()?; let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); assert!(matches!(writer.inner().read_record_ref(&reference, &mut Vec::new(), &mut out), Err(varlit::Error::ReferenceTypeMismatch { .. }))); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRef < T >::fn:from_parts@8a731408f4b605f7",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); file.read_record_ref(&varlit::RecordRef::from_parts(events[1].offset(), events[1].sequence()), &mut Vec::new(), &mut out)?; assert_eq!(out.step, 1); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_record_ref(&varlit::RecordRef::<RefEvent>::from_parts(events[1].offset() + 1, events[1].sequence()), &mut Vec::new(), &mut out), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRef < T >::fn:is_null@ccee43feee2850e2",
        valid { assert!(varlit::RecordRef::<RefEvent>::null().is_null()); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert!(!events[0].is_null()); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRef < T >::fn:null@890cb0b03aee83bf",
        valid { assert_eq!(varlit::RecordRef::<RefEvent>::null(), <varlit::RecordRef<RefEvent> as varlit::VarlitEmpty>::empty()); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); assert!(matches!(file.read_record_ref(&varlit::RecordRef::null(), &mut Vec::new(), &mut out), Err(varlit::Error::DanglingReference { block_id: 92 }))); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRef < T >::fn:offset@2aa8e0d8f7cb616c",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert_eq!(file.record_entry_at(events[2].offset())?.sequence(), events[2].sequence()); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert!(file.record_entry_at(varlit::RecordRef::<RefEvent>::null().offset()).is_err()); Ok(()) }
    ),
    contract!("core/references.rs::references::RecordRef < T >::fn:sequence@739beb713448b0ea",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert!(events.windows(2).all(|pair| pair[0].sequence() < pair[1].sequence())); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert_ne!(events[2].sequence(), file.record_entry_at(events[3].offset())?.sequence()); Ok(()) }
    ),
    contract!("core/references.rs::references::struct:KeyRef@972fdf3c7c3ee6c0",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let mut got = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(file.get_keyed::<RefIndex>(&1, &mut got)?); assert_eq!(got.peer, varlit::KeyRef::new(2)); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut index = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(file.read_key_ref(&varlit::KeyRef::<RefIndex>::new(5), &mut index).is_err()); Ok(()) }
    ),
    contract!("core/references.rs::references::struct:MatrixRef@a9f303e0a07a9ca3",
        valid { let a = varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::row(1, 0..2)); assert_eq!(a, a.clone()); assert!(format!("{a:?}").contains("MatrixRef")); Ok(()) },
        invalid { let (_d, path) = ref_grid_fixture()?; let file = RefGrid::spec().open_reader(&path)?; let mut out = ref_cells(); assert!(file.read_matrix_ref(&varlit::MatrixRef::<RefCell>::new(varlit::MatrixRegion::row(9, 0..2)), None, &mut out).is_err()); Ok(()) }
    ),
    contract!("core/references.rs::references::struct:RecordRange@f69ffa42b4fd0f58",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let mut got = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(file.get_keyed::<RefIndex>(&2, &mut got)?); assert_eq!(got.events, varlit::RecordRange::new(events[1], events[3])?); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; assert!(varlit::RecordRange::new(events[4], events[0]).is_err()); Ok(()) }
    ),
    contract!("core/references.rs::references::struct:RecordRef@f69ffa42b4fd0f58",
        valid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?; let mut got = <RefIndex as varlit::VarlitEmpty>::empty(); assert!(file.get_keyed::<RefIndex>(&2, &mut got)?); let first: varlit::RecordRef<RefEvent> = got.first; assert_eq!(first, events[2]); Ok(()) },
        invalid { let (_d, path, events, note) = refs_fixture()?; let file = varlit::VarlitFile::open(RefStore::spec(), &path)?;let mut out = <RefEvent as varlit::VarlitEmpty>::empty(); assert!(file.read_record_ref(&varlit::RecordRef::<RefEvent>::from_parts(note.offset(), note.sequence()), &mut Vec::new(), &mut out).is_err()); Ok(()) }
    ),
];

fn lazy_open_fixture(
    summary: bool,
) -> Result<(tempfile::TempDir, std::path::PathBuf, varlit::FormatSpec), Box<dyn std::error::Error>>
{
    let directory = private_tempdir::private_tempdir()?;
    let path = directory.path().join("lazy-contract.varlit");
    let spec = ProbeFormat::spec()
        .with_index_policy(varlit::IndexPolicy::BlockOffsetChain.with_open_digest_on_flush(summary))
        .with_commit_policy(varlit::CommitPolicy::RecordFooter);
    let mut writer = spec.create(&path)?;
    writer.push(&Probe { value: 7 })?;
    writer.flush()?;
    drop(writer);
    Ok((directory, path, spec))
}

#[derive(Default)]
struct Evidence {
    identifiers: BTreeSet<String>,
    calls: BTreeSet<String>,
    assertions: usize,
}

impl<'ast> Visit<'ast> for Evidence {
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func {
            self.calls
                .insert(path.path.segments.last().unwrap().ident.to_string());
        }
        syn::visit::visit_expr_call(self, call);
    }
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.calls.insert(call.method.to_string());
        syn::visit::visit_expr_method_call(self, call);
    }
    fn visit_member(&mut self, member: &'ast syn::Member) {
        if let syn::Member::Unnamed(index) = member {
            self.identifiers.insert(index.index.to_string());
        }
        syn::visit::visit_member(self, member);
    }
    fn visit_ident(&mut self, id: &'ast syn::Ident) {
        self.identifiers.insert(id.to_string());
    }
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = mac.path.segments.last().unwrap().ident.to_string();
        self.identifiers.insert(name.clone());
        if matches!(
            name.as_str(),
            "assert" | "assert_eq" | "assert_ne" | "prop_assert" | "prop_assert_eq"
        ) {
            self.assertions += 1;
        }
        // Assertions contain the API expression itself. Parse normal macro
        // arguments where possible, retaining identifier tokens for DSLs.
        fn identifiers(tokens: impl ToTokens, out: &mut BTreeSet<String>) {
            for token in tokens.to_token_stream() {
                match token {
                    proc_macro2::TokenTree::Ident(id) => {
                        out.insert(id.to_string());
                    }
                    proc_macro2::TokenTree::Group(group) => identifiers(group.stream(), out),
                    _ => {}
                }
            }
        }
        identifiers(mac.tokens.clone(), &mut self.identifiers);
        if let Ok(expressions) = mac.parse_body_with(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
        ) {
            for expression in expressions {
                self.visit_expr(&expression);
            }
        } else if name == "matches" {
            let first = mac.parse_body_with(|input: syn::parse::ParseStream| {
                let expression = input.parse::<syn::Expr>()?;
                let _rest = input.parse::<proc_macro2::TokenStream>()?;
                Ok(expression)
            });
            if let Ok(expression) = first {
                self.visit_expr(&expression);
            }
        }
    }
}

fn check_registration(surface: &Surface, contract: &Contract) -> Result<(), String> {
    for (name, source) in [
        ("valid", contract.valid_source),
        ("invalid", contract.invalid_source),
    ] {
        let block = syn::parse_str::<syn::Block>(source).map_err(|e| e.to_string())?;
        let mut evidence = Evidence::default();
        evidence.visit_block(&block);
        let generated =
            contract.symbol.contains("::generator:") || contract.symbol.contains("::macro:");
        let reference = contract.exercise.unwrap_or(&surface.reference);
        if generated != contract.exercise.is_some() {
            return Err(format!(
                "{}: only generator/macro contracts must declare the generated API they exercise",
                contract.symbol
            ));
        }
        let referenced = if contract.symbol.starts_with("feature/") {
            // Core-only features have no matching cfg in this facade test
            // crate. Exercise their observable API under workspace all-features.
            !evidence.calls.is_empty()
        } else if generated || contract.symbol.contains("::fn:") {
            evidence.calls.contains(reference)
        } else {
            evidence.identifiers.contains(reference)
        };
        if !referenced || evidence.assertions == 0 {
            return Err(format!(
                "{}: {name} contract must reference {} and assert its result",
                contract.symbol, surface.reference
            ));
        }
    }
    Ok(())
}

fn missing_contracts(
    current: &BTreeMap<String, Surface>,
    legacy: &BTreeSet<String>,
    contracts: &[Contract],
) -> Result<(), String> {
    let mut covered = legacy.clone();
    let mut seen = BTreeSet::new();
    for contract in contracts {
        if !seen.insert(contract.symbol) {
            return Err(format!("duplicate contract: {}", contract.symbol));
        }
        let Some(surface) = current.get(contract.symbol) else {
            let stem = contract.symbol.split('@').next().unwrap();
            let candidates: Vec<_> = current.keys().filter(|id| id.starts_with(stem)).collect();
            return Err(format!(
                "stale contract/signature: {}; current candidates: {candidates:?}",
                contract.symbol
            ));
        };
        check_registration(surface, contract)?;
        covered.insert(contract.symbol.into());
    }
    let missing: Vec<_> = current
        .keys()
        .filter(|key| !covered.contains(*key))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "new/changed interfaces require valid + invalid executable contracts (do not refresh the legacy inventory):\n{}",
            missing
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }
}

fn verify_policy_domains(current: &BTreeMap<String, Surface>) -> Result<(), String> {
    for domain in cases::DOMAINS {
        (domain.check_values)();
        let prefix = format!("core/format.rs::format::{}::variant:", domain.name);
        let actual: BTreeSet<_> = current
            .iter()
            .filter(|(id, _)| id.starts_with(&prefix))
            .map(|(_, surface)| surface.reference.as_str())
            .collect();
        let declared: BTreeSet<_> = domain.variants.iter().copied().collect();
        if actual != declared || actual.is_empty() || declared.len() != domain.variants.len() {
            return Err(format!(
                "{}: executable policy cases differ from source variants: source={actual:?}, cases={declared:?}",
                domain.name
            ));
        }
    }
    Ok(())
}

fn execute(contracts: &[Contract]) -> TestResult {
    for contract in contracts {
        (contract.valid)().map_err(|e| format!("{} valid: {e}", contract.symbol))?;
        (contract.invalid)().map_err(|e| format!("{} invalid: {e}", contract.symbol))?;
    }
    Ok(())
}

#[test]
fn every_new_interface_has_executed_validation_contracts() -> TestResult {
    let current = inventory();
    if let Some(output) = std::env::var_os("VARLIT_API_CATALOGUE_OUT") {
        std::fs::write(
            output,
            serde_json::to_vec_pretty(&current.keys().collect::<Vec<_>>())?,
        )?;
    }
    let snapshot = include_str!("support/validation_legacy.txt");
    let lines: Vec<_> = snapshot
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect();
    assert_eq!(
        source_audit::fingerprint(&(lines.join("\n") + "\n")),
        "f0de2897f986e21e",
        "the legacy inventory is frozen (entries are only removed when their source is gone); \
         register executable contracts instead of refreshing it"
    );
    let legacy: BTreeSet<_> = lines.into_iter().map(str::to_owned).collect();
    verify_policy_domains(current)?;
    missing_contracts(current, &legacy, CONTRACTS)?;
    execute(CONTRACTS)
}

fn fixture(source: &str) -> BTreeMap<String, Surface> {
    let mut audit = Audit {
        file: "probe.rs".into(),
        crate_name: "core".into(),
        inventory_only: true,
        ..Audit::default()
    };
    audit.visit_file(&syn::parse_file(source).unwrap());
    audit.inventory
}

#[test]
fn new_methods_fields_variants_and_signature_changes_require_contracts() {
    let old = "pub struct Reader { pub policy: bool } pub enum Mode { A } impl Reader { pub fn get(&self) {} }";
    let legacy = fixture(old).into_keys().collect();
    for new in [
        format!("{old} impl Reader {{ pub fn fetch_anything(&self) {{}} }}"),
        old.replace("pub policy: bool", "pub policy: bool, pub new_policy: u8"),
        old.replace("Mode { A }", "Mode { A, B }"),
        old.replace("fn get(&self)", "fn get(&self, offset: u64)"),
        format!("{old} pub mod new_module {{ pub fn load() {{}} }}"),
        format!("{old} pub trait Extension {{ type Value; const LIMIT: u64; }}"),
    ] {
        assert!(
            missing_contracts(&fixture(&new), &legacy, &[]).is_err(),
            "accepted {new}"
        );
    }
    // Ordinary implementation edits keep their existing regression obligations;
    // this specific gate inventories interfaces, not arbitrary semantics.
    let comments = format!("// New words are not interfaces\n{old}");
    assert!(missing_contracts(&fixture(&comments), &legacy, &[]).is_ok());
}

#[test]
fn stub_or_unrelated_callbacks_cannot_count_as_api_coverage() {
    let surface = Surface {
        signature: String::new(),
        reference: "read_block_at".into(),
    };
    let reference = CONTRACTS
        .iter()
        .find(|contract| contract.symbol.contains("::fn:read_block_at@"))
        .unwrap();
    for stub in [
        "{ Ok(()) }",
        "{ assert!(true); Ok(()) }",
        "{ let f = Reader::read_block_at; assert!(true); Ok(()) }",
        "{ let text = \"reader.read_block_at(); assert!(true)\"; Ok(()) }",
    ] {
        let mut contract = Contract {
            invalid_source: stub,
            ..*reference
        };
        assert!(check_registration(&surface, &contract).is_err());
        contract.invalid_source = reference.invalid_source;
        assert!(check_registration(&surface, &contract).is_ok());
    }
}

#[test]
fn registered_callbacks_are_executed_and_their_failure_is_fatal() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let contracts = [Contract {
        symbol: "fixture",
        exercise: None,
        valid_source: "{}",
        invalid_source: "{}",
        valid: || {
            CALLS.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
        invalid: || {
            CALLS.fetch_add(1, Ordering::Relaxed);
            Err("intentional contract failure".into())
        },
    }];
    assert!(
        execute(&contracts)
            .unwrap_err()
            .to_string()
            .contains("intentional contract failure")
    );
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
}

#[test]
fn unregistered_policy_variants_fail_even_for_non_exhaustive_enums() {
    let mut current = inventory().clone();
    assert!(verify_policy_domains(&current).is_ok());
    current.insert(
        "core/format.rs::format::IntegrityVerification::variant:Future@probe".into(),
        Surface {
            signature: String::new(),
            reference: "Future".into(),
        },
    );
    assert!(verify_policy_domains(&current).is_err());
}

#[test]
fn case_generators_retain_every_registered_shape_and_parameter() {
    use varlit::*;
    let commits = cases::commits();
    for shape in cases::COMMIT_SHAPES {
        assert!(
            commits
                .iter()
                .any(|value| std::mem::discriminant(value) == std::mem::discriminant(shape))
        );
    }
    for &mode in cases::TRANSACTIONS {
        assert!(commits.contains(&CommitPolicy::TransactionMarker(mode)));
    }
    let compressed = cases::compression();
    for shape in cases::COMPRESSION_SHAPES {
        assert!(
            compressed
                .iter()
                .any(|value| std::mem::discriminant(value) == std::mem::discriminant(shape))
        );
    }
    for &algorithm in cases::ALGORITHMS {
        for &header in cases::HEADERS {
            for &level in cases::LEVELS {
                assert!(compressed.iter().any(|policy| matches!(policy,
                    CompressionPolicy::VariableBlocks(value) if value.algorithm == algorithm && value.header_mode == header && value.level == level)));
            }
        }
    }
}

// Dedicated current-thread refusal; other concurrently running contracts are untouched.
struct ContractAllocator;
thread_local! { static REFUSE_CONTRACT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
fn contract_refuses() -> bool {
    REFUSE_CONTRACT
        .try_with(std::cell::Cell::get)
        .unwrap_or(false)
}
// SAFETY: forwarding preserves System's layout/ownership; refusal returns null.
unsafe impl std::alloc::GlobalAlloc for ContractAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if contract_refuses() {
            std::ptr::null_mut()
        } else {
            unsafe { std::alloc::GlobalAlloc::alloc(&std::alloc::System, layout) }
        }
    }
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        if contract_refuses() {
            std::ptr::null_mut()
        } else {
            unsafe { std::alloc::GlobalAlloc::alloc_zeroed(&std::alloc::System, layout) }
        }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        if contract_refuses() {
            std::ptr::null_mut()
        } else {
            unsafe { std::alloc::GlobalAlloc::realloc(&std::alloc::System, pointer, layout, size) }
        }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::GlobalAlloc::dealloc(&std::alloc::System, pointer, layout) }
    }
}
#[global_allocator]
static CONTRACT_ALLOCATOR: ContractAllocator = ContractAllocator;
fn refusing_allocations<T>(body: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REFUSE_CONTRACT.with(|state| state.set(false));
        }
    }
    REFUSE_CONTRACT.with(|state| state.set(true));
    let _reset = Reset;
    body()
}

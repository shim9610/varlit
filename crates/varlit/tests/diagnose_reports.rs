//! What `diagnose_spec`, `diagnose_file`, `classify_error`, `error_hint` and a
//! failing self-test step report: the code, severity, domain and hint of each
//! finding.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use varlit::{
    BlockDescriptor, BlockKind, CompressionHeaderMode, CompressionPolicy, Diagnostic,
    DiagnosticDomain, DiagnosticSeverity, Endian, Error, FormatDiagnostics, FormatSpec,
    IndexPolicy, IntegrityPolicy, LazyOpenSource, ManifestPolicy, MatrixCommitEvent,
    MatrixDimensions, MatrixKey, ReadLimits, RecoveryPolicy, SelfTestStepStatus,
    VariableCompression, VarlitBlock, VarlitDecode, VarlitEncode, WireType, classify_error,
    error_hint, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 61, version = 1, kind = "fixed")]
struct Tick {
    value: u64,
}

varlit_format! {
    struct Plain {
        magic: b"VDIAGPL1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        blocks: [Tick];
    }
}

varlit_format! {
    pub format Tiled {
        magic: b"VDIAGMX1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = data, tile = [4, 8]) {
                value: u64,
            }
        }
    }
}

const CALLER_HINT: &str = "check the API call, block type, key, dimensions, or commit state";
const FILE_HINT: &str =
    "the file bytes do not match the supplied format or failed integrity checks";
const ENVIRONMENT_HINT: &str = "check filesystem access, writer locks, and concurrent processes";
const FEATURE_HINT: &str = "enable the required Cargo feature or disable the policy that needs it";
const INVARIANT_HINT: &str =
    "this suggests an internal invariant failure; minimize the case and report it";
const LAZY_HINT: &str =
    "no full scan was attempted; explicitly choose a scanning open or lazy_or_scan if appropriate";

fn lock_marker(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    PathBuf::from(lock)
}

/// The one finding of `report` with `code`.
fn finding<'a>(report: &'a FormatDiagnostics, code: &str) -> &'a Diagnostic {
    let mut found = report.items.iter().filter(|item| item.code == code);
    let first = found
        .next()
        .unwrap_or_else(|| panic!("no {code} in {report:#?}"));
    assert!(found.next().is_none(), "{code} is reported twice");
    first
}

fn codes(report: &FormatDiagnostics) -> Vec<&'static str> {
    report.items.iter().map(|item| item.code).collect()
}

fn write_ticks(spec: FormatSpec, path: &Path, count: u64) -> varlit::Result<()> {
    let mut writer = spec.create(path)?;
    for value in 0..count {
        writer.push(&Tick { value })?;
    }
    writer.sync()?;
    Ok(())
}

#[test]
fn an_error_is_sorted_into_the_domain_that_can_act_on_it() {
    let hook_failure = Error::MatrixCommittedButHookFailed {
        event: Box::new(MatrixCommitEvent::new(
            1,
            "data",
            MatrixKey::new(0, 0),
            0,
            8,
        )),
        source: Box::new(Error::InvalidUtf8),
    };
    let cases: [(Error, DiagnosticDomain, &str); 18] = [
        (
            Error::StreamingUnsupported,
            DiagnosticDomain::FeatureGate,
            FEATURE_HINT,
        ),
        (
            Error::InvalidBatchOptions { field: "chunk" },
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::BatchBufferNotLent,
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::ChainHashRequired { function: 1 },
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::InvalidFollowCursor("stale"),
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::InvalidImmediatePolicy,
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::ReferenceTypeMismatch {
                expected: 1,
                found: 2,
            },
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::DanglingReference { block_id: 1 },
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::InvalidReference("empty"),
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::WriterLockBreakRefused("held".to_owned()),
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::BufferTooSmall {
                resource: "page",
                required: 2,
                provided: 1,
            },
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (
            Error::InvalidChunkedRange {
                start: 2,
                end: 1,
                len: 4,
            },
            DiagnosticDomain::CallerUsage,
            CALLER_HINT,
        ),
        (hook_failure, DiagnosticDomain::CallerUsage, CALLER_HINT),
        (
            Error::WriterLockMarkerNotDedicated {
                path: "x.lock".to_owned(),
                reason: "aliased",
            },
            DiagnosticDomain::Environment,
            ENVIRONMENT_HINT,
        ),
        (
            Error::MatrixLayoutMissing,
            DiagnosticDomain::LibraryInvariant,
            INVARIANT_HINT,
        ),
        // A lazy open that stopped short says so, whatever its domain.
        (
            Error::LazyOpenMetadataUnavailable {
                metadata: LazyOpenSource::Digest,
            },
            DiagnosticDomain::FileData,
            LAZY_HINT,
        ),
        (
            Error::LazyOpenVerificationRequiresScan,
            DiagnosticDomain::CallerUsage,
            LAZY_HINT,
        ),
        (
            Error::CorruptTail { offset: 9 },
            DiagnosticDomain::FileData,
            FILE_HINT,
        ),
    ];
    for (error, domain, hint) in &cases {
        assert_eq!(classify_error(error), *domain, "{error:?}");
        assert_eq!(error_hint(error), *hint, "{error:?}");
    }
}

#[test]
fn a_format_without_blocks_is_a_warning_and_not_an_error() {
    let spec = FormatSpec::new(
        b"VDIAGEM1",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        &[],
    );
    let report = spec.diagnostics();
    assert!(report.passed(), "{report:#?}");
    let empty = finding(&report, "format.blocks.empty");
    assert_eq!(empty.severity, DiagnosticSeverity::Warning);
    assert_eq!(empty.domain, DiagnosticDomain::FormatDefinition);
    assert_eq!(empty.message, "format has no registered user blocks");
    assert_eq!(
        empty.hint.as_deref(),
        Some("register at least one fixed, variable, or matrix block")
    );

    // A format with a block does not carry it.
    let report = Plain::spec().diagnostics();
    assert!(!codes(&report).contains(&"format.blocks.empty"));
}

#[test]
fn a_zstd_format_is_an_error_only_where_the_zstd_feature_is_not_built_in() {
    let spec = Plain::spec()
        .with_compression_policy(CompressionPolicy::VariableBlocks(
            VariableCompression::zstd(CompressionHeaderMode::RecordExplicit),
        ))
        .with_computed_schema_hash();
    let report = spec.diagnostics();
    let gate: Vec<_> = report
        .items
        .iter()
        .filter(|item| item.domain == DiagnosticDomain::FeatureGate)
        .map(|item| item.code)
        .collect();
    if cfg!(feature = "compression-zstd") {
        assert!(report.passed(), "{report:#?}");
        assert!(gate.is_empty(), "{report:#?}");
    } else {
        assert!(!report.passed(), "{report:#?}");
        assert_eq!(gate, ["feature.compression_zstd.disabled"], "{report:#?}");
    }
}

#[test]
fn an_invalid_format_ends_a_file_diagnosis_before_the_file_is_read() {
    static DUPLICATE: &[BlockDescriptor] = &[
        BlockDescriptor::new(1, "A", 1, BlockKind::Fixed, &[]),
        BlockDescriptor::new(1, "B", 1, BlockKind::Fixed, &[]),
    ];
    let spec = FormatSpec::new(
        b"VDIAGBD1",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        DUPLICATE,
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("never-read.varlit");
    std::fs::write(&path, b"not a varlit file").unwrap();

    let report = spec.diagnose_file(&path);
    assert!(!report.passed());
    assert_eq!(report.subject, format!("file {}", path.display()));
    // The format is the only finding: nothing is said about the file.
    assert_eq!(codes(&report), ["format.spec.invalid"]);
    let invalid = &report.items[0];
    assert_eq!(invalid.severity, DiagnosticSeverity::Error);
    assert_eq!(invalid.domain, DiagnosticDomain::FormatDefinition);
    assert!(
        invalid.message.contains("duplicate block id"),
        "{invalid:?}"
    );
}

#[test]
fn an_unreadable_writer_lock_is_a_warning_and_the_file_is_still_diagnosed() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("locked.varlit");
    write_ticks(Plain::spec(), &path, 3)?;
    let marker = lock_marker(&path);
    std::fs::write(&marker, b"this is not a writer lock marker\n")?;

    let report = Plain::spec().diagnose_file(&path);
    assert!(report.passed(), "{report:#?}");
    let lock = finding(&report, "file.writer_lock.inspect_failed");
    assert_eq!(lock.severity, DiagnosticSeverity::Warning);
    assert_eq!(lock.domain, DiagnosticDomain::Environment);
    assert_eq!(
        lock.message,
        Error::WriterLockMalformed(marker.display().to_string()).to_string()
    );
    assert_eq!(lock.hint.as_deref(), Some(ENVIRONMENT_HINT));
    // The data file itself was opened and walked.
    assert_eq!(
        finding(&report, "file.open_readonly.ok").severity,
        DiagnosticSeverity::Info
    );
    assert!(!codes(&report).contains(&"file.writer_lock.present"));
    Ok(())
}

/// `Plain`'s blocks with an unpinned schema hash, so that two declarations
/// differing only in what they say about the manifest open each other's files.
fn unpinned(manifest: ManifestPolicy) -> FormatSpec {
    Plain::spec()
        .with_manifest_policy(manifest)
        .with_schema_hash(0)
}

#[test]
fn a_file_without_the_manifest_its_format_asks_for_is_a_warning() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("no-manifest.varlit");
    write_ticks(unpinned(ManifestPolicy::None), &path, 3)?;

    // As written, the format asks for no manifest and none is missed.
    let report = unpinned(ManifestPolicy::None).diagnose_file(&path);
    assert!(report.passed(), "{report:#?}");
    assert!(!codes(&report).contains(&"file.manifest.missing"));

    let embedded = unpinned(ManifestPolicy::Embedded);
    let report = embedded.diagnose_file(&path);
    assert!(report.passed(), "{report:#?}");
    let missing = finding(&report, "file.manifest.missing");
    assert_eq!(missing.severity, DiagnosticSeverity::Warning);
    assert_eq!(missing.domain, DiagnosticDomain::FileData);
    assert_eq!(
        missing.message,
        "format requests embedded manifests but no manifest record was found"
    );
    assert_eq!(
        missing.hint.as_deref(),
        Some("older or manually written files may be missing diagnostic manifests")
    );
    assert!(!codes(&report).contains(&"file.manifest.ok"));

    // A file that carries its manifest reports it as matching.
    let with_manifest = directory.path().join("manifest.varlit");
    write_ticks(embedded, &with_manifest, 3)?;
    let report = embedded.diagnose_file(&with_manifest);
    assert!(report.passed(), "{report:#?}");
    assert_eq!(
        finding(&report, "file.manifest.ok").severity,
        DiagnosticSeverity::Info
    );
    assert!(!codes(&report).contains(&"file.manifest.missing"));
    Ok(())
}

#[test]
fn a_manifest_written_under_another_schema_hash_is_a_mismatch_warning() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pinned.varlit");
    let pinned = unpinned(ManifestPolicy::Embedded).with_schema_hash(7);
    write_ticks(pinned, &path, 3)?;

    let report = pinned.diagnose_file(&path);
    assert!(report.passed(), "{report:#?}");
    assert!(!codes(&report).contains(&"file.manifest.mismatch"));

    // An unpinned reader opens the file; its manifest names the pinned hash.
    let report = unpinned(ManifestPolicy::Embedded).diagnose_file(&path);
    assert!(report.passed(), "{report:#?}");
    let mismatch = finding(&report, "file.manifest.mismatch");
    assert_eq!(mismatch.severity, DiagnosticSeverity::Warning);
    assert_eq!(mismatch.domain, DiagnosticDomain::FileData);
    assert_eq!(
        mismatch.message,
        "embedded manifest does not match the supplied static spec"
    );
    assert_eq!(
        mismatch.hint.as_deref(),
        Some("ensure the reader is using the exact format registry that wrote the file")
    );
    assert!(!codes(&report).contains(&"file.manifest.ok"));
    Ok(())
}

fn put(writer: &mut varlit::VarlitWriter, key: MatrixKey, value: u64) -> varlit::Result<()> {
    writer.write_matrix_cell(key, &Cell { value })?;
    writer.commit_matrix_cell::<Cell>(key)
}

fn flip(path: &Path, offset: usize) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let mut byte = [0u8];
    file.seek(SeekFrom::Start(offset as u64))?;
    file.read_exact(&mut byte)?;
    file.seek(SeekFrom::Start(offset as u64))?;
    file.write_all(&[byte[0] ^ 1])?;
    file.sync_all()
}

#[test]
fn a_damaged_commit_bitmap_is_a_matrix_recovery_finding() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("matrix.varlit");
    let marker = 0x5eed_5eed_5eed_5eedu64;
    {
        // The smallest ring, cycled through another tile until the first
        // tile's frames are overwritten and its bytes are only in place.
        let small = Tiled::spec().with_ring_bytes(69_632);
        let mut writer = small.create_writer_with_dims(
            &path,
            MatrixDimensions::from_pairs([("row", 128), ("col", 8)]),
        )?;
        put(&mut writer, MatrixKey::new(0, 0), marker)?;
        put(&mut writer, MatrixKey::new(0, 1), 7)?;
        writer.sync()?;
        for round in 0..600 {
            put(&mut writer, MatrixKey::new(100, 0), round)?;
            writer.sync()?;
        }
    }

    let healthy = Tiled::spec().diagnose_file(&path);
    assert!(healthy.passed(), "{healthy:#?}");
    assert!(!codes(&healthy).contains(&"file.matrix.recovery_finding"));
    assert_eq!(
        finding(&healthy, "file.matrix.recovery_report").severity,
        DiagnosticSeverity::Info
    );

    // The tile's bitmap and its checksum sit just before its first slot.
    let bytes = std::fs::read(&path)?;
    let at = bytes
        .windows(8)
        .position(|window| window == marker.to_le_bytes())
        .expect("the cell is in place");
    flip(&path, at - 8)?;

    let damaged = Tiled::spec().diagnose_file(&path);
    let findings: Vec<&Diagnostic> = damaged
        .items
        .iter()
        .filter(|item| item.code == "file.matrix.recovery_finding")
        .collect();
    assert!(!findings.is_empty(), "{damaged:#?}");
    for item in findings {
        assert_eq!(item.severity, DiagnosticSeverity::Warning);
        assert_eq!(item.domain, DiagnosticDomain::FileData);
        assert!(
            item.message.starts_with("matrix recovery finding "),
            "{item:?}"
        );
        assert_eq!(
            item.hint.as_deref(),
            Some("inspect MatrixRecoveryReport and apply caller-approved recovery actions")
        );
    }
    // The report that carries the findings is still given.
    assert_eq!(
        finding(&damaged, "file.matrix.recovery_report").severity,
        DiagnosticSeverity::Info
    );
    Ok(())
}

/// What a `Lying` value decodes to: its own value, one more, or an error.
#[derive(Clone, Copy)]
enum Decoding {
    Faithful,
    OffByOne,
    Refused,
}

static DECODING: std::sync::Mutex<Decoding> = std::sync::Mutex::new(Decoding::Faithful);

#[derive(Clone, Debug, PartialEq)]
struct Lying {
    value: u32,
}

impl VarlitEncode for Lying {
    const WIRE_TYPE: WireType = WireType::Bytes;

    fn encode_varlit(&self, encoder: &mut varlit::Encoder) -> varlit::Result<()> {
        self.value.encode_varlit(encoder)
    }
}

impl VarlitDecode for Lying {
    const WIRE_TYPE: WireType = WireType::Bytes;

    fn decode_varlit(decoder: &mut varlit::Decoder<'_>) -> varlit::Result<Self> {
        let value = u32::decode_varlit(decoder)?;
        match *DECODING.lock().unwrap() {
            Decoding::Faithful => Ok(Self { value }),
            Decoding::OffByOne => Ok(Self { value: value + 1 }),
            Decoding::Refused => Err(Error::InvalidUtf8),
        }
    }
}

impl VarlitBlock for Lying {
    const ID: u32 = 730;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Fixed;
    const ENDIAN: Option<Endian> = None;
    const SCHEMA_FINGERPRINT: u64 = 0x5A17_C0DE_0A9B_0733;
    const IS_KEYED: bool = false;
}

fn lying_spec() -> FormatSpec {
    static BLOCKS: &[BlockDescriptor] = &[BlockDescriptor::new(
        Lying::ID,
        "Lying",
        Lying::VERSION,
        BlockKind::Fixed,
        Lying::FIELDS,
    )];
    FormatSpec::new(
        b"VDIAGLY1",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[Lying::IDENTITY])
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

#[test]
fn a_self_test_blames_a_roundtrip_mismatch_on_the_codec_and_a_read_error_on_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let run = |name: &str, decoding: Decoding| {
        *DECODING.lock().unwrap() = decoding;
        let report = lying_spec()
            .self_test(directory.path().join(name))
            .with_block(Lying { value: 5 })
            .cleanup(true)
            .run();
        *DECODING.lock().unwrap() = Decoding::Faithful;
        report
    };

    let faithful = run("faithful.varlit", Decoding::Faithful);
    assert!(faithful.passed(), "{faithful:#?}");

    // The value came back changed: nothing is wrong with the file.
    let report = run("off-by-one.varlit", Decoding::OffByOne);
    assert!(!report.passed());
    let failures: Vec<_> = report.failures().collect();
    assert_eq!(failures.len(), 1, "{report:#?}");
    let failure = failures[0];
    assert_eq!(failure.status, SelfTestStepStatus::Failed);
    assert_eq!(failure.domain, Some(DiagnosticDomain::LibraryInvariant));
    assert_eq!(
        failure.message,
        Error::InvalidFormatSpec("self-test block roundtrip mismatch").to_string()
    );
    assert_eq!(
        failure.hint.as_deref(),
        Some(
            "if this uses a custom codec, verify that codec first; otherwise this is a likely Varlit bug"
        )
    );

    // The read itself failed: the step carries that error's own domain.
    let report = run("refused.varlit", Decoding::Refused);
    let failures: Vec<_> = report.failures().collect();
    assert_eq!(failures.len(), 1, "{report:#?}");
    let failure = failures[0];
    assert_eq!(failure.status, SelfTestStepStatus::Failed);
    assert_eq!(failure.domain, Some(DiagnosticDomain::FileData));
    assert_eq!(failure.message, Error::InvalidUtf8.to_string());
    assert_eq!(failure.hint.as_deref(), Some(FILE_HINT));
}

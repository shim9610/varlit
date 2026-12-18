#[path = "support/pages.rs"]
mod pages;

#[path = "support/source_tree.rs"]
mod source_tree;

#[cfg(feature = "mmap")]
use std::fs::OpenOptions;
use std::fs::{File, metadata, remove_file};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use varlit::{
    BlockDescriptor, BlockKind, Endian, Error, FormatSpec, IndexPolicy, MatrixAuxDescriptor,
    MatrixBlockDescriptor, MatrixCellStatus, MatrixCommitDescriptor, MatrixCommitKind,
    MatrixDimensionDescriptor, MatrixDimensions, MatrixDurabilityBarrier, MatrixKey,
    MatrixResumeSignal, ReadLimits, VarlitBlock, VarlitDecode, VarlitEncode, VarlitMatrixBlock,
    varlit_format,
};

varlit_format! {
    pub format GeneratedMatrixFormat {
        magic: b"GMTX";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
            singles = [master_grid];
            per_channel = [threshold];
        };
        aux {
            thumbnail: 16,
        }
        blocks {
            matrix GeneratedCell(id = 300, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MatrixCell {
    value: u32,
}

impl VarlitEncode for MatrixCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn encode_varlit(&self, encoder: &mut varlit::Encoder) -> varlit::Result<()> {
        self.value.encode_varlit(encoder)
    }
}

impl VarlitDecode for MatrixCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn decode_varlit(decoder: &mut varlit::Decoder<'_>) -> varlit::Result<Self> {
        Ok(Self {
            value: u32::decode_varlit(decoder)?,
        })
    }
}

impl varlit::VarlitEmpty for MatrixCell {
    fn empty() -> Self {
        Self { value: 0 }
    }
}

impl VarlitBlock for MatrixCell {
    const ID: u32 = 100;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Matrix;
    const ENDIAN: Option<Endian> = None;
    const SCHEMA_FINGERPRINT: u64 = 0x6295E4AA349AD0C2;
    const IS_KEYED: bool = false;
}

impl VarlitMatrixBlock for MatrixCell {
    const DIMENSIONS: [&'static str; 2] = ["scan", "ch"];
    const CATEGORY: &'static str = "analysis";
    const SLOT_STRIDE: u64 = 4;
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BadSizedCell {
    value: u64,
}

impl VarlitEncode for BadSizedCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn encode_varlit(&self, encoder: &mut varlit::Encoder) -> varlit::Result<()> {
        self.value.encode_varlit(encoder)
    }
}

impl VarlitDecode for BadSizedCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn decode_varlit(decoder: &mut varlit::Decoder<'_>) -> varlit::Result<Self> {
        Ok(Self {
            value: u64::decode_varlit(decoder)?,
        })
    }
}

impl varlit::VarlitEmpty for BadSizedCell {
    fn empty() -> Self {
        Self { value: 0 }
    }
}

impl VarlitBlock for BadSizedCell {
    const ID: u32 = MatrixCell::ID;
    const VERSION: u16 = MatrixCell::VERSION;
    const KIND: BlockKind = BlockKind::Matrix;
    const ENDIAN: Option<Endian> = None;
    // Mirrors `MatrixCell`'s fingerprint (the documented escape hatch) so the
    //  first-seen registration gate passes and the encode-size check
    // below is what fires, keeping the stride-mismatch contract covered.
    const SCHEMA_FINGERPRINT: u64 = MatrixCell::SCHEMA_FINGERPRINT;
    const IS_KEYED: bool = false;
}

impl VarlitMatrixBlock for BadSizedCell {
    const DIMENSIONS: [&'static str; 2] = MatrixCell::DIMENSIONS;
    const CATEGORY: &'static str = MatrixCell::CATEGORY;
    const SLOT_STRIDE: u64 = MatrixCell::SLOT_STRIDE;
}

/// A hostile matrix block whose encode streams far more than the slot stride
/// in small chunks (1 MiB total in 4 KiB writes). : `write_matrix_cell`
/// must cut the encode off at the slot-stride bound instead of materializing
/// the whole encoding before the size check fires.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChunkedOversizedCell;

impl VarlitEncode for ChunkedOversizedCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn encode_varlit(&self, encoder: &mut varlit::Encoder) -> varlit::Result<()> {
        // 256 chunks x 4096 bytes = 1 MiB if fully materialized.
        for _ in 0..256 {
            encoder.write_all(&[0xAB; 4096]);
        }
        Ok(())
    }
}

impl VarlitDecode for ChunkedOversizedCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn decode_varlit(_decoder: &mut varlit::Decoder<'_>) -> varlit::Result<Self> {
        Ok(Self)
    }
}

impl varlit::VarlitEmpty for ChunkedOversizedCell {
    fn empty() -> Self {
        Self
    }
}

impl VarlitBlock for ChunkedOversizedCell {
    const ID: u32 = MatrixCell::ID;
    const VERSION: u16 = MatrixCell::VERSION;
    const KIND: BlockKind = BlockKind::Matrix;
    const ENDIAN: Option<Endian> = None;
    // Mirrors `MatrixCell`'s fingerprint (the documented escape hatch) so the
    //  first-seen registration gate passes and the bounded-encode size
    // check is what fires.
    const SCHEMA_FINGERPRINT: u64 = MatrixCell::SCHEMA_FINGERPRINT;
    const IS_KEYED: bool = false;
}

impl VarlitMatrixBlock for ChunkedOversizedCell {
    const DIMENSIONS: [&'static str; 2] = MatrixCell::DIMENSIONS;
    const CATEGORY: &'static str = MatrixCell::CATEGORY;
    const SLOT_STRIDE: u64 = MatrixCell::SLOT_STRIDE;
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OtherMatrixCell {
    value: u32,
}

impl VarlitEncode for OtherMatrixCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn encode_varlit(&self, encoder: &mut varlit::Encoder) -> varlit::Result<()> {
        self.value.encode_varlit(encoder)
    }
}

impl VarlitDecode for OtherMatrixCell {
    const WIRE_TYPE: varlit::WireType = varlit::WireType::Nested;

    fn decode_varlit(decoder: &mut varlit::Decoder<'_>) -> varlit::Result<Self> {
        Ok(Self {
            value: u32::decode_varlit(decoder)?,
        })
    }
}

impl varlit::VarlitEmpty for OtherMatrixCell {
    fn empty() -> Self {
        Self { value: 0 }
    }
}

impl VarlitBlock for OtherMatrixCell {
    const ID: u32 = 101;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Matrix;
    const ENDIAN: Option<Endian> = None;
    const SCHEMA_FINGERPRINT: u64 = 0xD1E2147D120E3576;
    const IS_KEYED: bool = false;
}

impl VarlitMatrixBlock for OtherMatrixCell {
    const DIMENSIONS: [&'static str; 2] = MatrixCell::DIMENSIONS;
    const CATEGORY: &'static str = MatrixCell::CATEGORY;
    const SLOT_STRIDE: u64 = MatrixCell::SLOT_STRIDE;
}

#[derive(Clone, Debug, PartialEq, Eq, VarlitBlock)]
#[varlit(id = 200, version = 1, kind = "fixed")]
struct LogPoint {
    value: u32,
}

#[cfg(feature = "zero-copy")]
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[varlit(id = 250, version = 1, kind = "matrix")]
struct RawMatrixCell {
    bytes: [u8; 4],
}

#[cfg(feature = "zero-copy")]
impl VarlitMatrixBlock for RawMatrixCell {
    const DIMENSIONS: [&'static str; 2] = ["scan", "ch"];
    const CATEGORY: &'static str = "raw";
    const SLOT_STRIDE: u64 = 4;
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawMatrixBlock for RawMatrixCell {
    const RAW_ENDIAN: Endian = Endian::Little;
}

fn matrix_spec() -> FormatSpec {
    matrix_spec_with_integrity(varlit::IntegrityPolicy::None)
}

fn matrix_aux_spec() -> FormatSpec {
    static AUX: &[MatrixAuxDescriptor] = &[MatrixAuxDescriptor::new("thumbnail", 16)];
    matrix_spec().with_matrix_aux(AUX)
}

fn other_matrix_spec() -> FormatSpec {
    static BLOCKS: &[BlockDescriptor] = &[BlockDescriptor::new(
        OtherMatrixCell::ID,
        "OtherMatrixCell",
        OtherMatrixCell::VERSION,
        BlockKind::Matrix,
        &[],
    )];
    static DIMS: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("scan"),
        MatrixDimensionDescriptor::new("ch"),
    ];
    static COMMITS: &[MatrixCommitDescriptor] = &[MatrixCommitDescriptor::new(
        OtherMatrixCell::CATEGORY,
        MatrixCommitKind::Cell,
    )];
    static MATRIX_BLOCKS: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        OtherMatrixCell::ID,
        OtherMatrixCell::DIMENSIONS,
        OtherMatrixCell::CATEGORY,
        OtherMatrixCell::SLOT_STRIDE,
        [0, 0],
    )];
    FormatSpec::new(
        b"OMTX",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        varlit::IntegrityPolicy::None,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[OtherMatrixCell::IDENTITY])
    .with_matrix_spec(DIMS, COMMITS, MATRIX_BLOCKS)
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

#[test]
fn matrix_aux_declaration_order_changes_schema_hash() {
    static AUX_AB: &[MatrixAuxDescriptor] = &[
        MatrixAuxDescriptor::new("a", 8),
        MatrixAuxDescriptor::new("b", 16),
    ];
    static AUX_BA: &[MatrixAuxDescriptor] = &[
        MatrixAuxDescriptor::new("b", 16),
        MatrixAuxDescriptor::new("a", 8),
    ];

    assert_ne!(
        matrix_spec().with_matrix_aux(AUX_AB).computed_schema_hash(),
        matrix_spec().with_matrix_aux(AUX_BA).computed_schema_hash()
    );
}

fn matrix_spec_with_integrity(integrity: varlit::IntegrityPolicy) -> FormatSpec {
    static BLOCKS: &[BlockDescriptor] = &[
        BlockDescriptor::new(
            MatrixCell::ID,
            "MatrixCell",
            MatrixCell::VERSION,
            BlockKind::Matrix,
            &[],
        ),
        BlockDescriptor::new(
            LogPoint::ID,
            "LogPoint",
            LogPoint::VERSION,
            BlockKind::Fixed,
            LogPoint::FIELDS,
        ),
    ];
    static DIMS: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("scan"),
        MatrixDimensionDescriptor::new("ch"),
    ];
    static COMMITS: &[MatrixCommitDescriptor] = &[
        MatrixCommitDescriptor::new("analysis", MatrixCommitKind::Cell),
        MatrixCommitDescriptor::new("master_grid", MatrixCommitKind::Single),
        MatrixCommitDescriptor::new("threshold", MatrixCommitKind::PerChannel),
    ];
    static MATRIX_BLOCKS: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        MatrixCell::ID,
        MatrixCell::DIMENSIONS,
        MatrixCell::CATEGORY,
        MatrixCell::SLOT_STRIDE,
        [0, 0],
    )];
    FormatSpec::new(
        b"MTX",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        integrity,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[MatrixCell::IDENTITY, LogPoint::IDENTITY])
    .with_matrix_spec(DIMS, COMMITS, MATRIX_BLOCKS)
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

#[cfg(feature = "zero-copy")]
fn raw_matrix_spec() -> FormatSpec {
    static BLOCKS: &[BlockDescriptor] = &[BlockDescriptor::new(
        RawMatrixCell::ID,
        "RawMatrixCell",
        RawMatrixCell::VERSION,
        BlockKind::Matrix,
        RawMatrixCell::FIELDS,
    )];
    static DIMS: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("scan"),
        MatrixDimensionDescriptor::new("ch"),
    ];
    static COMMITS: &[MatrixCommitDescriptor] = &[MatrixCommitDescriptor::new(
        RawMatrixCell::CATEGORY,
        MatrixCommitKind::Cell,
    )];
    static MATRIX_BLOCKS: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        RawMatrixCell::ID,
        RawMatrixCell::DIMENSIONS,
        RawMatrixCell::CATEGORY,
        RawMatrixCell::SLOT_STRIDE,
        [0, 0],
    )];
    FormatSpec::new(
        b"RMTX",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        varlit::IntegrityPolicy::None,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[RawMatrixCell::IDENTITY])
    .with_matrix_spec(DIMS, COMMITS, MATRIX_BLOCKS)
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

/// A matrix cell of one plain `u32`, declared in the host's byte order.
#[cfg(feature = "zero-copy")]
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[varlit(id = 251, version = 1, kind = "matrix")]
struct NativeWordCell {
    value: u32,
}

#[cfg(feature = "zero-copy")]
impl VarlitMatrixBlock for NativeWordCell {
    const DIMENSIONS: [&'static str; 2] = ["scan", "ch"];
    const CATEGORY: &'static str = "native";
    const SLOT_STRIDE: u64 = 4;
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawMatrixBlock for NativeWordCell {
    const RAW_ENDIAN: Endian = Endian::NATIVE;
}

/// The same layout declared big-endian, the order the (little-endian) file is
/// not, so its raw view is refused on every host and the cell is decoded.
/// (Declaring the host's *other* order instead would be a false promise on a
/// big-endian host, `Little` for big-endian bytes, which the file's order
/// would let through.)
#[cfg(feature = "zero-copy")]
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[varlit(id = 252, version = 1, kind = "matrix")]
struct ForeignWordCell {
    value: u32,
}

#[cfg(feature = "zero-copy")]
impl VarlitMatrixBlock for ForeignWordCell {
    const DIMENSIONS: [&'static str; 2] = ["scan", "ch"];
    const CATEGORY: &'static str = "foreign";
    const SLOT_STRIDE: u64 = 4;
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawMatrixBlock for ForeignWordCell {
    const RAW_ENDIAN: Endian = Endian::Big;
}

/// A matrix cell of one `U32<LE>`: alignment 1 and a stated byte order, so it
/// is viewed in place on every host and at any slot position.
#[cfg(feature = "zero-copy")]
#[repr(C)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[varlit(id = 253, version = 1, kind = "matrix")]
struct ByteorderWordCell {
    value: varlit::zerocopy::byteorder::U32<varlit::zerocopy::byteorder::LittleEndian>,
}

#[cfg(feature = "zero-copy")]
impl VarlitMatrixBlock for ByteorderWordCell {
    const DIMENSIONS: [&'static str; 2] = ["scan", "ch"];
    const CATEGORY: &'static str = "byteorder";
    const SLOT_STRIDE: u64 = 4;
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawMatrixBlock for ByteorderWordCell {
    const RAW_ENDIAN: Endian = Endian::Little;
}

#[cfg(feature = "zero-copy")]
fn word_matrix_spec() -> FormatSpec {
    static BLOCKS: &[BlockDescriptor] = &[
        BlockDescriptor::new(
            NativeWordCell::ID,
            "NativeWordCell",
            NativeWordCell::VERSION,
            BlockKind::Matrix,
            NativeWordCell::FIELDS,
        ),
        BlockDescriptor::new(
            ForeignWordCell::ID,
            "ForeignWordCell",
            ForeignWordCell::VERSION,
            BlockKind::Matrix,
            ForeignWordCell::FIELDS,
        ),
        BlockDescriptor::new(
            ByteorderWordCell::ID,
            "ByteorderWordCell",
            ByteorderWordCell::VERSION,
            BlockKind::Matrix,
            ByteorderWordCell::FIELDS,
        ),
    ];
    static DIMS: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("scan"),
        MatrixDimensionDescriptor::new("ch"),
    ];
    static COMMITS: &[MatrixCommitDescriptor] = &[
        MatrixCommitDescriptor::new(NativeWordCell::CATEGORY, MatrixCommitKind::Cell),
        MatrixCommitDescriptor::new(ForeignWordCell::CATEGORY, MatrixCommitKind::Cell),
        MatrixCommitDescriptor::new(ByteorderWordCell::CATEGORY, MatrixCommitKind::Cell),
    ];
    static MATRIX_BLOCKS: &[MatrixBlockDescriptor] = &[
        MatrixBlockDescriptor::new(
            NativeWordCell::ID,
            NativeWordCell::DIMENSIONS,
            NativeWordCell::CATEGORY,
            NativeWordCell::SLOT_STRIDE,
            [0, 0],
        ),
        MatrixBlockDescriptor::new(
            ForeignWordCell::ID,
            ForeignWordCell::DIMENSIONS,
            ForeignWordCell::CATEGORY,
            ForeignWordCell::SLOT_STRIDE,
            [0, 0],
        ),
        MatrixBlockDescriptor::new(
            ByteorderWordCell::ID,
            ByteorderWordCell::DIMENSIONS,
            ByteorderWordCell::CATEGORY,
            ByteorderWordCell::SLOT_STRIDE,
            [0, 0],
        ),
    ];
    FormatSpec::new(
        b"WMTX",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        varlit::IntegrityPolicy::None,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[
        NativeWordCell::IDENTITY,
        ForeignWordCell::IDENTITY,
        ByteorderWordCell::IDENTITY,
    ])
    .with_matrix_spec(DIMS, COMMITS, MATRIX_BLOCKS)
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

#[cfg(feature = "integrity")]
fn matrix_crc_spec() -> FormatSpec {
    matrix_spec_with_integrity(varlit::IntegrityPolicy::Crc32)
}

struct RecordingMatrixBarrier {
    events: Arc<Mutex<Vec<&'static str>>>,
    path: PathBuf,
}
impl RecordingMatrixBarrier {
    fn new(events: Arc<Mutex<Vec<&'static str>>>, path: PathBuf) -> Self {
        Self { events, path }
    }
}
fn assert_unpublished(path: &std::path::Path) -> varlit::Result<()> {
    let reader = matrix_spec().open_reader(path)?;
    assert_eq!(
        reader.matrix_cell_status::<MatrixCell>(MatrixKey::new(0, 0))?,
        MatrixCellStatus::NotCommitted
    );
    Ok(())
}

impl MatrixDurabilityBarrier for RecordingMatrixBarrier {
    fn sync_matrix_data(&mut self, file: &mut File) -> varlit::Result<()> {
        assert_unpublished(&self.path)?;
        file.sync_data()?;
        self.events.lock().expect("event mutex").push("data_sync");
        Ok(())
    }

    fn sync_matrix_commit(&mut self, file: &mut File) -> varlit::Result<()> {
        assert_unpublished(&self.path)?;
        file.sync_data()?;
        self.events.lock().expect("event mutex").push("commit_sync");
        Ok(())
    }
}

#[test]
fn matrix_random_order_write_read_commit_and_append_log_coexist() -> varlit::Result<()> {
    let path = temp_path("matrix_p0");
    cleanup(&path);
    let spec = matrix_spec();

    assert!(matches!(
        spec.create(&path),
        Err(Error::MatrixDimensionsRequired)
    ));

    {
        let dims = MatrixDimensions::from_pairs([("scan", 3), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        let key_a = MatrixKey::new(2, 1);
        let key_b = MatrixKey::new(0, 0);
        let key_zero = MatrixKey::new(1, 1);
        assert!(matches!(
            writer.commit_matrix_cell::<MatrixCell>(key_a),
            Err(Error::MatrixCellNotWritten)
        ));
        writer.write_matrix_cell(key_a, &MatrixCell { value: 21 })?;
        writer.write_matrix_cell(key_b, &MatrixCell { value: 1 })?;
        writer.write_matrix_cell(key_zero, &MatrixCell { value: 0 })?;
        writer.commit_matrix_cell::<MatrixCell>(key_a)?;
        writer.commit_matrix_cell::<MatrixCell>(key_b)?;
        writer.commit_matrix_cell::<MatrixCell>(key_zero)?;
        writer.write_matrix_cell(MatrixKey::new(1, 0), &MatrixCell { value: 10 })?;
        writer.set_matrix_single_committed("master_grid", true)?;
        writer.set_matrix_channel_committed("threshold", 1, true)?;
        writer.push_info(&LogPoint { value: 99 })?;
        writer.sync()?;
    }

    let file_len = metadata(&path)?.len();
    {
        let reader = spec.open_reader(&path)?;
        assert_eq!(
            reader.matrix_cell_status::<MatrixCell>(MatrixKey::new(2, 1))?,
            MatrixCellStatus::Committed
        );
        assert_eq!(
            val(|o| reader.read_matrix_cell::<MatrixCell>(MatrixKey::new(2, 1), o))?,
            MatrixCell { value: 21 }
        );
        assert_eq!(
            val(|o| reader.read_matrix_cell::<MatrixCell>(MatrixKey::new(1, 1), o))?,
            MatrixCell { value: 0 }
        );
        assert_eq!(
            reader.matrix_cell_status::<MatrixCell>(MatrixKey::new(1, 0))?,
            MatrixCellStatus::NotCommitted
        );
        assert!(matches!(
            val(|o| reader.read_matrix_cell::<MatrixCell>(MatrixKey::new(1, 0), o)),
            Err(Error::MatrixNotCommitted)
        ));
        assert!(reader.is_matrix_single_committed("master_grid")?);
        assert!(reader.is_matrix_channel_committed("threshold", 1)?);
        assert!(!reader.is_matrix_channel_committed("threshold", 0)?);
        assert_eq!(
            opt(|o| crate::pages::all_blocks!(reader, LogPoint)?.get(0, o))?,
            Some(LogPoint { value: 99 })
        );
    }

    {
        let mut writer = spec.open_writer(&path)?;
        writer.write_matrix_cell(MatrixKey::new(2, 1), &MatrixCell { value: 22 })?;
        writer.commit_matrix_cell::<MatrixCell>(MatrixKey::new(2, 1))?;
        assert!(matches!(
            writer.write_matrix_cell(MatrixKey::new(0, 1), &BadSizedCell { value: 7 }),
            Err(Error::MatrixSizeMismatch {
                expected: 4,
                actual: 8
            })
        ));
        writer.clear_matrix_cell::<MatrixCell>(MatrixKey::new(0, 0))?;
        writer.sync()?;
    }
    assert_eq!(metadata(&path)?.len(), file_len);

    {
        let mut writer = spec.open_writer(&path)?;
        writer.commit_matrix_cell::<MatrixCell>(MatrixKey::new(0, 0))?;
        writer.sync()?;
    }

    {
        let reader = spec.open_reader(&path)?;
        assert_eq!(
            val(|o| reader.read_matrix_cell::<MatrixCell>(MatrixKey::new(2, 1), o))?,
            MatrixCell { value: 22 }
        );
        assert_eq!(
            reader.matrix_cell_status::<MatrixCell>(MatrixKey::new(0, 0))?,
            MatrixCellStatus::Committed
        );
    }

    cleanup(&path);
    Ok(())
}

#[test]
fn matrix_write_cell_bounds_hostile_encode_at_the_slot_stride() -> varlit::Result<()> {
    let path = temp_path("matrix_chunked_oversized");
    cleanup(&path);
    let spec = matrix_spec();
    let dims = MatrixDimensions::from_pairs([("scan", 3), ("ch", 2)]);
    let mut writer = spec.create_writer_with_dims(&path, dims)?;

    // the encode is hard-bounded by the slot stride, so a hostile
    // encode that streams 1 MiB in 4 KiB chunks is cut off at its FIRST
    // over-stride write (actual = 4096) instead of being fully materialized
    // before the size check (which would report actual = 1_048_576). The
    // exact `actual` value is the behavioral pin that buffering stopped at
    // the bound; `Encoder::write_all` checks the budget before extending, so
    // nothing past the first over-limit chunk is ever buffered.
    assert!(matches!(
        writer.write_matrix_cell(MatrixKey::new(0, 0), &ChunkedOversizedCell),
        Err(Error::MatrixSizeMismatch {
            expected: 4,
            actual: 4096,
        })
    ));

    // The typed rejection leaves the writer usable and the slot untouched.
    writer.write_matrix_cell(MatrixKey::new(0, 0), &MatrixCell { value: 5 })?;
    writer.commit_matrix_cell::<MatrixCell>(MatrixKey::new(0, 0))?;
    writer.sync()?;
    drop(writer);

    let reader = spec.open_reader(&path)?;
    assert_eq!(
        val(|o| reader.read_matrix_cell::<MatrixCell>(MatrixKey::new(0, 0), o))?,
        MatrixCell { value: 5 }
    );
    drop(reader);
    cleanup(&path);
    Ok(())
}

#[test]
fn packed_bitmap_sets_reads_and_refuses_ordinals_past_its_length() -> varlit::Result<()> {
    let mut bitmap = varlit::PackedBitmap::new(20)?;
    assert_eq!(bitmap.bit_len(), 20);
    assert_eq!(bitmap.as_bytes(), &[0, 0, 0], "20 bits round up to 3 bytes");
    bitmap.set(0, true)?;
    bitmap.set(9, true)?;
    bitmap.set(19, true)?;
    assert!(bitmap.get(0)? && bitmap.get(9)? && bitmap.get(19)?);
    assert!(!bitmap.get(1)?);
    assert_eq!(bitmap.as_bytes(), &[0b0000_0001, 0b0000_0010, 0b0000_1000]);
    bitmap.set(9, false)?;
    assert!(!bitmap.get(9)?);
    assert_eq!(bitmap.as_bytes()[1], 0);

    // Ordinal 20 is inside the last byte but past the bit length: refused.
    assert!(matches!(
        bitmap.get(20),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
    assert!(matches!(
        bitmap.set(20, true),
        Err(Error::InvalidCanonicalEncoding(_))
    ));

    let empty = <varlit::PackedBitmap as varlit::VarlitEmpty>::empty();
    assert_eq!(empty.bit_len(), 0);
    assert!(empty.as_bytes().is_empty());
    assert!(empty.get(0).is_err());

    let copy = varlit::TryClone::try_clone(&bitmap)?;
    assert_eq!(copy, bitmap);
    Ok(())
}

#[test]
fn packed_bitmap_codec_roundtrips_and_rejects_a_length_mismatch() -> varlit::Result<()> {
    let mut bitmap = varlit::PackedBitmap::new(12)?;
    bitmap.set(3, true)?;
    bitmap.set(11, true)?;
    let bytes = varlit::encode_to_vec(&bitmap, Endian::Little)?;
    // The encoding is the bit length followed by the byte payload.
    let mut expected = varlit::encode_to_vec(&12u64, Endian::Little)?;
    expected.extend(varlit::encode_to_vec(
        &bitmap.as_bytes().to_vec(),
        Endian::Little,
    )?);
    assert_eq!(bytes, expected);
    let decoded: varlit::PackedBitmap = varlit::decode_from_slice(&bytes, Endian::Little)?;
    assert_eq!(decoded, bitmap);

    // A bit length of 20 needs 3 bytes; a 2-byte payload is malformed input.
    let mut mismatched = varlit::encode_to_vec(&20u64, Endian::Little)?;
    mismatched.extend(varlit::encode_to_vec(&vec![0u8; 2], Endian::Little)?);
    assert!(matches!(
        varlit::decode_from_slice::<varlit::PackedBitmap>(&mismatched, Endian::Little),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
    Ok(())
}

#[test]
fn matrix_dimensions_convert_look_up_and_clone() -> varlit::Result<()> {
    let dims: MatrixDimensions = [("scan", 3), ("ch", 2)].into();
    assert_eq!(dims, MatrixDimensions::from_pairs([("scan", 3), ("ch", 2)]));
    assert_eq!(dims.get("scan"), Some(3));
    assert_eq!(dims.get("ch"), Some(2));
    assert_eq!(dims.get("missing"), None);
    let names: Vec<(&str, u64)> = dims
        .values()
        .iter()
        .map(|value| (value.name.as_str(), value.value))
        .collect();
    assert_eq!(
        names,
        vec![("scan", 3), ("ch", 2)],
        "declaration order is kept"
    );
    assert_eq!(varlit::TryClone::try_clone(&dims)?, dims);
    Ok(())
}

#[test]
fn matrix_spec_rejects_duplicate_cell_categories() {
    static BLOCKS: &[BlockDescriptor] = &[
        BlockDescriptor::new(
            MatrixCell::ID,
            "MatrixCell",
            MatrixCell::VERSION,
            BlockKind::Matrix,
            &[],
        ),
        BlockDescriptor::new(
            OtherMatrixCell::ID,
            "OtherMatrixCell",
            OtherMatrixCell::VERSION,
            BlockKind::Matrix,
            &[],
        ),
    ];
    static DIMS: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("scan"),
        MatrixDimensionDescriptor::new("ch"),
    ];
    static COMMITS: &[MatrixCommitDescriptor] = &[MatrixCommitDescriptor::new(
        MatrixCell::CATEGORY,
        MatrixCommitKind::Cell,
    )];
    static MATRIX_BLOCKS: &[MatrixBlockDescriptor] = &[
        MatrixBlockDescriptor::new(
            MatrixCell::ID,
            MatrixCell::DIMENSIONS,
            MatrixCell::CATEGORY,
            MatrixCell::SLOT_STRIDE,
            [0, 0],
        ),
        MatrixBlockDescriptor::new(
            OtherMatrixCell::ID,
            OtherMatrixCell::DIMENSIONS,
            OtherMatrixCell::CATEGORY,
            OtherMatrixCell::SLOT_STRIDE,
            [0, 0],
        ),
    ];
    let spec = FormatSpec::new(
        b"DUPM",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        varlit::IntegrityPolicy::None,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[MatrixCell::IDENTITY, OtherMatrixCell::IDENTITY])
    .with_matrix_spec(DIMS, COMMITS, MATRIX_BLOCKS);
    assert!(matches!(
        spec.validate(),
        Err(Error::InvalidFormatSpec(
            "matrix cell commit category must be unique per block"
        ))
    ));
}

#[test]
fn format_first_matrix_dsl_generates_typed_api() -> varlit::Result<()> {
    let path = temp_path("matrix_dsl");
    cleanup(&path);

    {
        let mut writer = GeneratedMatrixFormat::create_writer_with_dims(
            &path,
            GeneratedMatrixFormatDims { scan: 2, ch: 2 },
        )?;
        let key = GeneratedCellKey { scan: 1, ch: 0 };
        assert_eq!(writer.thumbnail_aux_len()?, 16);
        writer.write_thumbnail_aux(2, &[5, 6, 7])?;
        assert_eq!(
            read_bytes(|o| writer.read_thumbnail_aux_into(0, 6, o))?,
            vec![0, 0, 5, 6, 7, 0]
        );
        writer.write_generated_cell(key, &GeneratedCell { value: 42 })?;
        assert_eq!(
            writer.generated_cell_status(GeneratedCellKey { scan: 0, ch: 0 })?,
            MatrixCellStatus::NotCommitted
        );
        writer.commit_generated_cell(key)?;
        writer.set_master_grid_committed(true)?;
        writer.set_threshold_committed(1, true)?;
        writer.sync()?;
    }

    {
        let reader = GeneratedMatrixFormat::open_reader(&path)?;
        let key = GeneratedCellKey { scan: 1, ch: 0 };
        assert_eq!(reader.thumbnail_aux_len()?, 16);
        assert_eq!(
            read_bytes(|o| reader.read_thumbnail_aux_into(2, 3, o))?,
            vec![5, 6, 7]
        );
        assert_eq!(
            reader.generated_cell_status(key)?,
            MatrixCellStatus::Committed
        );
        assert_eq!(
            val(|o| reader.generated_cell(key, o))?,
            GeneratedCell { value: 42 }
        );
        assert!(reader.is_master_grid_committed()?);
        assert!(reader.is_threshold_committed(1)?);
        assert!(!reader.is_threshold_committed(0)?);
    }

    cleanup(&path);
    Ok(())
}

#[test]
fn matrix_durable_barrier_observes_data_then_commit_sync_then_hook() -> varlit::Result<()> {
    let path = temp_path("matrix_durable_barrier");
    cleanup(&path);
    let spec = matrix_spec();
    let events = Arc::new(Mutex::new(Vec::new()));

    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        let mut barrier = RecordingMatrixBarrier::new(Arc::clone(&events), path.clone());
        let events_for_hook = Arc::clone(&events);
        writer.write_matrix_cell_durable_with_barrier(
            MatrixKey::new(0, 0),
            &MatrixCell { value: 11 },
            &mut barrier,
            move |event| {
                assert_eq!(event.block_id, MatrixCell::ID);
                assert_eq!(event.key, MatrixKey::new(0, 0));
                events_for_hook.lock().expect("event mutex").push("hook");
                Ok(())
            },
        )?;
    }

    assert_eq!(
        events.lock().expect("event mutex").as_slice(),
        &["data_sync", "commit_sync", "hook"]
    );

    {
        let reader = spec.open_reader(&path)?;
        assert_eq!(
            reader.matrix_cell_status::<MatrixCell>(MatrixKey::new(0, 0))?,
            MatrixCellStatus::Committed
        );
        assert_eq!(
            val(|o| reader.read_matrix_cell::<MatrixCell>(MatrixKey::new(0, 0), o))?,
            MatrixCell { value: 11 }
        );
    }

    cleanup(&path);
    Ok(())
}

/// Which of the two barrier phases the injected failure belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FailingBarrierPhase {
    Data,
    Commit,
}

/// A barrier that fails exactly one phase, and asserts the on-disk commit bit
/// it observes when it does, so the test cannot pass because the failure was
/// raised in the wrong place.
struct FailingMatrixBarrier {
    fail: FailingBarrierPhase,
    path: PathBuf,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl MatrixDurabilityBarrier for FailingMatrixBarrier {
    fn sync_matrix_data(&mut self, file: &mut File) -> varlit::Result<()> {
        // Pre-publication: the commit bit must still be clear here.
        assert_unpublished(&self.path)?;
        file.sync_data()?;
        self.events.lock().expect("event mutex").push("data_sync");
        if self.fail == FailingBarrierPhase::Data {
            return Err(Error::InvalidFormatSpec("injected data-sync failure"));
        }
        Ok(())
    }

    fn sync_matrix_commit(&mut self, file: &mut File) -> varlit::Result<()> {
        // Post-publication: the commit bit is already on disk at this point,
        // which is precisely why a failure here is a published outcome.
        assert_unpublished(&self.path)?;
        file.sync_data()?;
        self.events.lock().expect("event mutex").push("commit_sync");
        if self.fail == FailingBarrierPhase::Commit {
            return Err(Error::InvalidFormatSpec("injected commit-sync failure"));
        }
        Ok(())
    }
}

/// INVARIANT 3, round 11. Walking forward from the authoritative commit in
/// `write_matrix_cell_durable_with_barrier`, the commit sync is the step
/// *before* the hook that  typed. It used to return a bare `Err` although
/// the commit bit was already on disk and the cell was readable after a clean
/// exit, so "published, durability unproven" was indistinguishable from
/// "nothing happened" - the same complaint as , one step earlier.
///
/// The negative control in the same test is the data sync: it runs *before*
/// the commit, so its failure is genuinely pre-publication and must stay a
/// plain refusal with the cell left uncommitted. If the fix wrapped errors
/// indiscriminately, that half fails.
#[test]
fn barrier_failures_before_generation_publication_leave_readers_unchanged() -> varlit::Result<()> {
    let path = temp_path("matrix_durable_commit_sync_failure");
    cleanup(&path);
    let spec = matrix_spec();
    let events = Arc::new(Mutex::new(Vec::new()));
    // Ordinal 0, so the commit bit the barrier inspects is bit 0 of the first
    // commit-map byte.
    let key = MatrixKey::new(0, 0);

    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        let mut barrier = FailingMatrixBarrier {
            fail: FailingBarrierPhase::Commit,
            path: path.clone(),
            events: Arc::clone(&events),
        };
        let hook_ran = Arc::new(Mutex::new(false));
        let hook_flag = Arc::clone(&hook_ran);
        let failed = writer.write_matrix_cell_durable_with_barrier(
            key,
            &MatrixCell { value: 7 },
            &mut barrier,
            move |_event| {
                *hook_flag.lock().expect("hook mutex") = true;
                Ok(())
            },
        );
        assert!(matches!(
            failed,
            Err(Error::InvalidFormatSpec("injected commit-sync failure"))
        ));
        assert!(
            !*hook_ran.lock().expect("hook mutex"),
            "the hook must not run when the commit sync failed"
        );
        assert_eq!(
            events.lock().expect("event mutex").as_slice(),
            &["data_sync", "commit_sync"]
        );
        // The documented consequence of the typed variant: the handle is
        // poisoned, so recovery is to reopen and sync, not to keep writing.
        assert!(matches!(
            writer.write_matrix_cell(MatrixKey::new(1, 1), &MatrixCell { value: 1 }),
            Err(Error::WriterPoisoned(_))
        ));
    }

    assert_unpublished(&path)?;
    cleanup(&path);

    // NEGATIVE CONTROL: the same injection one phase earlier is pre-commit.
    let path = temp_path("matrix_durable_data_sync_failure");
    cleanup(&path);
    let events = Arc::new(Mutex::new(Vec::new()));
    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        let mut barrier = FailingMatrixBarrier {
            fail: FailingBarrierPhase::Data,
            path: path.clone(),
            events: Arc::clone(&events),
        };
        let failed = writer.write_matrix_cell_durable_with_barrier(
            key,
            &MatrixCell { value: 9 },
            &mut barrier,
            |_event| panic!("the hook must not run when the data sync failed"),
        );
        assert!(
            matches!(
                failed,
                Err(Error::InvalidFormatSpec("injected data-sync failure"))
            ),
            "a pre-publication failure must stay a plain refusal, got {failed:?}"
        );
        assert_eq!(
            events.lock().expect("event mutex").as_slice(),
            &["data_sync"]
        );
    }
    {
        let reader = spec.open_reader(&path)?;
        assert_ne!(
            reader.matrix_cell_status::<MatrixCell>(key)?,
            MatrixCellStatus::Committed,
            "a data-sync failure precedes the commit, so nothing may be published"
        );
    }

    cleanup(&path);
    Ok(())
}

#[test]
fn matrix_aux_region_is_preallocated_noncommit_storage() -> varlit::Result<()> {
    let path = temp_path("matrix_aux");
    cleanup(&path);
    let spec = matrix_aux_spec();

    let len_after_create;
    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        assert_eq!(writer.matrix_aux_len("thumbnail")?, 16);
        assert_eq!(
            read_bytes(|o| writer.read_matrix_aux_into("thumbnail", 0, 16, o))?,
            vec![0; 16]
        );
        len_after_create = metadata(&path)?.len();

        writer.write_matrix_aux("thumbnail", 4, &[1, 2, 3, 4])?;
        writer.sync()?;
        assert_eq!(metadata(&path)?.len(), len_after_create);
        assert_eq!(
            read_bytes(|o| writer.read_matrix_aux_into("thumbnail", 0, 8, o))?,
            vec![0, 0, 0, 0, 1, 2, 3, 4]
        );
        assert!(matches!(
            writer.write_matrix_aux("thumbnail", 15, &[9, 10]),
            Err(Error::MatrixAuxOutOfBounds { .. })
        ));

        writer.push(&LogPoint { value: 99 })?;
        writer.sync()?;
        assert!(metadata(&path)?.len() > len_after_create);
    }

    {
        let reader = spec.open_reader(&path)?;
        assert_eq!(reader.matrix_aux_len("thumbnail")?, 16);
        assert_eq!(
            read_bytes(|o| reader.read_matrix_aux_into("thumbnail", 4, 4, o))?,
            vec![1, 2, 3, 4]
        );
        assert!(matches!(
            read_bytes(|o| reader.read_matrix_aux_into("missing", 0, 1, o)),
            Err(Error::MatrixAuxMissing(name)) if name == "missing"
        ));
    }

    cleanup(&path);
    Ok(())
}

#[test]
fn matrix_recovery_clear_category_and_cell_actions_are_applied() -> varlit::Result<()> {
    let path = temp_path("matrix_recovery_actions");
    cleanup(&path);
    let spec = matrix_spec();

    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        for key in [MatrixKey::new(0, 0), MatrixKey::new(1, 1)] {
            writer.write_matrix_cell(key, &MatrixCell { value: 10 })?;
            writer.commit_matrix_cell::<MatrixCell>(key)?;
        }
        assert_eq!(writer.clear_matrix_category("analysis")?, 2);
        assert_eq!(
            writer.matrix_cell_status::<MatrixCell>(MatrixKey::new(0, 0))?,
            MatrixCellStatus::NotCommitted
        );

        let key = MatrixKey::new(0, 1);
        writer.write_matrix_cell(key, &MatrixCell { value: 20 })?;
        writer.commit_matrix_cell::<MatrixCell>(key)?;
        writer.apply_matrix_recovery_action(&varlit::MatrixRecoveryAction::ClearCell {
            category: "analysis".to_string(),
            key,
        })?;
        assert_eq!(
            writer.matrix_cell_status::<MatrixCell>(key)?,
            MatrixCellStatus::NotCommitted
        );
        writer.sync()?;
    }

    {
        let reader = spec.open_reader(&path)?;
        assert_eq!(
            reader.matrix_resume_signal("analysis")?,
            MatrixResumeSignal::Clean
        );
    }

    cleanup(&path);
    Ok(())
}

#[test]
fn matrix_byte_copy_migration_scaffold_copies_compatible_committed_slot() -> varlit::Result<()> {
    let source_path = temp_path("matrix_migration_source");
    let target_path = temp_path("matrix_migration_target");
    cleanup(&source_path);
    cleanup(&target_path);
    let source_spec = matrix_spec();
    let target_spec = other_matrix_spec();
    let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
    let key = MatrixKey::new(1, 0);

    {
        let mut writer = source_spec.create_writer_with_dims(&source_path, dims.clone())?;
        writer.write_matrix_cell(key, &MatrixCell { value: 123 })?;
        writer.commit_matrix_cell::<MatrixCell>(key)?;
        writer.sync()?;
    }

    {
        // Shared borrow: the read side of a byte copy no longer needs an
        // exclusive handle, so a copy may run beside other readers.
        let reader = source_spec.open_reader(&source_path)?;
        let mut writer = target_spec.create_writer_with_dims(&target_path, dims)?;
        writer.copy_matrix_cell_bytes_from::<MatrixCell, OtherMatrixCell>(&reader, key)?;
        writer.sync()?;
    }

    {
        let reader = target_spec.open_reader(&target_path)?;
        assert_eq!(
            val(|o| reader.read_matrix_cell::<OtherMatrixCell>(key, o))?,
            OtherMatrixCell { value: 123 }
        );
    }

    cleanup(&source_path);
    cleanup(&target_path);
    Ok(())
}

/// Every matrix read and resume query a `VarlitWriter` offers answers what the
/// file it wraps holds: rows and columns of committed cells, the single and
/// per-channel commit flags and the resume signal. A reader opened afterwards
/// agrees.
#[cfg(feature = "integrity")]
#[test]
fn writer_matrix_reads_and_resume_queries_forward_to_the_file() -> varlit::Result<()> {
    let path = temp_path("matrix_writer_forwarders");
    cleanup(&path);
    let spec = matrix_crc_spec();
    let dims = MatrixDimensions::from_pairs([("scan", 3), ("ch", 2)]);

    let mut writer = varlit::VarlitWriter::create_new_with_dims(spec, &path, dims.clone())?;
    // Every cell but (0, 0) is written and committed, so the category is
    // partially committed: five of six.
    for scan in 0..3u64 {
        for ch in 0..2u64 {
            if (scan, ch) == (0, 0) {
                continue;
            }
            let key = MatrixKey::new(scan, ch);
            let value = u32::try_from(scan * 10 + ch).expect("small");
            writer.write_matrix_cell(key, &MatrixCell { value })?;
            writer.commit_matrix_cell::<MatrixCell>(key)?;
        }
    }
    assert!(!writer.is_matrix_single_committed("master_grid")?);
    writer.set_matrix_single_committed("master_grid", true)?;
    writer.set_matrix_channel_committed("threshold", 1, true)?;
    assert!(writer.is_matrix_single_committed("master_grid")?);
    assert!(writer.is_matrix_channel_committed("threshold", 1)?);
    assert!(!writer.is_matrix_channel_committed("threshold", 0)?);

    let mut row = vec![MatrixCell { value: 0 }; 2];
    writer.read_matrix_row_into(2, &mut row)?;
    assert_eq!(
        row,
        vec![MatrixCell { value: 20 }, MatrixCell { value: 21 }]
    );
    let mut column = [0u8; 12];
    writer.read_matrix_column_bytes_into::<MatrixCell>(MatrixKey::new(0, 1), &mut column)?;
    let values: Vec<u32> = column
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect();
    assert_eq!(values, vec![1, 11, 21]);
    assert!(
        writer
            .read_matrix_column_bytes_into::<MatrixCell>(MatrixKey::new(0, 0), &mut column)
            .is_err(),
        "a column through an uncommitted cell is refused"
    );
    writer.sync()?;
    let generation = writer.matrix_generation();
    assert!(generation.is_some(), "a matrix file has a generation");

    // Five of six cells committed: a partial category.
    let partial = MatrixResumeSignal::Partial {
        committed: 5,
        total: 6,
    };
    assert_eq!(writer.matrix_resume_signal("analysis")?, partial);
    drop(writer);

    // create_new_with_dims never truncates an existing file.
    match varlit::VarlitWriter::create_new_with_dims(spec, &path, dims) {
        Err(Error::Io(error)) => assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists),
        other => panic!("expected AlreadyExists, got {other:?}"),
    }

    let reader = spec.open_reader(&path)?;
    assert_eq!(reader.matrix_generation(), generation);
    assert_eq!(reader.matrix_resume_signal("analysis")?, partial);
    assert_eq!(
        val(|o| reader.read_matrix_cell::<MatrixCell>(MatrixKey::new(1, 1), o))?,
        MatrixCell { value: 11 }
    );
    drop(reader);
    cleanup(&path);
    Ok(())
}

#[cfg(feature = "mmap")]
#[test]
fn matrix_mmap_payload_window_is_checked_and_snapshot_based() -> varlit::Result<()> {
    let path = temp_path("matrix_mmap_payload");
    cleanup(&path);
    let spec = matrix_spec();

    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        writer.write_matrix_cell(MatrixKey::new(0, 0), &MatrixCell { value: 77 })?;
        writer.commit_matrix_cell::<MatrixCell>(MatrixKey::new(0, 0))?;
        writer.write_matrix_cell(MatrixKey::new(1, 1), &MatrixCell { value: 88 })?;
        writer.sync()?;
    }

    {
        let reader = spec.open_reader(&path)?;
        // SAFETY: The fixture is not modified while the mapping is alive.
        let mmap = unsafe { reader.mmap_matrix()? };
        assert_eq!(
            mmap.cell_numeric::<MatrixCell, u32>(MatrixKey::new(0, 0))?,
            77
        );
        assert!(matches!(
            mmap.cell_numeric_at::<MatrixCell, u32>(MatrixKey::new(0, 0), 1),
            Err(Error::MatrixNumericOutOfBounds { .. })
        ));
        assert_eq!(
            mmap.cell_payload_window::<MatrixCell>(MatrixKey::new(0, 0))?,
            77u32.to_le_bytes()
        );
        assert!(matches!(
            mmap.cell_payload_window::<MatrixCell>(MatrixKey::new(1, 1)),
            Err(Error::MatrixNotCommitted)
        ));
    }

    cleanup(&path);
    Ok(())
}

#[cfg(feature = "mmap")]
#[test]
fn matrix_mmap_rejects_backing_file_truncated_after_open() -> varlit::Result<()> {
    let path = temp_path("matrix_mmap_truncated_snapshot");
    cleanup(&path);
    let spec = matrix_spec();

    let dims = MatrixDimensions::from_pairs([("scan", 1), ("ch", 1)]);
    let mut writer = spec.create_writer_with_dims(&path, dims)?;
    writer.push_info(&LogPoint { value: 99 })?;
    writer.sync()?;
    drop(writer);

    let reader = spec.open_reader(&path)?;
    let append_log_start = crate::pages::all_entries!(reader)[0].record_offset();
    OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(append_log_start)?;

    let mapped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Mutation is complete before this call and no mapping is returned.
        unsafe { reader.mmap_matrix() }
    }));
    assert!(mapped.is_ok(), "truncated matrix snapshot caused a panic");
    assert!(matches!(
        mapped.expect("checked above"),
        Err(Error::MmapPayloadOutOfBounds { .. })
    ));

    drop(reader);
    cleanup(&path);
    Ok(())
}

#[cfg(feature = "zero-copy")]
#[test]
fn matrix_zero_copy_raw_cell_views_committed_slot() -> varlit::Result<()> {
    let path = temp_path("matrix_zero_copy_raw");
    cleanup(&path);
    let spec = raw_matrix_spec();
    let key = MatrixKey::new(1, 0);

    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        writer.write_matrix_cell(
            key,
            &RawMatrixCell {
                bytes: 1234u32.to_le_bytes(),
            },
        )?;
        writer.commit_matrix_cell::<RawMatrixCell>(key)?;
        writer.sync()?;
    }

    {
        let reader = spec.open_reader(&path)?;
        // SAFETY: The fixture is not modified while the mapping is alive.
        let mmap = unsafe { reader.mmap_matrix()? };
        let raw = unsafe { mmap.raw_cell::<RawMatrixCell>(key) }?;
        assert_eq!(u32::from_le_bytes(raw.bytes), 1234);
    }

    cleanup(&path);
    Ok(())
}

/// `raw_cell_or_decode` views a cell where its byte order is the host's and
/// decodes it, converting, where it is not: the value is the same either way,
/// and the fallback says so.
#[cfg(feature = "zero-copy")]
#[test]
fn raw_cell_or_decode_views_or_falls_back_with_the_same_value() -> varlit::Result<()> {
    let path = temp_path("matrix_raw_or_decode");
    cleanup(&path);
    let spec = word_matrix_spec();
    let key = MatrixKey::new(1, 1);
    let value = 0x0102_0304u32;
    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        writer.write_matrix_cell(key, &NativeWordCell { value })?;
        writer.commit_matrix_cell::<NativeWordCell>(key)?;
        writer.write_matrix_cell(key, &ForeignWordCell { value })?;
        writer.commit_matrix_cell::<ForeignWordCell>(key)?;
        writer.write_matrix_cell(
            key,
            &ByteorderWordCell {
                value: value.into(),
            },
        )?;
        writer.commit_matrix_cell::<ByteorderWordCell>(key)?;
        writer.sync()?;
    }
    {
        let reader = spec.open_reader(&path)?;
        // SAFETY: The fixture is not modified while the mapping is alive.
        let mmap = unsafe { reader.mmap_matrix()? };
        // The file is little-endian: a native-order view opens on a
        // little-endian host and falls back on a big-endian one.
        // A view is also refused when the slot is not aligned for `u32`
        // (slots are packed with their checksums), so the fallback is taken
        // exactly when the raw view is refused, for either reason.
        let raw = unsafe { mmap.raw_cell::<NativeWordCell>(key) };
        let native = unsafe { mmap.raw_cell_or_decode::<NativeWordCell>(key) }?;
        assert_eq!(native.value, value);
        assert_eq!(native.is_fallback(), raw.is_err());
        match raw {
            Ok(view) => assert_eq!(view.value, value),
            Err(Error::ZeroCopyEndianMismatch { .. }) => {
                assert_ne!(Endian::NATIVE, Endian::Little);
            }
            Err(Error::ZeroCopyAlignmentMismatch { .. }) => {}
            Err(other) => panic!("unexpected refusal {other:?}"),
        }
        // Declared in the other order, the view is refused on every host and
        // the decoded value is still right.
        let foreign = unsafe { mmap.raw_cell_or_decode::<ForeignWordCell>(key) }?;
        assert_eq!(foreign.value, value);
        assert!(foreign.is_fallback());
        assert!(matches!(
            unsafe { mmap.raw_cell::<ForeignWordCell>(key) },
            Err(Error::ZeroCopyEndianMismatch { .. } | Error::ZeroCopyAlignmentMismatch { .. })
        ));
        // Alignment 1 and a stated order: viewed in place on every host, at a
        // slot position a `u32` could not be viewed at.
        let viewed = unsafe { mmap.raw_cell::<ByteorderWordCell>(key) }?;
        assert_eq!(viewed.value.get(), value);
        let view = unsafe { mmap.raw_cell_or_decode::<ByteorderWordCell>(key) }?;
        assert!(!view.is_fallback());
        assert_eq!(view.value.get(), value);
        let mut decoded = <ByteorderWordCell as varlit::VarlitEmpty>::empty();
        reader.read_matrix_cell(key, &mut decoded)?;
        assert_eq!(decoded.value.get(), value);
        // A cell that was never committed is refused, not decoded.
        assert!(matches!(
            unsafe { mmap.raw_cell_or_decode::<NativeWordCell>(MatrixKey::new(0, 0)) },
            Err(Error::MatrixNotCommitted)
        ));
    }
    cleanup(&path);
    Ok(())
}

struct TempPath {
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for TempPath {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl AsRef<std::path::Path> for TempPath {
    fn as_ref(&self) -> &std::path::Path {
        &self.path
    }
}

fn temp_path(name: &str) -> TempPath {
    let dir = tempfile::tempdir().expect("create per-test temp directory");
    let path = dir.path().join(format!(
        "varlit_{name}_{}_{}.vrv",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    TempPath { path, _dir: dir }
}

fn cleanup(path: &PathBuf) {
    match remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("failed to remove {}: {error}", path.display()),
    }
    let lock = path.with_extension("vrv.lock");
    match remove_file(&lock) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("failed to remove {}: {error}", lock.display()),
    }
}

/// Keep the documented preflight reservation and fallback publication facts
/// aligned across the durability guide, API reference and public rustdoc.
#[test]
fn the_allocator_failure_narrowing_is_published_with_the_outcome_family() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crates/varlit has a workspace root two levels up");

    let durability = std::fs::read_to_string(root.join("docs/durability-model.md"))
        .expect("docs/durability-model.md is readable");
    assert!(
        durability.contains("## Allocator Failure And Published Outcomes"),
        "the crate-wide allocator-failure policy must be published where the \
         published-outcome family is defined"
    );
    for needle in [
        "try_box",
        "AllocationFailureContext",
        "scalar placeholder",
        "post-commit allocation",
        "BTreeMap",
    ] {
        assert!(
            durability.contains(needle),
            "docs/durability-model.md no longer states {needle:?}: the policy \
             must describe preflight reservation, retained outcomes and the deferred allocation scope"
        );
    }

    let api = std::fs::read_to_string(root.join("docs/api-reference.md"))
        .expect("docs/api-reference.md is readable");
    assert!(
        api.contains("Allocator Failure And Published Outcomes"),
        "docs/api-reference.md states the two-variant family, so it must route \
         to the policy that scopes it"
    );

    // With the files `file.rs` includes, where `VarlitWriter` lives.
    let file_rs = source_tree::expanded_source(&root.join("crates/varlit-core/src/file.rs"));
    assert!(
        file_rs.contains("Allocator Failure And Published Outcomes"),
        "the rustdoc on write_matrix_cell_durable is the copy a user reads from \
         `cargo doc`; it must carry the same scope as the documents"
    );
}

// Test-local adapters over the caller-owned-output read API: the assertions
// around each call keep their old `Option` / value shape.
/// Decodes into a fresh caller-owned value; `None` when the read reports absence.
fn opt<T: varlit::VarlitEmpty>(
    read: impl FnOnce(&mut T) -> varlit::Result<bool>,
) -> varlit::Result<Option<T>> {
    let mut out = T::empty();
    Ok(read(&mut out)?.then_some(out))
}

/// Decodes into a fresh caller-owned value.
fn val<T: varlit::VarlitEmpty>(
    read: impl FnOnce(&mut T) -> varlit::Result<()>,
) -> varlit::Result<T> {
    let mut out = T::empty();
    read(&mut out)?;
    Ok(out)
}

varlit_format! {
    pub format TiledMatrixFormat {
        magic: b"TMTX";
        version: 1;
        endian: little;
        schema_hash: computed;
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [tiled, plain];
        };
        blocks {
            matrix TiledCell(id = 310, dims = [scan, ch], category = tiled, tile = [2, 8]) {
                value: u32,
            }
            matrix PlainCell(id = 311, dims = [scan, ch], category = plain) {
                value: u64,
            }
        }
    }
}

/// `tile = [rows, cols]` reaches the block and its descriptor as written; a
/// block that declares none gets the default for its stride, and the shape is
/// part of the schema hash.
#[test]
fn a_declared_tile_reaches_the_block_and_the_spec() {
    use varlit::VarlitMatrixBlock;
    assert_eq!(TiledCell::TILE, [2, 8]);
    assert_eq!(PlainCell::TILE, varlit::__private::matrix_default_tile(8));
    let spec = TiledMatrixFormat::spec();
    let tile_of = |id| {
        spec.matrix_blocks()
            .iter()
            .find(|block| block.block_id == id)
            .unwrap()
            .effective_tile()
    };
    assert_eq!(tile_of(310), [2, 8]);
    assert_eq!(tile_of(311), PlainCell::TILE);
    spec.validate().unwrap();
}

/// Runs a read that fills a caller's buffer and returns the buffer.
fn read_bytes(fill: impl FnOnce(&mut Vec<u8>) -> varlit::Result<()>) -> varlit::Result<Vec<u8>> {
    let mut out = Vec::new();
    fill(&mut out)?;
    Ok(out)
}

#[test]
fn matrix_payload_and_aux_reads_fill_the_callers_buffer() -> varlit::Result<()> {
    let path = temp_path("matrix_into");
    cleanup(&path);
    let spec = matrix_aux_spec();
    let key = MatrixKey::new(1, 0);
    let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
    let mut writer = spec.create_writer_with_dims(&path, dims)?;
    writer
        .file_mut()
        .write_matrix_cell_payload::<MatrixCell>(key, &[1, 2, 3, 4])?;
    writer.commit_matrix_cell::<MatrixCell>(key)?;
    writer.write_matrix_aux("thumbnail", 2, &[7, 8, 9])?;
    writer.sync()?;

    // A dirty buffer, longer than the result, ends exactly the result.
    let mut out = vec![0xee; 64];
    writer.matrix_cell_payload_into::<MatrixCell>(key, &mut out)?;
    assert_eq!(out, [1, 2, 3, 4]);
    out.resize(64, 0xee);
    writer.read_matrix_aux_into("thumbnail", 1, 5, &mut out)?;
    assert_eq!(out, [0, 7, 8, 9, 0]);
    out.resize(64, 0xee);
    writer
        .file()
        .matrix_cell_payload_into::<MatrixCell>(key, &mut out)?;
    assert_eq!(out, [1, 2, 3, 4]);
    out.resize(64, 0xee);
    writer
        .file()
        .read_matrix_aux_into("thumbnail", 1, 5, &mut out)?;
    assert_eq!(out, [0, 7, 8, 9, 0]);
    drop(writer);

    let reader = spec.open_reader(&path)?;
    out.resize(64, 0xee);
    reader.matrix_cell_payload_into::<MatrixCell>(key, &mut out)?;
    assert_eq!(out, [1, 2, 3, 4]);
    // The same bytes the typed read decodes.
    let mut cell = MatrixCell { value: 0 };
    reader.read_matrix_cell::<MatrixCell>(key, &mut cell)?;
    assert_eq!(cell.value, u32::from_le_bytes([1, 2, 3, 4]));
    out.resize(64, 0xee);
    reader.read_matrix_aux_into("thumbnail", 1, 5, &mut out)?;
    assert_eq!(out, [0, 7, 8, 9, 0]);
    assert!(matches!(
        reader.matrix_cell_payload_into::<MatrixCell>(MatrixKey::new(0, 1), &mut out),
        Err(Error::MatrixNotCommitted)
    ));
    assert!(matches!(
        reader.read_matrix_aux_into("thumbnail", 12, 8, &mut out),
        Err(Error::MatrixAuxOutOfBounds { .. })
    ));
    drop(reader);

    // The materialized-bytes limit applies as it did to the owned reads.
    let limited = spec.with_read_limits(ReadLimits::STANDARD.with_max_materialized_bytes(3));
    let reader = limited.open_reader(&path)?;
    assert!(matches!(
        reader.matrix_cell_payload_into::<MatrixCell>(key, &mut out),
        Err(Error::LimitExceeded { .. })
    ));
    assert!(matches!(
        reader.read_matrix_aux_into("thumbnail", 0, 4, &mut out),
        Err(Error::LimitExceeded { .. })
    ));
    reader.read_matrix_aux_into("thumbnail", 2, 3, &mut out)?;
    assert_eq!(out, [7, 8, 9]);
    drop(reader);
    cleanup(&path);
    Ok(())
}

/// A matrix spec like [`matrix_spec`] with the given commits and aux
/// regions.
fn flag_grid_spec(
    commits: &'static [MatrixCommitDescriptor],
    aux: &'static [MatrixAuxDescriptor],
) -> FormatSpec {
    static BLOCKS: &[BlockDescriptor] = &[BlockDescriptor::new(
        MatrixCell::ID,
        "MatrixCell",
        MatrixCell::VERSION,
        BlockKind::Matrix,
        &[],
    )];
    static DIMS: &[MatrixDimensionDescriptor] = &[
        MatrixDimensionDescriptor::new("scan"),
        MatrixDimensionDescriptor::new("ch"),
    ];
    static MATRIX_BLOCKS: &[MatrixBlockDescriptor] = &[MatrixBlockDescriptor::new(
        MatrixCell::ID,
        MatrixCell::DIMENSIONS,
        MatrixCell::CATEGORY,
        MatrixCell::SLOT_STRIDE,
        [0, 0],
    )];
    FormatSpec::new(
        b"MFG",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        varlit::IntegrityPolicy::None,
        varlit::RecoveryPolicy::Strict,
        varlit::ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[MatrixCell::IDENTITY])
    .with_matrix_spec(DIMS, commits, MATRIX_BLOCKS)
    .with_matrix_aux(aux)
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

// Issue #194: a per-channel bit set before a single flag must survive the
// single, the next page write, and a close (which checkpoints the ring).
#[test]
fn matrix_channel_flag_set_before_a_single_survives_it_and_a_checkpoint() -> varlit::Result<()> {
    let path = temp_path("matrix_flag_grid_generated");
    cleanup(&path);
    {
        let mut writer = GeneratedMatrixFormat::create_writer_with_dims(
            &path,
            GeneratedMatrixFormatDims { scan: 2, ch: 2 },
        )?;
        writer.write_thumbnail_aux(0, &[9, 9])?;
        writer.set_threshold_committed(1, true)?;
        writer.set_master_grid_committed(true)?;
        assert!(writer.is_threshold_committed(1)?);
        assert!(writer.is_master_grid_committed()?);
        writer.set_threshold_committed(0, true)?;
        writer.sync()?;
        {
            let reader = GeneratedMatrixFormat::open_reader(&path)?;
            assert!(reader.is_threshold_committed(0)?);
            assert!(reader.is_threshold_committed(1)?);
            assert!(reader.is_master_grid_committed()?);
        }
        drop(writer);
    }
    {
        let reader = GeneratedMatrixFormat::open_reader(&path)?;
        assert!(reader.is_threshold_committed(0)?);
        assert!(reader.is_threshold_committed(1)?);
        assert!(reader.is_master_grid_committed()?);
        assert_eq!(
            read_bytes(|o| reader.read_thumbnail_aux_into(0, 2, o))?,
            vec![9, 9]
        );
    }
    cleanup(&path);
    Ok(())
}

// Issue #194 with several singles: no page of per-channel bits or aux
// bytes may share a staged range with any of them.
#[test]
fn matrix_flag_pages_stay_apart_from_several_singles() -> varlit::Result<()> {
    static COMMITS: &[MatrixCommitDescriptor] = &[
        MatrixCommitDescriptor::new("analysis", MatrixCommitKind::Cell),
        MatrixCommitDescriptor::new("first", MatrixCommitKind::Single),
        MatrixCommitDescriptor::new("second", MatrixCommitKind::Single),
        MatrixCommitDescriptor::new("third", MatrixCommitKind::Single),
        MatrixCommitDescriptor::new("threshold", MatrixCommitKind::PerChannel),
    ];
    static AUX: &[MatrixAuxDescriptor] = &[MatrixAuxDescriptor::new("thumbnail", 16)];
    let spec = flag_grid_spec(COMMITS, AUX);
    let path = temp_path("matrix_flag_grid_singles");
    cleanup(&path);
    let singles = ["first", "second", "third"];
    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 20)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        writer.set_matrix_channel_committed("threshold", 1, true)?;
        writer.set_matrix_channel_committed("threshold", 13, true)?;
        writer.write_matrix_aux("thumbnail", 0, &[9, 9])?;
        for single in singles {
            writer.set_matrix_single_committed(single, true)?;
            assert!(writer.is_matrix_channel_committed("threshold", 1)?);
            assert!(writer.is_matrix_channel_committed("threshold", 13)?);
            assert_eq!(
                read_bytes(|o| writer.read_matrix_aux_into("thumbnail", 0, 2, o))?,
                vec![9, 9]
            );
        }
        writer.set_matrix_channel_committed("threshold", 0, true)?;
        writer.write_matrix_aux("thumbnail", 4, &[7])?;
        writer.sync()?;
        writer.close()?;
    }
    {
        let reader = spec.open_reader(&path)?;
        for channel in 0..20 {
            assert_eq!(
                reader.is_matrix_channel_committed("threshold", channel)?,
                matches!(channel, 0 | 1 | 13),
                "channel {channel}"
            );
        }
        for single in singles {
            assert!(reader.is_matrix_single_committed(single)?, "{single}");
        }
        assert_eq!(
            read_bytes(|o| reader.read_matrix_aux_into("thumbnail", 0, 6, o))?,
            vec![9, 9, 0, 0, 7, 0]
        );
    }
    cleanup(&path);
    Ok(())
}

// Issue #194 with aux right after the singles and no per-channel commit.
#[test]
fn matrix_aux_written_before_singles_survives_them_and_a_checkpoint() -> varlit::Result<()> {
    static COMMITS: &[MatrixCommitDescriptor] = &[
        MatrixCommitDescriptor::new("analysis", MatrixCommitKind::Cell),
        MatrixCommitDescriptor::new("first", MatrixCommitKind::Single),
        MatrixCommitDescriptor::new("second", MatrixCommitKind::Single),
    ];
    static AUX: &[MatrixAuxDescriptor] = &[MatrixAuxDescriptor::new("thumbnail", 16)];
    let spec = flag_grid_spec(COMMITS, AUX);
    let path = temp_path("matrix_flag_grid_aux");
    cleanup(&path);
    {
        let dims = MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]);
        let mut writer = spec.create_writer_with_dims(&path, dims)?;
        writer.write_matrix_aux("thumbnail", 0, &[1, 2, 3])?;
        writer.set_matrix_single_committed("first", true)?;
        writer.set_matrix_single_committed("second", true)?;
        assert_eq!(
            read_bytes(|o| writer.read_matrix_aux_into("thumbnail", 0, 3, o))?,
            vec![1, 2, 3]
        );
        writer.write_matrix_aux("thumbnail", 8, &[4])?;
        writer.sync()?;
        writer.close()?;
    }
    {
        let reader = spec.open_reader(&path)?;
        assert!(reader.is_matrix_single_committed("first")?);
        assert!(reader.is_matrix_single_committed("second")?);
        assert_eq!(
            read_bytes(|o| reader.read_matrix_aux_into("thumbnail", 0, 9, o))?,
            vec![1, 2, 3, 0, 0, 0, 0, 0, 4]
        );
    }
    cleanup(&path);
    Ok(())
}

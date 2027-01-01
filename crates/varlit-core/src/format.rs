use std::path::Path;

use crate::{
    Error, MatrixDimensions, Result, VarlitFile, VarlitReader, VarlitWriter, WireType,
    WriterLockBreakPolicy, WriterLockInfo,
};

const RESERVED_BLOCK_ID_START: u32 = 0xFFFF_FF00;

include!("format/read_policy.rs");
include!("format/read_limits.rs");

/// Byte order of the multi-byte values a format stores. The file header records it as
/// one byte ([`Self::to_byte`]), and an open refuses a file whose order differs from
/// the format's ([`Error::EndianMismatch`](crate::Error::EndianMismatch)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Endian {
    Little,
    Big,
}

impl Endian {
    /// The byte order of the machine the code is compiled for.
    ///
    /// A raw zero-copy type whose fields are plain integers or floats holds
    /// them in this order, so it declares `RAW_ENDIAN = Endian::NATIVE`: its
    /// views then open on a host whose order is the file's and are refused
    /// with [`Error::ZeroCopyEndianMismatch`](crate::Error::ZeroCopyEndianMismatch)
    /// on any other, instead of reading swapped values. A type built from
    /// explicit-endian fields (for example `zerocopy::byteorder::U32<LE>`)
    /// holds the same bytes on every host and declares that order instead.
    pub const NATIVE: Self = if cfg!(target_endian = "little") {
        Self::Little
    } else {
        Self::Big
    };

    /// Returns the byte that stores this byte order: 1 for little-endian, 2 for big-endian.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Little => 1,
            Self::Big => 2,
        }
    }

    /// Returns the byte order stored as `value`, or `None` when `value` is neither 1 nor 2.
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Little),
            2 => Some(Self::Big),
            _ => None,
        }
    }
}

/// The storage kind a block is registered with. `Fixed` blocks have a positional
/// payload whose encoded size stays stable, `Variable` blocks a payload that varies
/// by record, `Matrix` blocks are cells addressed by a matrix key, and `Internal`
/// blocks are records the library writes for itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// Not `#[non_exhaustive]`: generated code matches on it in the user's crate,
// and a new block kind is a format change the macros ship in lockstep with.
pub enum BlockKind {
    Fixed,
    Variable,
    Matrix,
    Internal,
}

include!("format/matrix_descriptors.rs");

include!("format/integrity.rs");

/// Which indexing structures a format writes and how an open uses them.
///
/// Built from the constants ([`Self::ScanOnOpen`], [`Self::KeyedOffsetChain`],
/// ...) or [`Self::new`] and the `with_*` setters, and read through the
/// getters of the same names. `#[non_exhaustive]`: the fields are private so
/// their layout can change without a breaking change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexPolicy {
    pub(crate) scan_on_open: bool,
    pub(crate) checkpoint_on_flush: bool,
    pub(crate) block_offset_chain: bool,
    pub(crate) keyed_offset_chain: bool,
    pub(crate) segment_on_flush: bool,
    pub(crate) open_digest_on_flush: bool,
    pub(crate) header_tails: bool,
}

include!("format/index_policy.rs");

include!("format/commit.rs");

include!("format/compression.rs");

/// One matrix dimension that grows past its declared extent, and the row count
/// each chunk covers.
///
/// A matrix's dimensions are otherwise fixed at create, which cannot model a
/// stream whose extent is unknown when the file is made. Declaring this makes
/// dimension 0 unbounded: rows past the declared extent land in new tiles,
/// added as they are written. The dimension's value at create must still equal
/// `rows_per_chunk`. A cell that never received a value keeps its clear commit
/// bit and reads as `MatrixNotCommitted`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GrowingMatrixDimension {
    /// The dimension that grows. Must be `dimensions[0]` of every matrix block.
    pub name: &'static str,
    /// The declared value of `name` at create. Rows no longer form chunks.
    pub rows_per_chunk: u64,
}

/// The static description of a file format: magic, version, byte order, schema hash,
/// policies and the registered blocks.
///
/// `Copy`. `varlit_format!` generates one; [`FormatSpec::builder`] and
/// [`FormatSpec::new`] build one by hand. The create and open entry points on this
/// type call [`FormatSpec::validate`] before they touch a file.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct FormatSpec {
    pub(crate) magic: &'static [u8],
    pub(crate) version: u16,
    pub(crate) endian: Endian,
    pub(crate) schema_hash: u64,
    pub(crate) extension: Option<&'static str>,
    pub(crate) index_policy: IndexPolicy,
    pub(crate) commit_policy: CommitPolicy,
    pub(crate) integrity_policy: IntegrityPolicy,
    pub(crate) liveness_policy: LivenessPolicy,
    pub(crate) header_slots: HeaderSlots,
    pub(crate) recovery_policy: RecoveryPolicy,
    pub(crate) manifest_policy: ManifestPolicy,
    pub(crate) compression_policy: CompressionPolicy,
    pub(crate) block_compression: &'static [BlockCompressionDescriptor],
    pub(crate) block_residency: &'static [BlockResidencyDescriptor],
    pub(crate) blocks: &'static [BlockDescriptor],
    pub(crate) matrix_dimensions: &'static [MatrixDimensionDescriptor],
    pub(crate) matrix_commits: &'static [MatrixCommitDescriptor],
    pub(crate) matrix_blocks: &'static [MatrixBlockDescriptor],
    pub(crate) matrix_aux: &'static [MatrixAuxDescriptor],
    pub(crate) growing_matrix: Option<GrowingMatrixDimension>,
    /// Bytes of the write-ahead ring a new file reserves, for matrix blocks,
    /// keyed storage, or both (they share one ring). `None` for the default
    /// of the kind: with matrix blocks, room for two rewrites of every cell
    /// the declared extents hold, from 256 KiB to 16 MiB and within the
    /// record payload limit (at least 2 MiB when the format also declares
    /// keyed storage); with keyed storage alone, 2 MiB. A reader may fall
    /// behind by as many publications as fit in it before its snapshot
    /// expires. Not part of the schema hash: the file records its ring.
    pub(crate) ring_bytes: Option<u64>,
    /// How large the write-ahead ring may grow, as a percent of the file:
    /// past its first record it takes segments up to this share of what the
    /// file holds, and puts publications in place once they fill half of
    /// it; [`FormatSpec::DEFAULT_RING_GROWTH_PERCENT`] unless declared.
    /// Not stored in the file: a writer applies its own.
    pub(crate) ring_growth_percent: u8,
    /// About how many ring bytes one automatic checkpoint puts in place;
    /// `None` for as many as the default rules take. Not stored in the file:
    /// a writer applies its own.
    pub(crate) checkpoint_bytes: Option<u64>,
    pub(crate) keyed_storage: Option<KeyedStorage>,
    /// Whether `keyed_storage` is there only to host the write-ahead ring of
    /// a log region in a format with neither matrix blocks nor declared keyed
    /// storage (a log-only format). Set when a create or an open resolves
    /// such a format to a region; such keyed storage holds no keyed block,
    /// is not folded into the schema hash, and
    /// [`FormatSpec::keyed_storage`] does not report it.
    pub(crate) ring_host: bool,
    /// Where log records go: see [`LogStorage`].
    pub(crate) log_storage: LogStorage,
    /// The hash chain over log records, when declared: see
    /// [`crate::HashChain`].
    pub(crate) hash_chain: Option<crate::HashChain>,
    pub(crate) block_identities: &'static [BlockIdentity],
    pub(crate) layout: LayoutSpec,
    pub(crate) read_limits: ReadLimits,
    /// Whether files this spec creates carry fixed-offset anchors. Not part of
    /// the schema: a file's own header says whether it is anchored, and that is
    /// how it is read and appended to. See [`crate::AnchorPolicy`].
    pub(crate) anchors: crate::AnchorPolicy,
    pub(crate) device_flush: crate::DeviceFlush,
    /// When a writer commits on its own; see [`TransactionLimit`]. Not part
    /// of the schema hash: it decides where markers go, not how a file reads.
    pub(crate) transaction_limit: TransactionLimit,
    /// How a variable block in a positional slot is written and read: see
    /// [`PositionalRule`]. Not part of the schema hash: a file's container
    /// marker records it, and a handle follows its file.
    pub(crate) positional_rule: PositionalRule,
}

include!("format/storage.rs");

/// Builds a [`FormatSpec`] setting by setting. Start with [`FormatSpec::builder`] and
/// finish with [`Self::build`], which validates the result.
#[derive(Clone, Copy, Debug)]
pub struct FormatSpecBuilder {
    magic: Option<&'static [u8]>,
    version: u16,
    endian: Endian,
    schema_hash: u64,
    extension: Option<&'static str>,
    index_policy: IndexPolicy,
    commit_policy: CommitPolicy,
    integrity_policy: IntegrityPolicy,
    liveness_policy: LivenessPolicy,
    header_slots: HeaderSlots,
    recovery_policy: RecoveryPolicy,
    manifest_policy: ManifestPolicy,
    compression_policy: CompressionPolicy,
    block_compression: &'static [BlockCompressionDescriptor],
    block_residency: &'static [BlockResidencyDescriptor],
    blocks: &'static [BlockDescriptor],
    matrix_dimensions: &'static [MatrixDimensionDescriptor],
    matrix_commits: &'static [MatrixCommitDescriptor],
    matrix_blocks: &'static [MatrixBlockDescriptor],
    matrix_aux: &'static [MatrixAuxDescriptor],
    growing_matrix: Option<GrowingMatrixDimension>,
    ring_bytes: Option<u64>,
    ring_growth_percent: u8,
    checkpoint_bytes: Option<u64>,
    keyed_storage: Option<KeyedStorage>,
    block_identities: &'static [BlockIdentity],
    layout: LayoutSpec,
    read_limits: ReadLimits,
    anchors: crate::AnchorPolicy,
    device_flush: crate::DeviceFlush,
    transaction_limit: TransactionLimit,
}

// The implementation is split by concern across these files, included here
// so they share this module (its privacy, and the paths the public API
// inventory records).
include!("format/spec_settings.rs");
include!("format/spec_getters.rs");
include!("format/spec_entrypoints.rs");
include!("format/spec_schema.rs");
include!("format/spec_validation.rs");
include!("format/spec_log_storage.rs");

include!("format/builder.rs");

impl Default for FormatSpecBuilder {
    fn default() -> Self {
        Self::new()
    }
}

include!("format/descriptors.rs");
include!("format/schema_hash.rs");
include!("format/test_mods.rs");

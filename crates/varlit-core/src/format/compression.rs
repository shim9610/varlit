#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompressionAlgorithm {
    Zstd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompressionLevel {
    Fast,
    Default,
    Best,
    Exact(i32),
}

impl CompressionLevel {
    pub const fn to_zstd_level(self) -> i32 {
        match self {
            Self::Fast => 1,
            Self::Default => 3,
            Self::Best => 19,
            Self::Exact(level) => level,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompressionHeaderMode {
    RecordExplicit,
    FileExplicit,
    FormatContract,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct VariableCompression {
    pub algorithm: CompressionAlgorithm,
    pub level: CompressionLevel,
    pub header_mode: CompressionHeaderMode,
    pub min_uncompressed_len: u64,
    pub only_if_smaller: bool,
    pub max_uncompressed_len: u64,
}

impl VariableCompression {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        algorithm: CompressionAlgorithm,
        level: CompressionLevel,
        header_mode: CompressionHeaderMode,
        min_uncompressed_len: u64,
        only_if_smaller: bool,
        max_uncompressed_len: u64,
    ) -> Self {
        Self {
            algorithm,
            level,
            header_mode,
            min_uncompressed_len,
            only_if_smaller,
            max_uncompressed_len,
        }
    }
}

impl VariableCompression {
    pub const DEFAULT_MAX_UNCOMPRESSED_LEN: u64 = 64 * 1024 * 1024;

    pub const fn zstd(header_mode: CompressionHeaderMode) -> Self {
        Self {
            algorithm: CompressionAlgorithm::Zstd,
            level: CompressionLevel::Default,
            header_mode,
            min_uncompressed_len: 0,
            only_if_smaller: true,
            max_uncompressed_len: Self::DEFAULT_MAX_UNCOMPRESSED_LEN,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompressionPolicy {
    None,
    VariableBlocks(VariableCompression),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BlockCompressionDescriptor {
    pub block_id: u32,
    pub compression: VariableCompression,
}

impl BlockCompressionDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(block_id: u32, compression: VariableCompression) -> Self {
        Self {
            block_id,
            compression,
        }
    }
}

/// Declares that a block's records are **not retained in the resident index**.
///
/// The resident index holds one 104-byte entry per record for the life of the
/// handle, which is what makes an open cost memory proportional to record count
/// rather than to bytes. A non-resident block breaks that for its own records:
/// they are written, sequenced, chained and recoverable exactly as before, and
/// they are simply not mirrored in memory.
///
/// **Not part of the computed schema hash.** Residency changes no byte of the
/// file — a file written with `resident = false` on a block is byte-identical
/// to one written without it — so hashing it would turn a memory optimisation
/// into a migration for files that did not change.
///
/// What a non-resident block gives up is everything that reads the resident
/// index: `blocks::<T>()` refuses rather than returning an empty collection,
/// the records are absent from `index_entries()`, and replacement cannot
/// resolve a target. Reach them through the block offset chain, which this
/// option requires for exactly that reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BlockResidencyDescriptor {
    pub block_id: u32,
    pub resident: bool,
}

impl BlockResidencyDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(block_id: u32, resident: bool) -> Self {
        Self { block_id, resident }
    }
}

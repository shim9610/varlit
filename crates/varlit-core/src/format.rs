use std::path::Path;

use crate::{
    Error, MatrixDimensions, Result, VarlitFile, VarlitReader, VarlitWriter, WireType,
    WriterLockBreakPolicy, WriterLockInfo,
};

const RESERVED_BLOCK_ID_START: u32 = 0xFFFF_FF00;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReadLimit {
    Missing,
    Finite(u64),
    TrustedUnbounded,
}

impl ReadLimit {
    pub const fn meet(self, other: Self) -> Self {
        match (self, other) {
            (Self::Finite(left), Self::Finite(right)) => {
                Self::Finite(if left < right { left } else { right })
            }
            (Self::Finite(value), _) | (_, Self::Finite(value)) => Self::Finite(value),
            (Self::Missing, _) | (_, Self::Missing) => Self::Missing,
            (Self::TrustedUnbounded, Self::TrustedUnbounded) => Self::TrustedUnbounded,
        }
    }

    pub fn require_finite(self, resource: &'static str) -> Result<u64> {
        match self {
            Self::Finite(value) => Ok(value),
            Self::Missing => Err(Error::MissingResourceLimit { resource }),
            Self::TrustedUnbounded => Err(Error::TrustedUnboundedRequiresExplicitApi { resource }),
        }
    }

    pub const fn trusted_ceiling(self) -> Option<u64> {
        match self {
            Self::Finite(value) => Some(value),
            Self::Missing | Self::TrustedUnbounded => None,
        }
    }

    const fn overlay(self, value: Self) -> Self {
        match value {
            Self::Missing => self,
            value => value,
        }
    }

    const fn tighten(self, value: Self) -> Self {
        match value {
            Self::Missing => self,
            value => self.meet(value),
        }
    }
}

/// When record integrity is verified.
///
/// Separate from [`IntegrityPolicy`], which says *whether* a checksum exists,
/// because the two answer different questions and conflating them is what made
/// open cost scale with the file. This is the same split `matrix.rs` made in
/// 0.5.0 between residency and verification, for the same defect and with the
/// same standing: **a choice about when damage is announced, not about whether
/// bytes are checked.**
///
/// Every typed read already re-verifies the record it returns —
/// `read_payload_snapshot` re-reads the header, compares all seven fields
/// against the index entry, checks the footer, and recomputes the payload CRC.
/// So verifying every record again while scanning at open is redundant for
/// everything a caller actually reads, and it is what makes open read the whole
/// file instead of its framing.
///
/// These scheduling descriptions assume the compatibility default for
/// [`ReadLimits::read_validation`]. An explicit [`ReadValidation`] override
/// independently chooses which optional checks run; with both off, `AtOpen`
/// does not force an otherwise unnecessary verification scan. Recovery and
/// explicit verification still use their strict contracts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IntegrityVerification {
    /// "Nobody declared a policy." Never overwrites a declaration, and resolves
    /// to [`Self::DEFAULT`] in [`ReadLimits::effective_integrity_verification`]
    /// and only there.
    Missing,
    /// Verify every record while scanning at open.
    ///
    /// The behaviour before this policy existed. Costs a full read of every
    /// payload in the file, and detects damage in records the caller never
    /// touches.
    AtOpen,
    /// Do not verify while scanning at open. Verify on the read that returns the
    /// record, which already happens, and on an explicit `verify_all`.
    ///
    /// **This is [`Self::DEFAULT`].** What it gives up is the *announcement*, not
    /// the check: damage in a record is reported when that record is read rather
    /// than when the file is opened, and damage in a record that is never read is
    /// never reported unless `verify_all` is called.
    ///
    /// One thing does not follow this policy, deliberately: a **recovery** scan
    /// verifies unconditionally, because a checksum mismatch is the evidence
    /// `RecoveryPolicy::TruncateTail` truncates on. Losing it there would turn a
    /// recoverable tail into a silently accepted one.
    OnDemand,
}

impl IntegrityVerification {
    /// The policy [`Self::Missing`] resolves to, and the one line that changes it.
    ///
    /// [`Self::OnDemand`], because the standing requirement is that open reads a
    /// header and work is bounded by what is used, and because the read path
    /// already performs the identical check on every record it returns. A caller
    /// that wants damage announced up front declares [`Self::AtOpen`] or calls
    /// `verify_all` — both are one line, and neither is silently lost.
    pub const DEFAULT: Self = Self::OnDemand;

    /// A runtime declaration replaces the format's; a runtime silence does not.
    const fn overlay(self, value: Self) -> Self {
        match value {
            Self::Missing => self,
            value => value,
        }
    }

    /// A declaration wins over the unset state, and only over that, so a
    /// runtime `ReadLimits` cannot silently drop a policy the format declared.
    const fn tighten(self, value: Self) -> Self {
        match self {
            Self::Missing => value,
            declared => declared,
        }
    }
}

/// The unset state is not a policy: [`IntegrityVerification::DEFAULT`] is what
/// resolves it, so it must itself be resolved.
const _: () = assert!(
    !matches!(
        IntegrityVerification::DEFAULT,
        IntegrityVerification::Missing
    ),
    "IntegrityVerification::DEFAULT must be a resolved policy"
);

/// Optional checks on returned data, independent of the checksums stored in
/// the file. Configure with [`ReadLimits::with_read_validation`].
///
/// Bounds, resource limits, decoder validity, finite traversal and committed
/// publication checks always apply. Trusting metadata may return incorrect but
/// well-formed data if the file violates that trust; skipped damage cannot be
/// promised an error. Protocol/publication checksums remain enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadValidation {
    /// Recompute stored record/cell checksums. Requires a CRC-bearing format.
    pub data_crc: bool,
    /// Additional record/index metadata consistency checks and eager matrix
    /// metadata reporting. Required parsing and publication guards remain.
    pub structure: bool,
}

impl ReadValidation {
    /// Builds the policy from its two checks. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(data_crc: bool, structure: bool) -> Self {
        Self {
            data_crc,
            structure,
        }
    }

    pub const FULL: Self = Self {
        data_crc: true,
        structure: true,
    };
    pub const CRC_ONLY: Self = Self {
        data_crc: true,
        structure: false,
    };
    pub const STRUCTURE_ONLY: Self = Self {
        data_crc: false,
        structure: true,
    };
    /// Trust captured framing; read payload without rereading its frame or CRC.
    /// Does not relax resource limits or authorize unsafe memory accesses.
    pub const TRUSTED: Self = Self {
        data_crc: false,
        structure: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadLimits {
    pub max_file_len: ReadLimit,
    pub max_records: ReadLimit,
    pub max_index_bytes: ReadLimit,
    pub max_scan_bytes: ReadLimit,
    pub max_record_payload_len: ReadLimit,
    pub max_logical_payload_len: ReadLimit,
    pub max_materialized_bytes: ReadLimit,
    pub max_segments: ReadLimit,
    pub max_matrix_dimension: ReadLimit,
    pub max_matrix_cells: ReadLimit,
    pub max_matrix_bitmap_bytes: ReadLimit,
    pub max_matrix_crc_bytes: ReadLimit,
    pub max_matrix_metadata_bytes: ReadLimit,
    pub max_matrix_slot_region_len: ReadLimit,
    pub max_mmap_len: ReadLimit,
    /// Ceiling on the file-header extension region a reader will accept, and
    /// on the region a format may reserve.
    ///
    /// The region's length field on disk is a `u32`, so an undeclared ceiling
    /// would let an untrusted header name a 4 GiB region and have open allocate
    /// it before a single block is parsed. It is a ceiling on one open's
    /// allocation, not a property of the file, which is why it lives here and
    /// not on `FormatSpec`: it changes no byte and is not hashed.
    ///
    /// Unset resolves to 64 KiB — see
    /// [`Self::effective_max_file_header_extension_len`]. Declare a larger one
    /// (`limits { header_extension: .. }`) when a `header_slots` region needs
    /// more room than that; both the reader's acceptance check and the
    /// `header_slots`/`header_tails` reservation checks read this value.
    pub max_file_header_extension_len: ReadLimit,
    /// Nominal per-block writer tail-cache budget. A full cache spills to a
    /// private temporary paged index before append, without sync/publication.
    /// The in-memory batch is capped at 2 MiB; one encoded key and fixed page
    /// scratch are minimum working storage even with a smaller cache budget.
    /// Allocator overhead and temporary serialization are additional.
    /// Explicit owned-map requests (`key_tail_offsets`) still enforce this
    /// limit on their result instead of spilling a `HashMap` behind the caller.
    pub max_keyed_tail_bytes: ReadLimit,
    /// Declared record-integrity verification policy; see
    /// [`IntegrityVerification`]. It lives on
    /// `ReadLimits` rather than on `FormatSpec`, because it is a property of
    /// one open and not of the file: it changes no byte, so it is neither
    /// hashed nor persisted.
    pub integrity_verification: IntegrityVerification,
    /// Optional read-side override. `None` preserves legacy checking according
    /// to the stored integrity policy. Does not alter file bytes or write CRCs.
    pub read_validation: Option<ReadValidation>,
    // Authorization state, not a secret payload. Keep the boolean name explicit.
    is_trusted_api: bool,
}

macro_rules! read_limit_setters {
    ($(($method:ident, $field:ident)),+ $(,)?) => {
        $(
            pub const fn $method(mut self, value: u64) -> Self {
                self.$field = ReadLimit::Finite(value);
                self
            }
        )+
    };
}

include!("format/read_limits.rs");

impl Default for ReadLimits {
    fn default() -> Self {
        Self::MISSING
    }
}

/// Runtime resource policy for readers and writers.
///
/// `ReadLimits` remains the canonical name for source compatibility.
pub type ResourceLimits = ReadLimits;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadLimitKey {
    /// The longest file a handle opens or writes, in bytes of the append log
    /// (anchors are not counted).
    ///
    /// It bounds no allocation: those are bounded by `Records`, `IndexBytes`,
    /// `ScanBytes`, `RecordPayloadLen` and `LogicalPayloadLen`. So, unlike
    /// them, it is not required to be declared, and it is never read through
    /// `ReadLimits::require`: an undeclared one is no limit. A declared one is
    /// enforced through `ReadLimits::check_file_len` at every open and follow
    /// and before every append, so a writer does not leave a file its own
    /// limits refuse.
    FileLen,
    Records,
    IndexBytes,
    ScanBytes,
    RecordPayloadLen,
    LogicalPayloadLen,
    MaterializedBytes,
    Segments,
    MatrixDimension,
    MatrixCells,
    MatrixBitmapBytes,
    MatrixCrcBytes,
    MatrixMetadataBytes,
    MatrixSlotRegionLen,
    KeyedTailBytes,
    #[cfg(feature = "mmap")]
    MmapLen,
}

impl ReadLimitKey {
    pub(crate) const fn resource(self) -> &'static str {
        match self {
            Self::FileLen => "file length",
            Self::Records => "record count",
            Self::IndexBytes => "index bytes",
            Self::ScanBytes => "scan bytes",
            Self::RecordPayloadLen => "record payload length",
            Self::LogicalPayloadLen => "logical payload length",
            Self::MaterializedBytes => "materialized bytes",
            Self::Segments => "segment count",
            Self::MatrixDimension => "matrix dimension",
            Self::MatrixCells => "matrix cells",
            Self::MatrixBitmapBytes => "matrix bitmap bytes",
            Self::MatrixCrcBytes => "matrix checksum bytes",
            Self::MatrixMetadataBytes => "matrix metadata bytes",
            Self::MatrixSlotRegionLen => "matrix slot region length",
            Self::KeyedTailBytes => "keyed tail bytes",
            #[cfg(feature = "mmap")]
            Self::MmapLen => "mmap length",
        }
    }

    const fn value(self, limits: ReadLimits) -> ReadLimit {
        match self {
            Self::FileLen => limits.max_file_len,
            Self::Records => limits.max_records,
            Self::IndexBytes => limits.max_index_bytes,
            Self::ScanBytes => limits.max_scan_bytes,
            Self::RecordPayloadLen => limits.max_record_payload_len,
            Self::LogicalPayloadLen => limits.max_logical_payload_len,
            Self::MaterializedBytes => limits.max_materialized_bytes,
            Self::Segments => limits.max_segments,
            Self::MatrixDimension => limits.max_matrix_dimension,
            Self::MatrixCells => limits.max_matrix_cells,
            Self::MatrixBitmapBytes => limits.max_matrix_bitmap_bytes,
            Self::MatrixCrcBytes => limits.max_matrix_crc_bytes,
            Self::MatrixMetadataBytes => limits.max_matrix_metadata_bytes,
            Self::MatrixSlotRegionLen => limits.max_matrix_slot_region_len,
            Self::KeyedTailBytes => limits.max_keyed_tail_bytes,
            #[cfg(feature = "mmap")]
            Self::MmapLen => limits.max_mmap_len,
        }
    }
}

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

    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Little => 1,
            Self::Big => 2,
        }
    }

    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Little),
            2 => Some(Self::Big),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// Not `#[non_exhaustive]`: generated code matches on it in the user's crate,
// and a new block kind is a format change the macros ship in lockstep with.
pub enum BlockKind {
    Fixed,
    Variable,
    Matrix,
    Internal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MatrixDimensionDescriptor {
    pub name: &'static str,
}

impl MatrixDimensionDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str) -> Self {
        Self { name }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixCommitKind {
    Cell,
    Single,
    PerChannel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MatrixCommitDescriptor {
    pub name: &'static str,
    pub kind: MatrixCommitKind,
}

impl MatrixCommitDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, kind: MatrixCommitKind) -> Self {
        Self { name, kind }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MatrixBlockDescriptor {
    pub block_id: u32,
    pub dimensions: [&'static str; 2],
    pub category: &'static str,
    pub slot_stride: u64,
    /// `[rows, cols]` of the tiles this block's cells are stored in: the unit
    /// a cell lives in, is allocated with, and is read back with. `[0, 0]`
    /// asks for the default shape of the slot stride: as many cells as fit
    /// 64 KiB, see [`Self::effective_tile`].
    pub tile: [u64; 2],
}

impl MatrixBlockDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        block_id: u32,
        dimensions: [&'static str; 2],
        category: &'static str,
        slot_stride: u64,
        tile: [u64; 2],
    ) -> Self {
        Self {
            block_id,
            dimensions,
            category,
            slot_stride,
            tile,
        }
    }
}

impl MatrixBlockDescriptor {
    /// The tile shape in effect: the declared one, or the default for the
    /// slot stride when none was declared.
    pub const fn effective_tile(&self) -> [u64; 2] {
        if self.tile[0] == 0 && self.tile[1] == 0 {
            matrix_default_tile(self.slot_stride)
        } else {
            self.tile
        }
    }
}

/// Bytes a tile of a matrix block aims for when its shape is not declared.
/// Reached through `varlit::__private`: not part of the stable API.
#[doc(hidden)]
pub const MATRIX_DEFAULT_TILE_BYTES: u64 = 64 * 1024;
/// The most cells one tile holds.
pub const MATRIX_MAX_TILE_CELLS: u64 = 1 << 20;
/// The most bytes one tile's record holds.
pub const MATRIX_MAX_TILE_BYTES: u64 = 64 << 20;

/// The tile shape a block of `slot_stride` gets when it declares none: as
/// many cells as fit [`MATRIX_DEFAULT_TILE_BYTES`] (a power of two, at least
/// one), arranged as close to square as powers of two allow, wider than tall.
///
/// Generated matrix blocks call it through `varlit::__private`; it is not part
/// of the stable API.
#[doc(hidden)]
pub const fn matrix_default_tile(slot_stride: u64) -> [u64; 2] {
    // Each slot carries its checksum.
    let per_cell = slot_stride.saturating_add(4);
    let fit = MATRIX_DEFAULT_TILE_BYTES / if per_cell == 0 { 1 } else { per_cell };
    let cells = if fit <= 1 {
        1
    } else {
        // The largest power of two not above `fit`.
        1u64 << (63 - fit.leading_zeros())
    };
    let log = cells.trailing_zeros();
    let cols = 1u64 << log.div_ceil(2);
    [cells / cols, cols]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MatrixAuxDescriptor {
    pub name: &'static str,
    pub byte_len: u64,
}

impl MatrixAuxDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, byte_len: u64) -> Self {
        Self { name, byte_len }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IntegrityPolicy {
    None,
    Crc32,
    Crc32WithHeader,
}

/// Whether a record can be marked dead after it was written.
///
/// Every other way a varlit record stops being the answer is either keyed — a
/// tombstone names a block id and a *key*, never an offset — or destructive,
/// where a `replace_*` publishes a whole new generation in which the record
/// simply is not there. A block with no key had no way to say "this record is
/// dead" at all, and that is what a defragmenting rewrite needs to be told.
///
/// # `FooterFlags`: the last word of the record footer, outside the checksum
///
/// The footer already ends with two fields that are written as zero and
/// validated as zero — a `crc32` placeholder that never held a checksum, and a
/// `reserved` word. This policy turns the trailing `reserved` word into a
/// mutable flag word, and takes it **out of the record checksum**, which is
/// what makes it writable after the fact:
///
/// - the record's own checksum stays valid when a flag is set, so nothing has
///   to re-read the payload to recompute a CRC;
/// - `IntegrityPolicy::Crc32WithHeader` is unaffected, because the mutable word
///   is in the footer and that policy covers the *header*;
/// - a reader holding a resident index does not disagree with the disk, because
///   the seven fields that establish a record's identity are all header fields.
///
/// The cost is that the word is unauthenticated: a flipped bit there is not
/// detected by anything. That is the honest trade for a field that must be
/// writable without rewriting the record, and it is why the flags are advisory
/// — a set flag says "the writer marked this dead", never "these bytes are
/// corrupt".
///
/// # What it costs to turn on
///
/// **No bytes.** The word is already in every footer this format writes; only
/// its meaning and its checksum coverage change. But turning it on changes the
/// schema hash, because excluding four bytes from the checksum changes the
/// checksum of every record — an existing file does not open under it.
///
/// Requires a record footer, for the obvious reason that there is nowhere to
/// put the word without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LivenessPolicy {
    /// The trailing footer word stays reserved, is written as zero, and is
    /// refused if it is not zero. Byte-identical to every file written before
    /// this policy existed.
    None,
    /// The trailing footer word carries mutable record flags and is excluded
    /// from the record checksum.
    FooterFlags,
}

/// What, if anything, checksums the editable header region.
///
/// The region is the one part of a varlit file that is *meant* to change without
/// the file becoming a new generation, which puts it outside every guarantee the
/// append log gets for free: a record is checksummed once and never rewritten,
/// so a torn write lands past the committed end and open truncates it. A header
/// write has no such luxury --- it overwrites the only copy, in place, at a
/// fixed offset. This is the knob that decides what that costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeaderSlotIntegrity {
    /// No checksum, no verification, editable for the life of the file.
    ///
    /// The region is excluded from every checksum the format computes, which is
    /// the point: a write is one `write_all` and nothing else in the file has to
    /// be recomputed. What you give up is detection --- a torn or rotted region
    /// reads back as whatever the bytes say, and the entry framing is the only
    /// thing that would notice.
    None,
    /// A checksum rewritten on every write and verified on every read.
    ///
    /// Costs one checksum over the region per write and per read; catches a
    /// torn write, which on a fixed-offset in-place rewrite is the failure that
    /// actually happens. The region stays editable for the life of the file.
    Rolling,
    /// A checksum written once, by an explicit seal, after which the region is
    /// frozen.
    ///
    /// Until the seal the region is editable and unverified; the seal computes
    /// the checksum and sets a flag, and from then on every write is refused and
    /// every read verifies. For the shape where a header is assembled during
    /// commissioning and must not move afterwards --- the seal is the moment the
    /// file stops being configurable, and it is recorded in the file rather than
    /// remembered by a caller.
    Sealed,
}

/// A fixed-size region of the file header that user blocks can be written into
/// after the file exists.
///
/// # Why the size is fixed and cannot be otherwise
///
/// Everything in a varlit file after the header is addressed by an absolute
/// offset --- `append_log_start`, every record offset, every chain link, the
/// matrix region. The header's *length* is therefore part of the file's
/// geometry, and a region that could grow would move every one of those. So the
/// capacity is declared once, reserved at create, and never changes; a write
/// that would not fit is refused rather than served by growing.
///
/// That is also why enabling this changes the schema hash: it moves
/// `append_log_start`, so a build that did not know about the region would
/// compute a different one and misread the file. Declaring it means existing
/// files of the old spec do not open, and there is no way to add the region to a
/// file in place --- write a new one.
///
/// # What it holds
///
/// Ordinary declared blocks, named by id in [`Self::blocks`], each stored at
/// most once. Writing the same block again replaces it. They are *header* blocks
/// rather than append-log records: they have no sequence, they are not part of
/// any chain, no commit marker covers them, and `blocks::<T>()` does not return
/// them.
///
/// # Cost
///
/// `capacity` bytes in every file of the format, whether written or not, plus 16
/// bytes of region header and 8 of block framing. One `write_all` per write, of
/// the whole region, at a fixed offset --- no record is appended and the file
/// does not grow. Reads are served from the header bytes open already holds, so
/// they cost no I/O at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeaderSlots {
    /// Bytes reserved for entries. Zero means the format declares no region and
    /// is byte-identical to one written before this existed.
    pub capacity: u32,
    /// What checksums the region. See [`HeaderSlotIntegrity`].
    pub integrity: HeaderSlotIntegrity,
    /// The block ids allowed in the region. A write of any other block is
    /// refused, so the declaration is what the file's header can ever contain.
    pub blocks: &'static [u32],
}

impl HeaderSlots {
    /// No region. The default, and byte-identical to a format written before
    /// this option existed.
    pub const NONE: Self = Self {
        capacity: 0,
        integrity: HeaderSlotIntegrity::None,
        blocks: &[],
    };

    /// Whether the format reserves a region at all.
    pub const fn is_declared(&self) -> bool {
        self.capacity > 0
    }

    /// Reserves `capacity` bytes for the given block ids.
    pub const fn new(
        capacity: u32,
        integrity: HeaderSlotIntegrity,
        blocks: &'static [u32],
    ) -> Self {
        Self {
            capacity,
            integrity,
            blocks,
        }
    }

    /// Whether `block_id` may be written into the region.
    pub fn permits(&self, block_id: u32) -> bool {
        let mut index = 0;
        while index < self.blocks.len() {
            if self.blocks[index] == block_id {
                return true;
            }
            index += 1;
        }
        false
    }
}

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

/// The most bytes a linked commit leaves between the durable end and a
/// published end that is not yet durable; see [`CommitPolicy::linked`]. A
/// writer open checks at most this many bytes past the published end.
pub const LINKED_COMMIT_BOUND: u64 = 4 << 20;

/// How many bytes one transaction may hold before the writer commits it on
/// its own: see [`FormatSpec::with_transaction_limit`].
///
/// A writer appends records before they are committed, so a crash leaves
/// the uncommitted ones in the file, and the next writer open cuts them
/// off. Cutting a file back costs the filesystem time in proportion to
/// what it frees, and some opens read the newest transaction again. A
/// limit bounds both. Past it the writer writes a commit marker before the
/// next record, as [`crate::VarlitFile::commit`] would, so the transaction
/// is committed in pieces; the commit that closes it reports how many
/// ([`CommitOutcome::Split`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TransactionLimit {
    /// Commit on its own once a transaction holds this many bytes.
    Bytes(u64),
    /// No limit: every transaction stays whole however large it grows, and
    /// a crash in one leaves all of it for the next open to cut.
    Unbounded,
}

impl TransactionLimit {
    /// The limit a format gets unless it declares one: as many bytes as a
    /// linked commit checks, so every link carries its CRC.
    pub const DEFAULT: Self = Self::Bytes(LINKED_COMMIT_BOUND);
    /// The smallest limit a format may declare.
    pub const MIN_BYTES: u64 = 4096;

    /// The limit in bytes, `None` when unbounded.
    pub const fn bytes(self) -> Option<u64> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            Self::Unbounded => None,
        }
    }
}

/// What a call that may commit did: [`crate::VarlitFile::commit`],
/// [`crate::VarlitFile::commit_durable`], [`crate::VarlitFile::flush`] and
/// [`crate::VarlitFile::sync`]. Failures are the call's `Err`, as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitOutcome {
    /// The transaction was committed whole by this call; `info` is its
    /// marker (or the newest one, when nothing was written since).
    Committed(crate::AppendInfo),
    /// The transaction passed the format's [`TransactionLimit`], so the
    /// writer committed `auto_commits` pieces of it on its own before this
    /// call committed the rest. A crash before this call would have kept
    /// those pieces.
    Split {
        last: crate::AppendInfo,
        auto_commits: u64,
    },
    /// Nothing was committed: the call made what was written durable or
    /// visible without a commit marker (a `sync` or `flush` under an explicit
    /// commit policy, or a policy without markers). Pieces the writer has
    /// committed on its own are reported by the next commit.
    NotCommitted,
}

impl CommitOutcome {
    /// The marker this call committed, if it committed.
    pub const fn info(&self) -> Option<crate::AppendInfo> {
        match self {
            Self::Committed(info) | Self::Split { last: info, .. } => Some(*info),
            Self::NotCommitted => None,
        }
    }

    /// Pieces the writer committed on its own before this call.
    pub const fn auto_commits(&self) -> u64 {
        match self {
            Self::Split { auto_commits, .. } => *auto_commits,
            Self::Committed(_) | Self::NotCommitted => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionMarkerMode {
    OnFlush,
    Explicit,
    /// [`Self::OnFlush`] with a single-barrier durable commit; see
    /// [`CommitPolicy::single_barrier`].
    OnFlushSingleBarrier,
    /// [`Self::Explicit`] with a single-barrier durable commit; see
    /// [`CommitPolicy::single_barrier`].
    ExplicitSingleBarrier,
    /// [`Self::OnFlush`] with linked commits; see [`CommitPolicy::linked`].
    OnFlushLinked,
    /// [`Self::Explicit`] with linked commits; see [`CommitPolicy::linked`].
    ExplicitLinked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitPolicy {
    None,
    RecordFooter,
    TransactionMarker(TransactionMarkerMode),
}

impl CommitPolicy {
    pub const fn requires_record_footer(self) -> bool {
        !matches!(self, Self::None) && !self.linked()
    }

    pub const fn marker_on_flush(self) -> bool {
        matches!(
            self,
            Self::TransactionMarker(
                TransactionMarkerMode::OnFlush
                    | TransactionMarkerMode::OnFlushSingleBarrier
                    | TransactionMarkerMode::OnFlushLinked
            )
        )
    }

    /// Whether `commit_durable` makes a transaction durable with one storage
    /// barrier instead of two.
    ///
    /// The ordered commit syncs the transaction's records, then writes the
    /// marker and syncs again, so a durable marker always follows durable
    /// records. A single-barrier commit writes records and marker and syncs
    /// once; storage may then persist the marker without some of the records
    /// before it. The marker therefore names the records it commits (where
    /// they start, how many, and a chain of their checksums), every open
    /// verifies the newest transaction against it before treating that marker
    /// as a commit point, and a transaction that fails is not committed. The
    /// mode requires `IntegrityPolicy::Crc32WithHeader`, so every byte of
    /// every record is under a checksum that open can check.
    pub const fn single_barrier(self) -> bool {
        matches!(
            self,
            Self::TransactionMarker(
                TransactionMarkerMode::OnFlushSingleBarrier
                    | TransactionMarkerMode::ExplicitSingleBarrier
            )
        )
    }

    /// Whether commits are linked: each marker carries the CRC of every byte
    /// since the previous marker, as a stream sync marker does, so records
    /// need no footer and an open checks a bounded window instead of the
    /// newest transaction.
    ///
    /// A durable commit takes one storage barrier, then publishes its end. A
    /// durable commit that leaves more than [`LINKED_COMMIT_BOUND`] bytes past
    /// the previous durable end takes a second barrier so that its published
    /// end is durable before it returns. A non-durable commit (`commit`,
    /// `flush`) writes its marker and publishes nothing: readers see it after
    /// the next durable commit. A writer open therefore checks at most
    /// [`LINKED_COMMIT_BOUND`] bytes past the published end, and a reader open
    /// checks nothing, whatever the size of the file or of any transaction.
    ///
    /// The mode requires anchors and refuses the options that would walk
    /// history or rewrite hashed bytes: segments, open digests, header tails,
    /// `mark_tail` recovery, matrix blocks, keyed storage and in-place
    /// replacement. See `docs/design/linked-commits.md`.
    pub const fn linked(self) -> bool {
        matches!(
            self,
            Self::TransactionMarker(
                TransactionMarkerMode::OnFlushLinked | TransactionMarkerMode::ExplicitLinked
            )
        )
    }

    pub const fn is_transaction_marker(self) -> bool {
        matches!(self, Self::TransactionMarker(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecoveryPolicy {
    Strict,
    TruncateTail,
    /// Keep a crashed writer's uncommitted tail, marked dead.
    ///
    /// `TruncateTail` answers a crash by deleting every record past the last
    /// commit marker. That is correct and it is cheap, and it is also the only
    /// operation in varlit that destroys data the caller might have wanted: the
    /// records framed, they are structurally complete, and the writer simply
    /// never got to say so.
    ///
    /// This keeps them. On a read-write open of a file whose liveness block
    /// says the previous writer never released, the tail is walked, every
    /// record in it is marked dead (`RECORD_MUTABLE_FLAG_DEAD`), and a commit marker
    /// is appended so the file ends at a commit point again.
    ///
    /// **The appended marker is not optional.** Without it the file ends past
    /// its last marker, and the *next* marker to be written would make
    /// `committed_prefix_len` treat the whole tail as committed — records the
    /// original writer never committed would become visible, retroactively.
    /// Committing them here, flagged dead, is the honest statement: they
    /// arrived, they were never committed, they are kept, and a defragmenting
    /// rewrite is free to drop them.
    ///
    /// Requires `liveness: footer_flags`, because the mark has nowhere to live
    /// without it.
    ///
    /// The cost is that the file keeps bytes `TruncateTail` would have
    /// reclaimed, until something defragments it.
    MarkTail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ManifestPolicy {
    None,
    Embedded,
}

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

/// How a file writes and reads a variable block (a value whose bytes carry
/// no end of their own) in a positional slot: an element of a sequence,
/// array or tuple, a map key or value, an `Option`'s value, or a field of a
/// fixed block (see `codec::encode_positional`).
///
/// Files of 0.13 and earlier wrote it without a length, which reads back
/// only where nothing follows it. A file created since writes it behind a
/// `u64` length when its format has a block that puts one there, and says
/// so with its container marker (`VARVF1/2/3` in place of `VARVE1/2/3`); a
/// format without such a block keeps the `VARVE` marker, and its files are
/// byte for byte what they were, since the two rules write its blocks alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PositionalRule {
    /// What a new file of the format gets: [`Self::Framed`] when a declared
    /// block identity puts a variable block in a positional slot,
    /// [`Self::Unframed`] otherwise.
    Declared,
    /// No length in front (`VARVE` marker): files of 0.13 and earlier, and
    /// files of formats with no block that puts one there.
    Unframed,
    /// A `u64` length in front (`VARVF` marker).
    Framed,
}

/// Where a format's log records go.
///
/// [`LogStorage::Region`] is part of the schema hash. A file whose log is a
/// region keeps its log records in one region shared by every log block,
/// published through the format's write-ahead ring: the matrix's, keyed
/// storage's in a format without matrix blocks, or, in a format with
/// neither (a log-only format), a minimal ring the region brings
/// ([`FormatSpec::MIN_RING_BYTES`] unless the format declares `ring_bytes`).
/// [`FormatSpec::validate`] refuses an explicit `Region` with the policies a
/// region does not hold (`docs/design/log-as-matrix.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LogStorage {
    /// The default. A new file gets a log region where the format can hold
    /// one ([`FormatSpec::log_region_by_default`]): log blocks, a computed
    /// schema hash and no policy a region refuses.
    /// Otherwise, and for a file written with the append log, records go to
    /// the append log. An existing file opens in the form it was written in,
    /// told by the schema hash it carries, so files written before this
    /// default keep opening. A handle's own spec ([`crate::VarlitFile::spec`])
    /// names the form it resolved to, never `Auto`.
    #[default]
    Auto,
    /// Records are appended to the log at the end of the file, in every
    /// new file of the format.
    Linear,
    /// Records go into one region of the file shared by every log block,
    /// in file order, and become visible when the write-ahead ring
    /// publishes the region's end. The format must pin its schema hash; a
    /// format without matrix blocks or keyed storage gets a minimal ring
    /// for the region.
    Region,
}

/// How a format stores its keyed blocks when it declares bounded keyed
/// storage: once per key, in a record heap inside the file, published
/// through the file's write-ahead ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct KeyedStorage {
    /// Free space allowed in the heap before the writer compacts, in
    /// thousandths of live bytes: 10 to 50 (1 to 5 %).
    pub(crate) free_space_permille: u16,
    /// Bytes one round of changes may allocate before the writer publishes
    /// it; `None` for the default (64 MiB). A `sync` that changes more is
    /// several publications, each atomic. 1 MiB to 1 TiB.
    pub(crate) change_budget: Option<u64>,
    /// Entries of the order a batch put or remove is sorted through: see
    /// [`Self::with_batch_order`]. Not stored in the file: a writer applies
    /// its own.
    pub(crate) batch_order: u32,
}

impl KeyedStorage {
    /// The default: 5 % free space and the default change budget. The ring
    /// is the format's ([`FormatSpec::with_ring_bytes`]).
    pub const IN_PLACE: Self = Self {
        free_space_permille: 50,
        change_budget: None,
        batch_order: Self::DEFAULT_BATCH_ORDER,
    };

    /// The entries of a batch's order by default: 16 384, which a writer
    /// reserves as 256 KiB when it opens.
    pub const DEFAULT_BATCH_ORDER: u32 = 16_384;

    /// The most entries a batch's order may hold: 1 048 576 (16 MiB).
    pub const MAX_BATCH_ORDER: u32 = 1 << 20;

    /// Allows `percent` (1 to 5) of free space before compaction.
    pub const fn with_free_space_percent(mut self, percent: u16) -> Self {
        self.free_space_permille = percent.saturating_mul(10);
        self
    }

    /// Lets one round of changes allocate `bytes` (1 MiB to 1 TiB).
    pub const fn with_change_budget(mut self, bytes: u64) -> Self {
        self.change_budget = Some(bytes);
        self
    }

    /// Sorts a batch put or remove ([`VarlitFile::put_keyed_many`],
    /// [`VarlitFile::remove_keyed_many`]) by key `entries` keys at a time
    /// (0 to [`Self::MAX_BATCH_ORDER`]; default
    /// [`Self::DEFAULT_BATCH_ORDER`]): keys stored near each other are then
    /// stored one after another, through the same pages, rather than in the
    /// order given. The writer reserves 16 bytes per entry when it opens and
    /// allocates nothing more for a batch; 0 stores a batch in the order
    /// given and reserves nothing. Not stored in the file.
    pub const fn with_batch_order(mut self, entries: u32) -> Self {
        self.batch_order = entries;
        self
    }

    /// Entries of the order a batch is sorted through, as
    /// [`Self::with_batch_order`] set it.
    pub const fn batch_order(self) -> u32 {
        self.batch_order
    }

    /// Free space allowed in the heap before the writer compacts, in percent
    /// of live bytes (1 to 5), as [`Self::with_free_space_percent`] and
    /// `free_space = N%` in `varlit_format!` set it.
    pub const fn free_space_percent(self) -> u16 {
        self.free_space_permille / 10
    }

    /// Bytes one round of changes may allocate before the writer publishes
    /// it: the value [`Self::with_change_budget`] set, or the default
    /// (64 MiB). A `sync` that changes more is several publications, each
    /// atomic.
    pub const fn change_budget(self) -> u64 {
        match self.change_budget {
            Some(bytes) => bytes,
            None => crate::keyed_heap::DEFAULT_BUDGET,
        }
    }

    pub(crate) const fn validate(self) -> Result<()> {
        if self.free_space_permille < 10 || self.free_space_permille > 50 {
            return Err(Error::InvalidFormatSpec(
                "keyed storage free space must be 1 to 5 %",
            ));
        }
        let budget = self.change_budget();
        if budget < crate::keyed_heap::MIN_BUDGET || budget > crate::keyed_heap::MAX_BUDGET {
            return Err(Error::InvalidFormatSpec(
                "keyed storage change budget must be 1 MiB to 1 TiB",
            ));
        }
        if self.batch_order > Self::MAX_BATCH_ORDER {
            return Err(Error::InvalidFormatSpec(
                "keyed storage batch order must be at most 1 048 576 entries",
            ));
        }
        Ok(())
    }
}

/// What a file's keyed storage holds (see
/// [`VarlitFile::keyed_storage_stats`](crate::VarlitFile::keyed_storage_stats)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyedStorageStats {
    /// The published generation the handle shows (a writer: its last).
    pub generation: u64,
    pub keys: u64,
    /// Bytes of the records stored: leaf entries and the items of records
    /// kept outside the leaves, headers and padding included.
    pub live_bytes: u64,
    /// Bytes of every keyed page: leaves, index pages, item pages, the
    /// freed item log and pooled pages.
    pub heap_bytes: u64,
    /// Bytes of pooled pages waiting for reuse.
    pub free_region_bytes: u64,
    /// Leaf pages, and interior pages: the key index, one boundary per
    /// leaf.
    pub leaf_pages: u64,
    pub index_pages: u64,
    /// Pages on the path from the root to a leaf in the tallest block
    /// type's tree (1: the root is a leaf); 0 when no key was ever stored.
    pub height: u64,
    /// Tree lookups this handle ran since it opened: a reader's point
    /// lookups; a writer's lookups and the descents its puts and deletes
    /// make.
    pub lookups: u64,
    /// Whole tree pages those lookups and changes visited since the handle
    /// opened, found in memory (a reader's page cache, a writer's page
    /// buffers) and read from the file. Pages visited per lookup is
    /// `(page_hits + page_loads) / lookups`.
    pub page_hits: u64,
    pub page_loads: u64,
}

/// Cumulative work counters of a handle's matrix and keyed storage engines,
/// since the handle opened (see
/// [`VarlitFile::storage_stats`](crate::VarlitFile::storage_stats)). Writer
/// counters are zero on a reader and reader counters zero on a writer; an
/// engine the handle has not opened yet counts nothing. Meant for
/// measurement, not for decisions: what each counts may change with the
/// implementation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StorageStats {
    /// Write-ahead ring of the writer: ordering barriers (`sync_data`
    /// class calls) paid, checkpoints run, frames written, positional
    /// writes that copied ring contents to their place, and segments the
    /// ring grew by. A writer's open counts a barrier of its own, for the
    /// ring space it clears.
    pub barriers: u64,
    pub checkpoints: u64,
    pub frames: u64,
    pub in_place_writes: u64,
    pub segments: u64,
    /// Keyed storage writer: leaf splits, full leaves that moved cells to a
    /// neighbour instead, merges of underfull pages, rounds published
    /// because the change budget was spent, and checkpoints the keyed
    /// storage ran itself.
    pub keyed_splits: u64,
    pub keyed_shifts: u64,
    pub keyed_merges: u64,
    pub keyed_rounds: u64,
    pub keyed_checkpoints: u64,
    /// Matrix reader: tiles located for cell reads.
    pub tile_reads: u64,
}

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

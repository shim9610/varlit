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
    /// Checked by nothing since the matrix sidecar API was removed in
    /// 0.13.0. Kept so existing `limits { sidecar: .. }` declarations still
    /// compile; setting it has no effect.
    pub max_sidecar_len: ReadLimit,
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
    /// **Deliberately never constructed outside tests.**
    ///
    /// A file-length ceiling bounded nothing: it refused a whole file for its
    /// size while every allocation the reader actually makes is bounded by
    /// `Records`, `IndexBytes`, `ScanBytes`, `RecordPayloadLen` and
    /// `LogicalPayloadLen` — each of which has a check that consults it. All
    /// twenty-two enforcement sites (twenty-one native, one layout) were
    /// removed, and neither `ensure_native_write_limits` nor
    /// `ensure_layout_open_limits` requires it to be declared any more.
    ///
    /// The variant and `ReadLimits::max_file_len` stay so that
    /// `limits { file_len: .. }` keeps parsing in every format already written.
    /// The value is inert. `no_file_length_ceiling_is_enforced` in
    /// `tests/enforcement_gates.rs` is what keeps it that way.
    #[allow(
        dead_code,
        reason = "kept so existing `file_len:` declarations parse; inert"
    )]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexPolicy {
    pub scan_on_open: bool,
    pub checkpoint_on_flush: bool,
    pub block_offset_chain: bool,
    pub keyed_offset_chain: bool,
    /// Whether a commit point appends an internal *segment* record.
    ///
    /// A segment is varlit's own lookup unit, not a unit the declaration names:
    /// one segment covers exactly the records a single commit point added, and
    /// its record's footer chains back to the previous segment through
    /// `prev_same_block_offset`. Open follows that chain backwards from the
    /// last record footer and never reads a data record.
    ///
    /// Deliberately absent from the layout DSL. Blocks are what a user
    /// declares; segment granularity is varlit's decision, so there is nothing
    /// here for a declaration to choose.
    ///
    /// **A recovery open does not take the chain**, and the cost difference is
    /// the whole file: `open_recover_writer` frames every record where
    /// `open_readonly` and `open_writer` frame one per commit point. Measured
    /// on a 20-per-flush file, 200 records then 800: 10 and 40 framed for the
    /// chained opens, 220 and 880 for the recovering one. That is deliberate --
    /// a recovery open exists to look at every record, and the chain names only
    /// the records a commit point closed, so walking it would skip exactly what
    /// recovery is there to find. See `segment_chain_open_is_allowed`, which
    /// also excludes `IntegrityVerification::AtOpen` for the same reason.
    ///
    /// **Combines with [`Self::open_digest_on_flush`]**, and the two are not
    /// alternatives: the chain builds an index and the digest avoids building
    /// one, so they serve different open entry points rather than competing to
    /// answer the same question. What they do interact over is the end of the
    /// file -- a digest is appended after the segment closing the same commit
    /// point, so the newest segment no longer ends at `file_len`, which the
    /// walk checks. `trailing_open_digest` finds the digest and ends the chain
    /// at it; without that the digest would silently switch the chain off, and
    /// silently is the word, because the result is a slower open rather than a
    /// failed one. Contrast [`Self::header_tails`], which *is* refused
    /// alongside the digest: two summary tables answering one question need a
    /// precedence rule, and no safe one exists.
    pub segment_on_flush: bool,
    /// Whether a commit point appends an internal *open digest* record.
    ///
    /// The three facts an open needs that are not in any one record: where the
    /// committed file ends, what the next append's sequence is, and where each
    /// block's newest record sits. Today they are the by-product of walking
    /// every record, which is the only reason an open that keeps no index still
    /// reads the whole file.
    ///
    /// A digest is those three facts written down. It is **constant size in the
    /// record count** — a header plus twelve bytes per distinct block id —
    /// where a segment writes an entry per record it covers. That is the whole
    /// difference between the two, and it is why this one can be on for a file
    /// that gets a billion records.
    ///
    /// It does not build an index and is not a substitute for one:
    /// [`VarlitFile::open_readonly_lazy`] is the open it serves, and the caller
    /// builds whatever index it needs with `record_map`. An open that wants the
    /// index still scans or walks the segment chain.
    ///
    /// **Combines with [`Self::segment_on_flush`]** for exactly that reason:
    /// the two serve different open entry points, so there is no choice to make
    /// between them and no precedence rule to define. `open_readonly_lazy`
    /// reads this digest, `open_readonly` walks the chain, and
    /// [`crate::LazyOpenSource`] reports which route a lazy open actually took.
    ///
    /// The one interaction is positional, and it is handled rather than
    /// forbidden. A digest is appended *after* the segment closing the same
    /// commit point, so with both on the newest segment no longer ends at
    /// `file_len` -- which is precisely what the chain walk verifies.
    /// `trailing_open_digest` frames the digest and ends the chain there, so
    /// the walk still succeeds and the digest still appears in the index it
    /// produces. Without it, declaring the digest would turn the chain off
    /// without any error, which surfaces as an open that got slower rather than
    /// one that failed.
    ///
    /// Refused alongside [`Self::header_tails`], which is the case that really
    /// is a conflict: both are summary tables answering one question, and their
    /// safety properties differ, so "whichever is newer" would sometimes prefer
    /// the weaker one.
    pub open_digest_on_flush: bool,
    /// Whether the file header carries a fixed region holding each block's
    /// newest record offset.
    ///
    /// The same three facts as [`Self::open_digest_on_flush`], written to a
    /// place that cannot move instead of appended as a record. That is the
    /// whole difference, and it is the difference between a resume that works
    /// and one that works most of the time: a digest record is only usable
    /// while it is the file's *last* record, so anything appended after it —
    /// a partial write, a record from a run that then crashed — hides it and
    /// the open falls back to reading every record. The moment a resume is
    /// needed is the moment that is most likely.
    ///
    /// The region is written at create and rewritten at the end of every commit
    /// point, after the commit marker and inside the durability request that
    /// already follows it — so it costs **no extra `fsync`**, and its length
    /// never changes, so it moves no record.
    ///
    /// **A slot has to earn belief, and it does so in two bounded steps.** It
    /// records the offset of the commit marker it was written for. An open
    /// frames that record and requires it to be a commit marker, then walks
    /// forward — at most a segment and an open digest may follow one — and
    /// requires the walk to land exactly on the end of the file. The second
    /// step is the one that matters: a stale table names an older marker that
    /// is still in the file and still checksums, and adopting it would seed the
    /// next append with a `prev_same_block_offset` that skips every record in
    /// between. "Reaches the end of the file" is exactly "nothing was committed
    /// after this". Every tail is then re-framed and its block id checked.
    ///
    /// **It serves a fresh open, not an open handle.** The header is read once,
    /// at open, so a handle held across many commits keeps the table it opened
    /// with. That is what the option is for — a resume — and it is not a live
    /// view.
    ///
    /// **The handle it opens keeps no resident directory.** That is the point —
    /// the memory a resume costs must not grow with the file — but it is a
    /// smaller handle than a scanning open's: `blocks::<T>()` and
    /// `mmap_payloads` refuse with `NoResidentDirectory`, and `record_map` is
    /// the way to walk records. Keyed lookups work: `key_tail_offsets` rebuilds
    /// from the chains, at a cost bounded by the keyed records rather than by
    /// the file.
    ///
    /// **What the two slots buy, precisely.** They alternate, and only one can
    /// pass the walk — the other names an older marker by construction. The
    /// exception is a commit point that appended nothing: both slots then name
    /// the same marker and both are true of the file, so a torn write to one is
    /// answered by the other, with `generation` breaking the tie. Outside that
    /// case a torn slot means the scan.
    ///
    /// **With [`Self::segment_on_flush`]** the commit point appends a segment
    /// after its marker, and the walk steps through it. That is the only
    /// combination where the walk covers more than the marker itself.
    ///
    /// Refused together with [`Self::open_digest_on_flush`]: they are two
    /// answers to the same question with different safety properties, and no
    /// precedence rule between them is safe in both directions. Also refused
    /// for a format declaring matrix blocks (the matrix region sits at a fixed
    /// offset behind the header, which these bytes would move), without a
    /// crc32 integrity policy (only a per-slot checksum separates a torn
    /// in-place rewrite from a good one), and without a `transaction_marker`
    /// commit policy (with no marker there is nothing for a slot to name, and
    /// the region would stay cold for the life of the file).
    ///
    /// **Changes the bytes on disk.** The region lives in the header, so
    /// `append_log_start` and every record offset move, and the schema hash
    /// changes with it — a file written without this option does not open with
    /// it, and there is no way to add the region to an existing file in place.
    ///
    /// Requires [`Self::block_offset_chain`], for the reason
    /// [`Self::open_digest_on_flush`] does: a tail offset is an entry point to
    /// a chain, and without the chain it names a record with nothing behind it.
    pub header_tails: bool,
}

include!("format/index_policy.rs");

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
        !matches!(self, Self::None)
    }

    pub const fn marker_on_flush(self) -> bool {
        matches!(
            self,
            Self::TransactionMarker(
                TransactionMarkerMode::OnFlush | TransactionMarkerMode::OnFlushSingleBarrier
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
    pub magic: &'static [u8],
    pub version: u16,
    pub endian: Endian,
    /// Declared schema hash compared against the value stored in a file's
    /// native header when the file is opened.
    ///
    /// Schema-hash comparison is opt-in: leaving this at `0` (the default)
    /// records the computed hash when files are created but **disables** the
    /// open-time equality check, so any schema-hash-bearing file of this
    /// format opens without a [`Error::SchemaHashMismatch`]. Pin a non-zero
    /// value (typically [`FormatSpec::computed_schema_hash`], via
    /// `schema_hash: computed;` in `varlit_format!` or
    /// [`FormatSpec::with_computed_schema_hash`]) to make mismatched schemas
    /// fail closed at open.
    pub schema_hash: u64,
    pub extension: Option<&'static str>,
    pub index_policy: IndexPolicy,
    pub commit_policy: CommitPolicy,
    pub integrity_policy: IntegrityPolicy,
    /// Whether a record can be marked dead after it was written.
    pub liveness_policy: LivenessPolicy,
    /// A fixed-size region of the file header that user blocks can be written
    /// into after the file exists. See [`HeaderSlots`].
    pub header_slots: HeaderSlots,
    pub recovery_policy: RecoveryPolicy,
    pub manifest_policy: ManifestPolicy,
    pub compression_policy: CompressionPolicy,
    pub block_compression: &'static [BlockCompressionDescriptor],
    pub block_residency: &'static [BlockResidencyDescriptor],
    pub blocks: &'static [BlockDescriptor],
    pub matrix_dimensions: &'static [MatrixDimensionDescriptor],
    pub matrix_commits: &'static [MatrixCommitDescriptor],
    pub matrix_blocks: &'static [MatrixBlockDescriptor],
    pub matrix_aux: &'static [MatrixAuxDescriptor],
    /// The dimension that grows past its declared extent, if any.
    pub growing_matrix: Option<GrowingMatrixDimension>,
    /// Bytes of the write-ahead ring a new matrix file reserves; `None` for
    /// the default (16 MiB). A reader may fall behind by as many
    /// publications as fit in it before its snapshot expires.
    pub matrix_ring_bytes: Option<u64>,
    /// How large the write-ahead ring may grow, as a percent of the file:
    /// past its first record it takes segments up to this share of what the
    /// file holds, and puts publications in place once they fill half of
    /// it. `None` for the default ([`FormatSpec::DEFAULT_RING_GROWTH_PERCENT`]).
    /// Not stored in the file: a writer applies its own.
    pub ring_growth_percent: Option<u8>,
    /// Bounded keyed storage: keyed blocks are stored once per key in a
    /// record heap inside the file and updated in place, so the file follows
    /// its live data (see `docs/design/bounded-keyed-storage.md`). `None`:
    /// keyed records are appended to the log, as before.
    pub keyed_storage: Option<KeyedStorage>,
    /// Per-block schema identity of the implementations backing
    /// [`FormatSpec::blocks`], as `(block_id, declared endian override,
    /// keyedness, generated schema fingerprint)` tuples.
    ///
    /// `varlit_format!` fills this from the registered block types so
    /// [`FormatSpec::computed_schema_hash`] covers the per-block encoding
    /// inputs that [`BlockDescriptor`] alone does not carry (endian override,
    /// keyedness, and the generated codec identity). Manual schemas use a
    /// static slice such as `&[MyBlock::IDENTITY]`. Every block used through
    /// typed APIs must have an entry; absent identities are rejected before
    /// encoding or decoding. Raw record access needs no Rust type contract.
    /// The fingerprint values themselves stay process-local: they are never
    /// compared against on-disk descriptors, only folded into the computed
    /// hash and checked by the in-process registration gate.
    ///
    /// Where an entry exists for a block id it is **authoritative** for that
    /// id's registration contract, including the endian override :
    /// typed registration rejects any [`crate::VarlitBlock`] implementation
    /// whose `ENDIAN`, resolved through [`FormatSpec::endian`], disagrees with
    /// the entry's — a manual type can no longer request a block written
    /// big-endian through a little-endian implementation and read
    /// byte-swapped values. `None` in the endian position means "no override;
    /// inherit [`FormatSpec::endian`]", which is how it is both hashed
    /// (as an explicit absence marker) and compared (after resolution).
    ///
    pub block_identities: &'static [BlockIdentity],
    pub layout: LayoutSpec,
    pub read_limits: ReadLimits,
    /// Whether files this spec creates carry fixed-offset anchors. Not part of
    /// the schema: a file's own header says whether it is anchored, and that is
    /// how it is read and appended to. See [`crate::AnchorPolicy`].
    pub anchors: crate::AnchorPolicy,
    /// Whether a durable sync also flushes the drive's write cache. Runtime
    /// policy, not part of the schema; it matters only on Apple platforms.
    /// See [`crate::DeviceFlush`].
    pub device_flush: crate::DeviceFlush,
}

/// How a format stores its keyed blocks when it declares bounded keyed
/// storage: once per key, in a record heap inside the file, published
/// through the file's write-ahead ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyedStorage {
    /// Free space allowed in the heap before the writer compacts, in
    /// thousandths of live bytes: 10 to 50 (1 to 5 %).
    pub free_space_permille: u16,
    /// Bytes of write-ahead ring a new file reserves; `None` for the default
    /// (2 MiB). A reader may fall behind by as many publications as fit.
    pub ring_bytes: Option<u64>,
    /// Bytes one round of changes may allocate before the writer publishes
    /// it; `None` for the default (64 MiB). A `sync` that changes more is
    /// several publications, each atomic. 1 MiB to 1 TiB.
    pub change_budget: Option<u64>,
}

impl KeyedStorage {
    /// The default: 5 % free space, the default ring and change budget.
    pub const IN_PLACE: Self = Self {
        free_space_permille: 50,
        ring_bytes: None,
        change_budget: None,
    };

    /// Allows `percent` (1 to 5) of free space before compaction.
    pub const fn with_free_space_percent(mut self, percent: u16) -> Self {
        self.free_space_permille = percent.saturating_mul(10);
        self
    }

    /// Reserves `bytes` of write-ahead ring in new files.
    pub const fn with_ring_bytes(mut self, bytes: u64) -> Self {
        self.ring_bytes = Some(bytes);
        self
    }

    /// Lets one round of changes allocate `bytes` (1 MiB to 1 TiB).
    pub const fn with_change_budget(mut self, bytes: u64) -> Self {
        self.change_budget = Some(bytes);
        self
    }

    /// The change budget in bytes.
    pub const fn budget(self) -> u64 {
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
        let budget = self.budget();
        if budget < crate::keyed_heap::MIN_BUDGET || budget > crate::keyed_heap::MAX_BUDGET {
            return Err(Error::InvalidFormatSpec(
                "keyed storage change budget must be 1 MiB to 1 TiB",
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
    block_identities: &'static [BlockIdentity],
    layout: LayoutSpec,
    read_limits: ReadLimits,
}

// The implementation is split by concern across these files, included here
// so they share this module (its privacy, and the paths the public API
// inventory records).
include!("format/spec_settings.rs");
include!("format/spec_entrypoints.rs");
include!("format/spec_schema.rs");
include!("format/spec_validation.rs");

include!("format/builder.rs");

impl Default for FormatSpecBuilder {
    fn default() -> Self {
        Self::new()
    }
}

include!("format/descriptors.rs");
include!("format/schema_hash.rs");
include!("format/test_mods.rs");

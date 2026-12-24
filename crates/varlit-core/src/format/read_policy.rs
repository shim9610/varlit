/// One resource limit: not declared (`Missing`), a finite ceiling, or explicitly unbounded, which
/// only the `*_trusted_unbounded` entry points accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReadLimit {
    Missing,
    Finite(u64),
    TrustedUnbounded,
}

impl ReadLimit {
    /// Returns the tighter of two limits: the smaller of two finite values, the finite one when
    /// only one is finite, and otherwise `Missing` unless both are `TrustedUnbounded`.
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

    /// Returns the finite ceiling.
    ///
    /// Fails with [`Error::MissingResourceLimit`] for `Missing` and with
    /// [`Error::TrustedUnboundedRequiresExplicitApi`] for `TrustedUnbounded`, both naming
    /// `resource`.
    pub fn require_finite(self, resource: &'static str) -> Result<u64> {
        match self {
            Self::Finite(value) => Ok(value),
            Self::Missing => Err(Error::MissingResourceLimit { resource }),
            Self::TrustedUnbounded => Err(Error::TrustedUnboundedRequiresExplicitApi { resource }),
        }
    }

    /// Returns the finite ceiling, or `None` for `Missing` and `TrustedUnbounded`.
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

    /// Both checks enabled.
    pub const FULL: Self = Self {
        data_crc: true,
        structure: true,
    };
    /// Checksums are recomputed; the structure checks are skipped.
    pub const CRC_ONLY: Self = Self {
        data_crc: true,
        structure: false,
    };
    /// The structure checks run; checksums are not recomputed.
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

/// The resource ceilings a handle enforces when it opens, scans and reads a file: file and scan
/// length, record and segment counts, payload and materialized sizes, matrix sizes and mapping
/// length. Also carries the integrity-verification and read-validation choices. Limits left unset
/// resolve to those of [`ReadLimits::STANDARD`].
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
            /// Sets this limit to the finite ceiling `value`.
            pub const fn $method(mut self, value: u64) -> Self {
                self.$field = ReadLimit::Finite(value);
                self
            }
        )+
    };
}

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

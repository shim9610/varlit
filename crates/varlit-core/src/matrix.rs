//! The public matrix vocabulary: keys, extents, cell status, recovery
//! findings and actions, resume signals, commit events and storage
//! diagnostics. Storage itself is `crate::matrix_tiles`.

use crate::{BlockKind, Error, FormatSpec, Result, TryClone, VarlitMatrixBlock};

/// The extent of one named matrix dimension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatrixDimensionValue {
    pub name: String,
    pub value: u64,
}

/// The extents of the dimensions of a matrix, by name. Given when a matrix file is created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatrixDimensions {
    values: Vec<MatrixDimensionValue>,
}

impl MatrixDimensions {
    /// Creates the dimensions from `(name, extent)` pairs, in the order given.
    pub fn from_pairs<const N: usize>(pairs: [(&'static str, u64); N]) -> Self {
        let values = pairs
            .into_iter()
            .map(|(name, value)| MatrixDimensionValue {
                name: name.to_string(),
                value,
            })
            .collect();
        Self { values }
    }

    /// Returns the extent of the dimension `name`, or `None` when there is none.
    pub fn get(&self, name: &str) -> Option<u64> {
        self.values
            .iter()
            .find(|value| value.name == name)
            .map(|value| value.value)
    }

    /// Returns the dimensions in the order they were given.
    pub fn values(&self) -> &[MatrixDimensionValue] {
        &self.values
    }
}

impl<const N: usize> From<[(&'static str, u64); N]> for MatrixDimensions {
    fn from(value: [(&'static str, u64); N]) -> Self {
        Self::from_pairs(value)
    }
}

/// One matrix cell: its position along the matrix's first and second
/// declared dimension, in declaration order. A [`MatrixRegion`] calls the
/// same two axes rows and columns, so [`Self::row`] and [`Self::col`] name
/// them that way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MatrixKey {
    pub(crate) scan: u64,
    pub(crate) ch: u64,
}

impl MatrixKey {
    /// The cell at `scan` along the first declared dimension and `ch` along
    /// the second.
    pub const fn new(scan: u64, ch: u64) -> Self {
        Self { scan, ch }
    }

    /// The position along the first declared dimension: the row of a
    /// [`MatrixRegion`].
    pub const fn row(&self) -> u64 {
        self.scan
    }

    /// The position along the second declared dimension: the column of a
    /// [`MatrixRegion`].
    pub const fn col(&self) -> u64 {
        self.ch
    }
}

/// Whether a matrix cell is committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixCellStatus {
    Committed,
    NotCommitted,
}

/// A bit vector of fixed length, packed eight bits to a byte. It has a codec, so it can be a field
/// value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackedBitmap {
    bit_len: u64,
    bytes: Vec<u8>,
}

/// A zero-length bitmap.
impl crate::VarlitEmpty for PackedBitmap {
    fn empty() -> Self {
        Self {
            bit_len: 0,
            bytes: Vec::new(),
        }
    }
}

/// Byte length of a `PackedBitmap` carrying `bit_len` bits.
///
/// Deliberately separate from [`bit_bytes`]: `PackedBitmap` is an ordinary
/// variable-field codec that happens to live in this module, so its failures
/// must be codec failures. Reporting `InvalidMatrixLayout` for a malformed
/// bitmap in a non-matrix field told the caller to look at a matrix layout that
/// may not even exist.
fn packed_bitmap_bytes(bit_len: u64) -> Result<u64> {
    bit_len
        .checked_add(7)
        .map(|value| value / 8)
        .ok_or(Error::LengthOverflow { value: bit_len })
}

impl PackedBitmap {
    /// Creates a bitmap of `bit_len` bits, all clear.
    ///
    /// Fails when the byte length overflows or the bytes cannot be allocated.
    pub fn new(bit_len: u64) -> Result<Self> {
        Ok(Self {
            bit_len,
            bytes: filled_bytes_for(packed_bitmap_bytes(bit_len)?, 0, PACKED_BITMAP_RESOURCE)?,
        })
    }

    /// Returns the number of bits.
    pub fn bit_len(&self) -> u64 {
        self.bit_len
    }

    /// Returns bit `ordinal`. Fails with [`Error::InvalidCanonicalEncoding`] when `ordinal` is
    /// not below [`Self::bit_len`].
    pub fn get(&self, ordinal: u64) -> Result<bool> {
        if ordinal >= self.bit_len {
            return Err(Error::InvalidCanonicalEncoding(
                "packed bitmap ordinal is past its bit length",
            ));
        }
        get_bit(&self.bytes, ordinal)
    }

    /// Sets bit `ordinal` to `value`. Fails with [`Error::InvalidCanonicalEncoding`] when
    /// `ordinal` is not below [`Self::bit_len`].
    pub fn set(&mut self, ordinal: u64, value: bool) -> Result<()> {
        if ordinal >= self.bit_len {
            return Err(Error::InvalidCanonicalEncoding(
                "packed bitmap ordinal is past its bit length",
            ));
        }
        set_bit(&mut self.bytes, ordinal, value)
    }

    /// Returns the packed bytes, `bit_len` rounded up to whole bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Structural codec identity of [`PackedBitmap`] .
///
/// Derived the way the built-in container codecs derive theirs: a tag naming
/// this codec folded with the identities of the codecs whose bytes it actually
/// emits, in emission order (`u64` bit length, then `Vec<u8>` payload). The
/// value is a const expression over compile-time constants only, so it is
/// stable across builds, distinct from any other built-in identity, and
/// non-zero — which is what `#[derive(VarlitBlock)]` requires of every field
/// codec, and therefore what makes a `PackedBitmap` *variable* field compile.
///
/// It deliberately does **not** make `PackedBitmap` usable as a fixed-width
/// matrix field: the encoding above has no width that is fixed by the type, so
/// there is no compile-time slot stride for it. See
/// `varlit-macros::matrix_field_is_fixed_width`.
const PACKED_BITMAP_SCHEMA_ID: u64 = crate::codec::container_schema_id_with_arity(
    b"packed_bitmap",
    1,
    &[
        <u64 as crate::VarlitEncode>::SCHEMA_ID,
        <Vec<u8> as crate::VarlitEncode>::SCHEMA_ID,
    ],
);

impl crate::VarlitEncode for PackedBitmap {
    const WIRE_TYPE: crate::WireType = crate::WireType::Bytes;
    const SCHEMA_ID: u64 = PACKED_BITMAP_SCHEMA_ID;

    fn encode_varlit(&self, encoder: &mut crate::Encoder) -> Result<()> {
        crate::VarlitEncode::encode_varlit(&self.bit_len, encoder)?;
        crate::VarlitEncode::encode_varlit(&self.bytes, encoder)
    }
}

impl crate::VarlitDecode for PackedBitmap {
    const WIRE_TYPE: crate::WireType = crate::WireType::Bytes;
    // Symmetric codec: `decode_varlit` accepts exactly what `encode_varlit`
    // emits, so it declares the same identity, as the built-in codecs do.
    const SCHEMA_ID: u64 = PACKED_BITMAP_SCHEMA_ID;

    fn decode_varlit(decoder: &mut crate::Decoder<'_>) -> Result<Self> {
        let bit_len = decoder.decode_value::<u64>()?;
        let bytes = decoder.decode_value::<Vec<u8>>()?;
        // Ordinary malformed codec input, so an ordinary decode error: this
        // type is accepted in plain variable fields and must not report a
        // matrix-layout fault there.
        if bytes.len() as u64 != packed_bitmap_bytes(bit_len)? {
            return Err(Error::InvalidCanonicalEncoding(
                "packed bitmap payload length does not match its bit length",
            ));
        }
        Ok(Self { bit_len, bytes })
    }
}

/// How serious a [`MatrixRecoveryFinding`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixCorruptionSeverity {
    Fatal,
    Recoverable,
    Advisory,
}

/// Which part of a matrix a [`MatrixRecoveryFinding`] concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixCorruptionKind {
    Header,
    Layout,
    CommitMap,
    Slot,
}

/// One problem found in the metadata of a matrix: what is affected, how serious it is and a
/// message.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MatrixRecoveryFinding {
    pub kind: MatrixCorruptionKind,
    pub severity: MatrixCorruptionSeverity,
    pub message: String,
}

/// A step that a [`MatrixRecoveryReport`] recommends.
/// [`VarlitFile::apply_matrix_recovery_action`](crate::VarlitFile::apply_matrix_recovery_action)
/// carries out the clearing ones.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixRecoveryAction {
    ClearCell { category: String, key: MatrixKey },
    ClearCategory { category: String },
    RebuildCommitMap { category: Option<String> },
    Resume,
    Restart,
}

/// The findings of a matrix metadata check and the actions recommended for them.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MatrixRecoveryReport {
    pub findings: Vec<MatrixRecoveryFinding>,
    pub recommended_actions: Vec<MatrixRecoveryAction>,
}

/// A rectangle of cells: rows `row_start..row_end` and columns
/// `col_start..col_end` ([`MatrixKey::row`] and [`MatrixKey::col`]), read
/// row-major. A row and a column are regions one cell wide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MatrixRegion {
    pub row_start: u64,
    pub row_end: u64,
    pub col_start: u64,
    pub col_end: u64,
}

impl MatrixRegion {
    /// Creates the region of rows `rows` and columns `cols`. The ranges are not checked; see
    /// [`Self::is_empty`].
    pub const fn new(rows: std::ops::Range<u64>, cols: std::ops::Range<u64>) -> Self {
        Self {
            row_start: rows.start,
            row_end: rows.end,
            col_start: cols.start,
            col_end: cols.end,
        }
    }

    /// Columns `cols` of one row.
    pub const fn row(row: u64, cols: std::ops::Range<u64>) -> Self {
        Self::new(row..row + 1, cols)
    }

    /// Rows `rows` of one column.
    pub const fn column(col: u64, rows: std::ops::Range<u64>) -> Self {
        Self::new(rows, col..col + 1)
    }

    /// Returns `true` when the region has no rows or no columns.
    pub const fn is_empty(&self) -> bool {
        self.row_start >= self.row_end || self.col_start >= self.col_end
    }

    /// Returns `true` when the cell at `key` lies in the region.
    pub const fn contains(&self, key: MatrixKey) -> bool {
        key.scan >= self.row_start
            && key.scan < self.row_end
            && key.ch >= self.col_start
            && key.ch < self.col_end
    }

    /// Cells in the region, when that fits a `u64`.
    pub const fn cells(&self) -> Option<u64> {
        if self.is_empty() {
            return Some(0);
        }
        (self.row_end - self.row_start).checked_mul(self.col_end - self.col_start)
    }

    /// The first cell, row-major.
    pub const fn first(&self) -> MatrixKey {
        MatrixKey::new(self.row_start, self.col_start)
    }
}

/// Where a region read stopped because the caller's buffer was full: pass
/// it to the `_from` read to continue with the next cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MatrixCursor {
    region: MatrixRegion,
    next: MatrixKey,
}

impl MatrixCursor {
    pub(crate) const fn new(region: MatrixRegion, next: MatrixKey) -> Self {
        Self { region, next }
    }
    /// The region being read.
    pub const fn region(&self) -> MatrixRegion {
        self.region
    }
    /// The next cell the continuation reads.
    pub const fn next_key(&self) -> MatrixKey {
        self.next
    }
}

/// One page of a region read: how many cells the caller's buffer received,
/// and where to continue when the region is not finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
#[non_exhaustive]
pub struct MatrixPage {
    pub filled: usize,
    pub next: Option<MatrixCursor>,
}

/// How far a commit category got: `Clean` when none or all of it is committed, `Partial` with the
/// counts otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixResumeSignal {
    Clean,
    Partial { committed: u64, total: u64 },
}

/// Describes a cell that was written and durably committed: its block, commit category and key, and
/// the file offset and length of its slot. Passed to the hook of
/// [`VarlitFile::write_matrix_cell_durable`](crate::VarlitFile::write_matrix_cell_durable).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MatrixCommitEvent {
    pub block_id: u32,
    pub category: &'static str,
    pub key: MatrixKey,
    pub slot_offset: u64,
    pub slot_len: u64,
}

impl MatrixCommitEvent {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        block_id: u32,
        category: &'static str,
        key: MatrixKey,
        slot_offset: u64,
        slot_len: u64,
    ) -> Self {
        Self {
            block_id,
            category,
            key,
            slot_offset,
            slot_len,
        }
    }
}

/// Validates `T` against the block the spec declares for `T::ID`, and returns
/// **the spec's category for that block** — which is the point, not a
/// by-product.
///
/// `T::CATEGORY` used to be checked against the descriptor here and then
/// trusted by thirteen call sites. That made a caller-declared constant the key
/// that selects which commit quarantine and which fatal-access gate apply to a
/// cell, and the check was the only thing holding it up — so the chunk path,
/// which never called this function, keyed those gates on an unvalidated
/// string. Returning the descriptor's category instead removes the load from
/// `T::CATEGORY` altogether: it is now descriptive, no code path can act on a
/// wrong value, and there is nothing left to check.
///
/// What stays checked is what a reader owes: `T` against the *file*. The spec's
/// descriptor table is tied to the file by the schema hash (`file.rs`
/// `SchemaHashMismatch`), so a `T::VERSION` or `T::DIMENSIONS` that disagrees
/// with it is a type that disagrees with the bytes on disk — which must be
/// refused rather than decoded into confidently wrong values.
pub(crate) fn ensure_matrix_block<T: VarlitMatrixBlock>(spec: FormatSpec) -> Result<&'static str> {
    // run the common registration gate first, exactly like the
    // fixed/variable block paths. It enforces the process-local first-seen
    // schema-fingerprint and keyedness contract, so a manual matrix type
    // with the same shape/stride but different codec/decode semantics is
    // rejected before any cell read, write, or mmap view.
    crate::collections::ensure_registered_block::<T>(spec)?;
    let descriptor = spec.block(T::ID).ok_or(Error::UnregisteredBlock(T::ID))?;
    if descriptor.kind != BlockKind::Matrix || T::KIND != BlockKind::Matrix {
        return Err(Error::BlockKindMismatch {
            expected: BlockKind::Matrix,
            actual: T::KIND,
        });
    }
    if descriptor.version != T::VERSION {
        return Err(Error::BlockVersionMismatch {
            block_id: T::ID,
            expected: descriptor.version,
            actual: T::VERSION,
        });
    }
    let matrix = spec
        .matrix_blocks
        .iter()
        .find(|block| block.block_id == T::ID)
        .ok_or(Error::MatrixBlockMissing(T::ID))?;
    if matrix.dimensions != T::DIMENSIONS
        || matrix.slot_stride != T::SLOT_STRIDE
        || matrix.effective_tile() != T::TILE
    {
        return Err(Error::InvalidMatrixLayout);
    }
    Ok(matrix.category)
}

const PACKED_BITMAP_RESOURCE: &str = "packed bitmap bytes";

fn filled_bytes_for(len: u64, value: u8, resource: &'static str) -> Result<Vec<u8>> {
    let len_usize = usize::try_from(len).map_err(|_| Error::LengthOverflow { value: len })?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len_usize)
        .map_err(|_| Error::AllocationFailed {
            resource,
            requested: len,
        })?;
    bytes.resize(len_usize, value);
    Ok(bytes)
}

fn get_bit(bits: &[u8], ordinal: u64) -> Result<bool> {
    let byte = usize::try_from(ordinal / 8).map_err(|_| Error::InvalidMatrixLayout)?;
    let mask = 1u8 << (ordinal % 8);
    Ok(bits.get(byte).ok_or(Error::InvalidMatrixLayout)? & mask != 0)
}

fn set_bit(bits: &mut [u8], ordinal: u64, value: bool) -> Result<()> {
    let byte = usize::try_from(ordinal / 8).map_err(|_| Error::InvalidMatrixLayout)?;
    let mask = 1u8 << (ordinal % 8);
    let target = bits.get_mut(byte).ok_or(Error::InvalidMatrixLayout)?;
    if value {
        *target |= mask;
    } else {
        *target &= !mask;
    }
    Ok(())
}

impl TryClone for MatrixDimensionValue {
    fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            name: self.name.try_clone()?,
            value: self.value,
        })
    }
}

impl TryClone for MatrixDimensions {
    fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            values: self.values.try_clone()?,
        })
    }
}

impl TryClone for PackedBitmap {
    fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            bit_len: self.bit_len,
            bytes: self.bytes.try_clone()?,
        })
    }
}

impl TryClone for MatrixRecoveryFinding {
    fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            kind: self.kind,
            severity: self.severity,
            message: self.message.try_clone()?,
        })
    }
}

#[cfg(test)]
mod commit_event_tests {
    use super::*;

    /// The post-commit outcome carries nothing that owns heap.
    ///
    /// After `commit_matrix_cell` the cell is authoritative, and the two remaining
    /// steps build `Error::MatrixCommittedButDurabilityUnproven` or
    /// `Error::MatrixCommittedButHookFailed`. Both box their event and their
    /// source, so each construction allocates twice *after* publication; a review
    /// harness failed the very next allocation at each branch and both children
    /// terminated on a 56-byte allocation while the reopened file held the
    /// committed values. The crate's answer is a stated policy rather than a code
    /// change (see "Allocator Failure And Published Outcomes" in
    /// `docs/durability-model.md`): those are shape-sized allocations, fixed by the
    /// type and never by a file length or caller count, and shape-sized allocation
    /// is infallible and abort-on-refusal.
    ///
    /// That policy is only true while the event stays shape-sized. `event.clone()`
    /// runs after the commit too, and a `String` or `Vec` field added to
    /// `MatrixCommitEvent` would make it a *content-sized* allocation on the
    /// post-publication path — the exact thing the policy says does not happen
    /// there. The destructuring below is exhaustive with no `..`, so adding a field
    /// fails to compile here (it lives in this crate because the type is
    /// `#[non_exhaustive]`, which forbids an exhaustive pattern anywhere else), and the `Copy` bound then refuses a field that owns
    /// heap.
    #[test]
    fn the_post_commit_event_stays_shape_sized() {
        fn assert_shape_sized<T: Copy>(_field: T) {}

        let event = MatrixCommitEvent::new(7, "cells", MatrixKey::new(3, 5), 4096, 4);
        // Exhaustive on purpose: no `..` arm, so a new field breaks this test
        // rather than the policy.
        let MatrixCommitEvent {
            block_id,
            category,
            key,
            slot_offset,
            slot_len,
        } = event.clone();
        assert_shape_sized(block_id);
        assert_shape_sized(category);
        assert_shape_sized(key);
        assert_shape_sized(slot_offset);
        assert_shape_sized(slot_len);

        assert_eq!(block_id, 7);
        assert_eq!(category, "cells");
        assert_eq!(key, MatrixKey::new(3, 5));
        assert_eq!(slot_offset, 4096);
        assert_eq!(slot_len, 4);
    }
}

/// `ensure_matrix_block` against a spec `FormatSpec::validate` would refuse:
/// a matrix block in the block table with no entry in the matrix table.
/// Every open validates first, so no handle carries such a spec; the check
/// is what keeps a cell from being read or written without its geometry.
#[cfg(test)]
mod block_check_tests {
    use super::*;
    use crate::{
        BlockDescriptor, Decoder, Encoder, Endian, IndexPolicy, IntegrityPolicy, ManifestPolicy,
        RecoveryPolicy, VarlitDecode, VarlitEncode, WireType,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Cell(u64);

    impl VarlitEncode for Cell {
        const WIRE_TYPE: WireType = WireType::U64;

        fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
            self.0.encode_varlit(encoder)
        }
    }

    impl VarlitDecode for Cell {
        const WIRE_TYPE: WireType = WireType::U64;

        fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
            Ok(Self(u64::decode_varlit(decoder)?))
        }
    }

    impl crate::VarlitBlock for Cell {
        const ID: u32 = 23;
        const VERSION: u16 = 1;
        const KIND: BlockKind = BlockKind::Matrix;
        const ENDIAN: Option<Endian> = None;
        const IS_KEYED: bool = false;
        const SCHEMA_FINGERPRINT: u64 = 0x4D41_5452_4958_0023;
    }

    impl VarlitMatrixBlock for Cell {
        const DIMENSIONS: [&'static str; 2] = ["row", "col"];
        const CATEGORY: &'static str = "cell";
        const SLOT_STRIDE: u64 = 8;
    }

    const BLOCKS: &[BlockDescriptor] =
        &[BlockDescriptor::new(23, "Cell", 1, BlockKind::Matrix, &[])];

    const IDENTITIES: &[crate::BlockIdentity] = &[crate::BlockIdentity::new(
        23,
        None,
        false,
        0x4D41_5452_4958_0023,
    )];

    fn spec(blocks: &'static [BlockDescriptor]) -> FormatSpec {
        FormatSpec::new(
            b"MTXCHECK",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            blocks,
        )
        .with_block_identities(IDENTITIES)
    }

    #[test]
    fn a_matrix_block_without_a_matrix_descriptor_is_missing() {
        assert!(matches!(
            ensure_matrix_block::<Cell>(spec(BLOCKS)),
            Err(Error::MatrixBlockMissing(23))
        ));
        // And one the block table does not hold at all is not registered.
        assert!(matches!(
            ensure_matrix_block::<Cell>(spec(&[])),
            Err(Error::UnregisteredBlock(23))
        ));
        // Validation is what keeps a handle from carrying the first spec.
        assert!(spec(BLOCKS).validate().is_err());
    }
}

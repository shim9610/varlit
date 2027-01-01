/// Declares one named matrix dimension. Its extent is given when a file is created, in a
/// [`MatrixDimensions`](crate::MatrixDimensions).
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

/// What a matrix commit category tracks: one bit per cell of a block (`Cell`), one flag (`Single`),
/// or one bit per channel (`PerChannel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatrixCommitKind {
    Cell,
    Single,
    PerChannel,
}

/// Declares a named matrix commit category and its kind.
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

/// Declares a matrix block: its id, the two dimensions that address its cells, its cell commit
/// category, the encoded size of one cell (`slot_stride`) and its tile shape.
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

/// Declares a named auxiliary byte region of fixed length, stored with the matrix.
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

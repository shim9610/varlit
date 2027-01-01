// Matrix numeric element types and the durability barrier a matrix publication
// uses.

// Included by `file.rs`, whose module it shares.

// Sealed: the supertrait is crate-private, so only this crate implements it.
/// A fixed-width number that can be read from the bytes of a matrix cell. Implemented by this
/// crate for its numeric element types, and for no type outside it.
#[allow(private_bounds)]
pub trait MatrixNumeric: Copy + crate::sealed::Numeric {
    /// The encoded width in bytes.
    const BYTE_LEN: usize;

    /// Reads a value from `bytes` in `endian` order. `bytes` must be exactly
    /// [`Self::BYTE_LEN`] long; another length can panic.
    fn read_matrix_numeric(bytes: &[u8], endian: Endian) -> Self;
}

macro_rules! impl_matrix_integer {
    ($ty:ty, $len:expr) => {
        impl MatrixNumeric for $ty {
            const BYTE_LEN: usize = $len;

            fn read_matrix_numeric(bytes: &[u8], endian: Endian) -> Self {
                let bytes: [u8; $len] = bytes.try_into().expect("validated matrix numeric width");
                match endian {
                    Endian::Little => <$ty>::from_le_bytes(bytes),
                    Endian::Big => <$ty>::from_be_bytes(bytes),
                }
            }
        }
    };
}

impl crate::sealed::Numeric for u8 {}
impl MatrixNumeric for u8 {
    const BYTE_LEN: usize = 1;

    fn read_matrix_numeric(bytes: &[u8], _endian: Endian) -> Self {
        bytes[0]
    }
}

impl crate::sealed::Numeric for i8 {}
impl MatrixNumeric for i8 {
    const BYTE_LEN: usize = 1;

    fn read_matrix_numeric(bytes: &[u8], _endian: Endian) -> Self {
        bytes[0] as i8
    }
}

impl crate::sealed::Numeric for u16 {}
impl crate::sealed::Numeric for i16 {}
impl crate::sealed::Numeric for u32 {}
impl crate::sealed::Numeric for i32 {}
impl crate::sealed::Numeric for u64 {}
impl crate::sealed::Numeric for i64 {}
impl crate::sealed::Numeric for u128 {}
impl crate::sealed::Numeric for i128 {}
impl_matrix_integer!(u16, 2);
impl_matrix_integer!(i16, 2);
impl_matrix_integer!(u32, 4);
impl_matrix_integer!(i32, 4);
impl_matrix_integer!(u64, 8);
impl_matrix_integer!(i64, 8);
impl_matrix_integer!(u128, 16);
impl_matrix_integer!(i128, 16);

impl crate::sealed::Numeric for f32 {}
impl MatrixNumeric for f32 {
    const BYTE_LEN: usize = 4;

    fn read_matrix_numeric(bytes: &[u8], endian: Endian) -> Self {
        let raw = u32::read_matrix_numeric(bytes, endian);
        Self::from_bits(raw)
    }
}

impl crate::sealed::Numeric for f64 {}
impl MatrixNumeric for f64 {
    const BYTE_LEN: usize = 8;

    fn read_matrix_numeric(bytes: &[u8], endian: Endian) -> Self {
        let raw = u64::read_matrix_numeric(bytes, endian);
        Self::from_bits(raw)
    }
}

/// Optional barriers for a durable matrix cell write. The file is the primary
/// file that holds the matrix: only synchronize it, do not seek or modify it.
/// Both callbacks run before the write is published. The notification hook
/// runs only after publication and sync.
pub trait MatrixDurabilityBarrier {
    /// Called after the cell is written and before it is committed, to sync the cell data.
    fn sync_matrix_data(&mut self, file: &mut File) -> Result<()>;
    /// Called after the cell is committed, to sync the commit.
    fn sync_matrix_commit(&mut self, file: &mut File) -> Result<()>;
}

/// The barrier `write_matrix_cell_durable` uses: syncs the primary file, with
/// the format's [`crate::DeviceFlush`]. `Default` flushes the drive cache.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileMatrixDurabilityBarrier {
    flush: crate::DeviceFlush,
}

impl FileMatrixDurabilityBarrier {
    /// A barrier that syncs under `flush`.
    pub const fn with_device_flush(flush: crate::DeviceFlush) -> Self {
        Self { flush }
    }
}

impl MatrixDurabilityBarrier for FileMatrixDurabilityBarrier {
    fn sync_matrix_data(&mut self, file: &mut File) -> Result<()> {
        crate::durability::sync_data(file, self.flush)?;
        Ok(())
    }

    fn sync_matrix_commit(&mut self, file: &mut File) -> Result<()> {
        crate::durability::sync_all(file, self.flush)?;
        Ok(())
    }
}

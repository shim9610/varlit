//! Numeric reads from a mapped matrix cell, for every element type and both
//! byte orders. A byte-order slip here returns a wrong number, not an error.
#![cfg(feature = "mmap")]

use varlit::{Error, MatrixDimensions, MatrixKey, varlit_format};

varlit_format! {
    pub format GridLittle {
        magic: b"GCMNUML1"; version: 1; endian: little; integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix CellLittle(id = 1, dims = [row, col], category = data) {
            a: u8, b: i8, c: u16, d: i16, e: u32, f: i32, g: u64, h: i64,
            i: u128, j: i128, k: f32, l: f64,
        } }
    }
}

varlit_format! {
    pub format GridBig {
        magic: b"GCMNUMB1"; version: 1; endian: big; integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix CellBig(id = 1, dims = [row, col], category = data) {
            a: u8, b: i8, c: u16, d: i16, e: u32, f: i32, g: u64, h: i64,
            i: u128, j: i128, k: f32, l: f64,
        } }
    }
}

/// Values with no repeated or mirrored bytes, so a read in the wrong order or
/// at the wrong offset gives another number.
macro_rules! cell {
    ($ty:ident, $salt:expr) => {{
        let salt: u8 = $salt;
        $ty {
            a: 0xF1 ^ salt,
            b: -0x12 - salt as i8,
            c: 0xA1B2 ^ u16::from(salt),
            d: -0x1234 - i16::from(salt),
            e: 0xC1D2_E3F4 ^ u32::from(salt),
            f: -0x1234_5678 - i32::from(salt),
            g: 0x0102_0304_0506_0708 ^ u64::from(salt),
            h: -0x1122_3344_5566_7788 - i64::from(salt),
            i: 0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10 ^ u128::from(salt),
            j: -0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00 - i128::from(salt),
            k: -1234.5678 + f32::from(salt),
            l: 9.875e-7 * f64::from(salt + 1),
        }
    }};
}

/// Checks every field of the mapped cell against the value written, and the
/// raw window against the fields' bytes in `$order` byte order.
macro_rules! check_cell {
    ($mmap:expr, $ty:ident, $key:expr, $value:expr, $order:ident) => {{
        let (mmap, key, value) = (&$mmap, $key, &$value);
        let mut expected = Vec::new();
        let mut at = Vec::new();
        macro_rules! lay {
            ($field:ident) => {
                at.push(expected.len() as u64);
                expected.extend_from_slice(&value.$field.$order());
            };
        }
        lay!(a);
        lay!(b);
        lay!(c);
        lay!(d);
        lay!(e);
        lay!(f);
        lay!(g);
        lay!(h);
        lay!(i);
        lay!(j);
        lay!(k);
        lay!(l);
        assert_eq!(mmap.cell_payload_window::<$ty>(key)?, &expected[..]);

        assert_eq!(mmap.cell_numeric::<$ty, u8>(key)?, value.a);
        assert_eq!(mmap.cell_numeric_at::<$ty, u8>(key, at[0])?, value.a);
        assert_eq!(mmap.cell_numeric_at::<$ty, i8>(key, at[1])?, value.b);
        assert_eq!(mmap.cell_numeric_at::<$ty, u16>(key, at[2])?, value.c);
        assert_eq!(mmap.cell_numeric_at::<$ty, i16>(key, at[3])?, value.d);
        assert_eq!(mmap.cell_numeric_at::<$ty, u32>(key, at[4])?, value.e);
        assert_eq!(mmap.cell_numeric_at::<$ty, i32>(key, at[5])?, value.f);
        assert_eq!(mmap.cell_numeric_at::<$ty, u64>(key, at[6])?, value.g);
        assert_eq!(mmap.cell_numeric_at::<$ty, i64>(key, at[7])?, value.h);
        assert_eq!(mmap.cell_numeric_at::<$ty, u128>(key, at[8])?, value.i);
        assert_eq!(mmap.cell_numeric_at::<$ty, i128>(key, at[9])?, value.j);
        assert_eq!(
            mmap.cell_numeric_at::<$ty, f32>(key, at[10])?.to_bits(),
            value.k.to_bits()
        );
        assert_eq!(
            mmap.cell_numeric_at::<$ty, f64>(key, at[11])?.to_bits(),
            value.l.to_bits()
        );

        // The signed read of an unsigned field reinterprets the same bytes.
        assert_eq!(mmap.cell_numeric_at::<$ty, i8>(key, at[0])?, value.a as i8);
        assert_eq!(
            mmap.cell_numeric_at::<$ty, i64>(key, at[6])?,
            value.g as i64
        );

        // A number is read only where it fits whole.
        let len = expected.len() as u64;
        assert_eq!(
            mmap.cell_numeric_at::<$ty, u8>(key, len - 1)?,
            expected[expected.len() - 1]
        );
        assert!(matches!(
            mmap.cell_numeric_at::<$ty, u8>(key, len),
            Err(Error::MatrixNumericOutOfBounds { .. })
        ));
        assert!(matches!(
            mmap.cell_numeric_at::<$ty, f64>(key, len - 7),
            Err(Error::MatrixNumericOutOfBounds { .. })
        ));
        assert!(matches!(
            mmap.cell_numeric_at::<$ty, u128>(key, u64::MAX),
            Err(Error::MatrixNumericOutOfBounds { .. })
        ));
    }};
}

macro_rules! numeric_test {
    ($name:ident, $format:ident, $ty:ident, $order:ident) => {
        #[test]
        fn $name() -> varlit::Result<()> {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("grid");
            let keys = [
                MatrixKey::new(0, 0),
                MatrixKey::new(1, 2),
                MatrixKey::new(2, 1),
            ];
            {
                let mut writer = $format::spec().create_writer_with_dims(
                    &path,
                    MatrixDimensions::from_pairs([("row", 3), ("col", 3)]),
                )?;
                for (salt, key) in keys.into_iter().enumerate() {
                    writer.write_matrix_cell(key, &cell!($ty, salt as u8 * 3))?;
                    writer.commit_matrix_cell::<$ty>(key)?;
                }
                writer.sync()?;
            }
            let reader = $format::spec().open_reader(&path)?;
            // SAFETY: the file is not modified while mapped; the writer is closed.
            let mmap = unsafe { reader.mmap_matrix()? };
            for (salt, key) in keys.into_iter().enumerate() {
                check_cell!(mmap, $ty, key, cell!($ty, salt as u8 * 3), $order);
            }
            assert!(matches!(
                mmap.cell_numeric::<$ty, u32>(MatrixKey::new(1, 1)),
                Err(Error::MatrixNotCommitted)
            ));
            Ok(())
        }
    };
}

numeric_test!(
    every_numeric_type_reads_back_from_a_little_endian_cell,
    GridLittle,
    CellLittle,
    to_le_bytes
);
numeric_test!(
    every_numeric_type_reads_back_from_a_big_endian_cell,
    GridBig,
    CellBig,
    to_be_bytes
);

/// A changed cell byte is found by the mapped read, as by the buffered one.
#[test]
fn a_damaged_cell_is_refused_through_the_mapping() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid");
    let (good, bad) = (MatrixKey::new(0, 0), MatrixKey::new(1, 2));
    {
        let mut writer = GridLittle::spec().create_writer_with_dims(
            &path,
            MatrixDimensions::from_pairs([("row", 3), ("col", 3)]),
        )?;
        for (key, salt) in [(good, 0u8), (bad, 9)] {
            writer.write_matrix_cell(key, &cell!(CellLittle, salt))?;
            writer.commit_matrix_cell::<CellLittle>(key)?;
        }
        writer.sync()?;
    }
    let marker = cell!(CellLittle, 9).i.to_le_bytes();
    let mut image = std::fs::read(&path)?;
    let at: Vec<usize> = image
        .windows(marker.len())
        .enumerate()
        .filter(|(_, window)| *window == marker)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(at.len(), 1, "the cell's bytes are stored once");
    image[at[0] + 5] ^= 0x04;
    std::fs::write(&path, &image)?;

    let reader = GridLittle::spec().open_reader(&path)?;
    // SAFETY: the file is not modified while mapped.
    let mmap = unsafe { reader.mmap_matrix()? };
    assert!(matches!(
        mmap.cell_payload_window::<CellLittle>(bad),
        Err(Error::MatrixChecksumMismatch { .. })
    ));
    assert!(matches!(
        mmap.cell_numeric::<CellLittle, u8>(bad),
        Err(Error::MatrixChecksumMismatch { .. })
    ));
    assert!(matches!(
        mmap.cell_numeric_at::<CellLittle, u128>(bad, 30),
        Err(Error::MatrixChecksumMismatch { .. })
    ));
    // The neighbour is untouched and still reads.
    assert_eq!(
        mmap.cell_numeric::<CellLittle, u8>(good)?,
        cell!(CellLittle, 0).a
    );
    let mut out = cell!(CellLittle, 1);
    assert!(matches!(
        reader.read_matrix_cell::<CellLittle>(bad, &mut out),
        Err(Error::MatrixChecksumMismatch { .. })
    ));
    Ok(())
}

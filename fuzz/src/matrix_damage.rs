//! A tiled matrix read back from damaged bytes. The valid file has what a
//! one-cell fixture never reaches: a ring that grew by segments and was
//! checkpointed, chunks added as the matrix grew, hundreds of tiles in
//! place, and a publication larger than the ring, taken as a crash right
//! after it leaves the file.
//!
//! The index pages of that publication are still followed in this image:
//! it is published but not yet copied into place, so a reader and a
//! recovering writer both walk them. Checked on 2026-12-08 by destroying
//! each index page (reads fail) and by running this harness against a
//! library with the leaf-chain bounds taken out (`run` on a chain pointed
//! at itself does not return). The unit tests of `matrix_tiles::index` and
//! the Kani harnesses beside them cover the same walks page by page.

use varlit::{MatrixDimensions, MatrixKey};

use crate::{FuzzCell, FuzzMatrixFormat};

const COLUMNS: u64 = 16;
const ROWS: u64 = 500;
/// Rows the last publications rewrite, a cell at a time.
const REWRITTEN: u64 = 40;

fn spec() -> varlit::FormatSpec {
    FuzzMatrixFormat::spec()
        .with_ring_bytes(69_632)
        .with_growing_matrix_dimension("row", 8)
}

/// What cell `(row, column)` holds after its `version`th write.
fn written(row: u64, column: u64, version: u64) -> u64 {
    (version << 48) | (row << 8) | column
}

/// Whether `value` is something the fixture wrote to `(row, column)`, or the
/// zero a read leaves for a cell it does not return.
fn was_written(row: u64, column: u64, value: u64) -> bool {
    value == 0 || (1..=2).any(|version| value == written(row, column, version))
}

/// The valid file every input damages a copy of, built once per process.
fn undamaged() -> &'static Vec<u8> {
    static FILE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let path = dir.path().join("matrix.varlit");
        let spec = spec();
        let mut writer = spec
            .create_writer_with_dims(
                &path,
                MatrixDimensions::from_pairs([("row", 8), ("column", COLUMNS)]),
            )
            .expect("create");
        let put = |writer: &mut varlit::VarlitWriter, row: u64, column: u64, version: u64| {
            let key = MatrixKey::new(row, column);
            writer
                .write_matrix_cell(
                    key,
                    &FuzzCell {
                        value: written(row, column, version),
                    },
                )
                .expect("write");
            writer.commit_matrix_cell::<FuzzCell>(key).expect("commit");
        };
        // Small publications first: the ring fills, grows and checkpoints.
        for row in 0..REWRITTEN {
            for column in 0..COLUMNS {
                put(&mut writer, row, column, 1);
            }
            writer.sync().expect("sync");
        }
        // One publication far larger than the ring.
        for row in REWRITTEN..ROWS {
            for column in 0..COLUMNS {
                put(&mut writer, row, column, 1);
            }
        }
        writer.sync().expect("sync");
        // The file as a crash here leaves it, with the writer still open.
        let image = std::fs::read(&path).expect("read the file back");
        drop(writer);
        image
    })
}

/// Reads every cell `reader` returns and holds each to what was written,
/// unless `resealed`. Returns whether every read succeeded.
fn read_all(reader: &varlit::VarlitReader, pristine: bool, resealed: bool) -> bool {
    let mut whole = true;
    let mut row = vec![FuzzCell { value: 0 }; COLUMNS as usize];
    // Every row near the start and the end, and a spread of the rest.
    let rows = (0..ROWS).filter(|row| *row < 64 || *row % 37 == 0 || *row + 8 >= ROWS);
    for at in rows {
        row.fill(FuzzCell { value: 0 });
        match reader.read_matrix_row_into(at, &mut row) {
            Ok(_) => {
                for (column, cell) in row.iter().enumerate() {
                    let column = column as u64;
                    if pristine {
                        let version = 1;
                        assert_eq!(cell.value, written(at, column, version), "({at}, {column})");
                    } else {
                        assert!(
                            resealed || was_written(at, column, cell.value),
                            "a damaged file returned {:#x} for ({at}, {column}), never written",
                            cell.value
                        );
                    }
                }
            }
            Err(error) => {
                assert!(!pristine, "the undamaged file refused row {at}: {error}");
                whole = false;
            }
        }
    }
    whole
}

/// Damages the valid file as `data` says and reads it: a reader (rows, a
/// follow), then a writer (recovery, a write and a publication). The first byte picks the
/// damage: an overwrite, bit flips, a cut, or page links pointed at other
/// pages; with its top bit set, or for links, the page checksums are put
/// right afterwards. Every call must end, in an error where the bytes make
/// no matrix; a value returned from bytes whose checksums were left alone
/// is one that was written. Returns whether every read succeeded.
pub fn run(data: &[u8]) -> bool {
    let Some((&control, rest)) = data.split_first() else {
        return true;
    };
    let Ok(dir) = tempfile::tempdir() else {
        return true;
    };
    let path = dir.path().join("matrix.varlit");
    let mut bytes = undamaged().clone();
    let pristine = rest.is_empty();
    let resealed = !pristine && (control % 4 == 3 || control & 0x80 != 0);
    if !pristine {
        let len = bytes.len();
        let at = |pair: &[u8]| {
            usize::from(u16::from_le_bytes([
                pair[0],
                pair.get(1).copied().unwrap_or(0),
            ])) * len
                / 65_536
        };
        match control % 4 {
            0 => {
                let start = at(rest);
                let patch = rest.get(2..).unwrap_or_default();
                let end = (start + patch.len()).min(bytes.len());
                bytes[start..end].copy_from_slice(&patch[..end - start]);
            }
            1 => {
                for triple in rest.chunks_exact(3) {
                    let index = at(triple) % len;
                    bytes[index] ^= 1 << (triple[2] % 8);
                }
            }
            2 => bytes.truncate(at(rest)),
            _ => {
                let pages = crate::hostile::pages(&bytes);
                crate::hostile::point(&mut bytes, &pages, rest);
            }
        }
        if resealed {
            let pages = crate::hostile::pages(&bytes);
            crate::hostile::reseal(&mut bytes, &pages);
        }
    }
    if std::fs::write(&path, &bytes).is_err() {
        return true;
    }
    let spec = spec();
    let mut whole = true;
    match spec.open_reader(&path) {
        Ok(mut reader) => {
            whole &= read_all(&reader, pristine, resealed);
            if reader.follow().is_ok() {
                whole &= read_all(&reader, pristine, resealed);
            }
        }
        Err(error) => {
            assert!(!pristine, "the undamaged file did not open: {error}");
            whole = false;
        }
    }
    match spec.open_writer(&path) {
        Ok(mut writer) => {
            let key = MatrixKey::new(1, 1);
            let wrote = writer
                .write_matrix_cell(
                    key,
                    &FuzzCell {
                        value: written(1, 1, 2),
                    },
                )
                .and_then(|()| writer.commit_matrix_cell::<FuzzCell>(key))
                .and_then(|()| writer.sync());
            assert!(
                !pristine || wrote.is_ok(),
                "the undamaged file refused a write"
            );
            whole &= wrote.is_ok();
        }
        Err(error) => {
            assert!(
                !pristine,
                "the undamaged file did not open for writing: {error}"
            );
            whole = false;
        }
    }
    whole
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_undamaged_matrix_reads_back_and_has_index_pages() {
        assert!(super::run(&[0]));
        let pristine = super::undamaged();
        let pages = crate::hostile::pages(pristine);
        assert!(!pages.is_empty(), "no index page in the fixture");
        // Sealing the undamaged file changes nothing: the pages are found
        // and sealed as the library seals them.
        let mut sealed = pristine.clone();
        crate::hostile::reseal(&mut sealed, &pages);
        assert!(sealed == *pristine);
    }

    /// Every index page's link to the next leaf pointed at the page itself
    /// and at the page after it, one at a time, with the checksums put
    /// right: a reader and a recovering writer come back from each.
    #[test]
    fn an_index_link_pointed_at_any_page_ends() {
        let pages = crate::hostile::pages(super::undamaged()).len();
        for page in 0..pages.min(256) {
            for target in [page, (page + 1) % pages] {
                super::run(&[3, page as u8, 2, target as u8, 0]);
            }
        }
    }

    #[test]
    fn damaged_matrices_are_refused_or_read_soundly() {
        let mut state = 0x0bad_5eed_u64;
        let mut refused = [0usize; 6];
        for (mode, control) in [0u8, 1, 2, 3, 0x80, 0x81].into_iter().enumerate() {
            for len in [2usize, 8, 40, 200] {
                for _ in 0..6 {
                    let mut data = vec![control];
                    for _ in 0..len {
                        state = state
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1);
                        data.push((state >> 56) as u8);
                    }
                    if !super::run(&data) {
                        refused[mode] += 1;
                    }
                }
            }
        }
        // Each kind of damage reaches something a read depends on.
        assert!(refused.iter().all(|count| *count > 0), "{refused:?}");
    }
}

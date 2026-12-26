#![cfg(feature = "experimental-matrix-reuse")]
//! The page-reusing matrix writer and damage: a damaged recovery journal is
//! refused with every file left as it was, a damaged confirmed page or
//! staged page is refused by the writer instead of being merged into and
//! published again, and the ordinary backend deletes cells.

use std::path::{Path, PathBuf};

use varlit::experimental_matrix::{MatrixOptions, MatrixReader, MatrixReuseError, MatrixWriter};
use varlit::{FormatSpec, MatrixDimensions, MatrixKey, varlit_format};

varlit_format! {
    pub format DamageFormat {
        magic: b"GAPMRUS1"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix Blob(id = 1, dims = [row, col], category = data) { bytes: [u8; 3000], }
        }
    }
}

const ROWS: u64 = 8;
const PAGE: usize = 4096;
const SLOT_HEADER: usize = 64;
const STRIDE: usize = SLOT_HEADER + PAGE;
#[cfg(feature = "__test-fault-injection")]
const JOURNAL_ENTRY: usize = 96;

fn spec() -> FormatSpec {
    DamageFormat::spec().with_growing_matrix_dimension("row", ROWS)
}

fn dims() -> MatrixDimensions {
    MatrixDimensions::from_pairs([("row", ROWS), ("col", 1)])
}

/// A writer that keeps one page: every other page it changes is staged in
/// the work file.
fn opts() -> MatrixOptions {
    MatrixOptions {
        reuse: true,
        rows_per_chunk: ROWS,
        max_chunk_bytes: 4096,
        cache_bytes: 0,
        ..MatrixOptions::default()
    }
}

fn put_all(w: &mut MatrixWriter, value: u8) -> Result<(), MatrixReuseError> {
    for row in 0..ROWS {
        w.put(
            MatrixKey::new(row, 0),
            &Blob {
                bytes: [value; 3000],
            },
        )?;
    }
    Ok(())
}

fn shows(path: &Path, value: u8) {
    let reader = MatrixReader::open(spec(), path, dims(), opts()).unwrap();
    let mut out = Blob { bytes: [0; 3000] };
    for row in 0..ROWS {
        reader.get(MatrixKey::new(row, 0), &mut out).unwrap();
        assert!(out.bytes == [value; 3000], "row {row} is {}", out.bytes[0]);
    }
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

/// The bytes of the primary file and of both sidecars.
fn all_bytes(path: &Path) -> [Vec<u8>; 3] {
    [
        std::fs::read(path).unwrap(),
        std::fs::read(sidecar(path, ".reuse-work")).unwrap(),
        std::fs::read(sidecar(path, ".reuse-journal")).unwrap(),
    ]
}

fn is_invalid<T>(result: &Result<T, MatrixReuseError>, message: &str) -> bool {
    matches!(result, Err(MatrixReuseError::Invalid(found)) if *found == message)
}

/// Flips a payload byte of every page staged in the work file; returns how
/// many there were.
fn damage_staged_pages(path: &Path) -> usize {
    let work = sidecar(path, ".reuse-work");
    let mut bytes = std::fs::read(&work).unwrap();
    let mut damaged = 0;
    let mut at = PAGE;
    while at + STRIDE <= bytes.len() {
        if &bytes[at..at + 8] == b"STRSLOT2" {
            bytes[at + SLOT_HEADER + 1500] ^= 0x10;
            damaged += 1;
        }
        at += STRIDE;
    }
    std::fs::write(&work, &bytes).unwrap();
    damaged
}

/// A confirmed page whose payload is damaged is refused by a writer that
/// would merge a cell into it; the file stays as it was.
#[test]
fn a_put_into_a_damaged_confirmed_page_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut w = MatrixWriter::create(spec(), &path, dims(), opts()).unwrap();
    put_all(&mut w, 1).unwrap();
    w.sync().unwrap();
    put_all(&mut w, 2).unwrap();
    w.sync().unwrap();
    drop(w);
    shows(&path, 2);

    // Every confirmed page of the second publication: a slot header whose
    // generation is 2, followed by its payload.
    let mut bytes = std::fs::read(&path).unwrap();
    let mut damaged = 0;
    let mut at = 3 * PAGE;
    while at + STRIDE <= bytes.len() {
        if &bytes[at..at + 8] == b"STRSLOT2" && bytes[at + 8..at + 16] == 2u64.to_le_bytes() {
            // Past the page of commit bits, which is small and at the front.
            bytes[at + SLOT_HEADER + 4000] ^= 0x01;
            damaged += 1;
        }
        at += STRIDE;
    }
    assert!(damaged >= 6, "{damaged} confirmed pages found");
    std::fs::write(&path, &bytes).unwrap();
    let before = all_bytes(&path);

    let mut w = MatrixWriter::open(spec(), &path, dims(), opts()).unwrap();
    // The first write that meets a damaged page is refused; the writer is
    // of no use after it.
    let mut refused = false;
    for row in 0..ROWS {
        let result = w.put(MatrixKey::new(row, 0), &Blob { bytes: [3; 3000] });
        match result {
            Ok(()) if !refused => {}
            Err(MatrixReuseError::Invalid("page payload checksum")) if !refused => refused = true,
            Err(MatrixReuseError::Poisoned) if refused => {}
            other => panic!("row {row}: {other:?}"),
        }
    }
    assert!(refused, "no write met a damaged page");
    assert!(matches!(w.sync(), Err(MatrixReuseError::Poisoned)));
    drop(w);
    let after = all_bytes(&path);
    assert!(after[0] == before[0], "the primary file changed");
    // A reader refuses the damaged pages too: nothing was laundered.
    let reader = MatrixReader::open(spec(), &path, dims(), opts()).unwrap();
    let mut out = Blob { bytes: [0; 3000] };
    let mut unreadable = 0;
    for row in 0..ROWS {
        match reader.get(MatrixKey::new(row, 0), &mut out) {
            Ok(()) => assert!(out.bytes == [2; 3000], "row {row} changed"),
            Err(MatrixReuseError::Invalid("page payload checksum")) => unreadable += 1,
            Err(other) => panic!("row {row}: {other}"),
        }
    }
    assert!(unreadable > 0);
}

/// A staged page that is damaged is refused when the writer loads it again
/// and when the publication would copy it: the confirmed generation stays.
#[test]
fn a_damaged_staged_page_is_not_reloaded_and_not_published() {
    for reload in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let mut w = MatrixWriter::create(spec(), &path, dims(), opts()).unwrap();
        put_all(&mut w, 1).unwrap();
        w.sync().unwrap();
        put_all(&mut w, 2).unwrap();
        assert!(damage_staged_pages(&path) >= 4);
        if reload {
            let result = put_all(&mut w, 3);
            assert!(is_invalid(&result, "staging checksum"), "{result:?}");
        } else {
            let result = w.sync();
            assert!(is_invalid(&result, "staging checksum"), "{result:?}");
            let again = w.put(MatrixKey::new(0, 0), &Blob { bytes: [4; 3000] });
            assert!(matches!(again, Err(MatrixReuseError::Poisoned)));
        }
        drop(w);
        // The writer that opens the file next shows the confirmed values
        // and goes on.
        let mut w = MatrixWriter::open(spec(), &path, dims(), opts()).unwrap();
        shows(&path, 1);
        put_all(&mut w, 5).unwrap();
        w.sync().unwrap();
        drop(w);
        shows(&path, 5);
    }
}

/// The ordinary backend behind the same writer deletes a cell with the
/// next publication and leaves the others.
#[test]
fn the_ordinary_backend_deletes_a_cell_with_the_next_sync() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let options = MatrixOptions {
        reuse: false,
        ..opts()
    };
    let mut w = MatrixWriter::create(spec(), &path, dims(), options).unwrap();
    put_all(&mut w, 1).unwrap();
    w.sync().unwrap();
    let mut reader = w.reader().unwrap();
    let gone = MatrixKey::new(3, 0);
    w.delete::<Blob>(gone).unwrap();
    let mut out = Blob { bytes: [0; 3000] };
    // Not published yet: the reader's snapshot holds the cell.
    reader.get(gone, &mut out).unwrap();
    assert!(out.bytes == [1; 3000]);
    w.sync().unwrap();
    reader.follow().unwrap();
    assert!(matches!(
        reader.get(gone, &mut out),
        Err(MatrixReuseError::Native(varlit::Error::MatrixNotCommitted))
    ));
    for row in (0..ROWS).filter(|row| *row != 3) {
        reader.get(MatrixKey::new(row, 0), &mut out).unwrap();
        assert!(out.bytes == [1; 3000], "row {row}");
    }
    drop(w);
    let reopened = MatrixReader::open(spec(), &path, dims(), options).unwrap();
    assert!(matches!(
        reopened.get(gone, &mut out),
        Err(MatrixReuseError::Native(varlit::Error::MatrixNotCommitted))
    ));
    reopened.get(MatrixKey::new(4, 0), &mut out).unwrap();
    assert!(out.bytes == [1; 3000]);
    // A written cell takes the place of the deleted one.
    let mut w = MatrixWriter::open(spec(), &path, dims(), options).unwrap();
    w.put(gone, &Blob { bytes: [9; 3000] }).unwrap();
    w.sync().unwrap();
    let reader = w.reader().unwrap();
    reader.get(gone, &mut out).unwrap();
    assert!(out.bytes == [9; 3000]);
}

#[cfg(feature = "__test-fault-injection")]
mod journal_damage {
    use super::*;
    use varlit::experimental_matrix::set_test_hook;

    /// CRC-32 (IEEE), as the journal's checksums are.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        !crc
    }

    /// Makes the last four bytes of `bytes` the checksum of the rest.
    fn seal(bytes: &mut [u8]) {
        let n = bytes.len() - 4;
        let crc = crc32(&bytes[..n]);
        bytes[n..].copy_from_slice(&crc.to_le_bytes());
    }

    /// A file whose third publication stopped at `point`: the recovery
    /// journal holds its intent, the primary file the second publication
    /// and whatever the third wrote before it stopped.
    fn interrupted(path: &Path, point: &'static str) {
        let mut w = MatrixWriter::create(spec(), path, dims(), opts()).unwrap();
        put_all(&mut w, 1).unwrap();
        w.sync().unwrap();
        put_all(&mut w, 2).unwrap();
        w.sync().unwrap();
        put_all(&mut w, 3).unwrap();
        set_test_hook(Some(Box::new(move |reached| {
            if reached == point {
                Err(std::io::Error::other("injected"))
            } else {
                Ok(())
            }
        })));
        let failed = w.sync();
        set_test_hook(None);
        assert!(failed.is_err());
    }

    /// Every kind of damage to the recovery journal of an interrupted
    /// publication is refused by the writer that opens the file, with the
    /// primary file and both sidecars byte for byte what they were. The
    /// undamaged journal then rolls the publication back.
    #[test]
    fn a_damaged_recovery_journal_is_refused_and_every_file_is_left_as_it_was() {
        let intent = "recovery intent is corrupt; file left untouched";
        let extent = "recovery intent extent or generation";
        let entry = "recovery entry checksum or slot";
        type Damage = fn(&mut Vec<u8>);
        let damages: [(&str, Damage, &str); 13] = [
            ("magic", |j| j[0] ^= 0x01, intent),
            ("creation id", |j| j[9] ^= 0x80, intent),
            ("base generation", |j| j[24] ^= 0x01, intent),
            ("entry count", |j| j[40] ^= 0x01, intent),
            ("intent checksum", |j| j[PAGE - 1] ^= 0x01, intent),
            ("one byte short", |j| j.truncate(j.len() - 1), extent),
            (
                "one entry short",
                |j| j.truncate(j.len() - JOURNAL_ENTRY),
                extent,
            ),
            ("one entry more", |j| j.extend([0; JOURNAL_ENTRY]), extent),
            ("first entry", |j| j[PAGE + 3] ^= 0x04, entry),
            // The same fields changed with their checksums made to agree.
            (
                "a generation that does not follow its base",
                |j| {
                    j[32] ^= 0x02;
                    seal(&mut j[..PAGE]);
                },
                extent,
            ),
            (
                "a slot that is neither of a page's two",
                |j| {
                    let last = j.len() - JOURNAL_ENTRY;
                    j[last + 8] = 2;
                    seal(&mut j[last..]);
                },
                entry,
            ),
            (
                "an original header that is not one",
                |j| {
                    let last = j.len() - JOURNAL_ENTRY;
                    j[last + 16 + 9] ^= 0x20;
                    seal(&mut j[last..]);
                },
                "recovery original header",
            ),
            (
                "an original header newer than the base",
                |j| {
                    let last = j.len() - JOURNAL_ENTRY;
                    j[last + 16 + 8] = 9;
                    seal(&mut j[last + 16..last + 80]);
                    seal(&mut j[last..]);
                },
                "recovery original generation",
            ),
        ];
        for point in ["matrix_reuse.intent_durable", "matrix_reuse.slot_written"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("data");
            interrupted(&path, point);
            let journal_path = sidecar(&path, ".reuse-journal");
            let pristine = all_bytes(&path);
            assert_eq!(&pristine[2][..8], b"STRINTN2");
            // The checksum the damages below make agree is the journal's.
            let mut resealed = pristine[2][..PAGE].to_vec();
            seal(&mut resealed);
            assert!(resealed == pristine[2][..PAGE]);
            assert!(pristine[2].len() >= PAGE + 2 * JOURNAL_ENTRY);
            for (name, damage, message) in damages {
                let mut journal = pristine[2].clone();
                damage(&mut journal);
                std::fs::write(&journal_path, &journal).unwrap();
                let opened = MatrixWriter::open(spec(), &path, dims(), opts());
                assert!(
                    is_invalid(&opened, message),
                    "{point}, {name}: {:?}",
                    opened.err()
                );
                let after = all_bytes(&path);
                assert!(after[0] == pristine[0], "{point}, {name}: primary changed");
                assert!(
                    after[1] == pristine[1],
                    "{point}, {name}: work file changed"
                );
                assert!(after[2] == journal, "{point}, {name}: journal changed");
            }
            // As the publication left it, the journal undoes the publication.
            std::fs::write(&journal_path, &pristine[2]).unwrap();
            let mut w = MatrixWriter::open(spec(), &path, dims(), opts()).unwrap();
            shows(&path, 2);
            put_all(&mut w, 4).unwrap();
            w.sync().unwrap();
            drop(w);
            shows(&path, 4);
        }
    }
}

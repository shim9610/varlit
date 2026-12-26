//! Files written by varlit 0.13.7 are read and continued by this build.
//!
//! `fixtures/v0.13.7/*.varlit` were written by the published 0.13.7 crate
//! from the declarations in `support/compat_0_13_7.rs` (the generator is in
//! `fixtures/v0.13.7/README.md`): a matrix published through the ring, a
//! `single_barrier` transaction log and a plain `transaction_marker` log.
//! This build must compute the schema hashes 0.13.7 computed, read every
//! record, and write to the same files.

#[path = "support/compat_0_13_7.rs"]
mod formats;

use std::path::{Path, PathBuf};

use formats::{barrier, marker, matrix};
use varlit::{MatrixKey, VarlitEmpty};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0.13.7")
        .join(format!("{name}.varlit"))
}

/// A copy of the fixture `name` to write to.
fn copied(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = dir.path().join(format!("{name}.varlit"));
    std::fs::copy(fixture(name), &path).expect("copy the fixture");
    path
}

/// The payload magic of every commit marker in `bytes`, in file order.
fn marker_magics(bytes: &[u8]) -> Vec<[u8; 4]> {
    const HEADER_LEN: usize = 32;
    let mut found = Vec::new();
    for at in HEADER_LEN..bytes.len().saturating_sub(3) {
        let header = at - HEADER_LEN;
        let magic: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
        if bytes[header..header + 4] == 0xFFFF_FFF9u32.to_le_bytes()
            && matches!(&magic, b"VCMT" | b"VCM2" | b"VCM3" | b"VCM4")
        {
            found.push(magic);
        }
    }
    found
}

#[test]
fn the_declarations_hash_as_0_13_7_hashed_them() {
    assert_eq!(matrix::Compat::spec().schema_hash(), 0xa6e6_151d_8fe6_077e);
    assert_eq!(barrier::Compat::spec().schema_hash(), 0x5e5d_d163_d3b8_48b0);
    assert_eq!(marker::Compat::spec().schema_hash(), 0x9bf5_56ab_6064_2ed9);
}

fn check_cells(file: &varlit::VarlitFile, rewritten: &[u64]) -> varlit::Result<()> {
    let mut cell = matrix::Cell::empty();
    for row in 0..matrix::ROWS {
        for col in 0..matrix::COLS {
            let read = file.read_matrix_cell(MatrixKey::new(row, col), &mut cell);
            if rewritten.contains(&row) {
                read?;
                assert_eq!(
                    cell.value,
                    matrix::value(row, col, 9),
                    "row {row} col {col}"
                );
            } else if matrix::written(row) {
                read?;
                assert_eq!(
                    cell.value,
                    matrix::value(row, col, 1),
                    "row {row} col {col}"
                );
            } else {
                assert!(read.is_err(), "row {row} col {col} was never committed");
            }
        }
    }
    Ok(())
}

fn notes(file: &varlit::VarlitFile) -> varlit::Result<Vec<u64>> {
    let (mut payload, mut out) = (Vec::new(), vec![matrix::Note::empty(); 256]);
    let page = file.blocks::<matrix::Note>(&mut payload, &mut out)?;
    Ok(out[..page.filled].iter().map(|note| note.at).collect())
}

#[test]
fn a_matrix_file_is_read_and_continued() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = copied(&dir, matrix::NAME);
    let mut written_notes = Vec::new();
    for round in 0..2 {
        for row in (0..matrix::ROWS).filter(|row| matrix::written(*row)) {
            written_notes.push(round * 100 + row);
        }
    }

    let reader = matrix::Compat::spec().open_readonly(&path)?;
    check_cells(&reader, &[])?;
    assert_eq!(notes(&reader)?, written_notes);
    drop(reader);
    assert_eq!(
        std::fs::read(&path).expect("read"),
        std::fs::read(fixture(matrix::NAME)).expect("read"),
        "a read-only open wrote to the file"
    );

    // A row that was written and one that never was, and a log record.
    let rewritten = [0, 7];
    let mut writer = matrix::Compat::spec().open_writer(&path)?;
    for row in rewritten {
        for col in 0..matrix::COLS {
            let key = MatrixKey::new(row, col);
            writer.write_matrix_cell(
                key,
                &matrix::Cell {
                    value: matrix::value(row, col, 9),
                },
            )?;
            writer.commit_matrix_cell::<matrix::Cell>(key)?;
        }
    }
    writer.push(&matrix::Note { at: 9_000 })?;
    writer.sync()?;
    drop(writer);
    written_notes.push(9_000);

    let reader = matrix::Compat::spec().open_readonly(&path)?;
    check_cells(&reader, &rewritten)?;
    assert_eq!(notes(&reader)?, written_notes);
    Ok(())
}

fn barrier_steps(file: &varlit::VarlitFile) -> varlit::Result<Vec<(u64, String)>> {
    let (mut payload, mut out) = (Vec::new(), vec![barrier::Entry::empty(); 256]);
    let page = file.blocks::<barrier::Entry>(&mut payload, &mut out)?;
    Ok(out[..page.filled]
        .iter()
        .map(|entry| (entry.step, entry.text.clone()))
        .collect())
}

#[test]
fn a_single_barrier_log_is_read_and_continued() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = copied(&dir, barrier::NAME);
    let total = barrier::TRANSACTIONS * barrier::PER_TRANSACTION;
    let mut expected: Vec<(u64, String)> = (0..total)
        .map(barrier::entry)
        .map(|entry| (entry.step, entry.text))
        .collect();

    let reader = barrier::Compat::spec().open_readonly(&path)?;
    reader.verify_all()?;
    assert_eq!(barrier_steps(&reader)?, expected);
    drop(reader);
    let before = marker_magics(&std::fs::read(&path).expect("read"));
    assert_eq!(before.len() as u64, barrier::TRANSACTIONS);
    assert!(before.iter().all(|magic| magic == b"VCM2"));

    let mut writer = barrier::Compat::open_writer(&path)?;
    for step in [total, total + 1] {
        writer.push_entry(&barrier::entry(step))?;
        writer.flush()?;
        writer.sync()?;
        let entry = barrier::entry(step);
        expected.push((entry.step, entry.text));
    }
    drop(writer);

    let reader = barrier::Compat::spec().open_readonly(&path)?;
    reader.verify_all()?;
    assert_eq!(barrier_steps(&reader)?, expected);
    let after = marker_magics(&std::fs::read(&path).expect("read"));
    assert_eq!(after.len(), before.len() + 2);
    assert!(after.iter().all(|magic| magic == b"VCM2"));
    Ok(())
}

fn marker_steps(file: &varlit::VarlitFile) -> varlit::Result<Vec<(u64, String)>> {
    let (mut payload, mut out) = (Vec::new(), vec![marker::Entry::empty(); 256]);
    let page = file.blocks::<marker::Entry>(&mut payload, &mut out)?;
    Ok(out[..page.filled]
        .iter()
        .map(|entry| (entry.step, entry.text.clone()))
        .collect())
}

/// A file whose markers are the bare `VCMT` of 0.13 is continued with the
/// marker that names a proven end: the bare one says nothing of what a
/// barrier covered. The markers 0.13 wrote stay as they are.
#[test]
fn a_transaction_marker_log_is_read_and_continued_with_proven_ends() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = copied(&dir, marker::NAME);
    let total = marker::TRANSACTIONS * marker::PER_TRANSACTION;
    let mut expected: Vec<(u64, String)> = (0..total)
        .map(marker::entry)
        .map(|entry| (entry.step, entry.text))
        .collect();

    let reader = marker::Compat::spec().open_readonly(&path)?;
    reader.verify_all()?;
    assert_eq!(marker_steps(&reader)?, expected);
    drop(reader);
    let before = marker_magics(&std::fs::read(&path).expect("read"));
    assert_eq!(before.len() as u64, marker::TRANSACTIONS);
    assert!(before.iter().all(|magic| magic == b"VCMT"));

    let mut writer = marker::Compat::open_writer(&path)?;
    writer.push_entry(&marker::entry(total))?;
    writer.commit()?;
    writer.sync()?;
    writer.push_entry(&marker::entry(total + 1))?;
    writer.commit_durable()?;
    // Not committed: the next open cuts it.
    writer.push_entry(&marker::entry(total + 2))?;
    writer.sync()?;
    drop(writer);
    for step in [total, total + 1] {
        let entry = marker::entry(step);
        expected.push((entry.step, entry.text));
    }

    drop(marker::Compat::open_writer(&path)?);
    let reader = marker::Compat::spec().open_readonly(&path)?;
    reader.verify_all()?;
    assert_eq!(marker_steps(&reader)?, expected);
    drop(reader);
    let after = marker_magics(&std::fs::read(&path).expect("read"));
    assert_eq!(after.len(), before.len() + 2);
    assert_eq!(after[..before.len()], before[..]);
    assert!(
        after[before.len()..].iter().all(|magic| magic == b"VCM4"),
        "{after:?}"
    );
    Ok(())
}

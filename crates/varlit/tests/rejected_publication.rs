//! A publication that a writer's recovery rejected stays rejected.
//!
//! A `sync` of log records into a shared log region pays one barrier: the
//! record bytes, the frame of checks and the commit frame are pending
//! together, and a crash may keep the frames and lose some of the bytes.
//! The writer that opens the file next reads the bytes back, finds they do
//! not match and adopts the publication before. These tests build that file
//! on disk, then let the next writer push the same records again without a
//! `sync`, and require every later open to show the publication before: the
//! frames of the rejected one must not count once its bytes are there.

use std::path::Path;

use varlit::{FormatSpec, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Sim {
        magic: b"REJECTED";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) {
                rho: f64,
            }
            variable Particles(id = 2, key = [cell]) {
                cell: u64,
                xs: Vec<f32>,
            }
            variable Event(id = 3) {
                step: u64,
                what: Vec<u8>,
            }
        }
    }
}

fn spec() -> FormatSpec {
    Sim::spec()
}

fn dims() -> MatrixDimensions {
    MatrixDimensions::from_pairs([("cell", 64), ("one", 1)])
}

/// A payload of `len` bytes, none zero, that depends on `seed` and on each
/// position.
fn body(seed: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|at| (seed.wrapping_mul(31).wrapping_add(at as u64 * 7) % 251) as u8 + 1)
        .collect()
}

fn event(step: u64) -> Event {
    Event {
        step,
        what: body(step, 900),
    }
}

/// The steps of every `Event` a handle shows, in file order.
fn steps(file: &varlit::VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out = Vec::new();
    let mut page = vec![Event::empty(); 3];
    let mut payload = Vec::new();
    let mut from = None;
    loop {
        let got = match from {
            None => file.blocks::<Event>(&mut payload, &mut page)?,
            Some(from) => file.blocks_from::<Event>(from, &mut payload, &mut page)?,
        };
        for event in &page[..got.filled] {
            assert_eq!(event.what, body(event.step, 900), "a torn record");
            out.push(event.step);
        }
        match got.next {
            Some(next) => from = Some(next),
            None => return Ok(out),
        }
    }
}

/// Where `needle` is in `bytes`: it must be there once.
fn find(bytes: &[u8], needle: &[u8]) -> usize {
    let mut found = bytes
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(at, _)| at);
    let at = found.next().expect("the bytes are in the file");
    assert!(found.next().is_none(), "the bytes are in the file twice");
    at
}

/// The file a crash leaves when the publication that took the file from
/// `before` to `after` kept its frames and lost the bytes of `lost`: the
/// ring header slots are those of `before` (the header that names a
/// publication is written after its barrier), and where `lost` was written
/// the file holds what it held before.
fn crashed(before: &[u8], after: &[u8], lost: &[u8]) -> Vec<u8> {
    assert_eq!(
        before.len(),
        after.len(),
        "the publication appended nothing"
    );
    let mut file = after.to_vec();
    let mut slots = 0;
    for at in 0..after.len() - 4 {
        // Two header slots of 128 bytes at the start of each ring record.
        if &after[at..at + 4] == b"VRNG" {
            file[at..at + 128].copy_from_slice(&before[at..at + 128]);
            slots += 1;
        }
    }
    assert_eq!(slots, 2, "one ring of two header slots");
    let at = find(after, lost);
    assert_ne!(before[at..at + lost.len()], *lost);
    file[at..at + lost.len()].copy_from_slice(&before[at..at + lost.len()]);
    file
}

/// Builds, at `path`, a file whose newest publication (one record, and a
/// matrix cell and a keyed value staged through the ring when `staged`)
/// crashed with its frames kept and the record's payload lost. Two records
/// are published before it.
fn rejected_file(path: &Path, scratch: &Path, staged: bool) -> varlit::Result<()> {
    let mut writer = spec().create_writer_with_dims(scratch, dims())?;
    writer.push(&event(1))?;
    writer.put_matrix_cell(MatrixKey::new(5, 0), &Field { rho: 1.0 })?;
    writer.put_keyed(&Particles {
        cell: 9,
        xs: vec![1.0],
    })?;
    writer.sync()?;
    writer.push(&event(2))?;
    writer.sync()?;
    let before = std::fs::read(scratch)?;
    let barriers = writer.file().storage_stats()?.barriers;
    writer.push(&event(3))?;
    if staged {
        writer.put_matrix_cell(MatrixKey::new(5, 0), &Field { rho: 2.0 })?;
    }
    writer.sync()?;
    assert_eq!(
        writer.file().storage_stats()?.barriers - barriers,
        1,
        "a publication of one barrier, its record bytes under a check"
    );
    let after = std::fs::read(scratch)?;
    drop(writer);
    std::fs::write(path, crashed(&before, &after, &body(3, 900)))?;
    Ok(())
}

fn cell(file: &varlit::VarlitFile) -> varlit::Result<f64> {
    let mut field = Field::empty();
    file.read_matrix_cell(MatrixKey::new(5, 0), &mut field)?;
    Ok(field.rho)
}

fn replayed_records_do_not_publish(staged: bool) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (scratch, first, second) = (
        dir.path().join("scratch"),
        dir.path().join("first"),
        dir.path().join("second"),
    );
    rejected_file(&first, &scratch, staged)?;
    // A reader shows the publication before, and writes nothing.
    let at_crash = std::fs::read(&first)?;
    {
        let reader = spec().open_reader(&first)?;
        assert_eq!(steps(reader.file())?, [1, 2]);
        assert_eq!(cell(reader.file())?, 1.0);
    }
    assert!(std::fs::read(&first)? == at_crash, "a reader wrote");
    // The writer that opens the file rejects the publication, pushes the
    // same record again, to the same end, and stops before its sync.
    {
        let mut writer = spec().open_writer(&first)?;
        assert_eq!(steps(writer.file())?, [1, 2], "the record is torn");
        assert_eq!(cell(writer.file())?, 1.0);
        writer.push(&event(3))?;
        // What the file holds now is what a crash here leaves at most.
        std::fs::copy(&first, &second)?;
    }
    // The record's bytes are whole in the file now.
    let now = std::fs::read(&second)?;
    find(&now, &body(3, 900));
    {
        let reader = spec().open_reader(&second)?;
        assert_eq!(steps(reader.file())?, [1, 2], "a reader");
        assert_eq!(cell(reader.file())?, 1.0);
    }
    let mut writer = spec().open_writer(&second)?;
    assert_eq!(
        steps(writer.file())?,
        [1, 2],
        "a publication no writer made was adopted"
    );
    assert_eq!(cell(writer.file())?, 1.0, "and the cell it staged");
    // The writer goes on and publishes its own.
    writer.push(&event(4))?;
    writer.sync()?;
    drop(writer);
    for reader in [spec().open_reader(&second)?, spec().open_reader(&second)?] {
        assert_eq!(steps(reader.file())?, [1, 2, 4]);
        assert_eq!(cell(reader.file())?, 1.0);
    }
    let writer = spec().open_recover_writer(&second)?;
    assert_eq!(steps(writer.file())?, [1, 2, 4]);
    Ok(())
}

#[test]
fn log_records_of_a_rejected_publication_do_not_appear_when_replayed() -> varlit::Result<()> {
    replayed_records_do_not_publish(false)
}

#[test]
fn a_cell_a_rejected_publication_staged_does_not_appear_when_its_records_are_replayed()
-> varlit::Result<()> {
    replayed_records_do_not_publish(true)
}

/// The same through `open_recover_writer`, and the rejection is paid for
/// once: every writer's open pays two barriers around clearing the ring's free
/// space (issue #121), and the open that rejects pays one more.
#[test]
fn a_recovering_writer_rejects_once_and_pays_one_more_barrier() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (scratch, first, second) = (
        dir.path().join("scratch"),
        dir.path().join("first"),
        dir.path().join("second"),
    );
    rejected_file(&first, &scratch, true)?;
    // The counters are those of the engines the handle has opened: a push
    // opens them.
    {
        let mut writer = spec().open_recover_writer(&first)?;
        assert_eq!(steps(writer.file())?, [1, 2]);
        writer.push(&event(3))?;
        assert_eq!(writer.file().storage_stats()?.barriers, 3, "rejected");
        std::fs::copy(&first, &second)?;
    }
    let mut writer = spec().open_recover_writer(&second)?;
    assert_eq!(steps(writer.file())?, [1, 2]);
    assert_eq!(cell(writer.file())?, 1.0);
    writer.push(&event(3))?;
    assert_eq!(
        writer.file().storage_stats()?.barriers,
        2,
        "nothing to reject"
    );
    drop(writer);
    // A file closed cleanly: its writer's open pays only the clearing.
    let mut writer = spec().open_writer(&scratch)?;
    assert_eq!(steps(writer.file())?, [1, 2, 3]);
    writer.push(&event(4))?;
    assert_eq!(writer.file().storage_stats()?.barriers, 2, "a clean open");
    Ok(())
}

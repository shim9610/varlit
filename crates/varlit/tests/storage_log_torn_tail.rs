//! A format with keyed storage or a matrix and no block that goes to the log
//! keeps an append log that holds storage and little else. Its write-ahead
//! ring names the length of the file that is acknowledged, so a power loss
//! among later appends leaves a file every open accepts, and damage to what a
//! `sync` acknowledged is still refused.

use std::path::Path;

use varlit::{Error, MatrixDimensions, MatrixKey, VarlitFile, varlit_format};

varlit_format! {
    pub format Keyed {
        magic: b"STORLOG1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        blocks {
            variable Note(id = 2, key = [id]) {
                id: u64,
                body: Vec<u8>,
            }
        }
    }
}

varlit_format! {
    pub format Joint {
        magic: b"STORLOG2";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        dims {
            row: u32,
            col: u32,
        }
        commit: cell_bitmap {
            keyspace = [row, col];
            categories = [data];
        };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = data, tile = [4, 4]) {
                value: u64,
            }
            variable Text(id = 2, key = [id]) {
                id: u64,
                body: Vec<u8>,
            }
        }
    }
}

const HEADER: usize = 32;

fn note(id: u64, len: usize) -> Note {
    Note {
        id,
        body: vec![id as u8; len],
    }
}

/// The records of the log from the first storage record on, as
/// `(offset, end)`.
fn records(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut at = (0..bytes.len() - HEADER)
        .find(|&at| bytes[at..].starts_with(&[0xF3, 0xFF, 0xFF, 0xFF]))
        .expect("a storage record");
    let mut found = Vec::new();
    while at + HEADER <= bytes.len() {
        let len = u64::from_le_bytes(bytes[at + 16..at + 24].try_into().expect("8 bytes"));
        let end = at + HEADER + usize::try_from(len).expect("fits");
        found.push((at, end));
        at = end;
    }
    found
}

/// A file with note 1 acknowledged, and its bytes with several storage
/// appends of a later step that never published.
fn crashed(path: &Path) -> varlit::Result<(usize, Vec<u8>)> {
    let mut writer = Keyed::spec().create_writer(path)?;
    writer.put_keyed(&note(1, 100))?;
    writer.sync()?;
    let acknowledged = std::fs::metadata(path)?.len() as usize;
    for id in 2..14 {
        writer.put_keyed(&note(id, 200_000))?;
    }
    let bytes = std::fs::read(path)?;
    std::mem::forget(writer);
    Ok((acknowledged, bytes))
}

fn shows_note_one(file: &VarlitFile) -> varlit::Result<bool> {
    let mut read = note(0, 0);
    Ok(file.get_keyed::<Note>(&1, &mut read)? && read.body == vec![1; 100])
}

#[test]
fn a_storage_append_lost_before_an_intact_one_is_cut_from_an_append_log() -> varlit::Result<()> {
    assert!(!Keyed::spec().log_region_by_default());
    let dir = tempfile::tempdir()?;
    let (acknowledged, bytes) = crashed(&dir.path().join("made.varlit"))?;
    let later: Vec<_> = records(&bytes)
        .into_iter()
        .filter(|&(at, _)| at >= acknowledged)
        .collect();
    assert!(later.len() >= 2, "{later:?}");
    for (index, &(at, _)) in later.iter().enumerate() {
        let mut lost = bytes.clone();
        lost[at..at + HEADER].fill(0);
        let path = dir.path().join(format!("lost{index}.varlit"));
        std::fs::write(&path, &lost)?;
        assert!(shows_note_one(Keyed::spec().open_reader(&path)?.file())?);
        // The strict recovery policy: the writer cuts it all the same.
        let mut writer = Keyed::spec().open_writer(&path)?;
        assert!(shows_note_one(writer.file())?);
        writer.put_keyed(&note(2, 300_000))?;
        writer.close()?;
        let reader = Keyed::spec().open_reader(&path)?;
        assert!(shows_note_one(reader.file())?);
        let mut read = note(0, 0);
        assert!(reader.file().get_keyed::<Note>(&2, &mut read)?);
        assert_eq!(read.body.len(), 300_000);
    }
    Ok(())
}

/// Metadata goes to the log beside the storage, and the ring does not publish
/// it: the sync that acknowledges it records the file's length first, with
/// and without a keyed change beside it.
#[test]
fn damage_to_acknowledged_metadata_of_a_storage_log_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    for keyed_too in [false, true] {
        let path = dir.path().join(format!("meta{keyed_too}.varlit"));
        let mut writer = Keyed::spec().create_writer(&path)?;
        writer.put_keyed(&note(1, 100))?;
        writer.sync()?;
        let before = std::fs::metadata(&path)?.len() as usize;
        writer.write_metadata("who", b"acknowledged")?;
        if keyed_too {
            writer.put_keyed(&note(2, 100))?;
        }
        let barriers = writer.file().storage_stats()?.barriers;
        writer.sync()?;
        assert!(writer.file().storage_stats()?.barriers > barriers);
        // Only the sync after an append of its own pays for it.
        let barriers = writer.file().storage_stats()?.barriers;
        writer.sync()?;
        assert_eq!(writer.file().storage_stats()?.barriers, barriers);
        writer.close()?;

        let good = std::fs::read(&path)?;
        assert_eq!(records(&good).last().map(|&(at, _)| at), Some(before));
        for zeroed in [HEADER, good.len() - before] {
            let mut damaged = good.clone();
            damaged[before..before + zeroed].fill(0);
            std::fs::write(&path, &damaged)?;
            for result in [
                Keyed::spec().open_writer(&path).map(drop),
                Keyed::spec().open_recover_writer(&path).map(drop),
            ] {
                assert!(
                    matches!(
                        result,
                        Err(Error::CorruptTail { .. } | Error::ChecksumMismatch { .. })
                    ),
                    "{result:?}"
                );
            }
            assert!(std::fs::read(&path)? == damaged, "nothing was cut");
        }
        std::fs::write(&path, &good)?;
        let reader = Keyed::spec().open_reader(&path)?;
        assert_eq!(
            reader.metadata("who")?.as_deref(),
            Some(&b"acknowledged"[..])
        );
    }
    Ok(())
}

/// The header that names the file's length is written after the first `sync`'s
/// barrier. A power loss that loses it leaves the header the ring was created
/// with, and the published frames tell the length.
#[test]
fn the_first_publication_tells_the_length_without_its_header() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("first.varlit");
    let dims = MatrixDimensions::from_pairs([("row", 8), ("col", 8)]);
    let mut writer = Joint::spec().create_writer_with_dims(&path, dims)?;
    writer.put_matrix_cell(MatrixKey::new(1, 1), &Cell { value: 7 })?;
    writer.sync()?;
    let mut bytes = std::fs::read(&path)?;
    std::mem::forget(writer);
    let slot = (0..bytes.len() - 128)
        .find(|&at| bytes[at..].starts_with(b"VRNG"))
        .expect("a ring header");
    let seq = |at: usize| u64::from_le_bytes(bytes[at + 8..at + 16].try_into().expect("8 bytes"));
    let newest = if bytes[slot + 128..].starts_with(b"VRNG") && seq(slot + 128) > seq(slot) {
        slot + 128
    } else {
        slot
    };
    bytes[newest..newest + 128].fill(0);
    let acknowledged = bytes.len();
    bytes.extend_from_slice(&[0; 124]);
    let path = dir.path().join("lost.varlit");
    std::fs::write(&path, &bytes)?;
    let writer = Joint::spec().open_writer(&path)?;
    let mut cell = Cell { value: 0 };
    writer
        .file()
        .read_matrix_cell(MatrixKey::new(1, 1), &mut cell)?;
    assert_eq!(cell.value, 7);
    assert_eq!(std::fs::metadata(&path)?.len() as usize, acknowledged);
    Ok(())
}

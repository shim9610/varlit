//! A stream file converts into a native file of a commit-marker format.
//!
//! `VarlitFile::convert_from_stream` copies every confirmed record, deletes
//! included, through the target's write path, and leaves out the stream's
//! sync markers and creation nonce. A target that would read the bytes
//! differently is refused before anything is written.

#![allow(deprecated)] // exercises the deprecated stream handles

use std::path::Path;

use varlit::{Error, StreamOptions, VarlitFile, VarlitStreamWriter, varlit_format};

#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct User {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    name: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    text: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 2, version = 2, kind = "variable")]
struct NoteV2 {
    #[varlit(field_id = 1)]
    text: Vec<u8>,
}

varlit_format! {
    pub struct Streamed {
        magic: b"CONVSTRM";
        version: 1;
        endian: little;
        commit: record_footer;
        integrity: crc32_with_header;
        blocks: [User, Note];
    }
}

varlit_format! {
    pub struct Marked {
        magic: b"CONVMARK";
        version: 1;
        endian: little;
        schema_hash: computed;
        commit: transaction_marker(explicit, single_barrier);
        integrity: crc32_with_header;
        blocks: [User, Note];
    }
}

varlit_format! {
    pub struct Chained {
        magic: b"CONVCHAI";
        version: 1;
        endian: little;
        index: keyed_offset_chain;
        commit: transaction_marker(explicit, single_barrier);
        integrity: crc32_with_header;
        blocks: [User, Note];
    }
}

varlit_format! {
    pub struct Renamed {
        magic: b"CONVRNMD";
        version: 1;
        endian: little;
        commit: transaction_marker(explicit, single_barrier);
        integrity: crc32_with_header;
        blocks: [User, NoteV2];
    }
}

fn user(id: u64, len: usize) -> User {
    User {
        id,
        name: (0..len).map(|i| (i as u64 ^ id) as u8).collect(),
    }
}

/// Writes users 0..40 (one of them a megabyte long), a note after every
/// tenth, deletes users 3 and 7, and syncs several times.
fn write_stream(path: &Path) -> varlit::Result<()> {
    let mut writer = VarlitStreamWriter::create(Streamed::spec(), path, StreamOptions::default())?;
    for id in 0..40 {
        let len = if id == 20 { 1 << 20 } else { 1 + id as usize };
        writer.push_info(&user(id, len))?;
        if id % 10 == 9 {
            writer.push_info(&Note {
                text: format!("after {id}").into_bytes(),
            })?;
            writer.sync()?;
        }
    }
    writer.delete_with_prev_key_info::<User>(&3, None)?;
    writer.delete_with_prev_key_info::<User>(&7, None)?;
    writer.sync()
}

#[test]
fn every_confirmed_record_arrives_in_order() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (source, target) = (dir.path().join("s.varlit"), dir.path().join("m.varlit"));
    write_stream(&source)?;
    // Appended after the last sync: not confirmed, so not converted.
    {
        let mut writer =
            VarlitStreamWriter::open(Streamed::spec(), &source, StreamOptions::default())?;
        writer.push_info(&user(99, 4))?;
        writer.flush()?;
        // A stream writer's drop syncs nothing, so the flushed record stays
        // behind the last sync marker. Dropping it, rather than leaking it,
        // also releases its buffers and lock.
        drop(writer);
    }
    let mut payload = Vec::new();
    let report = VarlitFile::convert_from_stream(
        Streamed::spec(),
        &source,
        Marked::spec(),
        &target,
        &mut payload,
    )?;
    assert_eq!((report.records, report.tombstones), (44, 2));
    assert!(report.skipped >= 5, "the nonce and the sync markers");

    let reader = Marked::spec().open_reader(&target)?;
    reader.verify_all()?;
    let mut entries = Vec::new();
    reader.block_entries_into::<User>(&mut entries)?;
    assert_eq!(entries.len(), 40);
    let mut scratch = Vec::new();
    for (id, entry) in entries.iter().enumerate() {
        let mut out = user(0, 0);
        reader.decode_block_into(entry, &mut scratch, &mut out)?;
        let len = if id == 20 { 1 << 20 } else { 1 + id };
        assert_eq!(out, user(id as u64, len));
    }
    let mut notes = Vec::new();
    reader.block_entries_into::<Note>(&mut notes)?;
    assert_eq!(notes.len(), 4);
    // The deletes arrived: the latest value per key leaves out 3 and 7.
    let live = reader.keyed_blocks::<User>()?;
    assert_eq!(live.len(), 38);
    let mut out = user(0, 0);
    assert!(!live.get(&3, &mut out)? && !live.get(&7, &mut out)?);
    assert!(!live.get(&99, &mut out)?);
    assert!(live.get(&8, &mut out)?);
    assert_eq!(out, user(8, 9));
    Ok(())
}

#[test]
fn an_existing_target_is_not_overwritten() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (source, target) = (dir.path().join("s.varlit"), dir.path().join("m.varlit"));
    write_stream(&source)?;
    std::fs::write(&target, b"keep")?;
    let result = VarlitFile::convert_from_stream(
        Streamed::spec(),
        &source,
        Marked::spec(),
        &target,
        &mut Vec::new(),
    );
    assert!(result.is_err());
    assert_eq!(std::fs::read(&target)?, b"keep");
    Ok(())
}

#[test]
fn a_target_that_reads_a_block_differently_is_refused_before_writing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (source, target) = (dir.path().join("s.varlit"), dir.path().join("m.varlit"));
    write_stream(&source)?;
    let result = VarlitFile::convert_from_stream(
        Streamed::spec(),
        &source,
        Renamed::spec(),
        &target,
        &mut Vec::new(),
    );
    assert!(
        matches!(result, Err(Error::InvalidFormatSpec(_))),
        "{result:?}"
    );
    assert!(!target.exists());
    Ok(())
}

#[test]
fn deletes_cannot_be_copied_into_a_keyed_chain() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (source, target) = (dir.path().join("s.varlit"), dir.path().join("m.varlit"));
    write_stream(&source)?;
    let result = VarlitFile::convert_from_stream(
        Streamed::spec(),
        &source,
        Chained::spec(),
        &target,
        &mut Vec::new(),
    );
    assert!(
        matches!(result, Err(Error::KeyedChainRequiresKeyedApi { .. })),
        "{result:?}"
    );
    Ok(())
}

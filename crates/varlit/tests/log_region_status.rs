//! A reader of a file whose log is a region: what `snapshot_status` reports
//! before `follow` adopts a publication, what an open with tighter read
//! limits refuses, and what an open finds when the region's tail entry,
//! read in place after a checkpoint where no checksum covers it, does not
//! agree with the records it names.

use varlit::{Error, LogStorage, MatrixDimensions, ReadLimits, Result, VarlitFile, varlit_format};

varlit_format! {
    pub format Journal {
        magic: b"RGNSTAT1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        blocks {
            variable Note(id = 1) { text: String, }
            fixed Tick(id = 2) { at: u64, }
        }
    }
}

mod ledger {
    use varlit::varlit_format;
    varlit_format! {
        pub format Ledger {
            magic: b"RGNSTAT2";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            blocks {
                variable Balance(id = 1, key = [account]) { account: u64, note: Vec<u8>, }
                fixed Ev(id = 2) { step: u64, at: u64, }
            }
        }
    }
}

mod sim {
    use varlit::varlit_format;
    varlit_format! {
        pub format Sim {
            magic: b"RGNSTAT3";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) { rho: f64, }
                variable Particles(id = 2, key = [cell]) { cell: u64, xs: Vec<f32>, }
                fixed Ev(id = 4) { step: u64, at: u64, }
            }
        }
    }
}

fn ticks(file: &VarlitFile) -> Result<Vec<u64>> {
    let mut all = Vec::new();
    file.decode_blocks_into::<Tick>(&mut all)?;
    Ok(all.into_iter().map(|t| t.at).collect())
}

/// Asserts that `status` announces exactly what `follow` then adopts.
fn status_matches_follow(file: &mut VarlitFile, records: u64, what: &str) -> Result<()> {
    let status = file.snapshot_status()?;
    assert_eq!(status.records_behind, records, "{what}: records behind");
    let before = file.committed_len();
    assert_eq!(status.committed_len, before, "{what}: committed length");
    let grown = file.follow()?;
    assert_eq!(status.bytes_behind, grown, "{what}: bytes behind");
    let after = file.snapshot_status()?;
    assert_eq!(
        (after.records_behind, after.bytes_behind),
        (0, 0),
        "{what}: caught up"
    );
    Ok(())
}

#[test]
fn snapshot_status_reports_what_follow_adopts() -> Result<()> {
    let dir = tempfile::tempdir()?;

    let path = dir.path().join("journal");
    let mut writer = Journal::create_writer(&path)?;
    assert!(matches!(writer.spec().log_storage(), LogStorage::Region));
    writer.push_tick(&Tick { at: 0 })?;
    writer.sync()?;
    let mut reader = Journal::spec().open_readonly(&path)?;
    for at in 1..4 {
        writer.push_tick(&Tick { at })?;
    }
    writer.sync()?;
    status_matches_follow(&mut reader, 3, "log-only")?;
    assert_eq!(ticks(&reader)?, [0, 1, 2, 3]);

    // A checkpoint past the reader's snapshot: the ring no longer keeps
    // what follows it, and the status reads the region in place.
    for at in 4..200 {
        writer.push_tick(&Tick { at })?;
        writer.sync()?;
    }
    writer.inner_mut().checkpoint()?;
    for at in 200..203 {
        writer.push_tick(&Tick { at })?;
        writer.sync()?;
    }
    status_matches_follow(&mut reader, 199, "log-only after a checkpoint")?;
    assert_eq!(ticks(&reader)?, (0..203).collect::<Vec<_>>());

    // One publication larger than the ring holds at once.
    let big = "y".repeat(4000);
    for i in 0..300 {
        writer.push_note(&Note {
            text: format!("{i}{big}"),
        })?;
    }
    writer.sync()?;
    status_matches_follow(&mut reader, 300, "log-only, one large publication")?;

    let path = dir.path().join("ledger");
    let mut writer = ledger::Ledger::spec().create_writer(&path)?;
    writer.push(&ledger::Ev { step: 0, at: 0 })?;
    writer.sync()?;
    let mut reader = ledger::Ledger::spec().open_readonly(&path)?;
    for step in 1..4 {
        writer.push(&ledger::Ev { step, at: step })?;
    }
    writer.sync()?;
    status_matches_follow(&mut reader, 3, "keyed")?;

    let path = dir.path().join("sim");
    let dims = MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let mut writer = sim::Sim::spec().create_writer_with_dims(&path, dims)?;
    writer.push(&sim::Ev { step: 0, at: 0 })?;
    writer.sync()?;
    let mut reader = sim::Sim::spec().open_readonly(&path)?;
    for step in 1..4 {
        writer.push(&sim::Ev { step, at: step })?;
    }
    writer.sync()?;
    status_matches_follow(&mut reader, 3, "matrix")?;
    Ok(())
}

/// Read limits too tight for the file's ring keep a new file on the append
/// log, but they do not change the form an existing file was written in: it
/// opens as a region file, whose ring the limit refuses, instead of being
/// read against the schema hash of the other form.
#[test]
fn tighter_limits_refuse_a_region_file_by_its_ring() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("journal");
    let mut writer = Journal::create_writer(&path)?;
    writer.push_tick(&Tick { at: 0 })?;
    writer.sync()?;
    drop(writer);
    let limits = ReadLimits::STANDARD.with_max_record_payload_len(16 * 1024);
    let refused = Journal::spec().open_readonly_with_limits(&path, limits);
    assert!(
        matches!(
            refused,
            Err(Error::InvalidFormatSpec(
                "the write-ahead ring is larger than the record payload limit"
            ))
        ),
        "{refused:?}"
    );
    // A new file under those limits keeps the append log, and opens again.
    let path = dir.path().join("journal_limited");
    let mut writer = Journal::spec().create_writer_with_limits(&path, limits)?;
    assert!(matches!(writer.spec().log_storage(), LogStorage::Linear));
    writer.push(&Tick { at: 1 })?;
    writer.sync()?;
    drop(writer);
    let file = Journal::spec().open_readonly_with_limits(&path, limits)?;
    assert_eq!(ticks(&file)?, [1]);
    Ok(())
}

fn find(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    hay.windows(needle.len())
        .enumerate()
        .filter(|(_, w)| *w == needle)
        .map(|(i, _)| i)
        .collect()
}

/// Writes three ticks, checkpoints them in place, and adds `delta` to word
/// `word` of the shared region's tail entry (end, records, newest start,
/// newest sequence).
fn damaged(dir: &std::path::Path, word: usize, delta: i64) -> Result<std::path::PathBuf> {
    let path = dir.join(format!("tail_{word}_{delta}"));
    let mut writer = Journal::create_writer(&path)?;
    for at in 0..3 {
        writer.push_tick(&Tick { at })?;
    }
    writer.sync()?;
    writer.inner_mut().checkpoint()?;
    drop(writer);
    let mut bytes = std::fs::read(&path)?;
    let areas = find(&bytes, b"VLGR");
    assert_eq!(areas.len(), 1, "one region area");
    let at = areas[0] + 48 + 8 * word;
    let value = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    bytes[at..at + 8].copy_from_slice(&(value as i64 + delta).to_le_bytes());
    std::fs::write(&path, &bytes)?;
    Ok(path)
}

#[test]
fn a_tail_entry_that_disagrees_with_its_records_is_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let clean = damaged(dir.path(), 0, 0)?;
    let file = Journal::spec().open_readonly(&clean)?;
    assert_eq!(ticks(&file)?, [0, 1, 2]);
    assert_eq!(file.verify_all()?, 3);
    drop(file);

    for (name, word, delta) in [
        ("end - 8", 0, -8i64),
        ("end + 8", 0, 8),
        ("records - 1", 1, -1),
        ("records + 1", 1, 1),
        ("newest start - 40", 2, -40),
        ("newest sequence - 1", 3, -1),
    ] {
        let path = damaged(dir.path(), word, delta)?;
        // Either the open refuses the file, or a full verification does:
        // never a log of another length read as intact.
        match Journal::spec().open_readonly(&path) {
            Err(Error::InvalidCanonicalEncoding(_)) => {}
            Err(other) => panic!("{name}: {other:?}"),
            Ok(file) => assert!(file.verify_all().is_err(), "{name}: verify_all"),
        }
        // A writer never continues past a tail entry the open could not
        // vouch for.
        if Journal::spec().open_readonly(&path).is_err() {
            assert!(Journal::open_writer(&path).is_err(), "{name}: writer");
        }
    }
    Ok(())
}

//! A log-only format (no matrix blocks, no keyed storage) keeps its log in a
//! shared log region by default (#154): its file gets a minimal write-ahead
//! ring for the region, which publishes the region's end. The ring is not
//! part of the format: `keyed_storage()` stays `None` and the schema hash is
//! the hash of the declaration alone. `log_storage: linear` keeps the append
//! log, and a file of the append log keeps opening as one.

use varlit::*;

/// Declares the same log-only blocks under `$storage` (nothing,
/// `log_storage: linear;` or `log_storage: region;`).
macro_rules! journal {
    ($($storage:tt)*) => {
        varlit::varlit_format! {
            pub format Journal {
                magic: b"LGRLOGON";
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32_with_header;
                $($storage)*
                blocks {
                    variable Note(id = 1) { text: String, }
                    fixed Tick(id = 2) { at: u64, }
                }
            }
        }
    };
}

journal!();

#[allow(dead_code)] // the generated API this file does not use
mod linear {
    journal!(log_storage: linear;);
}

#[allow(dead_code)] // the generated API this file does not use
mod region {
    journal!(log_storage: region;);
}

/// A log-only format that declares a policy a region refuses.
mod marked {
    varlit::varlit_format! {
        pub format Marked {
            magic: b"LGRLOGMK";
            version: 1;
            schema_hash: computed;
            integrity: crc32;
            commit: transaction_marker(on_flush);
            blocks {
                fixed Tick(id = 2) { at: u64, }
            }
        }
    }
}

fn ticks(file: &VarlitFile) -> Result<Vec<u64>> {
    let mut all = Vec::new();
    file.decode_blocks_into::<Tick>(&mut all)?;
    Ok(all.into_iter().map(|tick| tick.at).collect())
}

fn write(writer: &mut JournalWriter, from: u64, steps: u64) -> Result<()> {
    for at in from..from + steps {
        writer.push_tick(&Tick { at })?;
        writer.push_note(&Note {
            text: format!("note {at}"),
        })?;
        writer.sync()?;
    }
    Ok(())
}

#[test]
fn a_log_only_format_gets_a_region_by_default() {
    assert_eq!(Journal::spec().log_storage(), LogStorage::Auto);
    assert!(Journal::spec().log_region_by_default());
    assert!(!linear::Journal::spec().log_region_by_default());
    // The undeclared hash is the append log's, as before the default.
    assert_eq!(
        Journal::spec().schema_hash(),
        linear::Journal::spec().schema_hash()
    );
    assert_ne!(
        Journal::spec().schema_hash(),
        region::Journal::spec().schema_hash()
    );
    // The ring is no keyed storage of the format's.
    assert_eq!(Journal::spec().keyed_storage(), None);
    assert_eq!(region::Journal::spec().keyed_storage(), None);
    region::Journal::spec().validate().expect("valid");
}

#[test]
fn a_new_file_keeps_its_log_in_a_region_on_a_minimal_ring() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("journal.varlit");
    let mut writer = Journal::create_writer(&path)?;
    let spec = writer.inner().spec();
    assert_eq!(spec.log_storage(), LogStorage::Region);
    assert_eq!(spec.schema_hash(), region::Journal::spec().schema_hash());
    assert_eq!(spec.schema_hash(), spec.computed_schema_hash());
    assert_eq!(spec.keyed_storage(), None);
    write(&mut writer, 0, 3)?;
    drop(writer);

    // The minimal ring, not the 2 MiB default: well under a megabyte.
    let len = std::fs::metadata(&path)?.len();
    assert!(
        (FormatSpec::MIN_RING_BYTES..256 * 1024).contains(&len),
        "{len}"
    );

    let reader = Journal::open_reader(&path)?;
    assert_eq!(reader.inner().spec().log_storage(), LogStorage::Region);
    assert_eq!(ticks(reader.inner().file())?, [0, 1, 2]);
    assert_eq!(reader.inner().verify_all()?, 6);
    assert_eq!(
        ticks(region::Journal::spec().open_reader(&path)?.file())?,
        [0, 1, 2]
    );
    let file = VarlitFile::open_readonly(Journal::spec(), &path)?;
    assert_eq!(file.spec().keyed_storage(), None);
    assert_eq!(file.record_count()?, 6);
    drop(file);

    // A reader that knows only the append log refuses it and leaves it.
    let before = std::fs::read(&path)?;
    assert!(matches!(
        linear::Journal::open_reader(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
    assert!(matches!(
        linear::Journal::open_writer(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
    assert_eq!(std::fs::read(&path)?, before);

    // A writer continues it as a region file.
    let mut writer = Journal::open_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Region);
    write(&mut writer, 3, 2)?;
    drop(writer);
    assert_eq!(
        ticks(Journal::open_reader(&path)?.inner().file())?,
        [0, 1, 2, 3, 4]
    );

    let report = diagnose_file(Journal::spec(), &path);
    assert!(report.passed(), "{report:#?}");
    let report = diagnose_file(region::Journal::spec(), &path);
    assert!(report.passed(), "{report:#?}");
    Ok(())
}

#[test]
fn a_reader_follows_a_log_only_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("follow.varlit");
    let mut writer = Journal::create_writer(&path)?;
    write(&mut writer, 0, 1)?;
    let mut reader = Journal::spec().open_reader(&path)?;
    assert_eq!(ticks(reader.file())?, [0]);
    for round in 1..40u64 {
        assert_eq!(reader.follow()?, 0, "round {round}");
        // Records pushed and not yet synced are not visible.
        writer.push_tick(&Tick { at: round })?;
        assert_eq!(reader.follow()?, 0, "round {round}");
        writer.sync()?;
        assert!(reader.follow()? > 0, "round {round}");
        assert_eq!(ticks(reader.file())?.last(), Some(&round));
    }
    // Enough rounds to wrap the minimal ring more than once.
    for at in 40..2_000u64 {
        writer.push_note(&Note {
            text: "x".repeat(200),
        })?;
        writer.push_tick(&Tick { at })?;
        writer.sync()?;
    }
    reader.follow()?;
    assert_eq!(ticks(reader.file())?, (0..2_000).collect::<Vec<_>>());
    assert_eq!(reader.verify_all()?, 3961);
    Ok(())
}

#[test]
fn a_declared_linear_log_and_an_old_file_stay_on_the_append_log() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("linear.varlit");
    {
        let mut writer = linear::Journal::create_writer(&path)?;
        assert_eq!(writer.inner().spec().log_storage(), LogStorage::Linear);
        writer.push_tick(&linear::Tick { at: 7 })?;
        writer.sync()?;
    }
    // Small: no ring.
    assert!(std::fs::metadata(&path)?.len() < 4096);

    // The undeclared format opens it as the append log and keeps it so.
    let mut writer = Journal::open_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Linear);
    assert_eq!(writer.inner().spec().keyed_storage(), None);
    writer.push_tick(&Tick { at: 8 })?;
    writer.sync()?;
    drop(writer);
    assert!(std::fs::metadata(&path)?.len() < 4096);
    assert_eq!(ticks(Journal::open_reader(&path)?.inner().file())?, [7, 8]);

    // The declared region format does not open it.
    let before = std::fs::read(&path)?;
    for opened in [
        region::Journal::open_reader(&path).err(),
        region::Journal::open_writer(&path).err(),
    ] {
        assert!(
            matches!(
                opened,
                Some(Error::SchemaHashMismatch { expected, actual })
                    if expected == region::Journal::spec().schema_hash()
                        && actual == linear::Journal::spec().schema_hash()
            ),
            "{opened:?}"
        );
    }
    assert_eq!(std::fs::read(&path)?, before);
    assert!(diagnose_file(Journal::spec(), &path).passed());
    Ok(())
}

#[test]
fn a_log_only_format_with_a_policy_a_region_refuses_keeps_the_append_log() -> Result<()> {
    assert!(!marked::Marked::spec().log_region_by_default());
    let dir = tempfile::tempdir()?;
    let file = VarlitFile::create(marked::Marked::spec(), dir.path().join("marked"))?;
    assert_eq!(file.spec().log_storage(), LogStorage::Linear);
    // An unpinned hash keeps it too.
    let file = VarlitFile::create(
        Journal::spec().with_schema_hash(0),
        dir.path().join("unpinned"),
    )?;
    assert_eq!(file.spec().log_storage(), LogStorage::Linear);
    Ok(())
}

#[test]
fn a_declared_ring_size_is_kept() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ring.varlit");
    let spec = Journal::spec().with_ring_bytes(1 << 20);
    let mut file = VarlitFile::create(spec, &path)?;
    file.push(&Tick { at: 1 })?;
    file.sync()?;
    drop(file);
    assert!(std::fs::metadata(&path)?.len() > 1 << 20);
    assert_eq!(VarlitFile::open_readonly(spec, &path)?.record_count()?, 1);
    Ok(())
}

#[test]
#[allow(deprecated)]
fn the_stream_handles_refuse_a_log_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stream.varlit");
    assert!(matches!(
        VarlitStreamWriter::create(region::Journal::spec(), &path, StreamOptions::default()),
        Err(Error::StreamingUnsupported)
    ));
    assert!(!path.exists());
    // A region file is not read as a stream of the append log.
    let mut writer = Journal::create_writer(&path)?;
    write(&mut writer, 0, 2)?;
    drop(writer);
    // The undeclared format reads a stream as the append log, whose hash
    // the region file does not carry; the declared region is refused as
    // when creating.
    let opened = VarlitStreamReader::open(Journal::spec(), &path, StreamOptions::default()).err();
    assert!(
        matches!(
            opened,
            Some(Error::SchemaHashMismatch { expected, actual })
                if expected == linear::Journal::spec().schema_hash()
                    && actual == region::Journal::spec().schema_hash()
        ),
        "{opened:?}"
    );
    assert!(matches!(
        VarlitStreamReader::open(region::Journal::spec(), &path, StreamOptions::default()),
        Err(Error::StreamingUnsupported)
    ));
    Ok(())
}

/// A log-only format with a keyed block and no keyed storage: the block's
/// records stay log records, and the ring the region brings holds none.
mod keyed_log {
    varlit::varlit_format! {
        pub format KeyedLog {
            magic: b"LGRLOGKY";
            version: 1;
            schema_hash: computed;
            integrity: crc32;
            blocks {
                variable Reading(id = 3, key = [sensor]) { sensor: u32, value: u64, }
            }
        }
    }
}

#[test]
fn a_keyed_block_of_a_log_only_format_stays_in_the_log() -> Result<()> {
    use keyed_log::{KeyedLog, Reading};
    assert!(KeyedLog::spec().log_region_by_default());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("keyed-log.varlit");
    let mut writer = KeyedLog::create_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Region);
    for value in 0..4u64 {
        writer.push_reading(&Reading { sensor: 1, value })?;
    }
    writer.push_reading(&Reading {
        sensor: 2,
        value: 9,
    })?;
    writer.sync()?;
    drop(writer);
    let reader = KeyedLog::open_reader(&path)?;
    let mut all = Vec::new();
    reader
        .inner()
        .file()
        .decode_blocks_into::<Reading>(&mut all)?;
    let mut seen: Vec<(u32, u64)> = all.iter().map(|r| (r.sensor, r.value)).collect();
    seen.sort_unstable();
    assert_eq!(seen, [(1, 0), (1, 1), (1, 2), (1, 3), (2, 9)]);
    let tails = reader.inner().file().key_tail_offsets::<Reading>()?;
    assert_eq!(tails.len(), 2);
    Ok(())
}

#[test]
fn a_reader_that_pins_no_hash_refuses_a_log_only_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unpinned.varlit");
    let mut writer = Journal::create_writer(&path)?;
    write(&mut writer, 0, 2)?;
    drop(writer);
    let before = std::fs::read(&path)?;
    // Read as the append log, the file would show no records: refused.
    let unpinned = Journal::spec().with_schema_hash(0);
    for refused in [
        VarlitFile::open_readonly(unpinned, &path).map(drop),
        VarlitFile::open(unpinned, &path).map(drop),
    ] {
        assert!(
            matches!(&refused, Err(Error::InvalidFormatSpec(message)) if message.contains("log region")),
            "{refused:?}"
        );
    }
    assert_eq!(std::fs::read(&path)?, before);
    Ok(())
}

#[test]
fn the_tools_handle_a_log_only_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tools.varlit");
    let mut writer = Journal::create_writer(&path)?;
    write(&mut writer, 0, 3)?;
    drop(writer);
    let before = std::fs::read(&path)?;
    let report = Journal::check_file(&path)?;
    assert_eq!(std::fs::read(&path)?, before);
    for block in [1, 2] {
        let check = report
            .checks()
            .iter()
            .find(|check| check.block_id == Some(block))
            .expect("a log block");
        assert_eq!(check.status, FileCheckStatus::Passed, "{report:#?}");
        assert_eq!(check.records_checked, 3);
    }
    let extent = report
        .checks()
        .iter()
        .find(|check| check.code == "file.published_extent")
        .expect("the extent check");
    assert_eq!(extent.status, FileCheckStatus::Unverified);
    assert!(extent.message.contains("write-ahead ring"), "{report:#?}");
    assert!(!extent.message.contains("keyed storage"), "{report:#?}");

    // Functions of the append log are refused by name, and change nothing.
    let mut file = VarlitFile::open(Journal::spec(), &path)?;
    let replaced = file.replace_block(0, &Tick { at: 99 });
    assert!(
        matches!(&replaced, Err(Error::InvalidFormatSpec(message)) if message.contains("log region")),
        "{replaced:?}"
    );
    // In-place replacement too, before it reads the record's place: a
    // record of the region is not one run of the file's bytes.
    let replaced = file.replace_fixed(0, &Tick { at: 99 });
    assert!(
        matches!(&replaced, Err(Error::InvalidFormatSpec(message)) if message.contains("log region")),
        "{replaced:?}"
    );
    let replaced = file.replace(0, &Tick { at: 99 });
    assert!(
        matches!(&replaced, Err(Error::InvalidFormatSpec(message)) if message.contains("log region")),
        "{replaced:?}"
    );
    // SAFETY: refused before it writes, so no reader can see a torn record.
    #[allow(unsafe_code)]
    let replaced = unsafe { file.replace_fixed_in_place_exclusive(0, &Tick { at: 99 }) };
    assert!(
        matches!(&replaced, Err(Error::InvalidFormatSpec(message)) if message.contains("log region")),
        "{replaced:?}"
    );
    drop(file);
    assert_eq!(
        ticks(&VarlitFile::open_readonly(Journal::spec(), &path)?)?,
        [0, 1, 2]
    );
    let before = std::fs::read(&path)?;
    let inspected = Journal::spec().inspect_layout_file(&path);
    assert!(
        matches!(&inspected, Err(Error::InvalidFormatSpec(message)) if message.contains("log region")),
        "{inspected:?}"
    );
    assert_eq!(std::fs::read(&path)?, before);
    Ok(())
}

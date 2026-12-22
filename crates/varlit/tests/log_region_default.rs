//! `LogStorage::Auto`, the default: a format that declares no log storage
//! creates a file with a shared log region where it can hold one, and opens
//! a file of either form in the form the file has. A file written with the
//! append log, by an earlier release or by a format that declares
//! `log_storage: linear`, keeps opening and stays a file of the append log.

use varlit::*;

/// Declares the same blocks under `$storage` (nothing, `log_storage:
/// linear;` or `log_storage: region;`).
macro_rules! ledger {
    ($($storage:tt)*) => {
        varlit::varlit_format! {
            pub format Ledger {
                magic: b"LGRDFLT1";
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32_with_header;
                keyed_storage: in_place;
                $($storage)*
                blocks {
                    variable Balance(id = 1, key = [account]) {
                        account: u64,
                        note: Vec<u8>,
                    }
                    variable Event(id = 2) {
                        step: u64,
                    }
                }
            }
        }
    };
}

ledger!();

#[allow(dead_code)] // the generated API this file does not use
mod linear {
    ledger!(log_storage: linear;);
}

#[allow(dead_code)] // the generated API this file does not use
mod region {
    ledger!(log_storage: region;);
}

/// Writes `steps` events and one balance a step, publishing each step.
fn write(writer: &mut LedgerWriter, from: u64, steps: u64) -> Result<()> {
    for step in from..from + steps {
        writer.put_balance(&Balance {
            account: step % 4,
            note: step.to_le_bytes().to_vec(),
        })?;
        writer.push_event(&Event { step })?;
        writer.sync()?;
    }
    Ok(())
}

fn events(file: &VarlitFile) -> Result<Vec<u64>> {
    let mut all = Vec::new();
    file.decode_blocks_into::<Event>(&mut all)?;
    Ok(all.into_iter().map(|event| event.step).collect())
}

#[test]
fn the_default_is_auto_and_hashes_as_the_append_log() {
    assert_eq!(Ledger::spec().log_storage(), LogStorage::Auto);
    assert_eq!(linear::Ledger::spec().log_storage(), LogStorage::Linear);
    // A file that existed before the default changed carries this hash.
    assert_eq!(
        Ledger::spec().schema_hash(),
        linear::Ledger::spec().schema_hash()
    );
    assert_ne!(
        Ledger::spec().schema_hash(),
        region::Ledger::spec().schema_hash()
    );
    assert!(Ledger::spec().log_region_by_default());
    assert!(!linear::Ledger::spec().log_region_by_default());
    assert!(!region::Ledger::spec().log_region_by_default());
}

#[test]
fn a_new_file_keeps_its_log_in_a_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("new.varlit");
    let mut writer = Ledger::create_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Region);
    assert_eq!(
        writer.inner().spec().schema_hash(),
        region::Ledger::spec().schema_hash()
    );
    write(&mut writer, 0, 3)?;
    drop(writer);

    // The undeclared format and the declared one read it; a reader that
    // knows only the append log refuses it and leaves it as it was.
    let before = std::fs::read(&path)?;
    let reader = Ledger::open_reader(&path)?;
    assert_eq!(reader.inner().spec().log_storage(), LogStorage::Region);
    assert_eq!(events(reader.inner().file())?, [0, 1, 2]);
    let reader = region::Ledger::spec().open_reader(&path)?;
    assert_eq!(events(reader.file())?, [0, 1, 2]);
    assert!(matches!(
        linear::Ledger::open_reader(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
    assert!(matches!(
        linear::Ledger::open_writer(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
    assert_eq!(std::fs::read(&path)?, before);

    // A writer continues it as a region file.
    let mut writer = Ledger::open_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Region);
    write(&mut writer, 3, 2)?;
    drop(writer);
    let reader = region::Ledger::spec().open_reader(&path)?;
    assert_eq!(events(reader.file())?, [0, 1, 2, 3, 4]);
    Ok(())
}

#[test]
fn a_file_of_the_append_log_opens_and_stays_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("linear.varlit");
    {
        let mut writer = linear::Ledger::create_writer(&path)?;
        for step in 0..3 {
            writer.push_event(&linear::Event { step })?;
            writer.sync()?;
        }
    }
    let reader = Ledger::open_reader(&path)?;
    assert_eq!(reader.inner().spec().log_storage(), LogStorage::Linear);
    assert_eq!(
        reader.inner().spec().schema_hash(),
        linear::Ledger::spec().schema_hash()
    );
    assert_eq!(events(reader.inner().file())?, [0, 1, 2]);
    drop(reader);

    // The undeclared format's writer continues it with the append log, so
    // the format of the append log still reads every record.
    let mut writer = Ledger::open_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Linear);
    write(&mut writer, 3, 2)?;
    drop(writer);
    let reader = linear::Ledger::spec().open_reader(&path)?;
    assert_eq!(events(reader.file())?, [0, 1, 2, 3, 4]);
    assert!(matches!(
        region::Ledger::open_reader(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
    Ok(())
}

/// In a region file a log record is visible once the `sync` that publishes
/// the step's keyed changes is, never before: the log and the ring are one
/// publication.
#[test]
fn a_reader_sees_the_log_and_the_ring_together() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("together.varlit");
    let mut writer = Ledger::create_writer(&path)?;
    write(&mut writer, 0, 1)?;
    let mut reader = Ledger::spec().open_reader(&path)?;
    assert_eq!(reader.record_count()?, 1);

    writer.push_event(&Event { step: 1 })?;
    writer.put_balance(&Balance {
        account: 9,
        note: vec![1],
    })?;
    reader.follow()?;
    let mut out = Balance::empty();
    assert_eq!(reader.record_count()?, 1, "pushed, not yet published");
    assert!(!reader.get_keyed(&9u64, &mut out)?);

    writer.sync()?;
    reader.follow()?;
    assert_eq!(reader.record_count()?, 2);
    assert!(reader.get_keyed(&9u64, &mut out)?);
    Ok(())
}

/// A format that cannot hold a region keeps the append log for a new
/// file: a log-only format whose record limit is below the minimal ring
/// (a log-only format otherwise gets one, `log_region_log_only.rs`), with
/// an unpinned or literal schema hash, with a policy a region refuses, or
/// without a block whose records go to the log.
#[test]
fn a_format_that_cannot_hold_a_region_keeps_the_append_log() -> Result<()> {
    varlit::varlit_format! {
        pub format SmallRecords {
            magic: b"LGRDFLT2";
            version: 1;
            limits { record_payload: 1024; }
            schema_hash: computed;
            blocks { fixed Tick(id = 1) { at: u64, } }
        }
    }
    varlit::varlit_format! {
        pub format KeyedAlone {
            magic: b"LGRDFLT3";
            version: 1;
            schema_hash: computed;
            keyed_storage: in_place;
            blocks { variable Entry(id = 1, key = [key]) { key: u64, } }
        }
    }
    let dir = tempfile::tempdir()?;
    for (name, spec) in [
        ("record limit below the ring", SmallRecords::spec()),
        ("unpinned", Ledger::spec().with_schema_hash(0)),
        ("literal", Ledger::spec().with_schema_hash(0x1234)),
        (
            "transaction marker",
            Ledger::spec()
                .with_commit_policy(CommitPolicy::TransactionMarker(
                    TransactionMarkerMode::OnFlush,
                ))
                .with_computed_schema_hash(),
        ),
        ("no log blocks", KeyedAlone::spec()),
    ] {
        assert!(!spec.log_region_by_default(), "{name}");
        let path = dir.path().join(format!("{name}.varlit"));
        let file = VarlitFile::create(spec, &path)?;
        assert_eq!(file.spec().log_storage(), LogStorage::Linear, "{name}");
        drop(file);
        let file = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(file.spec().log_storage(), LogStorage::Linear, "{name}");
    }
    Ok(())
}

/// The recovery policy is folded into a computed schema hash, and a handle
/// may open with another one than the format declares.
#[test]
fn either_recovery_policy_opens_a_default_region_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let policies = [RecoveryPolicy::Strict, RecoveryPolicy::TruncateTail];
    let count = |file: &VarlitFile| events(file).map(|steps| steps.len());
    for created in policies {
        let path = dir.path().join(format!("{created:?}"));
        let spec = Ledger::spec().with_recovery_policy(created);
        let mut writer = spec.create_writer(&path)?;
        for step in 0..3 {
            writer.push(&Event { step })?;
            writer.sync()?;
        }
        drop(writer);
        let reader = region::Ledger::spec().open_reader(&path)?;
        assert_eq!(reader.file().spec().log_storage(), LogStorage::Region);
        for policy in policies {
            for spec in [Ledger::spec(), region::Ledger::spec()] {
                let spec = spec.with_recovery_policy(policy);
                assert_eq!(count(spec.open_reader(&path)?.file())?, 3);
                assert_eq!(count(spec.open_writer(&path)?.file())?, 3);
                assert_eq!(count(&spec.open_recover(&path)?)?, 3);
                let writer = VarlitWriter::open_recover(spec, &path)?;
                assert_eq!(writer.file().spec().recovery_policy(), policy);
                assert_eq!(count(writer.file())?, 3);
            }
        }
    }
    Ok(())
}

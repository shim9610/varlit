//! A log block with a region of its own (`log_region = own`): its records go
//! into that region instead of the one every other log block shares, a
//! whole-file walk still returns every record in write order, and a reader
//! follows every region.

use varlit::*;

varlit::varlit_format! {
    pub format Split {
        magic: b"LGROWN01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        blocks {
            variable Balance(id = 1, key = [account]) {
                account: u64,
                note: Vec<u8>,
            }
            variable Event(id = 2, log_region = own) {
                step: u64,
                body: Vec<u8>,
            }
            variable Audit(id = 3, log_region = own) {
                step: u64,
            }
            variable Note(id = 4) {
                step: u64,
            }
        }
    }
}

#[allow(dead_code)] // the generated API this file does not use
mod shared {
    varlit::varlit_format! {
        pub format Split {
            magic: b"LGROWN01";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            blocks {
                variable Balance(id = 1, key = [account]) {
                    account: u64,
                    note: Vec<u8>,
                }
                variable Event(id = 2) {
                    step: u64,
                    body: Vec<u8>,
                }
                variable Audit(id = 3) {
                    step: u64,
                }
                variable Note(id = 4) {
                    step: u64,
                }
            }
        }
    }
}

/// Writes `steps` steps: an event, an audit every other step, a note every
/// third, a balance, and a sync.
fn write(writer: &mut SplitWriter, from: u64, steps: u64) -> Result<()> {
    for step in from..from + steps {
        writer.push_event(&Event {
            step,
            body: vec![step as u8; (step % 7 * 40) as usize],
        })?;
        if step % 2 == 0 {
            writer.push_audit(&Audit { step })?;
        }
        if step % 3 == 0 {
            writer.push_note(&Note { step })?;
        }
        writer.put_balance(&Balance {
            account: step % 4,
            note: step.to_le_bytes().to_vec(),
        })?;
        writer.sync()?;
    }
    Ok(())
}

/// Every log record's block id and sequence, in the order a whole-file walk
/// returns them.
fn walk(file: &VarlitFile) -> Result<Vec<(u32, u64)>> {
    let mut entries = Vec::new();
    file.index_entries_into(&mut entries)?;
    Ok(entries
        .iter()
        .map(|entry| (entry.block_id(), entry.sequence()))
        .collect())
}

fn steps<T: VarlitBlock>(file: &VarlitFile, step: impl Fn(&T) -> u64) -> Result<Vec<u64>> {
    let mut all = Vec::new();
    file.decode_blocks_into::<T>(&mut all)?;
    Ok(all.iter().map(step).collect())
}

#[test]
fn own_regions_are_declared_and_hashed() {
    let spec = Split::spec();
    assert_eq!(spec.own_log_regions(), 2);
    assert_eq!(spec.log_region_of(Event::ID), 1);
    assert_eq!(spec.log_region_of(Audit::ID), 2);
    assert_eq!(spec.log_region_of(Note::ID), 0);
    assert_eq!(spec.log_region_of(Balance::ID), 0);
    assert!(Event::IDENTITY.has_own_log_region());
    assert!(!Note::IDENTITY.has_own_log_region());
    // The undeclared form hashes as the append log, as without own
    // regions; the region form is told apart from a file whose blocks all
    // share one region.
    assert_eq!(
        Split::spec().schema_hash(),
        shared::Split::spec().schema_hash()
    );
    let own = Split::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash();
    let one = shared::Split::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash();
    assert_ne!(own.schema_hash(), one.schema_hash());
}

#[test]
fn records_go_to_their_regions_and_read_back_in_write_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("own.varlit");
    let mut writer = Split::create_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Region);
    write(&mut writer, 0, 40)?;
    // The writer reads its own records at once, in write order.
    let order = walk(writer.inner().file())?;
    assert!(
        order.windows(2).all(|pair| pair[0].1 < pair[1].1),
        "{order:?}"
    );
    drop(writer);

    let reader = Split::open_reader(&path)?;
    let file = reader.inner().file();
    assert_eq!(
        steps::<Event>(file, |event| event.step)?,
        (0..40).collect::<Vec<_>>()
    );
    assert_eq!(
        steps::<Audit>(file, |audit| audit.step)?,
        (0..40).step_by(2).collect::<Vec<_>>()
    );
    assert_eq!(
        steps::<Note>(file, |note| note.step)?,
        (0..40).step_by(3).collect::<Vec<_>>()
    );
    let order = walk(file)?;
    assert_eq!(order.len(), 40 + 20 + 14);
    assert!(
        order.windows(2).all(|pair| pair[0].1 < pair[1].1),
        "{order:?}"
    );
    // Each own block's records carry the number of its region in their
    // offsets; the rest are in the shared region.
    let mut entries = Vec::new();
    file.index_entries_into(&mut entries)?;
    for entry in &entries {
        let region = entry.record_offset() >> 56;
        assert_eq!(
            region,
            u64::from(Split::spec().log_region_of(entry.block_id())),
            "{entry:?}"
        );
    }
    // Every record reads back from its offset.
    let mut body = Vec::new();
    for entry in entries.iter().filter(|entry| entry.block_id() == Event::ID) {
        let mut event = Event {
            step: 0,
            body: Vec::new(),
        };
        file.decode_block_into(entry, &mut body, &mut event)?;
        assert_eq!(event.body.len() as u64, event.step % 7 * 40);
    }
    Ok(())
}

#[test]
fn a_reopened_writer_continues_every_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("reopen.varlit");
    let mut writer = Split::create_writer(&path)?;
    write(&mut writer, 0, 5)?;
    drop(writer);
    let mut writer = Split::open_writer(&path)?;
    write(&mut writer, 5, 5)?;
    drop(writer);
    let reader = Split::open_reader(&path)?;
    let file = reader.inner().file();
    assert_eq!(
        steps::<Event>(file, |event| event.step)?,
        (0..10).collect::<Vec<_>>()
    );
    assert_eq!(
        steps::<Audit>(file, |audit| audit.step)?,
        vec![0, 2, 4, 6, 8]
    );
    let order = walk(file)?;
    assert!(
        order.windows(2).all(|pair| pair[0].1 < pair[1].1),
        "{order:?}"
    );
    Ok(())
}

#[test]
fn a_reader_follows_every_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("follow.varlit");
    let mut writer = Split::create_writer(&path)?;
    write(&mut writer, 0, 3)?;
    let mut reader = Split::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash()
        .open_reader(&path)?;
    assert_eq!(walk(reader.file())?.len(), 3 + 2 + 1);
    write(&mut writer, 3, 4)?;
    assert!(reader.follow()? > 0);
    let file = reader.file();
    assert_eq!(
        steps::<Event>(file, |event| event.step)?,
        (0..7).collect::<Vec<_>>()
    );
    assert_eq!(steps::<Audit>(file, |audit| audit.step)?, vec![0, 2, 4, 6]);
    assert_eq!(steps::<Note>(file, |note| note.step)?, vec![0, 3, 6]);
    assert_eq!(walk(file)?.len(), 7 + 4 + 3);
    Ok(())
}

#[test]
fn a_reader_pages_through_every_region_and_resumes_after_follow() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pages.varlit");
    let mut writer = Split::create_writer(&path)?;
    write(&mut writer, 0, 6)?;
    let mut reader = Split::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash()
        .open_reader(&path)?;
    let mut seen = Vec::new();
    let mut buffer = vec![RecordIndexEntry::EMPTY; 4];
    let mut page = reader.file().index_entries(&mut buffer)?;
    let resume = loop {
        seen.extend(buffer[..page.filled].iter().map(|entry| entry.sequence()));
        match page.next {
            Some(next) => page = reader.file().index_entries_from(next, &mut buffer)?,
            None => break page.resume,
        }
    };
    assert_eq!(seen.len(), 6 + 3 + 2);
    write(&mut writer, 6, 3)?;
    assert!(reader.follow()? > 0);
    let mut page = reader.file().index_entries_from(resume, &mut buffer)?;
    let before = seen.len();
    loop {
        seen.extend(buffer[..page.filled].iter().map(|entry| entry.sequence()));
        match page.next {
            Some(next) => page = reader.file().index_entries_from(next, &mut buffer)?,
            None => break,
        }
    }
    assert_eq!(seen.len() - before, 3 + 2 + 1);
    assert_eq!(seen.len(), 9 + 5 + 3);
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
    Ok(())
}

#[test]
fn own_regions_are_refused_where_they_cannot_hold() {
    let spec = Split::spec().with_log_storage(LogStorage::Linear);
    assert!(matches!(spec.validate(), Err(Error::InvalidFormatSpec(_))));
}

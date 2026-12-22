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

/// Own regions are recognised by a schema hash that folds the recovery
/// policy, which a handle may replace.
#[test]
fn either_recovery_policy_opens_own_regions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("policies.varlit");
    let mut writer = Split::create_writer(&path)?;
    write(&mut writer, 0, 6)?;
    drop(writer);
    for policy in [RecoveryPolicy::Strict, RecoveryPolicy::TruncateTail] {
        let spec = Split::spec().with_recovery_policy(policy);
        let all: Vec<u64> = (0..6).collect();
        let step = |event: &Event| event.step;
        assert_eq!(steps(spec.open_reader(&path)?.file(), step)?, all);
        assert_eq!(steps(spec.open_writer(&path)?.file(), step)?, all);
        assert_eq!(steps(&spec.open_recover(&path)?, step)?, all);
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
    assert!(matches!(
        spec.validate(),
        Err(Error::InvalidFormatSpec(
            "log_region = own needs a file whose log is a region: schema_hash: computed and no policy a region refuses"
        ))
    ));
}

/// Reading one own-region block walks that region alone: it frames that
/// block's records and no other block's, whatever the other regions hold.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn reading_an_own_block_frames_its_region_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("alone.varlit");
    let mut writer = Split::create_writer(&path)?;
    write(&mut writer, 0, 60)?;
    drop(writer);
    let reader = Split::open_reader(&path)?;
    let file = reader.inner().file();
    let framed = |read: &dyn Fn() -> Result<()>| -> Result<u64> {
        let before = VarlitFile::records_framed();
        read()?;
        Ok(VarlitFile::records_framed() - before)
    };
    // 30 audits; the walk counts them once, then reads them once.
    let audits = framed(&|| {
        let mut out = Vec::new();
        file.decode_blocks_into::<Audit>(&mut out)?;
        assert_eq!(out.len(), 30);
        Ok(())
    })?;
    assert_eq!(audits, 2 * 30);
    // A page of audits reads audits alone.
    let pages = framed(&|| {
        let mut out = vec![Audit { step: 0 }; 64];
        let page = file.blocks::<Audit>(&mut Vec::new(), &mut out)?;
        assert_eq!(page.filled, 30);
        assert!(out[..30].windows(2).all(|pair| pair[0].step < pair[1].step));
        Ok(())
    })?;
    assert_eq!(pages, 30);
    // A shared block is found among every region's records.
    let notes = framed(&|| {
        let mut out = Vec::new();
        file.decode_blocks_into::<Note>(&mut out)?;
        assert_eq!(out.len(), 20);
        Ok(())
    })?;
    assert!(notes >= 60 + 30 + 20, "{notes}");
    Ok(())
}

/// `diagnose_file` reports every region and holds each tail entry to the
/// records walked; `check_file` and `verify_all` pass on a healthy file.
#[test]
fn the_checks_cover_every_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("checked.varlit");
    let mut writer = Split::create_writer(&path)?;
    write(&mut writer, 0, 12)?;
    drop(writer);
    let spec = Split::spec()
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash();
    let report = diagnose_file(spec, &path);
    assert!(report.passed(), "{report:#?}");
    let areas: Vec<&str> = report
        .items
        .iter()
        .filter(|item| item.code == "file.log_region.area")
        .map(|item| item.message.as_str())
        .collect();
    assert_eq!(areas.len(), 3, "{areas:?}");
    assert!(
        areas[0].starts_with("shared log region: area version 2,"),
        "{}",
        areas[0]
    );
    assert!(areas[0].contains(", 4 records,"), "{}", areas[0]);
    assert!(
        areas[1].starts_with("own log region 1 of block 2: area version 2,"),
        "{}",
        areas[1]
    );
    assert!(areas[1].contains(", 12 records,"), "{}", areas[1]);
    assert!(
        areas[2].starts_with("own log region 2 of block 3: area version 2,"),
        "{}",
        areas[2]
    );
    assert!(areas[2].contains(", 6 records,"), "{}", areas[2]);
    let scanned = report
        .items
        .iter()
        .find(|item| item.code == "file.records.scanned")
        .expect("scanned");
    assert_eq!(scanned.message, "22 log region records validated");

    let check = Split::check_file(&path)?;
    assert!(
        check
            .checks()
            .iter()
            .all(|check| check.status != FileCheckStatus::Violated),
        "{check:#?}"
    );
    let reader = spec.open_reader(&path)?;
    assert_eq!(reader.file().verify_all()?, 22);
    Ok(())
}

#[cfg(feature = "hash-chain")]
mod chained {
    use varlit::*;

    varlit::varlit_format! {
        pub format Chained {
            magic: b"LGROWNCH";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            log_storage: region;
            hash_chain: sha256;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [16, 1]) {
                    rho: f64,
                }
                variable Event(id = 2, log_region = own) { step: u64, what: Vec<u8>, }
                variable Noise(id = 3, log_region = own, hash_chain = off) { step: u64, }
                variable Note(id = 4) { step: u64, }
            }
        }
    }

    fn dims() -> MatrixDimensions {
        MatrixDimensions::from_pairs([("cell", 16), ("one", 1)])
    }

    /// One chain over every region's records in write order: its head is in
    /// the shared region's tail entry, published with every region, and a
    /// reader recomputes it from a walk of all of them.
    #[test]
    fn one_chain_covers_every_region() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("chained");
        let mut writer = Chained::spec().create_writer_with_dims(&path, dims())?;
        assert_eq!(writer.file().chain_head()?, None);
        let mut heads = Vec::new();
        for round in 0..4u64 {
            for step in 0..15 {
                let step = round * 100 + step;
                writer.push(&Event {
                    step,
                    what: vec![step as u8; (step as usize * 311) % 3000],
                })?;
                writer.push(&Noise { step })?;
                if step % 4 == 0 {
                    writer.push(&Note { step })?;
                }
            }
            writer.sync()?;
            heads.push(writer.file().chain_head()?.expect("a head"));
        }
        // A round of own-region records alone still moves the head.
        writer.push(&Event {
            step: 999,
            what: Vec::new(),
        })?;
        writer.sync()?;
        let last = writer.file().chain_head()?.expect("a head");
        assert_ne!(last.digest(), heads[3].digest());
        // A round of records the chain leaves out does not.
        writer.push(&Noise { step: 1000 })?;
        writer.sync()?;
        assert_eq!(writer.file().chain_head()?, Some(last));
        let report = writer.file().verify_chain(None, Some(last))?;
        assert_eq!(report.records, 4 * 15 + 4 * 4 + 1);
        drop(writer);

        let reader = Chained::spec().open_reader(&path)?;
        let report = reader.file().verify_chain(None, Some(last))?;
        assert_eq!(report.records, 4 * 15 + 4 * 4 + 1);
        // An earlier head is not the file's head.
        assert!(matches!(
            reader.file().verify_chain(None, Some(heads[0])),
            Err(Error::ChainMismatch { .. })
        ));
        // One position cannot say where each region stood: a check from a
        // stored head is refused, and the whole chain is checked instead.
        assert!(matches!(
            reader.file().verify_chain(Some(heads[1]), None),
            Err(Error::InvalidFormatSpec(_))
        ));
        // A writer reopened continues the chain.
        let mut writer = Chained::spec().open_writer(&path)?;
        writer.push(&Note { step: 2000 })?;
        writer.sync()?;
        let next = writer.file().chain_head()?.expect("a head");
        drop(writer);
        let reader = Chained::spec().open_reader(&path)?;
        assert_eq!(
            reader.file().verify_chain(None, Some(next))?.records,
            4 * 15 + 4 * 4 + 2
        );
        Ok(())
    }

    /// A record of an own region changed after it was published breaks the
    /// chain.
    #[test]
    fn a_changed_own_region_record_breaks_the_chain() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("changed");
        let mut writer = Chained::spec().create_writer_with_dims(&path, dims())?;
        for step in 0..10u64 {
            writer.push(&Event {
                step,
                what: vec![0xA5; 64],
            })?;
            writer.push(&Note { step })?;
        }
        writer.sync()?;
        let head = writer.file().chain_head()?.expect("a head");
        drop(writer);
        let mut bytes = std::fs::read(&path)?;
        let pattern = [0xA5u8; 64];
        let at = bytes
            .windows(64)
            .position(|window| window == pattern)
            .expect("an event's payload");
        bytes[at + 10] ^= 0x01;
        std::fs::write(&path, &bytes)?;
        let reader = Chained::spec().open_reader(&path)?;
        // The flipped byte is in the first event, the chain's first link.
        let refused = reader.file().verify_chain(None, Some(head));
        assert!(
            matches!(
                refused,
                Err(Error::ChainMismatch {
                    kind: ChainMismatchKind::Expected,
                    link_index: 0,
                    ..
                })
            ),
            "{refused:?}"
        );
        Ok(())
    }
}

//! A shared log region in a format with keyed storage and no matrix
//! (`keyed_storage: in_place; log_storage: region;`): the
//! region's area is the end of the keyed storage metadata record, which
//! then carries version 8, and the log records are published through keyed
//! storage's own ring, so one `sync` publishes log records and keyed values
//! together.

use varlit::{Error, FormatSpec, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Ledger {
        magic: b"LOGRGKYD";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        blocks {
            variable Balance(id = 1, key = [account]) {
                account: u64,
                note: Vec<u8>,
            }
            variable Event(id = 2) {
                step: u64,
                what: Vec<u8>,
            }
            fixed Tick(id = 3) {
                step: u64,
                at: u64,
            }
        }
    }
}

/// The same blocks with the append log: a file of the append log.
mod linear {
    varlit::varlit_format! {
        pub format Ledger {
            magic: b"LOGRGKYD";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            log_storage: linear;
            blocks {
                variable Balance(id = 1, key = [account]) {
                    account: u64,
                    note: Vec<u8>,
                }
                variable Event(id = 2) {
                    step: u64,
                    what: Vec<u8>,
                }
                fixed Tick(id = 3) {
                    step: u64,
                    at: u64,
                }
            }
        }
    }
}

fn spec() -> FormatSpec {
    Ledger::spec()
}

/// A payload of `len` bytes that depends on `seed` and on each position.
fn body(seed: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|at| (seed.wrapping_mul(31).wrapping_add(at as u64 * 7) % 251) as u8)
        .collect()
}

/// Every `Event` a handle shows, in file order.
fn events(file: &varlit::VarlitFile) -> varlit::Result<Vec<Event>> {
    let mut out = Vec::new();
    let mut page = vec![Event::empty(); 3];
    let mut payload = Vec::new();
    let mut from = None;
    loop {
        let got = match from {
            None => file.blocks::<Event>(&mut payload, &mut page)?,
            Some(from) => file.blocks_from::<Event>(from, &mut payload, &mut page)?,
        };
        out.extend(page[..got.filled].iter().cloned());
        match got.next {
            Some(next) => from = Some(next),
            None => return Ok(out),
        }
    }
}

/// The note of `key` as `file` shows it.
fn note(file: &varlit::VarlitFile, key: u64) -> varlit::Result<Option<Vec<u8>>> {
    let mut out = Balance::empty();
    Ok(file
        .get_keyed::<Balance>(&key, &mut out)?
        .then_some(out.note))
}

#[test]
fn log_records_and_keyed_values_round_trip_and_reopen() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ledger");
    let mut writer = spec().create_writer(&path)?;
    for step in 0..10u64 {
        writer.push(&Event {
            step,
            what: body(step, 100 + step as usize * 13),
        })?;
        writer.push(&Tick { step, at: step * 3 })?;
        writer.put_keyed(&Balance {
            account: step,
            note: body(step, 40),
        })?;
    }
    // The writer reads its own records and values before they are
    // published.
    assert_eq!(events(writer.file())?.len(), 10);
    assert_eq!(note(writer.file(), 4)?, Some(body(4, 40)));
    writer.sync()?;
    let check = |file: &varlit::VarlitFile, steps: u64, context: &str| -> varlit::Result<()> {
        let seen = events(file)?;
        assert_eq!(seen.len() as u64, steps, "{context}");
        for (step, event) in seen.iter().enumerate() {
            assert_eq!(event.step, step as u64, "{context}");
            assert_eq!(
                event.what,
                body(step as u64, 100 + step * 13),
                "{context}: {step}"
            );
        }
        assert_eq!(file.record_count()? as u64, steps * 2, "{context}");
        for key in 0..steps {
            assert_eq!(note(file, key)?, Some(body(key, 40)), "{context}: {key}");
        }
        assert_eq!(note(file, steps)?, None, "{context}");
        file.verify_all()?;
        Ok(())
    };
    check(writer.file(), 10, "the writer")?;
    let reader = spec().open_reader(&path)?;
    check(reader.file(), 10, "a reader")?;
    drop(writer);
    let mut writer = spec().open_writer(&path)?;
    check(writer.file(), 10, "the writer, reopened")?;
    for step in 10..20u64 {
        writer.push(&Event {
            step,
            what: body(step, 100 + step as usize * 13),
        })?;
        writer.push(&Tick { step, at: step * 3 })?;
        writer.put_keyed(&Balance {
            account: step,
            note: body(step, 40),
        })?;
    }
    writer.sync()?;
    check(writer.file(), 20, "the second session")?;
    // The reader opened before still shows what it opened at.
    check(reader.file(), 10, "the reader, not followed")?;
    drop(writer);
    check(spec().open_reader(&path)?.file(), 20, "a second reader")?;
    Ok(())
}

// ---- one publication ----

/// A reader's view of a file: how many events, and the notes of the
/// accounts in `accounts`.
fn seen(file: &varlit::VarlitFile, accounts: u64) -> varlit::Result<(usize, u64)> {
    let mut present = 0;
    for account in 0..accounts {
        present += u64::from(note(file, account)?.is_some());
    }
    Ok((events(file)?.len(), present))
}

/// Nothing a writer wrote is visible to a reader before `sync`, neither a
/// log record nor a keyed value, and one `sync` publishes both: a reader
/// that follows sees all of it at once.
#[test]
fn one_sync_publishes_log_records_and_keyed_values_together() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("together");
    let mut writer = spec().create_writer(&path)?;
    writer.sync()?;
    let mut reader = spec().open_reader(&path)?;
    let generation = |file: &varlit::VarlitFile| file.keyed_storage_stats().map(|s| s.generation);
    let first = generation(writer.file())?;
    for round in 0..4u64 {
        let published = first + round;
        for step in 0..25u64 {
            let step = round * 25 + step;
            writer.push(&Event {
                step,
                what: body(step, 300),
            })?;
            writer.put_keyed(&Balance {
                account: step,
                note: body(step, 60),
            })?;
        }
        writer.flush()?;
        let before = (round as usize * 25, round * 25);
        // The reader that was open, after a follow, and a reader opened
        // now: neither sees any of the round.
        assert_eq!(reader.follow()?, 0, "round {round}");
        assert_eq!(seen(reader.file(), 100)?, before, "round {round}");
        let fresh = spec().open_reader(&path)?;
        assert_eq!(seen(fresh.file(), 100)?, before, "round {round}");
        assert_eq!(fresh.record_count()?, before.0, "round {round}");
        // The writer made no publication of its own.
        assert_eq!(generation(writer.file())?, published, "round {round}");
        writer.sync()?;
        // One generation carries the whole round.
        assert_eq!(generation(writer.file())?, published + 1, "round {round}");
        let after = (round as usize * 25 + 25, round * 25 + 25);
        // Not followed, the open reader still shows the round before.
        assert_eq!(seen(reader.file(), 100)?, before, "round {round}");
        assert!(reader.follow()? > 0, "round {round}");
        assert_eq!(seen(reader.file(), 100)?, after, "round {round}");
        assert_eq!(seen(fresh.file(), 100)?, before, "round {round}");
    }
    reader.verify_all()?;
    Ok(())
}

/// Keyed storage with its own ring ends a round, and publishes it, when a
/// change fills the ring: in a file of the append log a reader then sees
/// keyed values before `sync`. With a log region the same writes publish
/// nothing until `sync`, which carries them and the log records in one
/// generation, streamed past the ring.
#[test]
fn keyed_changes_larger_than_the_ring_wait_for_sync() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    const KEYS: u64 = 600;
    let small = |spec: FormatSpec| spec.with_ring_bytes(FormatSpec::MIN_RING_BYTES);
    // The append log: rounds publish early. Every key exists, so the
    // changes are to pages the file holds and go through the ring.
    let path = dir.path().join("linear");
    let mut writer = small(linear::Ledger::spec()).create_writer(&path)?;
    for account in 0..KEYS {
        writer.put_keyed(&linear::Balance {
            account,
            note: body(account, 900),
        })?;
    }
    writer.sync()?;
    let first = writer.file().keyed_storage_stats()?.generation;
    let rounds = writer.file().storage_stats()?.keyed_rounds;
    for account in 0..KEYS {
        writer.put_keyed(&linear::Balance {
            account,
            note: body(account + 1, 900),
        })?;
    }
    let rounds = writer.file().storage_stats()?.keyed_rounds - rounds;
    assert!(rounds > 0, "the workload ends no round");
    assert_eq!(
        writer.file().keyed_storage_stats()?.generation,
        first + rounds
    );
    let early = small(linear::Ledger::spec()).open_reader(&path)?;
    let mut out = linear::Balance::empty();
    assert!(early.get_keyed::<linear::Balance>(&0, &mut out)?);
    assert_eq!(out.note, body(1, 900), "a round published before sync");
    drop(writer);

    let path = dir.path().join("region");
    let mut writer = small(spec()).create_writer(&path)?;
    for account in 0..KEYS {
        writer.put_keyed(&Balance {
            account,
            note: body(account, 900),
        })?;
    }
    writer.sync()?;
    let first = writer.file().keyed_storage_stats()?.generation;
    for account in 0..KEYS {
        writer.put_keyed(&Balance {
            account,
            note: body(account + 1, 900),
        })?;
        if account % 50 == 0 {
            writer.push(&Event {
                step: account,
                what: body(account, 500),
            })?;
        }
    }
    assert_eq!(writer.file().keyed_storage_stats()?.generation, first);
    assert_eq!(writer.file().storage_stats()?.keyed_rounds, 0);
    let reader = small(spec()).open_reader(&path)?;
    assert_eq!(seen(reader.file(), KEYS)?, (0, KEYS));
    assert_eq!(note(reader.file(), 0)?, Some(body(0, 900)));
    writer.sync()?;
    assert_eq!(writer.file().keyed_storage_stats()?.generation, first + 1);
    drop(writer);
    for (context, file) in [
        ("a reader", small(spec()).open_reader(&path)?.into_inner()),
        ("a writer", small(spec()).open_writer(&path)?.into_inner()),
    ] {
        assert_eq!(seen(&file, KEYS)?, (12, KEYS), "{context}");
        for account in (0..KEYS).step_by(37) {
            assert_eq!(
                note(&file, account)?,
                Some(body(account + 1, 900)),
                "{context}"
            );
        }
        file.verify_all()?;
    }
    Ok(())
}

// ---- chunks ----

/// A writer that reopens continues at the published end, also when the next
/// record crosses from chunk 0 (64 KiB) into a chunk it appends, and
/// records written and never published are written over.
#[test]
fn a_reopened_writer_continues_across_a_chunk_boundary() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chunks");
    let mut expected = Vec::new();
    fn push(
        expected: &mut Vec<Event>,
        writer: &mut varlit::VarlitWriter,
        len: usize,
    ) -> varlit::Result<u64> {
        let step = expected.len() as u64;
        let event = Event {
            step,
            what: body(step, len),
        };
        let at = writer.push_info(&event)?.record_offset;
        expected.push(event);
        Ok(at)
    }
    let mut writer = spec().create_writer(&path)?;
    // 60 KiB into chunk 0.
    for _ in 0..6 {
        push(&mut expected, &mut writer, 10_000)?;
    }
    writer.put_keyed(&Balance {
        account: 1,
        note: body(1, 10),
    })?;
    writer.sync()?;
    // A reader that follows every publication below, into chunks appended
    // after it opened.
    let mut follower = spec().open_reader(&path)?;
    assert_eq!(events(follower.file())?, expected);
    // Written, never published: gone with the writer.
    writer.push(&Event {
        step: 999,
        what: body(999, 9_000),
    })?;
    writer.flush()?;
    drop(writer);
    assert_eq!(follower.follow()?, 0);
    assert_eq!(events(follower.file())?, expected);

    let mut writer = spec().open_writer(&path)?;
    assert_eq!(events(writer.file())?, expected);
    // From chunk 0 into chunk 1, which this writer appends.
    let at = push(&mut expected, &mut writer, 9_000)?;
    assert!(
        at < 64 * 1024 && at + 9_000 > 64 * 1024,
        "the record starts at {at}"
    );
    push(&mut expected, &mut writer, 300)?;
    writer.put_keyed(&Balance {
        account: 2,
        note: body(2, 10),
    })?;
    writer.sync()?;
    drop(writer);
    // The stream bytes of the two records (a header, the step, the length
    // of the bytes and a footer each), and the keyed value with them.
    assert_eq!(follower.follow()?, 2 * (32 + 8 + 8 + 32) + 9_000 + 300);
    assert_eq!(events(follower.file())?, expected);
    assert_eq!(note(follower.file(), 2)?, Some(body(2, 10)));

    // Chunks 2 and 3 in a third session, one record through both.
    let mut writer = spec().open_writer(&path)?;
    assert_eq!(events(writer.file())?, expected);
    let at = push(&mut expected, &mut writer, 300_000)?;
    assert!(at < 128 * 1024, "the record starts at {at}");
    writer.sync()?;
    assert_eq!(events(writer.file())?, expected);
    drop(writer);
    assert!(follower.follow()? > 300_000);
    assert_eq!(events(follower.file())?, expected);
    assert_eq!(follower.verify_all()?, expected.len());

    let reader = spec().open_reader(&path)?;
    assert_eq!(events(reader.file())?, expected);
    assert_eq!(reader.verify_all()?, expected.len());
    assert_eq!(note(reader.file(), 1)?, Some(body(1, 10)));
    assert_eq!(note(reader.file(), 2)?, Some(body(2, 10)));
    let report = varlit::diagnose_file(spec(), &path);
    assert!(report.passed(), "{report:#?}");
    // 64, 64, 128 and 256 KiB.
    assert!(
        report
            .items
            .iter()
            .any(|item| item.code == "file.log_region.area"
                && item.message.contains("4 chunks present")),
        "{report:#?}"
    );
    let mut writer = spec().open_writer(&path)?;
    push(&mut expected, &mut writer, 5)?;
    writer.sync()?;
    assert_eq!(events(spec().open_reader(&path)?.file())?, expected);
    Ok(())
}

// ---- the bytes of the keyed storage metadata record ----

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

fn find(bytes: &[u8], magic: &[u8; 4]) -> Option<usize> {
    bytes.windows(4).position(|window| window == magic)
}

/// The keyed storage metadata record of a file: its payload offset, its
/// payload length (from the record header in front of it) and its layout
/// version.
fn keyed_meta(bytes: &[u8]) -> (usize, u64, u16) {
    let at = find(bytes, b"VKMT").expect("the keyed storage metadata");
    // A record header is 32 bytes: block id, block version, flags,
    // sequence, payload length, checksum, length hint.
    let len = word(bytes, at - 32 + 16);
    let version = u16::from_le_bytes([bytes[at + 4], bytes[at + 5]]);
    (at, len, version)
}

/// The keyed storage metadata record without a region is 1224 bytes of
/// version 7; with one it is longer by the room kept for the region's area
/// (624 bytes, of which an area without a hash chain uses 592) and carries
/// version 8. Storage this build creates has page identities, which make
/// them versions 9 and 10, laid out as 7 and 8.
const META_LEN: u64 = 64 + 8 + 16 * 8 + 64 * 16;
const AREA_LEN: u64 = 624;

#[test]
fn only_a_region_file_without_a_matrix_carries_keyed_metadata_version_8() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    assert_eq!(META_LEN, 1224);
    // Without a region: version 7 (9 with page identities), the length it
    // always had, and no area anywhere in the file.
    let path = dir.path().join("linear");
    let mut writer = linear::Ledger::spec().create_writer(&path)?;
    writer.put_keyed(&linear::Balance {
        account: 1,
        note: body(1, 10),
    })?;
    writer.push(&linear::Event {
        step: 1,
        what: body(1, 10),
    })?;
    writer.sync()?;
    drop(writer);
    let bytes = std::fs::read(&path)?;
    let (_, len, version) = keyed_meta(&bytes);
    assert_eq!((len, version), (META_LEN, 9));
    assert_eq!(find(&bytes, b"VLGR"), None);

    // With a region and no matrix: version 8 (10 with page identities),
    // longer by the area, which is the end of the record.
    let path = dir.path().join("region");
    let mut writer = spec().create_writer(&path)?;
    writer.put_keyed(&Balance {
        account: 1,
        note: body(1, 10),
    })?;
    writer.push(&Event {
        step: 1,
        what: body(1, 10),
    })?;
    writer.sync()?;
    drop(writer);
    let bytes = std::fs::read(&path)?;
    let (at, len, version) = keyed_meta(&bytes);
    assert_eq!((len, version), (META_LEN + AREA_LEN, 10));
    assert_eq!(len, 1848);
    assert_eq!(find(&bytes, b"VLGR"), Some(at + META_LEN as usize));
    // The area's version, and chunk 0 of 64 KiB.
    let area = at + META_LEN as usize;
    assert_eq!(bytes[area + 4..area + 6], 1u16.to_le_bytes());
    assert_eq!(word(&bytes, area + 8), 64 * 1024);
    // Chunk 0 is in the file, after the record and the ring.
    let chunk0 = word(&bytes, area + 80);
    assert!(chunk0 > (at as u64 + len) && chunk0 + 64 * 1024 <= bytes.len() as u64);

    // With a matrix the area is in the matrix's metadata record, and the
    // keyed storage metadata stays what it was.
    let path = dir.path().join("matrix");
    let dims = varlit::MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let mut writer = with_matrix::Grid::spec().create_writer_with_dims(&path, dims)?;
    writer.put_keyed(&with_matrix::Balance {
        account: 1,
        note: body(1, 10),
    })?;
    writer.sync()?;
    drop(writer);
    let bytes = std::fs::read(&path)?;
    let (at, len, version) = keyed_meta(&bytes);
    assert_eq!((len, version), (META_LEN, 9));
    let area = find(&bytes, b"VLGR").expect("the log region area");
    assert!(area < at, "the area is in the matrix's metadata record");
    Ok(())
}

mod with_matrix {
    varlit::varlit_format! {
        pub format Grid {
            magic: b"LOGRGKYM";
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
                variable Balance(id = 2, key = [account]) {
                    account: u64,
                    note: Vec<u8>,
                }
            }
        }
    }
}

// ---- a declaration that does not match the file ----

/// A region file opened with the format that declares none, and a file of
/// the append log opened with the format that declares a region, are
/// refused: by the schema hash when the format pins its own, and by the
/// version of the keyed storage metadata record whatever it pins. Neither
/// open changes the file.
#[test]
fn a_declaration_that_does_not_match_the_file_is_refused_at_open() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let declared = spec();
    let undeclared = linear::Ledger::spec();
    assert_ne!(declared.schema_hash(), undeclared.schema_hash());
    let region = dir.path().join("region");
    let mut writer = declared.create_writer(&region)?;
    writer.push(&Event {
        step: 1,
        what: body(1, 100),
    })?;
    writer.put_keyed(&Balance {
        account: 1,
        note: body(1, 10),
    })?;
    writer.sync()?;
    drop(writer);
    let linear = dir.path().join("linear");
    let mut writer = undeclared.create_writer(&linear)?;
    writer.push(&linear::Event {
        step: 1,
        what: body(1, 100),
    })?;
    writer.put_keyed(&linear::Balance {
        account: 1,
        note: body(1, 10),
    })?;
    writer.sync()?;
    drop(writer);

    let opens = |spec: FormatSpec, path: &std::path::Path| -> [Option<Error>; 3] {
        [
            spec.open_reader(path).err(),
            spec.open_writer(path).err(),
            varlit::VarlitFile::open(spec, path).err(),
        ]
    };
    // (the format, the file, the keyed metadata version expected and found)
    for (what, own, other_hash, path, expected, actual) in [
        (
            "a region file, no region declared",
            undeclared,
            declared.schema_hash(),
            &region,
            9u16,
            10u16,
        ),
        (
            "a file of the append log, a region declared",
            declared,
            undeclared.schema_hash(),
            &linear,
            10,
            9,
        ),
    ] {
        let before = std::fs::read(path)?;
        // Pinned to its own hash: the hash answers.
        for error in opens(own, path) {
            assert!(
                matches!(error, Some(Error::SchemaHashMismatch { .. })),
                "{what}: {error:?}"
            );
        }
        // Pinned to the file's hash, or (where a format may) not pinned at
        // all: the metadata record's version answers.
        let mut specs = vec![own.with_schema_hash(other_hash)];
        if own.log_storage() == varlit::LogStorage::Linear {
            specs.push(own.with_schema_hash(0));
        }
        for spec in specs {
            for error in opens(spec, path) {
                assert!(
                    matches!(
                        error,
                        Some(Error::StorageVersionMismatch {
                            storage: "keyed storage",
                            expected: e,
                            actual: a,
                        }) if e == expected && a == actual
                    ),
                    "{what}: {error:?}"
                );
            }
            let report = varlit::diagnose_file(spec, path);
            let code = if actual == 10 {
                "file.log_region.undeclared"
            } else {
                "file.log_region.absent"
            };
            let errors: Vec<_> = report.errors().map(|item| item.code).collect();
            assert_eq!(errors, ["file.open_readonly.failed", code], "{what}");
        }
        assert_eq!(std::fs::read(path)?, before, "{what}: the file changed");
    }
    // An intact record of a version no build reads is named as that, by
    // either format; a record whose fixed part is damaged is not.
    for (own, path) in [(declared, &region), (undeclared, &linear)] {
        let good = std::fs::read(path)?;
        let (meta, _, _) = keyed_meta(&good);
        let mut other = good.clone();
        other[meta + 4..meta + 6].copy_from_slice(&11u16.to_le_bytes());
        let damaged = other.clone();
        let crc = crc32(&other[meta..meta + 56]);
        other[meta + 56..meta + 60].copy_from_slice(&crc.to_le_bytes());
        let probe = dir.path().join("probe");
        std::fs::write(&probe, &other)?;
        for error in opens(own, &probe) {
            assert!(
                matches!(
                    error,
                    Some(Error::StorageVersionMismatch {
                        storage: "keyed storage",
                        actual: 11,
                        ..
                    })
                ),
                "{error:?}"
            );
        }
        assert!(std::fs::read(&probe)? == other);
        std::fs::write(&probe, &damaged)?;
        for error in opens(own, &probe) {
            assert!(
                matches!(
                    error,
                    Some(Error::InvalidCanonicalEncoding(message))
                        if message.starts_with("keyed storage metadata is missing")
                ),
                "{error:?}"
            );
        }
    }
    // Each file still opens with its own format.
    assert_eq!(events(declared.open_reader(&region)?.file())?.len(), 1);
    undeclared.open_reader(&linear)?.verify_all()?;
    Ok(())
}

// ---- barriers ----

/// The barriers `sync` pays for what `write` wrote.
fn barriers_of(
    writer: &mut varlit::VarlitWriter,
    write: impl FnOnce(&mut varlit::VarlitWriter) -> varlit::Result<()>,
) -> varlit::Result<u64> {
    write(writer)?;
    let before = writer.file().storage_stats()?.barriers;
    writer.sync()?;
    Ok(writer.file().storage_stats()?.barriers - before)
}

/// A publication whose log records went into chunks the file already held
/// pays one barrier, with or without keyed changes, as in a file with a
/// matrix. A chunk appended for the records costs the second.
#[test]
fn a_publication_of_log_records_into_held_chunks_pays_one_barrier() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("barriers");
    let mut writer = spec().create_writer(&path)?;
    assert!(writer.lend_batch_buffer(vec![0u8; 64 * 1024]).is_none());
    let keyed = |writer: &mut varlit::VarlitWriter, step: u64| {
        writer.put_keyed(&Balance {
            account: step % 64,
            note: body(step, 36),
        })
    };
    let log = |writer: &mut varlit::VarlitWriter, step: u64| -> varlit::Result<()> {
        writer.push(&Tick { step, at: step })?;
        writer.push(&Event {
            step,
            what: body(step, 700),
        })?;
        Ok(())
    };
    let mut counts: Vec<(&str, u64)> = Vec::new();
    // The first publication after create: with the keyed pages it appends.
    let first = barriers_of(&mut writer, |w| {
        for step in 0..64 {
            keyed(w, step)?;
        }
        Ok(())
    })?;
    counts.push(("the first publication, keyed pages appended", first));
    let mut step = 100u64;
    let mut next = || {
        step += 1;
        step
    };
    let s = next();
    let keyed_alone = barriers_of(&mut writer, |w| keyed(w, s))?;
    counts.push(("a keyed value alone", keyed_alone));
    counts.push(("nothing written", barriers_of(&mut writer, |_| Ok(()))?));
    let s = next();
    counts.push((
        "log records alone, into chunk 0",
        barriers_of(&mut writer, |w| log(w, s))?,
    ));
    let s = next();
    counts.push((
        "log records and a keyed value",
        barriers_of(&mut writer, |w| {
            keyed(w, s)?;
            log(w, s)?;
            keyed(w, s + 1)?;
            log(w, s + 1000)
        })?,
    ));
    // A batch push reserves room for as much as its buffer can stage, 64
    // KiB here, which reaches past chunk 0: chunk 1 is appended. The batch
    // after it stays in the chunks held.
    let batch: Vec<Event> = (0..20u64)
        .map(|at| Event {
            step: at,
            what: body(at, 100 + at as usize * 37),
        })
        .collect();
    for name in [
        "a batch push that appends chunk 1",
        "a batch push into held chunks",
    ] {
        let barriers = barriers_of(&mut writer, |w| {
            w.file_mut()
                .push_iter::<Event, _>(&batch, varlit::BatchOptions::default())?;
            Ok(())
        })?;
        counts.push((name, barriers));
    }
    // A record from chunk 0 into chunk 1, both held: two runs.
    let mut at = 0;
    let crossing = barriers_of(&mut writer, |w| {
        at = w
            .push_info(&Event {
                step: 0,
                what: body(1, 70_000),
            })?
            .record_offset;
        Ok(())
    })?;
    assert!(at < 64 * 1024, "the record starts at {at}");
    counts.push(("a record across two held chunks", crossing));
    counts.push((
        "a record that reaches a new chunk",
        barriers_of(&mut writer, |w| {
            w.push(&Event {
                step: 0,
                what: body(2, 70_000),
            })
            .map(drop)
        })?,
    ));
    let s = next();
    counts.push((
        "log records after the chunk",
        barriers_of(&mut writer, |w| log(w, s))?,
    ));
    drop(writer);
    let mut writer = spec().open_writer(&path)?;
    let s = next();
    counts.push((
        "log records and a keyed value after a reopen",
        barriers_of(&mut writer, |w| {
            log(w, s)?;
            keyed(w, s)
        })?,
    ));
    for (name, barriers) in &counts {
        println!("barriers: {barriers}  {name}");
    }
    let measured: Vec<u64> = counts.iter().map(|(_, barriers)| *barriers).collect();
    assert_eq!(measured, [2, 1, 0, 1, 1, 2, 1, 1, 2, 1, 1], "{counts:#?}");
    spec().open_reader(&path)?.verify_all()?;
    Ok(())
}

// ---- the checks around the library ----

use varlit::{DiagnosticDomain, DiagnosticSeverity, FileCheckStatus, FormatDiagnostics};

fn item<'a>(report: &'a FormatDiagnostics, code: &str) -> &'a varlit::Diagnostic {
    report
        .items
        .iter()
        .find(|item| item.code == code)
        .unwrap_or_else(|| panic!("no {code} in {report:#?}"))
}

/// No report of a region file may describe its log as the append log.
fn never_an_append_log(report: &FormatDiagnostics) {
    assert!(
        report
            .items
            .iter()
            .all(|item| !item.message.contains("append-log records")),
        "{report:#?}"
    );
}

/// CRC-32 (IEEE), as the log region area's fixed part is sealed with.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

// Offsets inside the area, as `docs/design/log-as-matrix.md` lays it out.
const AREA_FLAGS: usize = 6;
const AREA_CRC: usize = 32;
const AREA_TAIL: usize = 48;
const AREA_TAIL_RECORDS: usize = AREA_TAIL + 8;
const AREA_CHUNKS: usize = 80;

const SETTLED_EVENTS: u64 = 5;

/// A small ring, so it is checkpointed after few publications.
fn tools_spec() -> FormatSpec {
    spec().with_ring_bytes(FormatSpec::MIN_RING_BYTES)
}

/// A file of [`SETTLED_EVENTS`] events and four keyed values whose tail
/// entry is in its place in the keyed storage metadata record, where only
/// its rules guard it: the tail is published through the ring and reaches
/// the record only when the ring is checkpointed, and a reader goes by the
/// record only once the ring no longer holds the frame that staged it. So
/// publications of a keyed value follow the events until a reader of a
/// copy whose record count was changed in place shows the changed count.
/// Returns the file's bytes.
fn settled(path: &std::path::Path) -> varlit::Result<Vec<u8>> {
    let mut writer = tools_spec().create_writer(path)?;
    for step in 0..SETTLED_EVENTS {
        writer.push(&Event {
            step,
            what: body(step, 200 + step as usize * 100),
        })?;
    }
    writer.sync()?;
    let area = find(&std::fs::read(path)?, b"VLGR").expect("the log region area");
    for round in 0..20_000u64 {
        let bytes = std::fs::read(path)?;
        if word(&bytes, area + AREA_TAIL_RECORDS) == SETTLED_EVENTS {
            let probe = path.with_extension("probe");
            let mut changed = bytes.clone();
            changed[area + AREA_TAIL_RECORDS..area + AREA_TAIL_RECORDS + 8]
                .copy_from_slice(&(SETTLED_EVENTS - 1).to_le_bytes());
            std::fs::write(&probe, &changed)?;
            let in_place = tools_spec()
                .open_reader(&probe)
                .and_then(|reader| reader.record_count())
                .is_ok_and(|count| count as u64 == SETTLED_EVENTS - 1);
            std::fs::remove_file(&probe)?;
            if in_place {
                drop(writer);
                let reader = tools_spec().open_reader(path)?;
                assert_eq!(reader.verify_all()?, SETTLED_EVENTS as usize);
                return Ok(std::fs::read(path)?);
            }
        }
        writer.put_keyed(&Balance {
            account: round % 4,
            note: body(round, 500),
        })?;
        writer.sync()?;
    }
    panic!("the ring was never checkpointed");
}

#[test]
fn diagnose_file_reports_the_region_of_a_healthy_file() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("healthy");
    let mut writer = spec().create_writer(&path)?;
    for step in 0..7u64 {
        writer.push(&Event {
            step,
            what: body(step, 100),
        })?;
        writer.put_keyed(&Balance {
            account: step,
            note: body(step, 30),
        })?;
    }
    writer.sync()?;
    // A record written and not published is not in the file for anyone.
    let end = writer
        .push_info(&Event {
            step: 7,
            what: body(7, 100),
        })?
        .record_offset;
    writer.flush()?;
    drop(writer);
    let before = std::fs::read(&path)?;
    let report = varlit::diagnose_file(spec(), &path);
    assert!(report.passed(), "{report:#?}");
    never_an_append_log(&report);
    let area = item(&report, "file.log_region.area");
    assert_eq!(area.severity, DiagnosticSeverity::Info);
    assert_eq!(area.domain, DiagnosticDomain::FileData);
    let mut page = vec![varlit::RecordIndexEntry::EMPTY; 16];
    let reader = spec().open_reader(&path)?;
    let got = reader.index_entries(&mut page)?;
    assert_eq!(got.filled, 7);
    let newest = page[6].sequence();
    assert_eq!(
        area.message,
        format!(
            "shared log region: area version 1, chunk 0 holds 65536 stream bytes, 1 chunks present, published end {end}, 7 records, newest sequence {newest}, hash chain no",
        )
    );
    assert_eq!(
        item(&report, "file.records.scanned").message,
        "7 log region records validated"
    );
    assert_eq!(std::fs::read(&path)?, before, "a diagnosis changes nothing");

    // A file that holds no record yet.
    let empty = dir.path().join("empty");
    drop(spec().create_writer(&empty)?);
    let report = varlit::diagnose_file(spec(), &empty);
    assert!(report.passed(), "{report:#?}");
    never_an_append_log(&report);
    assert!(
        item(&report, "file.log_region.area")
            .message
            .ends_with("published end 0, 0 records, newest sequence none, hash chain no")
    );
    Ok(())
}

/// Damage in the area's fixed part, in a chunk offset, in the tail entry
/// and in a record of the region is named by its part, as file data, and
/// no diagnosis changes the file.
#[test]
fn diagnose_file_names_the_damaged_part_of_a_region() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("damaged");
    let spec = tools_spec();
    let good = settled(&path)?;
    assert!(varlit::diagnose_file(spec, &path).passed());
    let (meta, _, _) = keyed_meta(&good);
    let area = find(&good, b"VLGR").expect("the log region area");
    assert_eq!(area, meta + META_LEN as usize);
    let len = good.len() as u64;
    let chunk0 = word(&good, area + AREA_CHUNKS) as usize;
    type Change = Box<dyn Fn(&mut Vec<u8>)>;
    let put = |at: usize, value: u64| -> Change {
        Box::new(move |bytes: &mut Vec<u8>| {
            bytes[area + at..area + at + 8].copy_from_slice(&value.to_le_bytes())
        })
    };
    let add = |at: usize, delta: i64| -> Change {
        Box::new(move |bytes: &mut Vec<u8>| {
            let value = word(bytes, area + at).wrapping_add_signed(delta);
            bytes[area + at..area + at + 8].copy_from_slice(&value.to_le_bytes())
        })
    };
    // (what, the change, the code, whether the file still opens)
    let cases: Vec<(&str, Change, &str, bool)> = vec![
        (
            "the magic",
            Box::new(move |bytes: &mut Vec<u8>| bytes[area] ^= 1),
            "file.log_region.area_invalid",
            false,
        ),
        (
            "a byte of the shape",
            Box::new(move |bytes: &mut Vec<u8>| bytes[area + 17] ^= 0x10),
            "file.log_region.area_invalid",
            false,
        ),
        (
            "an unknown flag, sealed",
            Box::new(move |bytes: &mut Vec<u8>| {
                bytes[area + AREA_FLAGS] = 2;
                let crc = crc32(&bytes[area..area + AREA_CRC]);
                bytes[area + AREA_CRC..area + AREA_CRC + 4].copy_from_slice(&crc.to_le_bytes());
            }),
            "file.log_region.area_invalid",
            false,
        ),
        (
            "another area version, sealed",
            Box::new(move |bytes: &mut Vec<u8>| {
                bytes[area + 4] = 3;
                let crc = crc32(&bytes[area..area + AREA_CRC]);
                bytes[area + AREA_CRC..area + AREA_CRC + 4].copy_from_slice(&crc.to_le_bytes());
            }),
            "file.log_region.version_unsupported",
            false,
        ),
        (
            "chunk 0 missing",
            put(AREA_CHUNKS, 0),
            "file.log_region.chunks_invalid",
            false,
        ),
        (
            "chunk 0 past the file",
            put(AREA_CHUNKS, len),
            "file.log_region.chunks_invalid",
            false,
        ),
        (
            "chunk 0 over the metadata record",
            put(AREA_CHUNKS, meta as u64 + 64),
            "file.log_region.chunks_invalid",
            false,
        ),
        (
            "an end past every chunk",
            put(AREA_TAIL, 1 << 40),
            "file.log_region.chunks_invalid",
            false,
        ),
        (
            "a newest record past the end",
            add(AREA_TAIL + 16, 1 << 20),
            "file.log_region.tail_invalid",
            false,
        ),
        (
            "one record more",
            add(AREA_TAIL_RECORDS, 1),
            "file.log_region.tail_mismatch",
            true,
        ),
        (
            "one record fewer",
            add(AREA_TAIL_RECORDS, -1),
            "file.log_region.tail_mismatch",
            true,
        ),
        (
            // The open frames the newest record the tail entry names and
            // refuses an end that is not where it ends: a writer would
            // otherwise append over its last bytes.
            "an end inside the newest record",
            add(AREA_TAIL, -40),
            "file.log_region.record_invalid",
            false,
        ),
        (
            "a payload byte of the second record",
            // The first record is a 32-byte header, 216 bytes of payload
            // and a 32-byte footer; the second record's payload follows
            // its header.
            Box::new(move |bytes: &mut Vec<u8>| bytes[chunk0 + 280 + 32 + 20] ^= 0x40),
            "file.record.payload_invalid",
            true,
        ),
    ];
    for (what, change, code, opens) in cases {
        let mut bytes = good.clone();
        change(&mut bytes);
        assert!(bytes != good, "{what}");
        std::fs::write(&path, &bytes)?;
        assert_eq!(spec.open_reader(&path).is_ok(), opens, "{what}");
        let report = varlit::diagnose_file(spec, &path);
        assert!(!report.passed(), "{what}: {report:#?}");
        never_an_append_log(&report);
        let named = item(&report, code);
        assert_eq!(named.severity, DiagnosticSeverity::Error, "{what}");
        if code != "file.log_region.version_unsupported" {
            assert_eq!(named.domain, DiagnosticDomain::FileData, "{what}");
        }
        assert!(
            std::fs::read(&path)? == bytes,
            "{what}: a reader or the diagnosis changed the file"
        );
        // A writer's open refuses what a reader's refuses. It has replayed
        // the ring by then, as every writer's open does, and may have
        // written the ring's header; the region's area and chunks are as
        // they were, and the diagnosis is the same.
        if !opens {
            assert!(spec.open_writer(&path).is_err(), "{what}");
            let now = std::fs::read(&path)?;
            assert_eq!(now.len(), bytes.len(), "{what}");
            assert!(
                now[meta..meta + (META_LEN + AREA_LEN) as usize]
                    == bytes[meta..meta + (META_LEN + AREA_LEN) as usize],
                "{what}: the metadata record changed"
            );
            assert!(
                now[chunk0..chunk0 + 64 * 1024] == bytes[chunk0..chunk0 + 64 * 1024],
                "{what}: chunk 0 changed"
            );
            let again = varlit::diagnose_file(spec, &path);
            assert_eq!(item(&again, code).message, named.message, "{what}");
        }
    }
    // A damaged record answers `verify_all` with the checksum error.
    let mut bytes = good.clone();
    bytes[chunk0 + 280 + 32 + 20] ^= 0x40;
    std::fs::write(&path, &bytes)?;
    assert!(matches!(
        spec.open_reader(&path)?.verify_all(),
        Err(Error::ChecksumMismatch { .. })
    ));
    Ok(())
}

#[test]
fn check_file_and_the_self_test_handle_a_region_file() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("checked");
    let mut writer = spec().create_writer(&path)?;
    for step in 0..6u64 {
        writer.push(&Event {
            step,
            what: body(step, 100),
        })?;
        writer.push(&Tick { step, at: step })?;
        writer.put_keyed(&Balance {
            account: step,
            note: body(step, 30),
        })?;
    }
    writer.sync()?;
    drop(writer);
    let before = std::fs::read(&path)?;
    let report = Ledger::check_file(&path)?;
    for (at, code) in [
        (0, "spec.valid"),
        (1, "file.structure"),
        (2, "file.integrity"),
    ] {
        assert_eq!(report.checks()[at].code, code);
        assert_eq!(
            report.checks()[at].status,
            FileCheckStatus::Passed,
            "{report:#?}"
        );
    }
    for block in [2, 3] {
        let check = report
            .checks()
            .iter()
            .find(|check| check.block_id == Some(block))
            .expect("a log block");
        assert_eq!(check.status, FileCheckStatus::Passed, "{report:#?}");
        assert_eq!(check.records_checked, 6);
    }
    // The extent check claims nothing of a region file: a record's end is a
    // stream position, not a file offset.
    let extent = &report.checks()[7];
    assert_eq!(extent.code, "file.published_extent");
    assert_eq!(extent.status, FileCheckStatus::Unverified);
    assert_eq!(extent.offset, None);
    assert!(extent.message.contains("log region"));
    assert!(extent.message.contains("keyed storage"));
    assert!(!extent.message.contains("matrix"));
    assert_eq!(std::fs::read(&path)?, before);

    let path = dir.path().join("self-test");
    let report = Ledger::self_test(&path)
        .with_block(Tick { step: 3, at: 4 })
        .with_block(Event {
            step: 5,
            what: body(5, 50),
        })
        .cleanup(true)
        .run();
    assert!(report.passed(), "{report:#?}");
    assert!(!path.exists());
    Ok(())
}

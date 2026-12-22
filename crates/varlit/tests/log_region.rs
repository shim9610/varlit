//! A shared log region (`log_storage: region`, experimental): the log
//! records of a format with a matrix go into a region published through the
//! matrix's ring, so one `sync` publishes log records, matrix cells and
//! keyed values together.

#![allow(deprecated)] // exercises the deprecated stream handles

use varlit::{Error, FormatSpec, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Sim {
        magic: b"LOGRGSIM";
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
            fixed Tick(id = 4) {
                step: u64,
                at: u64,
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

#[test]
fn records_round_trip_across_sizes_and_reopen() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sizes");
    // Tiny, around the end of chunk 0 (64 KiB), larger than chunk 0 and
    // larger than several chunks.
    let sizes = [
        0usize,
        1,
        100,
        65_000,
        300,
        64 * 1024,
        70_000,
        5,
        1_000_000,
        17,
        200_000,
    ];
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    for (step, len) in sizes.iter().enumerate() {
        writer.push(&Event {
            step: step as u64,
            what: body(step as u64, *len),
        })?;
    }
    // The writer reads its own records before they are published.
    let own = events(writer.file())?;
    assert_eq!(own.len(), sizes.len());
    writer.sync()?;
    let check = |seen: &[Event], context: &str| {
        assert_eq!(seen.len(), sizes.len(), "{context}");
        for (step, (event, len)) in seen.iter().zip(sizes).enumerate() {
            assert_eq!(event.step, step as u64, "{context}");
            assert_eq!(event.what, body(step as u64, len), "{context}: {step}");
        }
    };
    check(&own, "the writer's own view");
    let reader = spec().open_reader(&path)?;
    check(&events(reader.file())?, "a reader");
    assert_eq!(reader.record_count()?, sizes.len());
    drop(writer);
    let mut writer = spec().open_writer(&path)?;
    check(&events(writer.file())?, "the writer, reopened");
    writer.push(&Event {
        step: 99,
        what: body(99, 10),
    })?;
    // The second session also grows the region by chunks and the file by
    // keyed pages and matrix tiles, after the region's own records.
    writer.push(&Event {
        step: 100,
        what: body(100, 3_000_000),
    })?;
    for cell in 0..64 {
        writer.put_keyed(&Particles {
            cell,
            xs: vec![cell as f32; 2000],
        })?;
        writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: cell as f64 })?;
    }
    writer.sync()?;
    drop(writer);
    for session in 0..3u64 {
        let mut writer = spec().open_writer(&path)?;
        writer.push(&Event {
            step: 200 + session,
            what: body(session, 1_000),
        })?;
        writer.close()?;
    }
    let reader = spec().open_reader(&path)?;
    let seen = events(reader.file())?;
    assert_eq!(seen.len(), sizes.len() + 5);
    check(&seen[..sizes.len()], "after later sessions");
    assert_eq!(seen[sizes.len()].step, 99);
    assert!(seen[sizes.len() + 1].what == body(100, 3_000_000));
    assert_eq!(seen[sizes.len() + 4].step, 202);
    assert_eq!(reader.file().verify_all()?, seen.len());
    let mut list = Particles::empty();
    let mut field = Field::empty();
    for cell in 0..64 {
        assert!(reader.get_keyed(&cell, &mut list)?);
        assert_eq!(list.xs, vec![cell as f32; 2000]);
        reader.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
        assert_eq!(field.rho, cell as f64);
    }
    // Sequences rise across sessions.
    let walked = entries(reader.file())?;
    assert!(
        walked
            .windows(2)
            .all(|pair| pair[0].sequence() < pair[1].sequence())
    );
    Ok(())
}

#[test]
fn unpublished_records_are_invisible_and_gone_after_reopen() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unpublished");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    writer.push(&Event {
        step: 0,
        what: body(0, 40),
    })?;
    writer.sync()?;
    let mut reader = spec().open_reader(&path)?;
    writer.push(&Event {
        step: 1,
        what: body(1, 90_000),
    })?;
    writer.flush()?;
    assert_eq!(reader.follow()?, 0);
    assert_eq!(events(reader.file())?.len(), 1);
    assert_eq!(events(spec().open_reader(&path)?.file())?.len(), 1);
    assert_eq!(events(writer.file())?.len(), 2);
    // Dropped without a sync: the record was never published.
    drop(writer);
    let mut writer = spec().open_writer(&path)?;
    assert_eq!(events(writer.file())?.len(), 1);
    // The next writer writes over it.
    writer.push(&Event {
        step: 2,
        what: body(2, 30),
    })?;
    writer.sync()?;
    assert!(reader.follow()? > 0);
    let seen = events(reader.file())?;
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].step, 2);
    assert_eq!(seen[1].what, body(2, 30));
    Ok(())
}

#[test]
fn one_sync_publishes_log_matrix_and_keyed_together() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("together");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    let write = |writer: &mut varlit::VarlitWriter, step: u64| -> varlit::Result<()> {
        for cell in 0..64 {
            writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: step as f64 })?;
            writer.put_keyed(&Particles {
                cell,
                xs: vec![step as f32; (step % 7) as usize + 1],
            })?;
        }
        writer.push(&Tick {
            step,
            at: step * 10,
        })?;
        writer.push(&Event {
            step,
            what: body(step, (step as usize * 977) % 5000),
        })?;
        Ok(())
    };
    // What a reader shows: the same step in the matrix, in keyed storage
    // and as the newest log records.
    let seen = |reader: &varlit::VarlitReader| -> varlit::Result<Option<u64>> {
        let all = events(reader.file())?;
        let Some(last) = all.last() else {
            return Ok(None);
        };
        let step = last.step;
        assert_eq!(all.len() as u64, step + 1);
        assert_eq!(last.what, body(step, (step as usize * 977) % 5000));
        let mut field = Field::empty();
        let mut list = Particles::empty();
        for cell in 0..64 {
            reader.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
            assert_eq!(field.rho as u64, step, "cell {cell}");
            assert!(reader.get_keyed(&cell, &mut list)?);
            assert_eq!(list.xs, vec![step as f32; (step % 7) as usize + 1]);
        }
        let mut ticks = vec![Tick::empty(); 64];
        let mut payload = Vec::new();
        let page = reader.blocks::<Tick>(&mut payload, &mut ticks)?;
        assert_eq!(page.filled as u64, step + 1);
        assert_eq!(ticks[page.filled - 1].at, step * 10);
        Ok(Some(step))
    };
    write(&mut writer, 0)?;
    writer.sync()?;
    let mut reader = spec().open_reader(&path)?;
    assert_eq!(seen(&reader)?, Some(0));
    for step in 1..12 {
        write(&mut writer, step)?;
        reader.follow()?;
        assert_eq!(seen(&reader)?, Some(step - 1), "staged, not published");
        writer.sync()?;
        assert_eq!(seen(&reader)?, Some(step - 1), "before follow");
        reader.follow()?;
        assert_eq!(seen(&reader)?, Some(step));
    }
    Ok(())
}

#[test]
fn a_region_file_carries_layout_version_4() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("version");
    drop(spec().create_writer_with_dims(&path, dims())?);
    let bytes = std::fs::read(&path)?;
    let at = bytes
        .windows(4)
        .position(|window| window == b"VMTA")
        .expect("the matrix metadata record");
    assert_eq!(&bytes[at + 4..at + 6], &4u16.to_le_bytes());
    assert!(bytes.windows(4).any(|window| window == b"VLGR"));
    // The same format without the declaration refuses the file by its
    // layout version, whatever it pins.
    let linear = spec()
        .with_log_storage(varlit::LogStorage::Linear)
        .with_schema_hash(0);
    assert!(matches!(
        linear.open_reader(&path),
        Err(Error::StorageVersionMismatch {
            storage: "matrix",
            expected: 3,
            actual: 4
        })
    ));
    // And a file without a region is not opened as one, whatever hash the
    // declaring format is given.
    let path = dir.path().join("linear");
    let undeclared = spec()
        .with_log_storage(varlit::LogStorage::Linear)
        .with_computed_schema_hash();
    drop(undeclared.create_writer_with_dims(&path, dims())?);
    let bytes = std::fs::read(&path)?;
    assert!(!bytes.windows(4).any(|window| window == b"VLGR"));
    assert!(matches!(
        spec().open_reader(&path),
        Err(Error::SchemaHashMismatch { .. })
    ));
    for opened in [
        spec()
            .with_schema_hash(undeclared.schema_hash())
            .open_reader(&path)
            .map(drop),
        spec()
            .with_schema_hash(undeclared.schema_hash())
            .open_writer(&path)
            .map(drop),
    ] {
        assert!(matches!(
            opened,
            Err(Error::StorageVersionMismatch {
                storage: "matrix",
                expected: 4,
                actual: 3
            })
        ));
    }
    assert_eq!(
        std::fs::read(&path)?,
        bytes,
        "a refused open changes nothing"
    );
    Ok(())
}

/// A reader that follows a publication reads the chunks the region grew
/// by since it opened.
#[test]
fn a_reader_follows_into_new_chunks() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("follow");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    writer.push(&Event {
        step: 0,
        what: body(0, 10),
    })?;
    writer.sync()?;
    let mut reader = spec().open_reader(&path)?;
    let mut grown = 0;
    for step in 1..40u64 {
        writer.push(&Event {
            step,
            what: body(step, 50_000),
        })?;
        if step % 4 == 3 {
            writer.sync()?;
            grown += reader.follow()?;
            let seen = events(reader.file())?;
            assert_eq!(seen.len() as u64, step + 1);
            for event in &seen[1..] {
                assert!(event.what == body(event.step, 50_000), "{}", event.step);
            }
        }
    }
    // Every byte of the region the reader did not have when it opened.
    assert!(grown > 39 * 50_000);
    assert_eq!(reader.follow()?, 0);
    Ok(())
}

/// Every record a handle shows, in file order.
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
/// pays one barrier: the ring checks their bytes instead of making them
/// durable first. Matrix and keyed changes in the same publication cost
/// what they cost without the log records. A chunk appended for the
/// records costs the second barrier, as any appended record does.
#[test]
fn a_publication_of_log_records_into_held_chunks_pays_one_barrier() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("barriers");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    assert!(writer.lend_batch_buffer(vec![0u8; 64 * 1024]).is_none());
    let cell = |writer: &mut varlit::VarlitWriter, step: u64| {
        writer.put_matrix_cell(MatrixKey::new(step % 64, 0), &Field { rho: step as f64 })
    };
    let keyed = |writer: &mut varlit::VarlitWriter, step: u64| {
        writer.put_keyed(&Particles {
            cell: step % 64,
            xs: vec![step as f32; 9],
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
    // Every tile and keyed page written once, so the rounds below change
    // what the file holds.
    for step in 0..64 {
        cell(&mut writer, step)?;
        keyed(&mut writer, step)?;
    }
    writer.sync()?;
    let mut step = 100u64;
    let mut next = || {
        step += 1;
        step
    };
    // Without log records.
    let s = next();
    let matrix_alone = barriers_of(&mut writer, |w| cell(w, s))?;
    let s = next();
    let keyed_alone = barriers_of(&mut writer, |w| keyed(w, s))?;
    let s = next();
    let both_alone = barriers_of(&mut writer, |w| {
        cell(w, s)?;
        keyed(w, s)
    })?;
    assert_eq!((matrix_alone, keyed_alone, both_alone), (1, 1, 1));
    // Log records alone, into chunk 0.
    let s = next();
    assert_eq!(barriers_of(&mut writer, |w| log(w, s))?, 1, "log alone");
    // With matrix and keyed changes: what those cost alone.
    let s = next();
    let with_matrix = barriers_of(&mut writer, |w| {
        log(w, s)?;
        cell(w, s)
    })?;
    assert_eq!(with_matrix, matrix_alone, "log and matrix");
    let s = next();
    let with_keyed = barriers_of(&mut writer, |w| {
        keyed(w, s)?;
        log(w, s)
    })?;
    assert_eq!(with_keyed, keyed_alone, "log and keyed");
    let s = next();
    let with_both = barriers_of(&mut writer, |w| {
        log(w, s)?;
        cell(w, s)?;
        keyed(w, s)?;
        log(w, s + 1000)
    })?;
    assert_eq!(with_both, both_alone, "log, matrix and keyed");
    // A batch push reserves room for as much as its buffer can stage, 64
    // KiB here, which reaches past chunk 0: chunk 1 is appended. The batch
    // after it stays in the chunks held.
    let batch: Vec<Event> = (0..20u64)
        .map(|at| Event {
            step: at,
            what: body(at, 100 + at as usize * 37),
        })
        .collect();
    let mut batched = [0u64; 2];
    for barriers in &mut batched {
        *barriers = barriers_of(&mut writer, |w| {
            w.file_mut()
                .push_iter::<Event, _>(&batch, varlit::BatchOptions::default())?;
            Ok(())
        })?;
    }
    assert_eq!(batched, [2, 1], "batch pushes");
    // A record from chunk 0 into chunk 1, both held: two runs, one barrier.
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
    assert_eq!(crossing, 1, "a record across two held chunks");
    // A record that reaches chunk 2: the chunk is appended.
    let grown = barriers_of(&mut writer, |w| {
        w.push(&Event {
            step: 0,
            what: body(2, 70_000),
        })
        .map(drop)
    })?;
    assert_eq!(grown, 2, "a new chunk");
    // And the publication after it, inside that chunk.
    let s = next();
    assert_eq!(
        barriers_of(&mut writer, |w| log(w, s))?,
        1,
        "after the chunk"
    );
    // A reopened writer continues the same way.
    drop(writer);
    let mut writer = spec().open_writer(&path)?;
    let s = next();
    assert_eq!(
        barriers_of(&mut writer, |w| log(w, s))?,
        1,
        "after a reopen"
    );
    let reader = spec().open_reader(&path)?;
    assert_eq!(writer.file().record_count()?, reader.file().record_count()?);
    Ok(())
}

/// A recovery reads the checked bytes of an unconfirmed publication back,
/// so a publication checks at most 32 MiB of log records: with more it
/// pays the barrier before its commit frame instead. Nothing is refused.
#[test]
fn a_publication_past_the_read_back_bound_pays_two_barriers() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("bound");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    let mut step = 0u64;
    let mut push = |writer: &mut varlit::VarlitWriter, len: usize| {
        step += 1;
        writer
            .push(&Event {
                step,
                what: vec![step as u8; len],
            })
            .map(drop)
    };
    // Past stream position 64 MiB: the chunk from there holds 64 MiB.
    for _ in 0..9 {
        push(&mut writer, 8 << 20)?;
    }
    writer.sync()?;
    let under = barriers_of(&mut writer, |w| {
        push(w, 8 << 20)?;
        push(w, 8 << 20)
    })?;
    assert_eq!(under, 1, "16 MiB into a held chunk");
    let over = barriers_of(&mut writer, |w| {
        for _ in 0..4 {
            push(w, 8 << 20)?;
        }
        push(w, 1 << 20)
    })?;
    assert_eq!(over, 2, "33 MiB into a held chunk");
    let after = barriers_of(&mut writer, |w| push(w, 1000))?;
    assert_eq!(after, 1, "the publication after");
    drop(writer);
    let reader = spec().open_reader(&path)?;
    assert_eq!(reader.file().record_count()?, 17);
    Ok(())
}

fn entries(file: &varlit::VarlitFile) -> varlit::Result<Vec<varlit::RecordIndexEntry>> {
    let mut out = Vec::new();
    let mut page = vec![varlit::RecordIndexEntry::EMPTY; 5];
    let mut at = file.index_entries(&mut page)?;
    loop {
        out.extend(page[..at.filled].iter().cloned());
        match at.next {
            Some(next) => at = file.index_entries_from(next, &mut page)?,
            None => return Ok(out),
        }
    }
}

/// Records are laid end to end in the region, whichever block they are of:
/// a reader walks them in the order they were pushed, with rising
/// sequences, each starting where the one before it ends.
#[test]
fn several_log_blocks_keep_their_file_order() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("interleaved");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    let mut pushed = Vec::new();
    for step in 0..400u64 {
        if step % 3 == 0 {
            writer.push(&Tick { step, at: step + 1 })?;
            pushed.push(4u32);
        }
        writer.push(&Event {
            step,
            what: body(step, (step as usize * 131) % 1500),
        })?;
        pushed.push(3);
        if step % 50 == 49 {
            // Storage records (a matrix publication) do not enter the walk.
            writer.put_matrix_cell(MatrixKey::new(step % 64, 0), &Field { rho: 1.0 })?;
            writer.sync()?;
        }
    }
    writer.sync()?;
    let reader = spec().open_reader(&path)?;
    for file in [writer.file(), reader.file()] {
        let walked = entries(file)?;
        let ids: Vec<u32> = walked.iter().map(|entry| entry.block_id()).collect();
        assert_eq!(ids, pushed);
        let mut end = 0;
        let mut sequence = 0;
        for entry in &walked {
            assert_eq!(entry.record_offset(), end, "records are end to end");
            assert!(entry.sequence() > sequence || end == 0);
            sequence = entry.sequence();
            end = entry.physical_end();
        }
        assert_eq!(file.record_count()?, pushed.len());
        let scanned = file.scan().collect::<varlit::Result<Vec<_>>>()?;
        assert_eq!(scanned.len(), pushed.len());
        let mut ticks = Vec::new();
        file.decode_blocks_into::<Tick>(&mut ticks)?;
        assert_eq!(ticks.len(), 134);
        assert!(ticks.iter().all(|tick| tick.at == tick.step + 1));
        // One record by its position, as the walk named it.
        let entry = &walked[walked.len() / 2];
        let mut payload = Vec::new();
        file.read_payload_into(entry, &mut payload)?;
        assert_eq!(payload.len() as u64, entry.payload_len());
        assert_eq!(file.verify_all()?, pushed.len());
    }
    Ok(())
}

mod small_records {
    varlit::varlit_format! {
        pub format SmallRecords {
            magic: b"LOGRGSML";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            log_storage: region;
            limits { record_payload: 131_072; }
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [8, 1]) {
                    rho: f64,
                }
                variable Event(id = 3) {
                    step: u64,
                    what: Vec<u8>,
                }
            }
        }
    }
}

/// With a record payload limit of 128 KiB a region record holds 128 KiB:
/// chunk 3 of the region (256 KiB, from stream position 256 KiB) is two
/// region records, with a record header between them in the file. Records
/// of the log cross that boundary and read back whole.
#[test]
fn records_cross_a_region_record_boundary() -> varlit::Result<()> {
    use small_records::{Event, SmallRecords};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("boundary");
    let dims = MatrixDimensions::from_pairs([("cell", 8), ("one", 1)]);
    let mut writer = SmallRecords::spec().create_writer_with_dims(&path, dims)?;
    let boundary = 384 * 1024u64;
    let mut step = 0u64;
    let mut crossed = 0;
    let mut end = 0u64;
    while end < boundary + 300_000 {
        // Lengths that put record starts, headers and payloads at
        // different distances from the boundary.
        let len = 3_000 + (step as usize * 7919) % 90_000;
        let info = writer.push_info(&Event {
            step,
            what: body(step, len),
        })?;
        assert_eq!(info.record_offset, end);
        end = writer.file().record_entry_at(end)?.physical_end();
        if info.record_offset < boundary && end > boundary {
            crossed += 1;
        }
        step += 1;
        if step.is_multiple_of(4) {
            writer.sync()?;
        }
    }
    writer.sync()?;
    assert_eq!(crossed, 1);
    let reader = SmallRecords::spec().open_reader(&path)?;
    for file in [writer.file(), reader.file()] {
        let mut all = Vec::new();
        file.decode_blocks_into::<Event>(&mut all)?;
        assert_eq!(all.len() as u64, step);
        for (step, event) in all.iter().enumerate() {
            let len = 3_000 + (step * 7919) % 90_000;
            assert_eq!(event.step, step as u64);
            assert!(event.what == body(step as u64, len), "record {step}");
        }
    }
    // A record longer than the declared limit is refused as in any file.
    assert!(matches!(
        writer.push(&Event {
            step,
            what: vec![0; 131_072],
        }),
        Err(Error::LimitExceeded { .. })
    ));
    Ok(())
}

/// A batch push writes the records single pushes write, in the same order
/// at the same positions, whatever the buffer holds at a time. Sequences
/// may differ between the two files: a chunk of the region takes one when
/// it is appended, and a batch reserves room for its whole buffer first.
#[test]
fn a_batch_push_writes_what_single_pushes_write() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let lens = [
        0usize, 10, 3000, 50, 61_000, 9, 2000, 120_000, 77, 4000, 4001, 1, 300_000, 12,
    ];
    let batch: Vec<Event> = lens
        .iter()
        .enumerate()
        .map(|(step, len)| Event {
            step: step as u64,
            what: body(step as u64, *len),
        })
        .collect();
    let single_path = dir.path().join("single");
    let mut single = spec().create_writer_with_dims(&single_path, dims())?;
    for round in 0..3 {
        for event in &batch {
            single.push(event)?;
        }
        if round == 1 {
            single.sync()?;
        }
    }
    single.sync()?;
    let expected = entries(single.file())?;
    assert_eq!(expected.len(), 3 * lens.len());
    // Buffers smaller than most records, of a few records, and of all.
    for capacity in [256usize, 8192, 100_000, 1 << 20] {
        let path = dir.path().join(format!("batch-{capacity}"));
        let mut writer = spec().create_writer_with_dims(&path, dims())?;
        let mut buffer = vec![0u8; capacity];
        let info = writer
            .file_mut()
            .push_batch::<Event, _>(&batch, &mut buffer)?;
        assert_eq!(info.records, lens.len() as u64);
        assert_eq!(info.start_offset, 0);
        // The lent buffer serves the same.
        assert!(writer.lend_batch_buffer(buffer).is_none());
        let again = writer
            .file_mut()
            .push_iter::<Event, _>(&batch, varlit::BatchOptions::default())?;
        assert_eq!(again.start_offset, info.end_offset);
        writer.sync()?;
        let mut scratch = vec![0u8; capacity];
        writer
            .file_mut()
            .push_batch::<Event, _>(&batch, &mut scratch)?;
        // Before the last batch is published a reader shows two of three.
        let reader = spec().open_reader(&path)?;
        assert_eq!(reader.record_count()?, 2 * lens.len());
        writer.sync()?;
        let reader = spec().open_reader(&path)?;
        for file in [writer.file(), reader.file()] {
            let seen = entries(file)?;
            assert_eq!(seen.len(), expected.len(), "capacity {capacity}");
            let mut sequence = 0;
            for (seen, expected) in seen.iter().zip(&expected) {
                assert_eq!(seen.record_offset(), expected.record_offset());
                assert_eq!(seen.payload_len(), expected.payload_len());
                assert_eq!(seen.block_id(), expected.block_id());
                assert!(seen.sequence() > sequence);
                sequence = seen.sequence();
            }
            let all = events(file)?;
            for (index, event) in all.iter().enumerate() {
                assert_eq!(*event, batch[index % lens.len()], "capacity {capacity}");
            }
            assert_eq!(file.verify_all()?, expected.len());
        }
    }
    Ok(())
}

mod ledger {
    varlit::varlit_format! {
        pub format Ledger {
            magic: b"LOGRGLED";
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
                    note: String,
                }
                variable Audit(id = 5, key = [account], keyed_storage = log) {
                    account: u64,
                    change: String,
                }
                fixed Tick(id = 4) {
                    step: u64,
                    at: u64,
                }
            }
        }
    }
}

fn refusal<T>(result: varlit::Result<T>) -> &'static str {
    match result {
        Err(Error::InvalidFormatSpec(message)) => message,
        Err(other) => panic!("expected a refusal by the format, got {other:?}"),
        Ok(_) => panic!("expected a refusal, and it was accepted"),
    }
}

/// What a log region does not hold is refused when the format is
/// validated, by name, before any file is created or opened.
#[test]
fn declarations_a_log_region_does_not_support_are_refused() {
    use varlit::{
        BlockResidencyDescriptor, CommitPolicy, LivenessPolicy, ManifestPolicy,
        TransactionMarkerMode,
    };
    let spec = spec();
    let index = spec.index_policy();
    static LEFT_OUT: [BlockResidencyDescriptor; 1] = [BlockResidencyDescriptor::new(3, false)];
    let cases = [
        (
            spec.with_commit_policy(CommitPolicy::TransactionMarker(
                TransactionMarkerMode::OnFlush,
            )),
            "a log region publishes through the ring: transaction-marker commit policies are not supported with log_storage: region",
        ),
        (
            spec.with_commit_policy(CommitPolicy::TransactionMarker(
                TransactionMarkerMode::ExplicitSingleBarrier,
            )),
            "a log region publishes through the ring: transaction-marker commit policies are not supported with log_storage: region",
        ),
        (
            spec.with_index_policy(index.with_checkpoint_on_flush(true)),
            "index checkpoints are not supported with log_storage: region",
        ),
        (
            spec.with_index_policy(index.with_segment_on_flush(true)),
            "segments are not supported with log_storage: region",
        ),
        (
            spec.with_index_policy(index.with_open_digest_on_flush(true)),
            "open digests are not supported with log_storage: region",
        ),
        (
            spec.with_index_policy(index.with_block_offset_chain(true).with_header_tails(true)),
            // Header tails need a transaction-marker commit policy, which
            // is refused above: that requirement answers first.
            "header_tails requires a transaction_marker commit policy",
        ),
        (
            // A format without keyed storage, which refuses a chain of its
            // own accord.
            fixture::RegionFixture::spec().with_index_policy(index.with_keyed_offset_chain(true)),
            "keyed offset chains are not supported with log_storage: region",
        ),
        (
            spec.with_index_policy(index.with_block_offset_chain(true)),
            "block offset chains are not supported with log_storage: region",
        ),
        (
            spec.with_manifest_policy(ManifestPolicy::Embedded),
            "an embedded manifest is not supported with log_storage: region",
        ),
        (
            spec.with_liveness_policy(LivenessPolicy::FooterFlags),
            // Liveness flags live in a record footer, which only a refused
            // commit policy or chain gives a record: that answers first.
            "liveness: footer_flags requires a record footer (declare a commit policy or an offset chain)",
        ),
        (
            spec.with_block_residency(&LEFT_OUT),
            // A block left out of the record list needs a block offset
            // chain, which is refused above: that answers first.
            "a non-resident block requires block_offset_chain to stay reachable",
        ),
    ];
    for (declared, expected) in cases {
        let declared = declared.with_computed_schema_hash();
        assert_eq!(refusal(declared.validate()), expected);
        // And so no file is created.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("refused");
        assert_eq!(
            refusal(declared.create_writer_with_dims(&path, fixture::dims())),
            expected
        );
        assert!(!path.exists());
    }
    spec.validate().expect("the format itself is valid");
}

/// The calls a region file refuses, each with its reason, and what it
/// leaves working beside them.
#[test]
fn operations_a_log_region_does_not_support_are_refused() -> varlit::Result<()> {
    use ledger::{Audit, Balance, Ledger, Tick};
    #[cfg(feature = "mmap")]
    const NO_MMAP: &str = "mmap record views are not supported on a file with a log region: a record of the region is not one run of the file's bytes";
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refusals");
    let mut writer = Ledger::spec().create_writer_with_dims(&path, dims())?;
    writer.push(&Tick { step: 1, at: 2 })?;
    // A keyed block kept in the log is a log record like any other: its
    // newest record per key is what a read shows.
    for (account, change) in [(1u64, "opened"), (2, "opened"), (1, "credited")] {
        writer.push_keyed(&Audit {
            account,
            change: change.into(),
        })?;
    }
    writer.put_keyed(&Balance {
        account: 1,
        note: "one".into(),
    })?;
    writer.sync()?;

    // No marker goes into the region (tombstones, ops and metadata entries
    // do; see `a_delete_in_a_log_region_is_kept_as_history` and
    // `metadata_entries_in_a_log_region_are_published_and_kept`).
    assert_eq!(
        refusal(writer.commit()),
        "commit markers require transaction_marker commit policy"
    );
    assert_eq!(
        refusal(writer.commit_durable()),
        "commit markers require transaction_marker commit policy"
    );
    // Nothing rewrites a record of the region.
    assert_eq!(
        refusal(writer.replace_rewrite(0, &Tick { step: 1, at: 3 })),
        "native rewrite is not supported for matrix files"
    );
    assert_eq!(
        refusal(writer.defragment()),
        "defragment requires liveness: footer_flags — without it no record is ever dead"
    );
    assert_eq!(
        refusal(writer.mark_record_dead(0)),
        "marking a record requires liveness: footer_flags"
    );
    // No chain and no sequence mark is kept.
    assert_eq!(
        refusal(writer.seek_sequence(1)),
        "seek_sequence is not supported on a file with a log region"
    );
    assert_eq!(
        refusal(writer.file().block_chain(4).map(drop)),
        "block_chain requires block_offset_chain"
    );
    assert_eq!(
        refusal(writer.file().keyed_chain(0).map(drop)),
        "keyed_chain requires keyed_offset_chain"
    );
    assert_eq!(writer.file().block_tail_offset(4), None);
    assert_eq!(writer.file().anchor(1)?, None);
    assert_eq!(writer.file().metadata("key")?, None);
    // The refused calls wrote nothing and left the writer usable.
    writer.push(&Tick { step: 2, at: 4 })?;
    writer.sync()?;

    let reader = Ledger::spec().open_reader(&path)?;
    assert_eq!(reader.record_count()?, 5);
    let audits = reader.file().keyed_blocks::<Audit>()?;
    assert_eq!(audits.len(), 2);
    let mut balance = Balance::empty();
    assert!(reader.get_keyed(&1, &mut balance)?);
    let mut page = vec![varlit::RecordIndexEntry::EMPTY; 8];
    let walked = reader.index_entries(&mut page)?;
    assert_eq!(walked.filled, 5);
    // SAFETY: nothing is mapped: each call is refused before it maps.
    #[cfg(feature = "mmap")]
    unsafe {
        assert_eq!(refusal(reader.file().mmap_payloads().map(drop)), NO_MMAP);
        assert_eq!(
            refusal(reader.file().mmap_payload_window(&page[0]).map(drop)),
            NO_MMAP
        );
        assert_eq!(
            refusal(reader.file().mmap_payload_range(0..1).map(drop)),
            NO_MMAP
        );
        // The matrix is not a record view.
        reader.file().mmap_matrix()?;
    }
    // A stream handle has no matrix, so it has no log region either.
    assert!(matches!(
        varlit::VarlitStreamReader::open(Ledger::spec(), &path, varlit::StreamOptions::default()),
        Err(Error::StreamingUnsupported)
    ));
    Ok(())
}

#[path = "support/log_region_fixture.rs"]
mod fixture;
#[path = "support/ring_frames.rs"]
mod ring_frames;

fn fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/log-region")
        .join(format!("{}.varlit", fixture::NAME))
}

/// Writes `fixtures/log-region/region.varlit` again when
/// `VARLIT_WRITE_LOG_REGION_FIXTURE` is set; see the README beside it.
#[test]
#[ignore = "writes fixtures on request; checks nothing"]
fn the_fixture_is_written_on_request() -> varlit::Result<()> {
    // A larger file of the `Sim` format, for the same check with an earlier
    // release: its keyed pages pass the first anchor, so an open that
    // resumes there frames no region record.
    if let Some(path) = std::env::var_os("VARLIT_WRITE_LOG_REGION_PROBE") {
        let path = std::path::PathBuf::from(path);
        let _ = std::fs::remove_file(&path);
        let mut writer = spec().create_writer_with_dims(&path, dims())?;
        writer.push(&Event {
            step: 0,
            what: body(0, 100),
        })?;
        for cell in 0..3000u64 {
            writer.put_keyed(&Particles {
                cell,
                xs: vec![cell as f32; 600],
            })?;
        }
        writer.sync()?;
    }
    // And a matrix-only file whose last records are a matrix chunk that
    // passes several anchors.
    if let Some(path) = std::env::var_os("VARLIT_WRITE_LOG_REGION_GROWN") {
        let path = std::path::PathBuf::from(path);
        let _ = std::fs::remove_file(&path);
        let growing = fixture::RegionFixture::spec()
            .with_growing_matrix_dimension("cell", 8)
            .with_computed_schema_hash();
        let mut writer = growing.create_writer_with_dims(&path, fixture::dims())?;
        writer.push(&fixture::event(1))?;
        writer.put_matrix_cell(MatrixKey::new(600_000, 0), &fixture::Field { rho: 1.0 })?;
        writer.sync()?;
    }
    if std::env::var_os("VARLIT_WRITE_LOG_REGION_FIXTURE").is_none() {
        return Ok(());
    }
    let path = fixture_path();
    let _ = std::fs::remove_file(&path);
    fixture::write(&path)?;
    let _ = std::fs::remove_file(path.with_extension("varlit.lock"));
    Ok(())
}

/// The committed fixture is a region file: this build reads it, and an
/// earlier release refuses it.
///
/// What refuses it there cannot run here: 0.13.1 was run against this file
/// and two larger ones outside the repository (the README beside the
/// fixture has the program and what it printed). This test pins the bytes
/// those refusals rest on: the matrix metadata record's layout version is
/// 4, which 0.13.1 answers with `StorageVersionMismatch`, and the region's
/// chunk is a storage record of version 8, which 0.13.1 refuses when it
/// frames it; and the schema hash is not the one the undeclared format has.
#[test]
fn the_fixture_is_a_region_file_earlier_releases_refuse() -> varlit::Result<()> {
    use fixture::{CELLS, EVENTS, RegionFixture};
    let bytes = std::fs::read(fixture_path())?;
    let meta = bytes
        .windows(4)
        .position(|window| window == b"VMTA")
        .expect("the matrix metadata record");
    assert_eq!(&bytes[meta + 4..meta + 6], &4u16.to_le_bytes());
    // The metadata record's own header, 32 bytes before its payload: block
    // id `0xFFFF_FFF3`, storage record version 1.
    assert_eq!(&bytes[meta - 32..meta - 28], &0xFFFF_FFF3u32.to_le_bytes());
    assert_eq!(&bytes[meta - 28..meta - 26], &1u16.to_le_bytes());
    // A storage record of version 8 (a chunk of the log region) follows.
    let region_record = [0xF3, 0xFF, 0xFF, 0xFF, 8, 0];
    assert!(bytes.windows(6).any(|window| window == region_record));
    let spec = RegionFixture::spec();
    let undeclared = spec
        .with_log_storage(varlit::LogStorage::Linear)
        .with_computed_schema_hash();
    assert_ne!(spec.schema_hash(), undeclared.schema_hash());
    // The hash 0.13.1 computed for the undeclared format.
    assert_eq!(undeclared.schema_hash(), 0xac64_a264_f7ee_dcf5);
    assert!(matches!(
        undeclared.open_reader(fixture_path()),
        Err(Error::SchemaHashMismatch { .. })
    ));
    assert!(matches!(
        undeclared.with_schema_hash(0).open_reader(fixture_path()),
        Err(Error::StorageVersionMismatch {
            storage: "matrix",
            expected: 3,
            actual: 4
        })
    ));

    // This build reads what was published, and not the record after it.
    let reader = spec.open_reader(fixture_path())?;
    assert_eq!(reader.record_count()?, EVENTS as usize);
    let mut page = vec![fixture::Event::empty(); EVENTS as usize + 1];
    let mut payload = Vec::new();
    let got = reader.blocks::<fixture::Event>(&mut payload, &mut page)?;
    assert_eq!(got.filled, EVENTS as usize);
    for (step, event) in page[..got.filled].iter().enumerate() {
        assert_eq!(*event, fixture::event(step as u64));
    }
    let mut field = fixture::Field::empty();
    for cell in 0..CELLS {
        reader.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
        assert_eq!(field.rho, cell as f64);
    }
    Ok(())
}

/// The committed fixture was written before ring frames were chained: its
/// ring has header version 2. This build reads it, continues it and keeps
/// its ring at version 2, each frame checked alone, so the file stays one
/// the build that wrote it reads; the same writes in a file this build
/// creates go to a ring of version 4.
#[test]
fn the_fixture_keeps_the_ring_version_it_was_written_with() -> varlit::Result<()> {
    use fixture::{CELLS, EVENTS, RegionFixture};
    use ring_frames::{Ring, VERSION_DIGESTED, VERSION_SEPARATE};
    const RING_BYTES: usize = 69_632;
    let dir = tempfile::tempdir()?;
    let continued = dir.path().join("continued.varlit");
    std::fs::copy(fixture_path(), &continued)?;
    let created = dir.path().join("created.varlit");
    fixture::write(&created)?;
    for (path, version) in [(&continued, VERSION_SEPARATE), (&created, VERSION_DIGESTED)] {
        let before = std::fs::read(path)?;
        let ring = Ring::find(&before, RING_BYTES);
        let old = ring.header(&before);
        let spec = RegionFixture::spec();
        let mut writer = spec.open_writer(path)?;
        for cell in 0..CELLS {
            writer.put_matrix_cell(
                MatrixKey::new(cell, 0),
                &fixture::Field {
                    rho: -(cell as f64),
                },
            )?;
        }
        writer.push(&fixture::event(EVENTS))?;
        writer.sync()?;
        drop(writer);
        let after = std::fs::read(path)?;
        for file in [&before, &after] {
            assert!(ring.slots(file).iter().all(|slot| slot.version == version));
            assert_eq!(ring.believed_by_0_13(file), version == VERSION_SEPARATE);
        }
        let new = ring.header(&after);
        assert!(new.published > old.published, "{old:?} {new:?}");
        let frames = ring.frames(&after, old.head, new.published);
        assert!(!frames.is_empty());
        let mut link = None;
        for frame in &frames {
            let expected = if version == VERSION_DIGESTED {
                frame.check_v4(&after, link)
            } else {
                frame.crc_alone(&after)
            };
            assert_eq!(frame.stored_crc(&after), expected, "{frame:?}");
            link = Some(frame.stored_crc(&after));
        }
        let reader = spec.open_reader(path)?;
        assert_eq!(reader.record_count()?, EVENTS as usize + 1);
        let mut field = fixture::Field::empty();
        for cell in 0..CELLS {
            reader.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
            assert_eq!(field.rho, -(cell as f64));
        }
    }
    Ok(())
}

/// A `delete` in a region file appends a tombstone to the region, as it
/// appends one to the log of a file without a region: the key reads as
/// deleted, and every record before it, the tombstone included, stays in
/// the file as its history. It is published with the `sync` that publishes
/// the matrix and keyed changes made with it.
#[test]
fn a_delete_in_a_log_region_is_kept_as_history() -> varlit::Result<()> {
    use ledger::{Audit, Ledger, Tick};
    const TOMBSTONE: u32 = 0xFFFF_FFFE;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history");
    let mut writer = Ledger::spec().create_writer_with_dims(&path, dims())?;
    for (account, change) in [(1u64, "opened"), (2, "opened"), (1, "credited")] {
        writer.push_keyed(&Audit {
            account,
            change: change.into(),
        })?;
    }
    writer.sync()?;
    let reader = Ledger::spec().open_reader(&path)?;
    writer.delete::<Audit>(&1)?;
    writer.push(&Tick { step: 1, at: 2 })?;
    // Not published yet: a reader still sees account 1.
    let accounts = |file: &varlit::VarlitFile| -> varlit::Result<Vec<u64>> {
        let mut out: Vec<u64> = file.keyed_blocks::<Audit>()?.keys().copied().collect();
        out.sort_unstable();
        Ok(out)
    };
    assert_eq!(accounts(reader.file())?, [1, 2]);
    // The writer sees its own delete.
    assert_eq!(accounts(writer.file())?, [2]);
    writer.sync()?;
    let mut reader = reader;
    reader.follow()?;
    let history = |file: &varlit::VarlitFile| -> varlit::Result<Vec<(u32, u64)>> {
        let mut page = vec![varlit::RecordIndexEntry::EMPTY; 16];
        let walked = file.index_entries(&mut page)?;
        Ok(page[..walked.filled]
            .iter()
            .map(|entry| (entry.block_id(), entry.sequence()))
            .collect())
    };
    for (what, file) in [("the writer", writer.file()), ("a follower", reader.file())] {
        assert_eq!(accounts(file)?, [2], "{what}");
        let seen = history(file)?;
        // Three audits, the tombstone, the tick: nothing was removed.
        assert_eq!(seen.len(), 5, "{what}: {seen:?}");
        assert_eq!(seen[3].0, TOMBSTONE, "{what}: {seen:?}");
        assert_eq!(file.record_count()?, 5, "{what}");
    }
    drop(reader);
    drop(writer);
    // Reopened, the history is the same, and the key can come back.
    let mut writer = Ledger::spec().open_writer(&path)?;
    assert_eq!(accounts(writer.file())?, [2]);
    writer.push_keyed(&Audit {
        account: 1,
        change: "reopened".into(),
    })?;
    writer.sync()?;
    drop(writer);
    let reader = Ledger::spec().open_reader(&path)?;
    assert_eq!(accounts(reader.file())?, [1, 2]);
    let seen = history(reader.file())?;
    assert_eq!(seen.len(), 6, "{seen:?}");
    assert_eq!(seen[3].0, TOMBSTONE);
    reader.file().verify_all()?;
    Ok(())
}

/// A publication that deletes a key, changes a cell and appends a record,
/// cut short by a failed write at each of its writes in turn, shows all of
/// it or none of it: the key is deleted exactly when the cell changed.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_delete_is_published_with_the_rest_of_its_publication_or_not_at_all() -> varlit::Result<()> {
    use ledger::{Audit, Field, Ledger, Tick};
    use varlit::VarlitFile;
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("base");
    {
        let mut writer = Ledger::spec().create_writer_with_dims(&base, dims())?;
        writer.push_keyed(&Audit {
            account: 1,
            change: "opened".into(),
        })?;
        writer.put_matrix_cell(MatrixKey::new(0, 0), &Field { rho: 0.0 })?;
        writer.sync()?;
    }
    let bytes = std::fs::read(&base)?;
    let state = |file: &VarlitFile, context: &str| -> varlit::Result<bool> {
        let mut field = Field::empty();
        file.read_matrix_cell(MatrixKey::new(0, 0), &mut field)?;
        let deleted = file.keyed_blocks::<Audit>()?.is_empty();
        let ticks = file.record_count()?;
        let changed = field.rho == 1.0;
        assert_eq!(deleted, changed, "{context}: the delete without the cell");
        // The audit, then the tombstone and the tick of the publication.
        assert_eq!(ticks, if changed { 3 } else { 1 }, "{context}");
        file.verify_all()?;
        Ok(changed)
    };
    let (mut failed, mut absent) = (0u32, 0u32);
    for after in 0u64.. {
        let path = dir.path().join(format!("fail-{after}"));
        std::fs::write(&path, &bytes)?;
        let stored = {
            let mut writer = Ledger::spec().open_writer(&path)?;
            VarlitFile::inject_in_place_write_failure(Some(after));
            let result = (|| {
                writer.delete::<Audit>(&1)?;
                writer.put_matrix_cell(MatrixKey::new(0, 0), &Field { rho: 1.0 })?;
                writer.push(&Tick { step: 1, at: 2 })?;
                writer.sync()
            })();
            VarlitFile::inject_in_place_write_failure(None);
            result.is_ok()
        };
        let context = format!("write {after} failed");
        let reader = Ledger::spec().open_reader(&path)?;
        let shown = state(reader.file(), &context)?;
        drop(reader);
        let writer = Ledger::spec().open_writer(&path)?;
        let recovered = state(writer.file(), &context)?;
        assert!(
            recovered || !shown,
            "{context}: the writer lost a publication"
        );
        drop(writer);
        std::fs::remove_file(&path)?;
        if stored {
            assert!(shown, "{context}: an acknowledged publication is missing");
            break;
        }
        failed += 1;
        absent += u32::from(!shown);
        assert!(after < 10_000, "the publication never completed");
    }
    assert!(failed > 0 && absent > 0, "{failed} failed, {absent} absent");
    Ok(())
}

/// `write_metadata` in a region file appends its entry to the region: it is
/// visible to the writer at once, to readers from the `sync` that publishes
/// it, and the newest entry per key wins, across reopen.
#[test]
fn metadata_entries_in_a_log_region_are_published_and_kept() -> varlit::Result<()> {
    use ledger::{Ledger, Tick};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("metadata");
    let mut writer = Ledger::spec().create_writer_with_dims(&path, dims())?;
    writer.push(&Tick { step: 1, at: 2 })?;
    writer.write_metadata("run", b"first")?;
    writer.write_metadata("units", b"si")?;
    assert_eq!(
        writer.file().metadata("run")?.as_deref(),
        Some(&b"first"[..])
    );
    let reader = Ledger::spec().open_reader(&path)?;
    assert_eq!(reader.metadata("run")?, None);
    drop(reader);
    writer.sync()?;
    let reader = Ledger::spec().open_reader(&path)?;
    assert_eq!(reader.metadata("run")?.as_deref(), Some(&b"first"[..]));
    drop(reader);
    writer.write_metadata("run", b"second")?;
    writer.sync()?;
    drop(writer);

    let reader = Ledger::spec().open_reader(&path)?;
    assert_eq!(reader.metadata("run")?.as_deref(), Some(&b"second"[..]));
    let mut out = Vec::new();
    assert!(reader.metadata_into("units", &mut out)?);
    assert_eq!(out, b"si");
    assert_eq!(reader.metadata("absent")?, None);
    // Every entry stays as history: one tick and three entries.
    assert_eq!(reader.record_count()?, 4);
    drop(reader);
    let mut writer = Ledger::spec().open_writer(&path)?;
    writer.write_metadata("run", b"third")?;
    writer.sync()?;
    assert_eq!(
        writer.file().metadata("run")?.as_deref(),
        Some(&b"third"[..])
    );
    Ok(())
}

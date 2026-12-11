//! A publication of matrix cells, keyed values and log records in a file
//! with a shared log region (`log_storage: region`, experimental) is
//! recovered whole or not at all by the real open: after the writing
//! process is killed, and after a write of the publication fails part way.
//!
//! The harnesses are the ones `matrix_with_keyed.rs` and `keyed_batch.rs`
//! use for a matrix with keyed storage. Neither keeps an arbitrary subset
//! of the pending writes, as a power loss may; that is tested below the
//! file, on the ring (`matrix_tiles/log_io_tests.rs`).

use varlit::{FormatSpec, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Sim {
        magic: b"LOGRGCRS";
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

const CELLS: u64 = 64;

fn dims() -> MatrixDimensions {
    MatrixDimensions::from_pairs([("cell", CELLS), ("one", 1)])
}

/// A small ring, so kills and failed writes land in checkpoints as well as
/// in publications.
fn spec() -> FormatSpec {
    Sim::spec().with_ring_bytes(4096 + 64 * 1024)
}

fn particles(cell: u64, step: u64) -> Particles {
    Particles {
        cell,
        xs: vec![step as f32; ((cell * 7 + step * 13) % 97) as usize],
    }
}

/// The event of `step`: its length changes from step to step, and every
/// 16th is longer than chunk 0 of the region.
fn event(step: u64) -> Event {
    let len = if step % 16 == 5 {
        70_000
    } else {
        (step as usize * 977) % 3000
    };
    Event {
        step,
        what: (0..len)
            .map(|at| (step.wrapping_mul(31).wrapping_add(at as u64 * 7) % 251) as u8)
            .collect(),
    }
}

/// Writes one step: every cell's field and particle list, a tick and an
/// event. One `sync` publishes it.
fn step(writer: &mut varlit::VarlitWriter, step: u64) -> varlit::Result<()> {
    for cell in 0..CELLS {
        writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: step as f64 })?;
        writer.put_keyed(&particles(cell, step))?;
    }
    writer.push(&Tick {
        step,
        at: step * 10,
    })?;
    writer.push(&event(step))?;
    Ok(())
}

/// The step a file shows through `file`, held to be the same step in the
/// matrix, in keyed storage and in the log: steps `0..=step` are in the log,
/// whole, and nothing of a later one is anywhere.
fn one_step(file: &varlit::VarlitFile, context: &str) -> varlit::Result<u64> {
    let mut field = Field::empty();
    file.read_matrix_cell(MatrixKey::new(0, 0), &mut field)?;
    let at = field.rho as u64;
    let mut list = Particles::empty();
    for cell in 0..CELLS {
        file.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
        assert_eq!(field.rho as u64, at, "{context}: cell {cell}");
        assert!(file.get_keyed(&cell, &mut list)?, "{context}: key {cell}");
        assert_eq!(list, particles(cell, at), "{context}: key {cell}");
    }
    assert_eq!(file.record_count()? as u64, 2 * (at + 1), "{context}");
    assert_eq!(file.verify_all()? as u64, 2 * (at + 1), "{context}");
    let mut events = vec![Event::empty(); 4];
    let mut ticks = vec![Tick::empty(); 64];
    let mut payload = Vec::new();
    let (mut seen, mut from) = (0u64, None);
    loop {
        let page = match from {
            None => file.blocks::<Event>(&mut payload, &mut events)?,
            Some(from) => file.blocks_from::<Event>(from, &mut payload, &mut events)?,
        };
        for got in &events[..page.filled] {
            assert!(*got == event(seen), "{context}: event {seen}");
            seen += 1;
        }
        match page.next {
            Some(next) => from = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, at + 1, "{context}: events");
    let (mut seen, mut from) = (0u64, None);
    loop {
        let page = match from {
            None => file.blocks::<Tick>(&mut payload, &mut ticks)?,
            Some(from) => file.blocks_from::<Tick>(from, &mut payload, &mut ticks)?,
        };
        for got in &ticks[..page.filled] {
            assert_eq!((got.step, got.at), (seen, seen * 10), "{context}: tick");
            seen += 1;
        }
        match page.next {
            Some(next) => from = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, at + 1, "{context}: ticks");
    Ok(at)
}

// ---- a writer process killed mid-step ----

const CRASH_CHILD: &str = "VARLIT_LOG_REGION_CRASH_CHILD";

fn acked(path: &std::path::Path) -> u64 {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| {
            bytes
                .get(..8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        })
        .unwrap_or(0)
}

/// The writer the parent test kills, run by its parent with `--ignored`.
#[test]
#[ignore = "subprocess entry point; run by a_killed_writer_leaves_whole_publications"]
fn crash_child_writes_steps_until_killed() -> varlit::Result<()> {
    let Some(path) = std::env::var_os(CRASH_CHILD) else {
        return Ok(());
    };
    let path = std::path::PathBuf::from(path);
    let ack = path.with_extension("ack");
    let mut writer = spec()
        .open_writer_with_lock_policy(&path, varlit::WriterLockBreakPolicy::BreakIfProcessAbsent)?;
    // The writer that recovers shows a whole step, as a reader does.
    let mut at = one_step(writer.file(), "the recovering writer")?;
    loop {
        at += 1;
        step(&mut writer, at)?;
        writer.sync()?;
        let staged = ack.with_extension("ack-next");
        std::fs::write(&staged, at.to_le_bytes())?;
        std::fs::rename(&staged, &ack)?;
    }
}

#[test]
fn a_killed_writer_leaves_whole_publications() -> varlit::Result<()> {
    if std::env::var_os(CRASH_CHILD).is_some() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("killed");
    let ack = path.with_extension("ack");
    {
        let mut writer = spec().create_writer_with_dims(&path, dims())?;
        step(&mut writer, 0)?;
        writer.sync()?;
    }
    let mut last = 0;
    for attempt in 0..16u64 {
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "crash_child_writes_steps_until_killed",
                "--ignored",
                "--test-threads=1",
            ])
            .env(CRASH_CHILD, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let started = std::time::Instant::now();
        while acked(&ack) <= last {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "attempt {attempt}: the child wrote no step in 60 s"
            );
            assert!(
                child.try_wait()?.is_none(),
                "attempt {attempt}: the child exited"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis((attempt * 37) % 200));
        child.kill()?;
        child.wait()?;
        let acknowledged = acked(&ack);
        let reader = spec().open_reader(&path)?;
        let seen = one_step(reader.file(), &format!("attempt {attempt}"))?;
        assert!(
            seen == acknowledged || seen == acknowledged + 1,
            "attempt {attempt}: the file shows step {seen}, the writer acknowledged {acknowledged}"
        );
        last = seen;
    }
    assert!(last >= 16, "{last} steps over 16 kills");
    Ok(())
}

// ---- a write of the publication fails ----

/// A step whose `n`th in-place write fails, for every `n` until the step
/// goes through: a reader of the file shows the step before or the whole
/// step, the next writer recovers a whole step and goes on from it.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_publication_cut_short_by_a_failed_write_is_whole_or_absent() -> varlit::Result<()> {
    use varlit::VarlitFile;
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("base");
    {
        let mut writer = spec().create_writer_with_dims(&base, dims())?;
        // Step 5 appends a chunk of the region; the failed step is the one
        // after it and the one that appends the next chunk.
        for at in 0..=4 {
            step(&mut writer, at)?;
            writer.sync()?;
        }
    }
    let bytes = std::fs::read(&base)?;
    let (mut failed, mut absent, mut adopted_by_the_writer) = (0u32, 0u32, 0u32);
    for next in [5u64, 6] {
        let before = next - 1;
        let start = if next == 5 {
            bytes.clone()
        } else {
            let path = dir.path().join("six");
            std::fs::write(&path, &bytes)?;
            let mut writer = spec().open_writer(&path)?;
            step(&mut writer, 5)?;
            writer.sync()?;
            drop(writer);
            std::fs::read(&path)?
        };
        let mut after = 0u64;
        loop {
            let path = dir.path().join(format!("fail-{next}-{after}"));
            std::fs::write(&path, &start)?;
            let stored = {
                let mut writer = spec().open_writer(&path)?;
                VarlitFile::inject_in_place_write_failure(Some(after));
                let result = step(&mut writer, next).and_then(|()| writer.sync());
                VarlitFile::inject_in_place_write_failure(None);
                result.is_ok()
            };
            let context = format!("step {next}, write {after} failed");
            let reader = spec().open_reader(&path)?;
            let seen = one_step(reader.file(), &context)?;
            drop(reader);
            if stored {
                assert_eq!(seen, next, "{context}");
            } else {
                assert!(seen == before || seen == next, "{context}: step {seen}");
                failed += 1;
                absent += u32::from(seen == before);
            }
            // The next writer recovers a whole step and goes on from it:
            // the one the reader showed, or the failed step when its frames
            // all reached the file and only the ring header, which a reader
            // goes by, was not written. A recovering writer reads the
            // frames and checks the bytes they name.
            let mut writer = spec().open_writer(&path)?;
            let recovered = one_step(writer.file(), &context)?;
            assert!(
                recovered == seen || (recovered == next && !stored),
                "{context}: a reader showed step {seen}, the next writer {recovered}"
            );
            adopted_by_the_writer += u32::from(recovered != seen);
            step(&mut writer, recovered + 1)?;
            writer.sync()?;
            drop(writer);
            let reader = spec().open_reader(&path)?;
            assert_eq!(
                one_step(reader.file(), &context)?,
                recovered + 1,
                "{context}"
            );
            drop(reader);
            std::fs::remove_file(&path)?;
            if stored {
                break;
            }
            after += 1;
            assert!(after < 100_000, "the step never completed");
        }
    }
    // Failures landed in the step's writes; some of them before anything
    // was published.
    assert!(
        failed > 10 && absent > 0,
        "{failed} failed, {absent} absent, {adopted_by_the_writer} adopted by the next writer"
    );
    Ok(())
}

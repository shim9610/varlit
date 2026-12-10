//! A format with a matrix and keyed storage: both publish through the
//! matrix's ring, as one generation per `sync`. A simulation step that
//! updates the grid's cells and the per-cell particle lists is seen whole or
//! not at all, by readers and after a crash.

// The matrix and keyed storage verify their data with CRCs.
#![cfg(feature = "integrity")]

use varlit::{FormatSpec, MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

varlit_format! {
    pub format Sim {
        magic: b"SIMKEYED";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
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
        }
    }
}

const CELLS: u64 = 256;

fn spec() -> FormatSpec {
    Sim::spec()
}

fn dims() -> MatrixDimensions {
    MatrixDimensions::from_pairs([("cell", CELLS), ("one", 1)])
}

/// A cell's particle list at `step`: its length changes from step to step.
fn particles(cell: u64, step: u64) -> Particles {
    let len = ((cell * 7 + step * 13) % 97) as usize;
    Particles {
        cell,
        xs: vec![step as f32; len],
    }
}

/// Writes one step: every cell's field and particle list.
fn step(writer: &mut varlit::VarlitWriter, step: u64) -> varlit::Result<()> {
    for cell in 0..CELLS {
        writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: step as f64 })?;
        writer.put_keyed(&particles(cell, step))?;
    }
    Ok(())
}

/// The step a reader shows, checked to be the same step for every cell and
/// every particle list.
fn one_step(reader: &varlit::VarlitReader, context: &str) -> varlit::Result<u64> {
    let mut field = Field::empty();
    reader.read_matrix_cell(MatrixKey::new(0, 0), &mut field)?;
    let at = field.rho as u64;
    let mut list = Particles::empty();
    for cell in 0..CELLS {
        reader.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
        assert_eq!(field.rho as u64, at, "{context}: cell {cell}'s field");
        assert!(
            reader.get_keyed(&cell, &mut list)?,
            "{context}: cell {cell} has no particle list"
        );
        assert_eq!(
            list.xs,
            particles(cell, at).xs,
            "{context}: cell {cell}'s list"
        );
        // The same list as its stored bytes, read in parts.
        let mut buf = [0u8; 16];
        let mut value = Vec::new();
        let len = reader.read_keyed_value_parts::<Particles>(&cell, 0, &mut buf, &mut |part| {
            value.extend_from_slice(part.bytes);
            Ok(true)
        })?;
        assert_eq!(len, Some(value.len() as u64), "{context}: cell {cell}");
        assert!(
            value.ends_with(&xs_bytes(&list.xs)),
            "{context}: cell {cell}'s list in parts"
        );
    }
    Ok(at)
}

/// A particle list's values as keyed storage keeps them at the end of the
/// record's value.
fn xs_bytes(xs: &[f32]) -> Vec<u8> {
    xs.iter().flat_map(|x| x.to_le_bytes()).collect()
}

#[test]
fn a_step_is_published_whole_and_readers_see_one_step() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sim");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    step(&mut writer, 0)?;
    writer.sync()?;
    let mut reader = spec().open_reader(&path)?;
    assert_eq!(one_step(&reader, "first")?, 0);
    // A reader the writer's checkpoints move past is told to follow, as any
    // reader of a ring; what it reads before that is its own step, whole.
    let older =
        |reader: &varlit::VarlitReader, at: u64, context: &str| match one_step(reader, context) {
            Ok(seen) => assert_eq!(seen, at - 1, "{context}"),
            Err(varlit::Error::SnapshotExpired { .. }) => {}
            Err(error) => panic!("{context}: {error}"),
        };
    for at in 1..20 {
        step(&mut writer, at)?;
        // Staged, not published: a follow finds nothing newer.
        reader.follow()?;
        older(&reader, at, "staged");
        writer.sync()?;
        older(&reader, at, "before follow");
        reader.follow()?;
        assert_eq!(one_step(&reader, "after follow")?, at);
    }
    drop(writer);
    // A writer opened again goes on from the last step.
    let mut writer = spec().open_writer(&path)?;
    assert_eq!(writer.file().keyed_storage_stats()?.keys, CELLS);
    step(&mut writer, 20)?;
    // The writer reads what it staged, in parts too.
    let mut buf = [0u8; 16];
    let mut value = Vec::new();
    writer.read_keyed_value_parts::<Particles>(&5, 0, &mut buf, &mut |part| {
        value.extend_from_slice(part.bytes);
        Ok(true)
    })?;
    assert!(value.ends_with(&xs_bytes(&particles(5, 20).xs)));
    writer.sync()?;
    drop(writer);
    let reader = spec().open_reader(&path)?;
    assert_eq!(one_step(&reader, "reopened")?, 20);
    Ok(())
}

/// Keyed changes larger than a round (the change budget) are not published
/// in rounds before the `sync`, as keyed storage alone would: the matrix's
/// staged changes would be published with them. The whole step is one
/// publication, past the ring when it does not fit.
#[test]
fn a_step_larger_than_a_round_is_one_publication() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("big");
    // The smallest change budget: keyed storage alone would end a round
    // (and publish) every MiB of a step.
    let small =
        spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_change_budget(1 << 20));
    let mut writer = small.create_writer_with_dims(&path, dims())?;
    step(&mut writer, 0)?;
    writer.sync()?;
    let mut reader = small.open_reader(&path)?;
    let before = writer.file().keyed_storage_stats()?.generation;
    for at in 1..4 {
        for cell in 0..CELLS {
            writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: at as f64 })?;
            // 16 KiB a list: 4 MiB a step, four times the budget.
            writer.put_keyed(&Particles {
                cell,
                xs: vec![at as f32; 4096],
            })?;
        }
        assert_eq!(
            writer.file().keyed_storage_stats()?.generation,
            before + at - 1,
            "step {at} was published before its sync"
        );
        reader.follow()?;
        let mut field = Field::empty();
        reader.read_matrix_cell(MatrixKey::new(0, 0), &mut field)?;
        assert_eq!(
            field.rho as u64,
            at - 1,
            "step {at} was published before its sync"
        );
        writer.sync()?;
        reader.follow()?;
        let mut list = Particles::empty();
        for cell in 0..CELLS {
            reader.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
            assert_eq!(field.rho as u64, at);
            assert!(reader.get_keyed(&cell, &mut list)?);
            assert_eq!(list.xs, vec![at as f32; 4096], "cell {cell} at step {at}");
        }
    }
    Ok(())
}

// ---- a writer process killed mid-step ----

const CRASH_CHILD: &str = "VARLIT_MATRIX_KEYED_CRASH_CHILD";

/// A small ring, so kills land in checkpoints and in steps streamed past the
/// ring as well as in publications.
fn crash_spec() -> FormatSpec {
    spec().with_ring_bytes(4096 + 64 * 1024)
}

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
#[ignore = "subprocess entry point; run by a_killed_writer_leaves_whole_steps"]
fn crash_child_writes_steps_until_killed() -> varlit::Result<()> {
    let Some(path) = std::env::var_os(CRASH_CHILD) else {
        return Ok(());
    };
    let path = std::path::PathBuf::from(path);
    let ack = path.with_extension("ack");
    let mut writer = crash_spec()
        .open_writer_with_lock_policy(&path, varlit::WriterLockBreakPolicy::BreakIfProcessAbsent)?;
    let mut field = Field::empty();
    writer.read_matrix_cell(MatrixKey::new(0, 0), &mut field)?;
    let mut at = field.rho as u64;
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
fn a_killed_writer_leaves_whole_steps() -> varlit::Result<()> {
    if std::env::var_os(CRASH_CHILD).is_some() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("killed");
    let ack = path.with_extension("ack");
    {
        let mut writer = crash_spec().create_writer_with_dims(&path, dims())?;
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
        let reader = crash_spec().open_reader(&path)?;
        let seen = one_step(&reader, &format!("attempt {attempt}"))?;
        assert!(
            seen == acknowledged || seen == acknowledged + 1,
            "attempt {attempt}: the file shows step {seen}, the writer acknowledged {acknowledged}"
        );
        last = seen;
    }
    Ok(())
}

/// A file created again at the same path is the same file object, emptied
/// and rewritten. A reader opened before holds the old matrix's geometry and
/// pages; `is_current` and `follow` tell it so, instead of reading the new
/// file through them.
#[test]
fn a_reader_is_told_its_file_was_created_again_in_place() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sim");
    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    step(&mut writer, 3)?;
    writer.sync()?;
    drop(writer);
    let mut reader = spec().open_reader(&path)?;
    assert_eq!(one_step(&reader, "first file")?, 3);
    assert!(reader.is_current()?);
    assert_eq!(reader.follow()?, 0);

    let mut writer = spec().create_writer_with_dims(&path, dims())?;
    step(&mut writer, 9)?;
    writer.sync()?;
    assert!(!reader.is_current()?, "the same object holds another file");
    assert!(matches!(reader.follow(), Err(varlit::Error::FileRecreated)));
    // The refusal is not a one-off: the handle never adopts the new file.
    assert!(matches!(reader.follow(), Err(varlit::Error::FileRecreated)));
    let reader = reader.reopen()?;
    assert!(reader.is_current()?);
    assert_eq!(one_step(&reader, "second file")?, 9);
    Ok(())
}

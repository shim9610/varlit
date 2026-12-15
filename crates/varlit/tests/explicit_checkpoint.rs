//! `VarlitFile::checkpoint`: a checkpoint the caller asks for, between
//! publications, instead of one the write-ahead ring runs when it fills.

#[path = "common/private_tempdir.rs"]
mod private_tempdir;

use std::path::Path;

use varlit::{MatrixDimensions, MatrixKey, VarlitWriter, varlit_format};

varlit_format! {
    pub format Shared {
        magic: b"CKPTSHR1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        ring_bytes: 1_048_576;
        keyed_storage: in_place;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [8, 1]) {
                rho: f64,
            }
            variable Particles(id = 2, key = [cell]) {
                cell: u64,
                data: Vec<u8>,
            }
        }
    }
}

mod keyed_only {
    use varlit::varlit_format;

    varlit_format! {
        pub format KeyedOnly {
            magic: b"CKPTKEY1";
            version: 1;
            schema_hash: computed;
            integrity: crc32;
            ring_bytes: 1_048_576;
            keyed_storage: in_place;
            blocks {
                variable Particles(id = 2, key = [cell]) {
                    cell: u64,
                    data: Vec<u8>,
                }
            }
        }
    }
}

varlit_format! {
    pub format Plain {
        magic: b"CKPTPLN1";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        // The append log: a file without a ring. (A log-only format's
        // region brings a ring of its own; see the end of the test.)
        log_storage: linear;
        blocks {
            variable Event(id = 3) {
                step: u64,
            }
        }
    }
}

const CELLS: u64 = 16;

fn dims() -> MatrixDimensions {
    MatrixDimensions::from_pairs([("cell", CELLS), ("one", 1)])
}

fn data(cell: u64, step: u64) -> Vec<u8> {
    (0..(cell * 37 + step * 11) % 700 + 1)
        .map(|at| (at ^ cell ^ step) as u8)
        .collect()
}

/// One step of `writer`: every cell's field and particle list.
fn step(writer: &mut VarlitWriter, step: u64) -> varlit::Result<()> {
    for cell in 0..CELLS {
        writer.put_matrix_cell(
            MatrixKey::new(cell, 0),
            &Field {
                rho: (cell * 1000 + step) as f64,
            },
        )?;
        writer.put_keyed(&Particles {
            cell,
            data: data(cell, step),
        })?;
    }
    Ok(())
}

/// Whether `file` shows every cell as `step` wrote it.
fn shows_step(file: &varlit::VarlitFile, step: u64) -> varlit::Result<bool> {
    let mut field = Field { rho: 0.0 };
    let mut list = Particles {
        cell: 0,
        data: Vec::new(),
    };
    for cell in 0..CELLS {
        file.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
        if field.rho != (cell * 1000 + step) as f64
            || !file.get_keyed::<Particles>(&cell, &mut list)?
            || list.data != data(cell, step)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Asserts that a read of a snapshot a checkpoint moved past either
/// failed with `SnapshotExpired` or showed that snapshot whole, from pages
/// the reader already held: never a mix.
fn expired(read: varlit::Result<bool>) {
    assert!(
        matches!(read, Ok(true) | Err(varlit::Error::SnapshotExpired { .. })),
        "{read:?}"
    );
}

fn checkpoints(writer: &VarlitWriter) -> varlit::Result<u64> {
    Ok(writer.file().storage_stats()?.checkpoints)
}

#[test]
fn a_checkpoint_puts_what_is_published_in_place_and_expires_older_snapshots() -> varlit::Result<()>
{
    let dir = private_tempdir::private_tempdir()?;
    let path = dir.path().join("shared");
    let mut writer = Shared::spec().create_writer_with_dims(&path, dims())?;
    step(&mut writer, 1)?;
    writer.sync()?;
    let mut reader = Shared::spec().open_reader(&path)?;
    assert!(shows_step(reader.file(), 1)?);

    for at in 2..=4 {
        step(&mut writer, at)?;
        writer.sync()?;
    }
    let before = writer.file().storage_stats()?;
    writer.checkpoint()?;
    let after = writer.file().storage_stats()?;
    assert_eq!(after.checkpoints, before.checkpoints + 1);
    assert_eq!(after.barriers, before.barriers + 2, "a checkpoint pays two");
    assert!(after.in_place_writes > before.in_place_writes);
    // The ring is empty: another checkpoint has nothing to do.
    writer.checkpoint()?;
    assert_eq!(checkpoints(&writer)?, after.checkpoints);

    assert!(shows_step(writer.file(), 4)?);
    // A reader that held the first publication gets `SnapshotExpired`
    // instead of a mix of generations, and follows to the newest.
    expired(shows_step(reader.file(), 1));
    reader.follow()?;
    assert!(shows_step(reader.file(), 4)?);
    assert!(shows_step(Shared::spec().open_reader(&path)?.file(), 4)?);

    // Publications after it go through the ring as before.
    step(&mut writer, 5)?;
    writer.sync()?;
    reader.follow()?;
    assert!(shows_step(reader.file(), 5)?);
    writer.close()?;
    let reopened = Shared::spec().open_writer(&path)?;
    assert!(shows_step(reopened.file(), 5)?);
    Ok(())
}

#[test]
fn a_checkpoint_publishes_what_is_staged_first() -> varlit::Result<()> {
    let dir = private_tempdir::private_tempdir()?;
    let path = dir.path().join("staged");
    let mut writer = Shared::spec().create_writer_with_dims(&path, dims())?;
    step(&mut writer, 1)?;
    writer.sync()?;
    let mut reader = Shared::spec().open_reader(&path)?;
    step(&mut writer, 2)?;
    // Not synced: the checkpoint publishes it, then puts it in place.
    writer.checkpoint()?;
    reader.follow()?;
    assert!(shows_step(reader.file(), 2)?);
    drop(writer);
    assert!(shows_step(Shared::spec().open_writer(&path)?.file(), 2)?);
    Ok(())
}

#[test]
fn a_checkpoint_of_keyed_storage_without_a_matrix() -> varlit::Result<()> {
    let dir = private_tempdir::private_tempdir()?;
    let path = dir.path().join("keyed");
    let mut writer = keyed_only::KeyedOnly::spec().create_writer(&path)?;
    let put = |writer: &mut VarlitWriter, at: u64| -> varlit::Result<()> {
        for cell in 0..CELLS {
            writer.put_keyed(&keyed_only::Particles {
                cell,
                data: data(cell, at),
            })?;
        }
        writer.sync().map(|_| ())
    };
    let shows = |file: &varlit::VarlitFile, at: u64| -> varlit::Result<bool> {
        let mut list = keyed_only::Particles {
            cell: 0,
            data: Vec::new(),
        };
        for cell in 0..CELLS {
            if !file.get_keyed::<keyed_only::Particles>(&cell, &mut list)?
                || list.data != data(cell, at)
            {
                return Ok(false);
            }
        }
        Ok(true)
    };
    put(&mut writer, 1)?;
    let mut reader = keyed_only::KeyedOnly::spec().open_reader(&path)?;
    // Keyed storage takes its snapshot on the first keyed read.
    assert!(shows(reader.file(), 1)?);
    put(&mut writer, 2)?;
    let before = checkpoints(&writer)?;
    writer.checkpoint()?;
    assert_eq!(checkpoints(&writer)?, before + 1);
    assert!(shows(writer.file(), 2)?);
    expired(shows(reader.file(), 1));
    reader.follow()?;
    assert!(shows(reader.file(), 2)?);
    put(&mut writer, 3)?;
    drop(writer);
    assert!(shows(
        keyed_only::KeyedOnly::spec().open_writer(&path)?.file(),
        3
    )?);
    Ok(())
}

#[test]
fn a_checkpoint_needs_a_writer_and_only_syncs_a_file_without_a_ring() -> varlit::Result<()> {
    let dir = private_tempdir::private_tempdir()?;
    let shared = dir.path().join("shared");
    let mut writer = Shared::spec().create_writer_with_dims(&shared, dims())?;
    step(&mut writer, 1)?;
    writer.sync()?;
    let mut read_only = varlit::VarlitFile::open_readonly(Shared::spec(), &shared)?;
    let refused = read_only.checkpoint().unwrap_err();
    assert!(
        matches!(&refused, varlit::Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied),
        "{refused:?}"
    );
    assert!(shows_step(Shared::spec().open_reader(&shared)?.file(), 1)?);

    let plain = dir.path().join("plain");
    // The writer `varlit_format!` generates has the call too.
    let mut writer = Plain::create_writer(&plain)?;
    writer.push_event(&Event { step: 7 })?;
    writer.checkpoint()?;
    let writer = writer.into_inner();
    assert_eq!(writer.file().storage_stats()?.checkpoints, 0);
    drop(writer);
    let reader = Plain::spec().open_reader(&plain)?;
    assert_eq!(reader.file().record_count()?, 1);
    assert!(Path::new(&plain).exists());

    // A log-only format whose log is a region checkpoints its own ring.
    let region = dir.path().join("region");
    let spec = Plain::spec()
        .with_log_storage(varlit::LogStorage::Region)
        .with_computed_schema_hash();
    let mut file = varlit::VarlitFile::create(spec, &region)?;
    file.push(&Event { step: 8 })?;
    file.checkpoint()?;
    assert_eq!(file.storage_stats()?.checkpoints, 1);
    drop(file);
    assert_eq!(spec.open_reader(&region)?.file().record_count()?, 1);
    Ok(())
}

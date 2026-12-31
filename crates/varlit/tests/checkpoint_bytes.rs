//! `checkpoint_bytes` (`FormatSpec::with_checkpoint_bytes`): a bound on what
//! one automatic checkpoint puts in place. The work of the busiest step
//! falls, and what the file shows does not change.

#[path = "common/private_tempdir.rs"]
mod private_tempdir;

use varlit::{FormatSpec, MatrixDimensions, MatrixKey, VarlitFile, varlit_format};

varlit_format! {
    pub format Shared {
        magic: b"CKPTBND1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        ring_bytes: 1_048_576;
        ring_growth: 0;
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
            magic: b"CKPTBND2";
            version: 1;
            schema_hash: computed;
            integrity: crc32;
            ring_bytes: 1_048_576;
            ring_growth: 0;
            checkpoint_bytes: 65_536;
            keyed_storage: in_place;
            blocks {
                variable Row(id = 2, key = [cell]) {
                    cell: u64,
                    data: Vec<u8>,
                }
            }
        }
    }
}

/// The cells of a run that fills the ring with bytes, and of one that fills
/// the index of its ranges.
const CELLS: u64 = 4_096;
const MANY_CELLS: u64 = 16_384;

/// What a run of steps cost: checkpoints, and the most ranges any one step
/// put in place.
#[derive(Debug, PartialEq)]
struct Cost {
    checkpoints: u64,
    busiest: u64,
}

/// The cells of `all` that step `step` writes: spread over the matrix, so
/// that each is a place of its own.
fn cells(all: u64, step: u64, count: u64) -> impl Iterator<Item = u64> {
    (0..count).map(move |at| (at * 1_009 + step * 389) % all)
}

fn data(cell: u64, step: u64) -> Vec<u8> {
    (0..200 + cell % 100)
        .map(|at| (at ^ cell ^ step) as u8)
        .collect()
}

/// Runs `steps` publications of `count` cells each, with a particle list per
/// cell when `lists`, and checks after each one what the writer and a
/// follower show, and at the end what a reopened writer shows.
fn run(spec: FormatSpec, steps: u64, count: u64, lists: bool) -> varlit::Result<Cost> {
    let all = if lists { CELLS } else { MANY_CELLS };
    let dir = private_tempdir::private_tempdir()?;
    let path = dir.path().join("bounded");
    let mut file = VarlitFile::create_with_dims(
        spec,
        &path,
        MatrixDimensions::from_pairs([("cell", all), ("one", 1)]),
    )?;
    for cell in 0..all {
        file.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: 0.0 })?;
        if lists {
            file.put_keyed(&Particles {
                cell,
                data: data(cell, 0),
            })?;
        }
    }
    file.checkpoint()?;
    let mut last = vec![0; all as usize];
    let mut reader = spec.open_reader(&path)?;
    let start = file.storage_stats()?;
    let mut before = start;
    let mut busiest = 0;
    for step in 1..=steps {
        for cell in cells(all, step, count) {
            last[cell as usize] = step;
            file.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: step as f64 })?;
            if lists {
                file.put_keyed(&Particles {
                    cell,
                    data: data(cell, step),
                })?;
            }
        }
        file.sync()?;
        let now = file.storage_stats()?;
        busiest = busiest.max(now.in_place_writes - before.in_place_writes);
        before = now;
        reader.follow()?;
        for cell in cells(all, step, count).chain(cells(all, step / 2 + 1, 16)) {
            shows(&file, cell, last[cell as usize], lists)?;
            shows(reader.file(), cell, last[cell as usize], lists)?;
        }
    }
    drop(file);
    let reopened = spec.open_writer(&path)?;
    for cell in 0..all {
        shows(reopened.file(), cell, last[cell as usize], lists)?;
    }
    Ok(Cost {
        checkpoints: before.checkpoints - start.checkpoints,
        busiest,
    })
}

fn shows(file: &VarlitFile, cell: u64, step: u64, lists: bool) -> varlit::Result<()> {
    let mut field = Field { rho: -1.0 };
    file.read_matrix_cell(MatrixKey::new(cell, 0), &mut field)?;
    assert_eq!(field.rho, step as f64, "cell {cell}");
    if lists {
        let mut list = Particles {
            cell: 0,
            data: Vec::new(),
        };
        assert!(file.get_keyed::<Particles>(&cell, &mut list)?);
        assert_eq!(list.data, data(cell, step), "cell {cell}");
    }
    Ok(())
}

/// The ring fills with bytes: matrix cells and keyed pages in one ring.
#[test]
fn a_bound_splits_the_checkpoint_of_a_full_ring() -> varlit::Result<()> {
    let whole = run(Shared::spec(), 60, 24, true)?;
    let bounded = run(Shared::spec().with_checkpoint_bytes(1), 60, 24, true)?;
    println!("whole {whole:?} bounded {bounded:?}");
    assert!(whole.checkpoints >= 3, "{whole:?}");
    assert!(bounded.checkpoints > whole.checkpoints, "{bounded:?}");
    assert!(
        bounded.busiest * 2 <= whole.busiest,
        "{bounded:?} {whole:?}"
    );
    // A bound past the ring changes nothing.
    let wide = run(Shared::spec().with_checkpoint_bytes(u64::MAX), 60, 24, true)?;
    assert_eq!(wide, whole);
    Ok(())
}

/// Many small ranges fill the index of what the ring holds before they fill
/// the ring. Without a bound that puts everything published in place.
#[test]
fn a_bound_splits_the_checkpoint_of_a_full_range_index() -> varlit::Result<()> {
    let whole = run(Shared::spec(), 300, 64, false)?;
    let bounded = run(
        Shared::spec().with_checkpoint_bytes(16 << 10),
        300,
        64,
        false,
    )?;
    println!("whole {whole:?} bounded {bounded:?}");
    assert!(whole.checkpoints >= 2, "{whole:?}");
    assert!(bounded.checkpoints > whole.checkpoints, "{bounded:?}");
    assert!(
        bounded.busiest * 4 <= whole.busiest,
        "{bounded:?} {whole:?}"
    );
    Ok(())
}

/// Keyed storage alone checkpoints before its ring is full, on the barriers
/// of later publications. A bound splits that too, and a reader keeps its
/// snapshot while its publication is among those left in the ring.
#[test]
fn a_bound_splits_the_checkpoints_of_keyed_storage_alone() -> varlit::Result<()> {
    use keyed_only::{KeyedOnly, Row};
    let run = |spec: FormatSpec| -> varlit::Result<(u64, u64)> {
        let dir = private_tempdir::private_tempdir()?;
        let path = dir.path().join("keyed");
        let mut file = VarlitFile::create(spec, &path)?;
        for cell in 0..CELLS {
            file.put_keyed(&Row {
                cell,
                data: data(cell, 0),
            })?;
        }
        file.checkpoint()?;
        let mut last = vec![0; CELLS as usize];
        let (mut busiest, mut expired) = (0, 0);
        let mut out = Row {
            cell: 0,
            data: Vec::new(),
        };
        for step in 1..=120 {
            let reader = spec.open_reader(&path)?;
            assert!(reader.file().get_keyed::<Row>(&0, &mut out)?);
            let shown = last.clone();
            let before = file.storage_stats()?.in_place_writes;
            for cell in cells(CELLS, step, 12) {
                last[cell as usize] = step;
                file.put_keyed(&Row {
                    cell,
                    data: data(cell, step),
                })?;
            }
            file.sync()?;
            busiest = busiest.max(file.storage_stats()?.in_place_writes - before);
            // The reader is one publication behind: its snapshot whole, or
            // an expiry, never a mix.
            for cell in cells(CELLS, step, 12) {
                match reader.file().get_keyed::<Row>(&cell, &mut out) {
                    Ok(found) => {
                        assert!(found);
                        assert_eq!(out.data, data(cell, shown[cell as usize]));
                    }
                    Err(varlit::Error::SnapshotExpired { .. }) => {
                        expired += 1;
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        drop(file);
        let reopened = spec.open_writer(&path)?;
        for cell in 0..CELLS {
            assert!(reopened.file().get_keyed::<Row>(&cell, &mut out)?);
            assert_eq!(out.data, data(cell, last[cell as usize]));
        }
        Ok((busiest, expired))
    };
    let declared = KeyedOnly::spec();
    assert_eq!(declared.checkpoint_bytes(), Some(65_536));
    let bounded = run(declared)?;
    let whole = run(declared.with_checkpoint_bytes(u64::MAX))?;
    println!("whole {whole:?} bounded {bounded:?}");
    assert!(bounded.0 * 2 <= whole.0, "{bounded:?} {whole:?}");
    assert!(bounded.1 <= whole.1, "{bounded:?} {whole:?}");
    Ok(())
}

/// The setting is the writer's own: not in the schema hash, not in the file,
/// and 0 is refused.
#[test]
fn the_bound_is_a_writer_setting() -> varlit::Result<()> {
    let plain = Shared::spec();
    let bounded = plain.with_checkpoint_bytes(4_096);
    assert_eq!(plain.checkpoint_bytes(), None);
    assert_eq!(bounded.checkpoint_bytes(), Some(4_096));
    assert_eq!(plain.computed_schema_hash(), bounded.computed_schema_hash());
    let dir = private_tempdir::private_tempdir()?;
    let path = dir.path().join("either");
    let dims = MatrixDimensions::from_pairs([("cell", CELLS), ("one", 1)]);
    let mut file = VarlitFile::create_with_dims(bounded, &path, dims)?;
    file.put_matrix_cell(MatrixKey::new(3, 0), &Field { rho: 2.0 })?;
    file.close()?;
    shows(plain.open_writer(&path)?.file(), 3, 2, false)?;

    let zero = plain.with_checkpoint_bytes(0);
    for refused in [
        zero.validate(),
        zero.open_writer(&path).map(drop),
        zero.create_writer(dir.path().join("zero")).map(drop),
    ] {
        assert!(
            matches!(&refused, Err(varlit::Error::InvalidFormatSpec(message)) if message.contains("checkpoint bytes")),
            "{refused:?}"
        );
    }
    Ok(())
}

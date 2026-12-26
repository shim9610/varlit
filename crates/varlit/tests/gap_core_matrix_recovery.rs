//! Applying each kind of matrix recovery action: which commit bits it
//! clears, which it leaves, and which actions change nothing.

use varlit::{
    Error, MatrixCellStatus, MatrixDimensions, MatrixKey, MatrixRecoveryAction, VarlitEmpty,
    varlit_format,
};

varlit_format! {
    pub format Grid {
        magic: b"GCMRECV1"; version: 1; endian: little; integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data, extra]; };
        blocks {
            matrix Data(id = 1, dims = [row, col], category = data) { value: u64, }
            matrix Extra(id = 2, dims = [row, col], category = extra) { value: u32, }
        }
    }
}

const KEYS: [MatrixKey; 3] = [
    MatrixKey::new(0, 0),
    MatrixKey::new(0, 1),
    MatrixKey::new(1, 1),
];

fn data_value(key: MatrixKey) -> u64 {
    1_000 + key.row() * 10 + key.col()
}

fn extra_value(key: MatrixKey) -> u32 {
    (7_000 + key.row() * 10 + key.col()) as u32
}

fn build(path: &std::path::Path) -> varlit::Result<()> {
    let mut writer = Grid::spec()
        .create_writer_with_dims(path, MatrixDimensions::from_pairs([("row", 2), ("col", 2)]))?;
    for key in KEYS {
        writer.write_matrix_cell(
            key,
            &Data {
                value: data_value(key),
            },
        )?;
        writer.commit_matrix_cell::<Data>(key)?;
        writer.write_matrix_cell(
            key,
            &Extra {
                value: extra_value(key),
            },
        )?;
        writer.commit_matrix_cell::<Extra>(key)?;
    }
    writer.sync()?;
    Ok(())
}

type Committed = (Vec<Option<u64>>, Vec<Option<u32>>);

/// The committed values of both blocks, `None` where a cell is not committed.
fn committed(path: &std::path::Path) -> varlit::Result<Committed> {
    let reader = Grid::spec().open_reader(path)?;
    let mut data = Vec::new();
    let mut extra = Vec::new();
    for key in KEYS {
        let mut cell = Data::empty();
        data.push(match reader.read_matrix_cell::<Data>(key, &mut cell) {
            Ok(()) => Some(cell.value),
            Err(Error::MatrixNotCommitted) => None,
            Err(other) => return Err(other),
        });
        let mut cell = Extra::empty();
        extra.push(match reader.read_matrix_cell::<Extra>(key, &mut cell) {
            Ok(()) => Some(cell.value),
            Err(Error::MatrixNotCommitted) => None,
            Err(other) => return Err(other),
        });
    }
    Ok((data, extra))
}

fn all_data() -> Vec<Option<u64>> {
    KEYS.iter().map(|key| Some(data_value(*key))).collect()
}

fn all_extra() -> Vec<Option<u32>> {
    KEYS.iter().map(|key| Some(extra_value(*key))).collect()
}

#[test]
fn clear_category_clears_that_category_and_no_other() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid");
    build(&path)?;
    assert_eq!(committed(&path)?, (all_data(), all_extra()));

    let mut writer = Grid::spec().open_writer(&path)?;
    writer.apply_matrix_recovery_action(&MatrixRecoveryAction::ClearCategory {
        category: "data".to_string(),
    })?;
    for key in KEYS {
        assert_eq!(
            writer.matrix_cell_status::<Data>(key)?,
            MatrixCellStatus::NotCommitted
        );
        assert_eq!(
            writer.matrix_cell_status::<Extra>(key)?,
            MatrixCellStatus::Committed
        );
    }
    writer.sync()?;
    drop(writer);
    assert_eq!(committed(&path)?, (vec![None; 3], all_extra()));

    // Only the commit bits went: committing a cell again brings its value back.
    let mut writer = Grid::spec().open_writer(&path)?;
    writer.commit_matrix_cell::<Data>(KEYS[1])?;
    writer.sync()?;
    drop(writer);
    assert_eq!(
        committed(&path)?,
        (vec![None, Some(data_value(KEYS[1])), None], all_extra())
    );
    Ok(())
}

#[test]
fn clear_cell_clears_one_cell_of_one_category() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid");
    build(&path)?;

    let mut writer = Grid::spec().open_writer(&path)?;
    writer.apply_matrix_recovery_action(&MatrixRecoveryAction::ClearCell {
        category: "extra".to_string(),
        key: KEYS[2],
    })?;
    writer.sync()?;
    drop(writer);
    assert_eq!(
        committed(&path)?,
        (
            all_data(),
            vec![Some(extra_value(KEYS[0])), Some(extra_value(KEYS[1])), None]
        )
    );
    Ok(())
}

#[test]
fn actions_that_clear_nothing_leave_every_cell_committed() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid");
    build(&path)?;

    let mut writer = Grid::spec().open_writer(&path)?;
    // A sound file recommends nothing.
    assert!(
        writer
            .verify_matrix_metadata()?
            .recommended_actions
            .is_empty()
    );

    writer.apply_matrix_recovery_action(&MatrixRecoveryAction::Resume)?;
    writer.apply_matrix_recovery_action(&MatrixRecoveryAction::Restart)?;

    // A rebuild needs the block type, so it is refused here, by name.
    for category in [None, Some("data".to_string())] {
        match writer
            .apply_matrix_recovery_action(&MatrixRecoveryAction::RebuildCommitMap { category })
        {
            Err(Error::InvalidFormatSpec(message)) => {
                assert!(
                    message.contains("rebuild_matrix_commit_from_crc"),
                    "{message}"
                )
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    // A category the format does not declare is an error, not a clear.
    assert!(
        writer
            .apply_matrix_recovery_action(&MatrixRecoveryAction::ClearCategory {
                category: "missing".to_string(),
            })
            .is_err()
    );
    assert!(
        writer
            .apply_matrix_recovery_action(&MatrixRecoveryAction::ClearCell {
                category: "missing".to_string(),
                key: KEYS[0],
            })
            .is_err()
    );

    for key in KEYS {
        assert_eq!(
            writer.matrix_cell_status::<Data>(key)?,
            MatrixCellStatus::Committed
        );
        assert_eq!(
            writer.matrix_cell_status::<Extra>(key)?,
            MatrixCellStatus::Committed
        );
    }
    // The typed rebuild the refusal names does work, and finds every cell.
    assert_eq!(writer.rebuild_matrix_commit_from_crc::<Data>()?, 3);
    writer.sync()?;
    drop(writer);
    assert_eq!(committed(&path)?, (all_data(), all_extra()));
    Ok(())
}

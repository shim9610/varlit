//! Shared deterministic/fuzz oracle: working, published and pinned generations are independent.
//!
//! A pinned reader keeps its snapshot only while the file can still serve it.
//! Once a checkpoint puts a newer published generation in place, reads of an
//! older snapshot return `SnapshotExpired` and the reader must follow
//! (docs/durability-model.md, "Readers"). The oracle accepts exactly that:
//! expiry of a reader that is behind the newest published generation, after
//! which it follows and must match the published model. Expiry of a reader
//! that is already current is still a failure.
use varlit::{Error, MatrixCellStatus, MatrixKey, VarlitEmpty, varlit_format};
varlit_format! {
    pub format Model {
        magic: b"MMDL";
        version: 1;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        aux { note: 8, }
        blocks { matrix Entry(id = 1, dims = [row, col], category = data) { value: u64, } }
    }
}
pub fn run(data: &[u8]) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("model.varlit");
    let mut writer = Model::create_writer_with_dims(&path, ModelDims { row: 8, col: 1 })?;
    writer.sync()?;
    let mut reader = Model::open_reader(&path)?;
    let mut working = [None; 8];
    let mut published = working;
    let mut captured = working;
    let mut working_aux = [0; 8];
    let mut published_aux = working_aux;
    let mut captured_aux = working_aux;
    for (step, op) in data.chunks(3).take(128).enumerate() {
        let row = usize::from(op.get(1).copied().unwrap_or(0) % 8);
        let key = EntryKey {
            row: row as u64,
            col: 0,
        };
        match op[0] % 10 {
            0 | 1 => {
                let value = ((step as u64) << 8) | u64::from(op.get(2).copied().unwrap_or(0));
                writer.write_entry(key, &Entry { value })?;
                writer.commit_entry(key)?;
                working[row] = Some(value);
            }
            2 => {
                writer
                    .inner_mut()
                    .clear_matrix_cell::<Entry>(MatrixKey::new(row as u64, 0))?;
                working[row] = None;
            }
            3 => {
                writer.sync()?;
                published = working;
                published_aux = working_aux;
            }
            4 => {
                writer.flush()?;
            }
            5 => {
                reader.follow()?;
                captured = published;
                captured_aux = published_aux;
            }
            6 => {
                drop(writer);
                writer = Model::open_writer(&path)?;
                working = published;
                working_aux = published_aux;
            }
            7 => {
                writer.inner_mut().clear_matrix_category("data")?;
                working = [None; 8];
            }
            8 => {
                writer.sync()?;
                published = working;
                published_aux = working_aux;
            }
            _ => {
                working_aux = (step as u64).to_le_bytes();
                writer.write_note_aux(0, &working_aux)?;
            }
        }
        let fresh = Model::open_reader(&path)?;
        match check(&reader, &captured, captured_aux, step) {
            Err(Error::SnapshotExpired { .. })
                if reader.matrix_generation() < fresh.matrix_generation() =>
            {
                reader.follow()?;
                captured = published;
                captured_aux = published_aux;
                check(&reader, &captured, captured_aux, step)?;
            }
            other => other?,
        }
        check(&fresh, &published, published_aux, step)?;
    }
    Ok(())
}

/// Every row and the aux area of `view` match `model`.
fn check(
    view: &ModelReader,
    model: &[Option<u64>; 8],
    aux: [u8; 8],
    step: usize,
) -> varlit::Result<()> {
    assert_eq!(
        read_bytes(|o| view.read_note_aux_into(0, 8, o))?,
        aux,
        "step={step}"
    );
    for (row, expected) in model.iter().enumerate() {
        let key = EntryKey {
            row: row as u64,
            col: 0,
        };
        if let Some(value) = expected {
            assert_eq!(view.entry_status(key)?, MatrixCellStatus::Committed);
            let mut entry = Entry::empty();
            view.entry(key, &mut entry)?;
            assert_eq!(entry.value, *value, "step={step} row={row}");
        } else {
            assert_eq!(
                view.entry_status(key)?,
                MatrixCellStatus::NotCommitted,
                "step={step} row={row}"
            );
        }
    }
    Ok(())
}

/// Runs a read that fills a caller's buffer and returns the buffer.
fn read_bytes(fill: impl FnOnce(&mut Vec<u8>) -> varlit::Result<()>) -> varlit::Result<Vec<u8>> {
    let mut out = Vec::new();
    fill(&mut out)?;
    Ok(out)
}

//! The declaration and contents of `fixtures/log-region/region.varlit`: a
//! file with a shared log region, written by this tree.

#![allow(dead_code)]

use varlit::{MatrixDimensions, MatrixKey, varlit_format};

varlit_format! {
    pub format RegionFixture {
        magic: b"LGRFIXT1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        ring_bytes: 69_632;
        log_storage: region;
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

pub const NAME: &str = "region";
pub const CELLS: u64 = 8;
pub const EVENTS: u64 = 5;

pub fn dims() -> MatrixDimensions {
    MatrixDimensions::from_pairs([("cell", CELLS), ("one", 1)])
}

pub fn event(step: u64) -> Event {
    Event {
        step,
        what: (0..step * 300).map(|at| (at % 251) as u8).collect(),
    }
}

/// Writes the fixture: every cell and [`EVENTS`] events, published by one
/// sync, then one more event that is never published.
pub fn write(path: &std::path::Path) -> varlit::Result<()> {
    let mut writer = RegionFixture::spec().create_writer_with_dims(path, dims())?;
    for cell in 0..CELLS {
        writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: cell as f64 })?;
    }
    for step in 0..EVENTS {
        writer.push(&event(step))?;
    }
    writer.sync()?;
    writer.push(&event(EVENTS))?;
    Ok(())
}

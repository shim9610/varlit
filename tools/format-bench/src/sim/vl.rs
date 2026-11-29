//! Varlit: the fields as one matrix block (a cell per grid cell) and the
//! particle lists as keyed storage (a record per cell, keyed by its id), in
//! one file. Both publish through the matrix's write-ahead ring, so one
//! `sync()` publishes a step's fields and particle lists as one generation.
//! The initial grid is published every 65,536 cells. Readers follow; a read
//! the writer's checkpoints moved past is run again after a follow.
//! Candidates: ring size.
//! app-built: nothing
use super::*;
use varlit::{MatrixKey, VarlitEmpty, VarlitFile, VarlitReader, varlit_format};

pub const CANDIDATES: &[&str] = &["ring16m", "ring64m"];

varlit_format! {
    pub format SimGrid {
        magic: b"SIMGRID1";
        version: 1;
        limits {
            record_payload: 268_435_456;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 268_435_456;
            matrix_cells: 268_435_456;
            matrix_bitmap: 268_435_456;
            matrix_crc: 1_073_741_824;
            matrix_metadata: 1_073_741_824;
            matrix_slot_region: 68_719_476_736;
            sidecar: 1_073_741_824;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [1024, 1]) {
                v: [u8; 64],
            }
            variable Particles(id = 2, key = [cell]) {
                cell: u64,
                data: Vec<u8>,
            }
        }
    }
}

const LOAD_PUBLISH: u32 = 1 << 16;

fn spec(cand: &str) -> varlit::FormatSpec {
    let ring = if cand == "ring64m" {
        64 << 20
    } else {
        16 << 20
    };
    SimGrid::spec().with_matrix_ring_bytes(ring)
}
fn key(id: u32) -> MatrixKey {
    MatrixKey::new(u64::from(id), 0)
}

pub struct W {
    f: VarlitFile,
    list: Particles,
    loading: bool,
}
pub fn create(p: &Path, cand: &str) -> Result<Box<dyn SimWriter>> {
    let dims = varlit::MatrixDimensions::from_pairs([("cell", cells() as u64), ("one", 1)]);
    Ok(Box::new(W {
        f: vl_write(spec(cand)).create_with_dims(p, dims)?,
        list: Particles::empty(),
        loading: true,
    }))
}
impl SimWriter for W {
    fn write(&mut self, id: u32, field: &[u8; FIELD], particles: &[u8]) -> Result<()> {
        self.f.put_matrix_cell(key(id), &Field { v: *field })?;
        self.list.cell = u64::from(id);
        self.list.data.clear();
        self.list.data.extend_from_slice(particles);
        self.f.put_keyed(&self.list)?;
        if self.loading && (id + 1) % LOAD_PUBLISH == 0 {
            self.f.sync()?;
        }
        Ok(())
    }
    fn loaded(&mut self) -> Result<()> {
        self.loading = false;
        self.f.sync()?;
        Ok(())
    }
    fn publish(&mut self) -> Result<()> {
        self.f.sync()?;
        Ok(())
    }
}

pub struct R {
    r: VarlitReader,
    field: Field,
    list: Particles,
}
pub fn open(p: &Path, cand: &str) -> Result<Box<dyn SimReader>> {
    Ok(Box::new(R {
        r: vl_spec(spec(cand)).open_reader(p)?,
        field: Field::empty(),
        list: Particles::empty(),
    }))
}
fn retry(e: varlit::Error) -> Box<dyn std::error::Error + Send + Sync> {
    match e {
        varlit::Error::SnapshotExpired { .. } => RETRY.into(),
        e => e.into(),
    }
}
impl SimReader for R {
    fn refresh(&mut self) -> Result<()> {
        self.r.follow().map_err(retry)?;
        Ok(())
    }
    fn read(&mut self, id: u32, field: &mut [u8; FIELD], particles: &mut Vec<u8>) -> Result<()> {
        self.r
            .read_matrix_cell(key(id), &mut self.field)
            .map_err(retry)?;
        if !self
            .r
            .get_keyed(&u64::from(id), &mut self.list)
            .map_err(retry)?
        {
            return Err(format!("cell {id} has no particle list").into());
        }
        *field = self.field.v;
        particles.clear();
        particles.extend_from_slice(&self.list.data);
        Ok(())
    }
}

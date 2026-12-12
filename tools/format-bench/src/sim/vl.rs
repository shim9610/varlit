//! Varlit: the fields as one matrix block (a cell per grid cell) and the
//! particle lists as keyed storage (a record per cell, keyed by its id), in
//! one file. Both publish through the matrix's write-ahead ring, so one
//! `sync()` publishes a step's fields and particle lists as one generation.
//! The initial grid is published every 65,536 cells. Readers follow; a read
//! the writer's checkpoints moved past is run again after a follow.
//! Candidates: ring size; `batch`: a step's fields handed to
//! `put_matrix_cells` and its particle lists to `put_keyed_many` once per
//! publication instead of one put per cell; `batch-sorted`: the same with the
//! particle lists sorted by key first, so the keyed tree is walked in order; `keyed`: field and particle list in one keyed
//! record per cell (keyed storage alone, no matrix), so a changed cell is one
//! tree page; `keyed-batch`: the same records handed to `put_keyed_many`
//! once per step (and per initial publication) instead of one `put_keyed`
//! per cell.
//! app-built: nothing
use super::*;
use varlit::{MatrixKey, VarlitEmpty, VarlitFile, VarlitReader, varlit_format};

pub const CANDIDATES: &[&str] = &[
    "ring16m",
    "ring32m",
    "ring64m",
    "batch",
    "batch-ring64m",
    "batch-sorted",
    "keyed",
    "keyed-ring64m",
    "keyed-batch",
    "keyed-batch-ring64m",
    "keyed-grow0",
    "keyed-grow25",
];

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
            variable Obj(id = 3, key = [key]) {
                key: u64,
                data: Vec<u8>,
            }
        }
    }
}

varlit_format! {
    pub format SimRows {
        magic: b"SIMROWS1";
        version: 1;
        limits {
            record_payload: 268_435_456;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        blocks {
            variable Row(id = 1, key = [cell]) {
                cell: u64,
                field: [u8; 64],
                data: Vec<u8>,
            }
            variable RowObj(id = 2, key = [key]) {
                key: u64,
                data: Vec<u8>,
            }
        }
    }
}

fn rows_spec(cand: &str) -> varlit::FormatSpec {
    // `...-ring<N>m` picks an N MiB ring; 16 MiB otherwise.
    let ring = cand
        .split('-')
        .find_map(|part| part.strip_prefix("ring"))
        .and_then(|n| n.strip_suffix('m'))
        .and_then(|n| n.parse::<u64>().ok())
        .map_or(16 << 20, |mib| mib << 20);
    // `...-grow<N>...` lets the ring grow to N percent of the file.
    let spec = SimRows::spec()
        .with_keyed_storage(varlit::KeyedStorage::IN_PLACE)
        .with_ring_bytes(ring);
    match cand
        .split('-')
        .find_map(|part| part.strip_prefix("grow"))
        .and_then(|n| n.parse::<u8>().ok())
    {
        Some(percent) => spec.with_ring_growth_percent(percent),
        None => spec,
    }
}

const LOAD_PUBLISH: u32 = 1 << 16;

fn spec(cand: &str) -> varlit::FormatSpec {
    let ring = match cand {
        "ring64m" | "batch-ring64m" => 64 << 20,
        "ring32m" => 32 << 20,
        _ => 16 << 20,
    };
    SimGrid::spec().with_ring_bytes(ring)
}
fn key(id: u32) -> MatrixKey {
    MatrixKey::new(u64::from(id), 0)
}

pub struct W {
    f: VarlitFile,
    list: Particles,
    obj: Obj,
    loading: bool,
    /// Whether cells wait in `keys`, `fields` and `lists` (`[..used]`) for
    /// one `put_matrix_cells` and one `put_keyed_many` before each
    /// publication. They are kept across steps, so their buffers are reused.
    batch: bool,
    /// Whether the particle lists of a batch are handed over in key order.
    sorted: bool,
    keys: Vec<MatrixKey>,
    fields: Vec<Field>,
    lists: Vec<Particles>,
    used: usize,
}
impl W {
    fn sync(&mut self) -> Result<()> {
        if self.used > 0 {
            self.f
                .put_matrix_cells(&self.keys[..self.used], &self.fields[..self.used])?;
            if self.sorted {
                // Fields and lists are separate calls: each in key order.
                self.lists[..self.used].sort_by_key(|list| list.cell);
            }
            self.f.put_keyed_many(&self.lists[..self.used])?;
            self.used = 0;
        }
        self.f.sync()?;
        Ok(())
    }
}
pub fn create(p: &Path, cand: &str) -> Result<Box<dyn SimWriter>> {
    if cand.starts_with("keyed") {
        return Ok(Box::new(RowsW {
            f: vl_write(rows_spec(cand)).create(p)?,
            row: Row::empty(),
            obj: RowObj::empty(),
            loading: true,
            batch: cand.starts_with("keyed-batch"),
            rows: Vec::new(),
            used: 0,
            published: 0,
        }));
    }
    let dims = varlit::MatrixDimensions::from_pairs([("cell", cells() as u64), ("one", 1)]);
    Ok(Box::new(W {
        f: vl_write(spec(cand)).create_with_dims(p, dims)?,
        list: Particles::empty(),
        obj: Obj::empty(),
        loading: true,
        batch: cand.starts_with("batch"),
        sorted: cand == "batch-sorted",
        keys: Vec::new(),
        fields: Vec::new(),
        lists: Vec::new(),
        used: 0,
    }))
}
/// `FB_RING_STATS=1`: the ring writer's counters (barriers, checkpoints
/// lazy and synchronous, in-place writes, segments) after the load and when
/// the writer closes.
fn ring_stats(f: &VarlitFile, when: &str) {
    if std::env::var_os("FB_RING_STATS").is_none() {
        return;
    }
    if let Some(s) = f.ring_writer_stats() {
        eprintln!(
            "ring {when}: barriers {} checkpoints {} (lazy {} sync {}) in_place_writes {} \
             segments {} frames {} indexed {} checked {}",
            s.barriers,
            s.checkpoints,
            s.lazy_checkpoints,
            s.checkpoints - s.lazy_checkpoints,
            s.in_place_writes,
            s.segments,
            s.frames,
            s.indexed,
            s.checked_publications,
        );
    }
}
impl Drop for W {
    fn drop(&mut self) {
        ring_stats(&self.f, "end");
    }
}
impl SimWriter for W {
    fn stats(&self) -> Option<serde_json::Value> {
        Some(vl_stats(
            Some(self.f.keyed_storage_stats()),
            self.f.storage_stats(),
        ))
    }
    fn write(&mut self, id: u32, field: &[u8; FIELD], particles: &[u8]) -> Result<()> {
        if self.batch {
            if self.used == self.lists.len() {
                self.keys.push(key(id));
                self.fields.push(Field { v: *field });
                self.lists.push(Particles::empty());
            }
            let at = self.used;
            self.used += 1;
            self.keys[at] = key(id);
            self.fields[at].v = *field;
            self.lists[at].cell = u64::from(id);
            self.lists[at].data.clear();
            self.lists[at].data.extend_from_slice(particles);
        } else {
            self.f.put_matrix_cell(key(id), &Field { v: *field })?;
            self.list.cell = u64::from(id);
            self.list.data.clear();
            self.list.data.extend_from_slice(particles);
            self.f.put_keyed(&self.list)?;
        }
        if self.loading && (id + 1) % LOAD_PUBLISH == 0 {
            self.sync()?;
        }
        Ok(())
    }
    fn loaded(&mut self) -> Result<()> {
        self.loading = false;
        self.sync()?;
        ring_stats(&self.f, "loaded");
        Ok(())
    }
    fn publish(&mut self) -> Result<()> {
        self.sync()
    }
    fn put_object(&mut self, key: u64, data: &[u8]) -> Result<()> {
        self.obj.key = key;
        self.obj.data.clear();
        self.obj.data.extend_from_slice(data);
        self.f.put_keyed(&self.obj)?;
        Ok(())
    }
    fn remove_object(&mut self, key: u64) -> Result<()> {
        self.f.remove_keyed::<Obj>(&key)?;
        Ok(())
    }
}

pub struct R {
    r: VarlitReader,
    field: Field,
    list: Particles,
    obj: Obj,
}
pub fn open(p: &Path, cand: &str) -> Result<Box<dyn SimReader>> {
    if cand.starts_with("keyed") {
        return Ok(Box::new(RowsR {
            r: vl_spec(rows_spec(cand)).open_reader(p)?,
            row: Row::empty(),
            obj: RowObj::empty(),
        }));
    }
    Ok(Box::new(R {
        r: vl_spec(spec(cand)).open_reader(p)?,
        field: Field::empty(),
        list: Particles::empty(),
        obj: Obj::empty(),
    }))
}
fn retry(e: varlit::Error) -> Box<dyn std::error::Error + Send + Sync> {
    match e {
        varlit::Error::SnapshotExpired { .. } => RETRY.into(),
        e => e.into(),
    }
}
impl SimReader for R {
    fn read_object(&mut self, key: u64, out: &mut Vec<u8>) -> Result<bool> {
        if !self.r.get_keyed(&key, &mut self.obj).map_err(retry)? {
            return Ok(false);
        }
        out.clear();
        out.extend_from_slice(&self.obj.data);
        Ok(true)
    }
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

pub struct RowsW {
    f: VarlitFile,
    row: Row,
    obj: RowObj,
    loading: bool,
    /// Whether rows wait in `rows[..used]` for one `put_keyed_many` before
    /// each publication. The rows are kept across steps, so their buffers
    /// are reused.
    batch: bool,
    rows: Vec<Row>,
    used: usize,
    published: u64,
}
impl RowsW {
    fn sync(&mut self) -> Result<()> {
        if self.used > 0 {
            self.f.put_keyed_many(&self.rows[..self.used])?;
            self.used = 0;
        }
        self.f.sync()?;
        Ok(())
    }
}
impl Drop for RowsW {
    fn drop(&mut self) {
        ring_stats(&self.f, "end");
        if std::env::var_os("FB_KEYED_STATS").is_some() {
            eprintln!("end {:?}", self.f.keyed_storage_stats());
            eprintln!("end {:?}", self.f.storage_stats());
        }
    }
}
impl SimWriter for RowsW {
    fn stats(&self) -> Option<serde_json::Value> {
        Some(vl_stats(
            Some(self.f.keyed_storage_stats()),
            self.f.storage_stats(),
        ))
    }
    fn write(&mut self, id: u32, field: &[u8; FIELD], particles: &[u8]) -> Result<()> {
        let row = if self.batch {
            if self.used == self.rows.len() {
                self.rows.push(Row::empty());
            }
            self.used += 1;
            &mut self.rows[self.used - 1]
        } else {
            &mut self.row
        };
        row.cell = u64::from(id);
        row.field = *field;
        row.data.clear();
        row.data.extend_from_slice(particles);
        if !self.batch {
            self.f.put_keyed(&self.row)?;
        }
        if self.loading && (id + 1) % LOAD_PUBLISH == 0 {
            self.sync()?;
        }
        Ok(())
    }
    fn loaded(&mut self) -> Result<()> {
        self.loading = false;
        self.sync()?;
        if std::env::var_os("FB_KEYED_STATS").is_some() {
            eprintln!("loaded {:?}", self.f.keyed_storage_stats()?);
            eprintln!("loaded {:?}", self.f.storage_stats()?);
        }
        Ok(())
    }
    fn publish(&mut self) -> Result<()> {
        self.sync()?;
        self.published += 1;
        if self.published % 250 == 0 && std::env::var_os("FB_KEYED_STATS").is_some() {
            eprintln!(
                "step {} {:?} {:?}",
                self.published,
                self.f.keyed_storage_stats()?,
                self.f.storage_stats()?
            );
        }
        Ok(())
    }
    fn put_object(&mut self, key: u64, data: &[u8]) -> Result<()> {
        self.obj.key = key;
        self.obj.data.clear();
        self.obj.data.extend_from_slice(data);
        self.f.put_keyed(&self.obj)?;
        Ok(())
    }
    fn remove_object(&mut self, key: u64) -> Result<()> {
        self.f.remove_keyed::<RowObj>(&key)?;
        Ok(())
    }
}

pub struct RowsR {
    r: VarlitReader,
    row: Row,
    obj: RowObj,
}
impl SimReader for RowsR {
    fn read_object(&mut self, key: u64, out: &mut Vec<u8>) -> Result<bool> {
        if !self.r.get_keyed(&key, &mut self.obj).map_err(retry)? {
            return Ok(false);
        }
        out.clear();
        out.extend_from_slice(&self.obj.data);
        Ok(true)
    }
    fn refresh(&mut self) -> Result<()> {
        self.r.follow().map_err(retry)?;
        Ok(())
    }
    fn read(&mut self, id: u32, field: &mut [u8; FIELD], particles: &mut Vec<u8>) -> Result<()> {
        if !self
            .r
            .get_keyed(&u64::from(id), &mut self.row)
            .map_err(retry)?
        {
            return Err(format!("cell {id} has no row").into());
        }
        *field = self.row.field;
        particles.clear();
        particles.extend_from_slice(&self.row.data);
        Ok(())
    }
}

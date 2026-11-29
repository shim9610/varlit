//! Varlit matrix, one account per cell: dense ids map straight to cells
//! (no key, no index), each cell the account's packed 44 bytes. The matrix
//! is two-dimensional, so ids fold into a near-square grid `cols()` cells
//! wide (a power of two of at least one tile): the tile grid is then near
//! square too, and the tile directory, keyed by interleaving tile row and
//! column bits, is no deeper than the tile count needs. Account `id` is row
//! `id / cols()`, column `id % cols()`. A transaction reads each touched
//! account, puts its cell back (write and commit in one step) and `sync()`s.
//! The branch index is CSR in two more matrix blocks of the same grid (ids
//! and offsets, 1024 per cell), as HDF5 keeps it in two datasets: keyed
//! storage and matrix blocks cannot share a format yet.
//! app-built: CSR branch index in matrix cells (csr.rs)
use super::*;
use varlit::{MatrixDimensions, MatrixKey, VarlitFile, varlit_format};

const IDS: usize = 1024;

/// A cell's payload: the block's fields in order, little-endian.
const AB: usize = 44;
/// The default tile of a 48-byte cell is 32 x 32.
const TILE: u64 = 32;

/// Columns of the account grid: the power of two nearest the square root of
/// the account count, at least one tile wide.
fn cols() -> u64 {
    static COLS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *COLS.get_or_init(|| {
        let side = (accounts() as f64).sqrt().ceil() as u64;
        side.next_power_of_two().max(TILE)
    })
}

fn enc(id: u64, out: &mut [u8]) {
    let r = initial_row(id);
    out[0..4].copy_from_slice(&r.branch.to_le_bytes());
    out[4..12].copy_from_slice(&r.balance.to_le_bytes());
    out[12..36].copy_from_slice(&r.name);
    out[36..44].copy_from_slice(&r.created.to_le_bytes());
}

varlit_format! {
    pub format BankMatrix {
        magic: b"BANKMTX1";
        version: 1;
        limits {
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 1_000_000;
            matrix_cells: 1_000_000_000_000;
            matrix_bitmap: 1_073_741_824;
            matrix_crc: 4_294_967_296;
            matrix_metadata: 1_073_741_824;
            matrix_slot_region: 68_719_476_736;
            sidecar: 1_073_741_824;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [acct, brid, broff]; };
        blocks {
            matrix Acct(id = 1, dims = [row, col], category = acct) {
                branch: u32,
                balance: i64,
                name: [u8; 24],
                created: u64,
            }
            matrix BrIds(id = 2, dims = [row, col], category = brid) { ids: [u64; 1024], }
            matrix BrOffs(id = 3, dims = [row, col], category = broff) { off: [u64; 1024], }
        }
    }
}

fn k(n: u64) -> MatrixKey {
    MatrixKey::new(n / cols(), n % cols())
}
fn acct(id: u64) -> Acct {
    let r = initial_row(id);
    Acct {
        branch: r.branch,
        balance: r.balance,
        name: r.name,
        created: r.created,
    }
}
fn row(id: u64, a: &Acct) -> Row {
    Row {
        id,
        branch: a.branch,
        balance: a.balance,
        name: a.name,
        created: a.created,
    }
}

pub struct W {
    f: VarlitFile,
    a: Acct,
}
pub fn create(p: &Path) -> Result<Box<dyn Oltp>> {
    let f = vl_write(BankMatrix::spec()).create_with_dims(
        p,
        MatrixDimensions::from_pairs([("row", accounts().div_ceil(cols())), ("col", cols())]),
    )?;
    Ok(Box::new(W { f, a: acct(0) }))
}
impl Oltp for W {
    fn load(&mut self) -> Result<()> {
        // Whole rows of the grid at a time, as one run each.
        let mut run = vec![0u8; cols() as usize * AB];
        let mut id = 0;
        while id < accounts() {
            let n = (accounts() - id).min(cols()) as usize;
            for (i, cell) in run[..n * AB].chunks_exact_mut(AB).enumerate() {
                enc(id + i as u64, cell);
            }
            self.f
                .write_matrix_run_bytes::<Acct>(k(id), &run[..n * AB])?;
            id += n as u64;
        }
        // The CSR: ids in branch order, then the offset of each branch.
        let (mut ids, mut offs) = (BrIds { ids: [0; IDS] }, BrOffs { off: [0; IDS] });
        let (mut ni, mut no, mut cell_i, mut cell_o, mut pos) = (0usize, 1usize, 0u64, 0u64, 0u64);
        let f = &mut self.f;
        csr::by_branch(&std::env::temp_dir().join("csr"), |_, list| {
            for &id in list {
                ids.ids[ni] = id;
                ni += 1;
                if ni == IDS {
                    f.put_matrix_cell(k(cell_i), &ids)?;
                    cell_i += 1;
                    ni = 0;
                }
            }
            pos += list.len() as u64;
            offs.off[no] = pos;
            no += 1;
            if no == IDS {
                f.put_matrix_cell(k(cell_o), &offs)?;
                cell_o += 1;
                no = 0;
            }
            Ok(())
        })?;
        if ni > 0 {
            f.put_matrix_cell(k(cell_i), &ids)?;
        }
        if no > 0 {
            f.put_matrix_cell(k(cell_o), &offs)?;
        }
        self.f.sync()?;
        Ok(())
    }
    fn txn(&mut self, deltas: &[(u64, i64)]) -> Result<()> {
        for &(id, d) in deltas {
            self.f.read_matrix_cell(k(id), &mut self.a)?;
            self.a.balance += d;
            // Write and commit in one step: the cell is already committed,
            // so only its slot is staged.
            self.f.put_matrix_cell(k(id), &self.a)?;
        }
        self.f.sync()?;
        Ok(())
    }
}

pub struct R {
    r: varlit::VarlitReader,
    a: Acct,
    ids: BrIds,
    offs: BrOffs,
}
pub fn open(p: &Path) -> Result<Box<dyn OltpRead>> {
    Ok(Box::new(R {
        r: vl_spec(BankMatrix::spec()).open_reader(p)?,
        a: acct(0),
        ids: BrIds { ids: [0; IDS] },
        offs: BrOffs { off: [0; IDS] },
    }))
}
impl R {
    fn offset(&mut self, i: u64) -> Result<u64> {
        self.r.read_matrix_cell(k(i / IDS as u64), &mut self.offs)?;
        Ok(self.offs.off[(i % IDS as u64) as usize])
    }
}
impl OltpRead for R {
    fn point(&mut self, id: u64) -> Result<Row> {
        self.r.read_matrix_cell(k(id), &mut self.a)?;
        Ok(row(id, &self.a))
    }
    fn branch(&mut self, b: u32) -> Result<(i64, u64)> {
        let (from, to) = (self.offset(u64::from(b))?, self.offset(u64::from(b) + 1)?);
        let mut sum = 0;
        let mut cell = u64::MAX;
        for i in from..to {
            if i / IDS as u64 != cell {
                cell = i / IDS as u64;
                self.r.read_matrix_cell(k(cell), &mut self.ids)?;
            }
            let id = self.ids.ids[(i % IDS as u64) as usize];
            self.r.read_matrix_cell(k(id), &mut self.a)?;
            sum += self.a.balance;
        }
        Ok((sum, to - from))
    }
}

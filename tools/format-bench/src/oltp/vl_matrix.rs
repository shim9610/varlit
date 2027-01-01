//! Varlit matrix, one account per row: the accounts are an `[accounts, 1]`
//! matrix, account `id` the cell at row `id`, each cell the account's packed
//! 44 bytes, in tiles of 1024 rows. Dense ids map straight to cells (no key,
//! no index), and consecutive ids are consecutive on disk. A transaction
//! reads each touched account, puts its cell back (write and commit in one
//! step) and `sync()`s.
//! The branch index is CSR in two more matrices of the same file, each with
//! its own extent: the account ids in branch order, 512 to a cell
//! (`[ceil(accounts / 512), 1]`), and the offset of each branch in that
//! sequence (`[branches + 1, 1]`), as HDF5 keeps it in two datasets. A branch
//! sum reads its two offsets, then the cells holding its ids as one run.
//! app-built: CSR branch index in matrix cells (csr.rs)
use super::*;
use varlit::{MatrixDimensions, MatrixKey, VarlitFile, varlit_format};

/// A cell's payload: the block's fields in order, little-endian.
const AB: usize = 44;
/// Rows written or read through one run buffer.
const RUN: usize = 64 * 1024;
/// Account ids to a cell of the branch-ordered id sequence.
const IDS: usize = 512;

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
            matrix_dimension: 1_000_000_000_000;
            matrix_cells: 1_000_000_000_000;
            matrix_bitmap: 1_073_741_824;
            matrix_crc: 4_294_967_296;
            matrix_metadata: 1_073_741_824;
            matrix_slot_region: 68_719_476_736;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        dims { account: u64, one: u64, branch: u64, idcell: u64, }
        commit: cell_bitmap { keyspace = [account, one]; categories = [acct, brid, broff]; };
        blocks {
            matrix Acct(id = 1, dims = [account, one], category = acct, tile = [1024, 1]) {
                branch: u32,
                balance: i64,
                name: [u8; 24],
                created: u64,
            }
            matrix BrIds(id = 2, dims = [idcell, one], category = brid, tile = [16, 1]) {
                ids: [u64; 512],
            }
            matrix BrOff(id = 3, dims = [branch, one], category = broff, tile = [4096, 1]) {
                at: u64,
            }
        }
    }
}

fn k(n: u64) -> MatrixKey {
    MatrixKey::new(n, 0)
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
        MatrixDimensions::from_pairs([
            ("account", accounts()),
            ("one", 1),
            ("branch", branches() as u64 + 1),
            ("idcell", accounts().div_ceil(IDS as u64)),
        ]),
    )?;
    Ok(Box::new(W { f, a: acct(0) }))
}
impl Oltp for W {
    fn load(&mut self) -> Result<()> {
        // Consecutive accounts, one run of rows at a time.
        let mut run = vec![0u8; RUN * AB];
        let mut id = 0;
        while id < accounts() {
            let n = (accounts() - id).min(RUN as u64) as usize;
            for (i, cell) in run[..n * AB].chunks_exact_mut(AB).enumerate() {
                enc(id + i as u64, cell);
            }
            self.f
                .write_matrix_run_bytes::<Acct>(k(id), &run[..n * AB])?;
            id += n as u64;
        }
        // The CSR: ids in branch order, then the offset of each branch.
        let f = &mut self.f;
        // Whole cells of ids, 64 cells (32768 ids) to a run.
        let cell_bytes = IDS * 8;
        let mut ids = Vec::with_capacity(64 * cell_bytes);
        let mut offs = Vec::with_capacity(RUN * 8);
        let (mut ids_at, mut offs_at, mut pos) = (0u64, 0u64, 0u64);
        offs.extend_from_slice(&0u64.to_le_bytes());
        csr::by_branch(&std::env::temp_dir().join("csr"), |_, list| {
            for &id in list {
                ids.extend_from_slice(&id.to_le_bytes());
                if ids.len() == 64 * cell_bytes {
                    f.write_matrix_run_bytes::<BrIds>(k(ids_at), &ids)?;
                    ids_at += 64;
                    ids.clear();
                }
            }
            pos += list.len() as u64;
            offs.extend_from_slice(&pos.to_le_bytes());
            if offs.len() == RUN * 8 {
                f.write_matrix_run_bytes::<BrOff>(k(offs_at), &offs)?;
                offs_at += RUN as u64;
                offs.clear();
            }
            Ok(())
        })?;
        if !ids.is_empty() {
            // The last cell is filled out with zeros past the last id.
            ids.resize(ids.len().div_ceil(cell_bytes) * cell_bytes, 0);
            f.write_matrix_run_bytes::<BrIds>(k(ids_at), &ids)?;
        }
        if !offs.is_empty() {
            f.write_matrix_run_bytes::<BrOff>(k(offs_at), &offs)?;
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
    fn stats(&self) -> Option<serde_json::Value> {
        Some(vl_stats(None, self.f.storage_stats()))
    }
}

pub struct R {
    r: varlit::VarlitReader,
    a: Acct,
    offs: [BrOff; 2],
    ids: Vec<BrIds>,
}
pub fn open(p: &Path) -> Result<Box<dyn OltpRead>> {
    Ok(Box::new(R {
        r: vl_spec(BankMatrix::spec()).open_reader(p)?,
        a: acct(0),
        offs: [BrOff { at: 0 }, BrOff { at: 0 }],
        ids: Vec::new(),
    }))
}
impl OltpRead for R {
    fn point(&mut self, id: u64) -> Result<Row> {
        self.r.read_matrix_cell(k(id), &mut self.a)?;
        Ok(row(id, &self.a))
    }
    fn branch(&mut self, b: u32) -> Result<(i64, u64)> {
        self.r
            .read_matrix_run_into(k(u64::from(b)), &mut self.offs)?;
        let (from, to) = (self.offs[0].at, self.offs[1].at);
        if from == to {
            return Ok((0, 0));
        }
        // The cells holding ids `from..to`, as one run.
        let (first, last) = (from / IDS as u64, (to - 1) / IDS as u64);
        self.ids.clear();
        self.ids
            .resize((last - first + 1) as usize, BrIds { ids: [0; IDS] });
        self.r.read_matrix_run_into(k(first), &mut self.ids)?;
        let mut sum = 0;
        for at in from..to {
            let cell = &self.ids[(at / IDS as u64 - first) as usize];
            let id = cell.ids[(at % IDS as u64) as usize];
            self.r.read_matrix_cell(k(id), &mut self.a)?;
            sum += self.a.balance;
        }
        Ok((sum, to - from))
    }
    fn stats(&self) -> Option<serde_json::Value> {
        Some(vl_stats(None, self.r.storage_stats()))
    }
}

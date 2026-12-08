//! SQLite: one row per cell (`id INTEGER PRIMARY KEY, field BLOB, particles
//! BLOB`); a step is one transaction at `synchronous=FULL`. WAL mode lets the
//! followers read while the writer commits, each poll in one read
//! transaction; the WAL is checkpointed after commits once ~16 MB
//! accumulated. The initial grid commits every 256 MiB.
//! Candidates: page size; the particle lists in the row or in a table of
//! their own (so the field rows stay small).
//! app-built: nothing
use super::*;
use ::rusqlite::{Connection, OpenFlags, params};

pub const CANDIDATES: &[&str] = &["p4096", "p4096-split", "p16384"];

const LOAD_COMMIT: usize = 256 << 20;

pub struct W {
    c: Connection,
    split: bool,
    wal: usize,
    loading: bool,
}
pub fn create(p: &Path, cand: &str) -> Result<Box<dyn SimWriter>> {
    let c = crate::platform::sqlite_open(p)?;
    let page = if cand.starts_with("p16384") {
        16384
    } else {
        4096
    };
    let split = cand.ends_with("-split");
    let tables = if split {
        "CREATE TABLE cells(id INTEGER PRIMARY KEY, field BLOB NOT NULL);
         CREATE TABLE particles(id INTEGER PRIMARY KEY, data BLOB NOT NULL);"
    } else {
        "CREATE TABLE cells(id INTEGER PRIMARY KEY, field BLOB NOT NULL, particles BLOB NOT NULL);"
    };
    c.execute_batch(&format!(
        "PRAGMA page_size={page}; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
         PRAGMA wal_autocheckpoint=0; {tables}
         CREATE TABLE objects(id INTEGER PRIMARY KEY, data BLOB NOT NULL); BEGIN;"
    ))?;
    Ok(Box::new(W {
        c,
        split,
        wal: 0,
        loading: true,
    }))
}
impl W {
    fn checkpoint(&mut self, limit: usize) -> Result<()> {
        if self.wal >= limit {
            self.c
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))?;
            self.wal = 0;
        }
        Ok(())
    }
}
impl SimWriter for W {
    fn write(&mut self, id: u32, field: &[u8; FIELD], particles: &[u8]) -> Result<()> {
        if self.split {
            self.c
                .prepare_cached("INSERT OR REPLACE INTO cells VALUES (?1, ?2)")?
                .execute(params![id as i64, &field[..]])?;
            self.c
                .prepare_cached("INSERT OR REPLACE INTO particles VALUES (?1, ?2)")?
                .execute(params![id as i64, particles])?;
        } else {
            self.c
                .prepare_cached("INSERT OR REPLACE INTO cells VALUES (?1, ?2, ?3)")?
                .execute(params![id as i64, &field[..], particles])?;
        }
        self.wal += FIELD + particles.len();
        if self.loading && self.wal >= LOAD_COMMIT {
            self.c.execute_batch("COMMIT")?;
            self.c
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
            self.c.execute_batch("BEGIN")?;
            self.wal = 0;
        }
        Ok(())
    }
    fn loaded(&mut self) -> Result<()> {
        self.c.execute_batch("COMMIT")?;
        self.c
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        self.wal = 0;
        self.loading = false;
        self.c.execute_batch("BEGIN")?;
        Ok(())
    }
    fn publish(&mut self) -> Result<()> {
        self.c.execute_batch("COMMIT")?;
        self.checkpoint(16 << 20)?;
        self.c.execute_batch("BEGIN")?;
        Ok(())
    }
    fn put_object(&mut self, key: u64, data: &[u8]) -> Result<()> {
        self.c
            .prepare_cached("INSERT OR REPLACE INTO objects VALUES (?1, ?2)")?
            .execute(params![key as i64, data])?;
        self.wal += data.len();
        Ok(())
    }
    fn remove_object(&mut self, key: u64) -> Result<()> {
        self.c
            .prepare_cached("DELETE FROM objects WHERE id = ?1")?
            .execute([key as i64])?;
        Ok(())
    }
}
impl Drop for W {
    fn drop(&mut self) {
        let _ = self.c.execute_batch("COMMIT");
    }
}

pub struct R {
    c: Connection,
    split: bool,
}
pub fn open(p: &Path, cand: &str) -> Result<Box<dyn SimReader>> {
    let c = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(Box::new(R {
        c,
        split: cand.ends_with("-split"),
    }))
}
impl SimReader for R {
    fn refresh(&mut self) -> Result<()> {
        self.c.execute_batch("BEGIN")?;
        Ok(())
    }
    fn read(&mut self, id: u32, field: &mut [u8; FIELD], particles: &mut Vec<u8>) -> Result<()> {
        if self.split {
            let mut st = self
                .c
                .prepare_cached("SELECT field FROM cells WHERE id = ?1")?;
            let mut rows = st.query([id as i64])?;
            let r = rows.next()?.ok_or("cell missing")?;
            field.copy_from_slice(r.get_ref(0)?.as_blob()?);
            let mut st = self
                .c
                .prepare_cached("SELECT data FROM particles WHERE id = ?1")?;
            let mut rows = st.query([id as i64])?;
            let r = rows.next()?.ok_or("particles missing")?;
            particles.clear();
            particles.extend_from_slice(r.get_ref(0)?.as_blob()?);
        } else {
            let mut st = self
                .c
                .prepare_cached("SELECT field, particles FROM cells WHERE id = ?1")?;
            let mut rows = st.query([id as i64])?;
            let r = rows.next()?.ok_or("cell missing")?;
            field.copy_from_slice(r.get_ref(0)?.as_blob()?);
            particles.clear();
            particles.extend_from_slice(r.get_ref(1)?.as_blob()?);
        }
        Ok(())
    }
    fn end(&mut self) -> Result<()> {
        self.c.execute_batch("COMMIT")?;
        Ok(())
    }
    fn read_object(&mut self, key: u64, out: &mut Vec<u8>) -> Result<bool> {
        let mut st = self
            .c
            .prepare_cached("SELECT data FROM objects WHERE id = ?1")?;
        let mut rows = st.query([key as i64])?;
        let Some(r) = rows.next()? else {
            return Ok(false);
        };
        out.clear();
        out.extend_from_slice(r.get_ref(0)?.as_blob()?);
        Ok(true)
    }
}

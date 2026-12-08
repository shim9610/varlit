//! HDF5 SWMR: the fields as a (cells, 64) u8 dataset and the particle lists
//! as a variable-length u8 dataset, one element per cell, rewritten in place;
//! `H5Fflush` publishes a step, fsync makes it durable. SWMR has no
//! multi-write atomicity, so a reader can see part of a step (counted as
//! torn).
//! Candidates: cells per chunk.
//! app-built: nothing (atomic steps are not available)
use super::*;
use ::hdf5::types::VarLenArray;
use ::hdf5::{File, OpenMode};
use ndarray::{Array1, ArrayView2, s};

pub const CANDIDATES: &[&str] = &["c1024", "c64"];

pub struct W {
    f: File,
    fields: ::hdf5::Dataset,
    lists: ::hdf5::Dataset,
    p: PathBuf,
}
pub fn create(p: &Path, cand: &str) -> Result<Box<dyn SimWriter>> {
    let rows: usize = cand.trim_start_matches('c').parse().unwrap_or(1024);
    let f = File::with_options()
        .with_fapl(|a| a.libver_latest())
        .create(p)?;
    let fields = f
        .new_dataset::<u8>()
        .chunk((rows, FIELD))
        .shape((cells(), FIELD))
        .create("fields")?;
    let lists = f
        .new_dataset::<VarLenArray<u8>>()
        .chunk(rows)
        .shape(cells())
        .create("particles")?;
    Ok(Box::new(W {
        f,
        fields,
        lists,
        p: p.to_path_buf(),
    }))
}
impl SimWriter for W {
    fn write(&mut self, id: u32, field: &[u8; FIELD], particles: &[u8]) -> Result<()> {
        let id = id as usize;
        let a = ArrayView2::from_shape((1, FIELD), &field[..])?;
        self.fields.write_slice(&a, s![id..id + 1, ..])?;
        let l = Array1::from(vec![VarLenArray::from_slice(particles)]);
        self.lists.write_slice(&l, s![id..id + 1])?;
        Ok(())
    }
    fn loaded(&mut self) -> Result<()> {
        self.f.flush()?;
        fsync_file(&self.p)?;
        self.f.start_swmr()?;
        Ok(())
    }
    fn publish(&mut self) -> Result<()> {
        self.f.flush()?;
        fsync_file(&self.p)?;
        Ok(())
    }
}

pub struct R {
    _f: File,
    fields: ::hdf5::Dataset,
    lists: ::hdf5::Dataset,
}
pub fn open(p: &Path, _cand: &str) -> Result<Box<dyn SimReader>> {
    let f = File::open_as(p, OpenMode::ReadSWMR)?;
    let fields = f.dataset("fields")?;
    let lists = f.dataset("particles")?;
    Ok(Box::new(R {
        _f: f,
        fields,
        lists,
    }))
}
impl SimReader for R {
    fn refresh(&mut self) -> Result<()> {
        self.fields.refresh()?;
        self.lists.refresh()?;
        Ok(())
    }
    fn read(&mut self, id: u32, field: &mut [u8; FIELD], particles: &mut Vec<u8>) -> Result<()> {
        let id = id as usize;
        let v = self.fields.read_slice_1d::<u8, _>(s![id, ..])?;
        field.copy_from_slice(v.as_slice().ok_or("layout")?);
        let l = self
            .lists
            .read_slice_1d::<VarLenArray<u8>, _>(s![id..id + 1])?;
        particles.clear();
        particles.extend_from_slice(l[0].as_slice());
        Ok(())
    }
}

//! Scenario `sim`: a simulation checkpointed as it runs, with live readers.
//!
//! Situation (the only thing this module decides):
//! - A grid of cells (2,097,152; `FB_SMALL=1`: 65,536; `FB_DATA_GB` sizes it
//!   at about 560 bytes a cell). Each cell has a fixed 64-byte field (density,
//!   velocity, ...) and a particle list of 0 to 80 particles of 12 bytes
//!   (x, y, z as f32), 40 on average.
//! - The whole grid is written first (timed separately).
//! - Then 1000 steps (`FB_STEPS`). A step changes 1024 cells: each one's field
//!   and its particle list, whose length changes, and records the step number
//!   and its publication time in cell 0. A step is one atomic, durable
//!   publication: a reader must never see part of it, and never a cell whose
//!   field and particle list come from different steps.
//! - Followers (`FB_READERS`, default 2) read cell 0, the 1024 cells of that
//!   step and 64 random cells, and check them against the deterministic
//!   contents.
//! - Objective: steps per second and follower lag. Space growth is reported:
//!   particle lists change length every step.
//!
//! How fields and particle lists are stored, grouped and published is each
//! adapter's choice (`candidates`).
use crate::common::*;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(feature = "hdf5")]
mod h5;
mod sq;
mod vl;

pub const FIELD: usize = 64;
pub const PARTICLE: usize = 12;
pub const MAX_PARTICLES: u64 = 80;
pub const ACTIVE: usize = 1024;
const POLL: Duration = Duration::from_micros(100);
/// A read an adapter asks to run again after a refresh (a snapshot the
/// writer moved past): not counted as a corrupt read.
pub const RETRY: &str = "retry: snapshot expired";

pub fn cells() -> usize {
    if std::env::var_os("FB_SMALL").is_some() {
        1 << 16
    } else if let Some(gb) = data_gb() {
        ((gb * 1e9 / 560.0) as usize / (1 << 16)).max(1) * (1 << 16)
    } else {
        1 << 21
    }
}
pub fn steps() -> u64 {
    std::env::var("FB_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000)
}
fn readers() -> usize {
    std::env::var("FB_READERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2)
}

/// Cells step `s` changes (distinct, never cell 0).
pub fn step_cells(s: u64) -> Vec<u32> {
    let n = cells() as u64;
    let mut v: Vec<u32> = Vec::with_capacity(ACTIVE);
    let mut seen = std::collections::HashSet::with_capacity(ACTIVE);
    let mut x = s.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x51;
    while v.len() < ACTIVE {
        x = splitmix(x);
        let c = 1 + (x % (n - 1)) as u32;
        if seen.insert(c) {
            v.push(c);
        }
    }
    v
}

/// A cell's field at `version`; `extra` is the publication time in cell 0.
pub fn fill_field(id: u32, version: u64, extra: u64, out: &mut [u8; FIELD]) {
    out[0..8].copy_from_slice(&version.to_le_bytes());
    out[8..16].copy_from_slice(&(id as u64).to_le_bytes());
    out[16..24].copy_from_slice(&extra.to_le_bytes());
    let mut x = splitmix(((id as u64) << 32) ^ version ^ 0xF1E1D);
    for c in out[24..].chunks_exact_mut(8) {
        x = splitmix(x);
        c.copy_from_slice(&x.to_le_bytes());
    }
}
/// How many particles a cell has at `version`.
pub fn particle_count(id: u32, version: u64) -> usize {
    (splitmix(((id as u64) << 32) ^ version ^ 0xBA11) % (MAX_PARTICLES + 1)) as usize
}
/// A cell's particle list at `version`: the version, then the particles.
pub fn fill_particles(id: u32, version: u64, out: &mut Vec<u8>) {
    let n = particle_count(id, version);
    out.clear();
    out.extend_from_slice(&version.to_le_bytes());
    let mut x = splitmix(((id as u64) << 32) ^ version ^ 0x9A27);
    for _ in 0..n * PARTICLE / 4 {
        x = splitmix(x);
        out.extend_from_slice(&((x >> 40) as f32 / 16777216.0).to_le_bytes());
    }
}
fn check_field(id: u32, b: &[u8; FIELD]) -> Result<(u64, u64)> {
    let v = u64::from_le_bytes(b[0..8].try_into().unwrap());
    let e = u64::from_le_bytes(b[16..24].try_into().unwrap());
    let mut want = [0u8; FIELD];
    fill_field(id, v, e, &mut want);
    if *b != want {
        return Err(format!("cell {id} field mismatch at version {v}").into());
    }
    Ok((v, e))
}
fn check_particles(id: u32, b: &[u8], want: &mut Vec<u8>) -> Result<u64> {
    let v = u64::from_le_bytes(b.get(0..8).ok_or("particle list too short")?.try_into()?);
    fill_particles(id, v, want);
    if b != &want[..] {
        return Err(format!("cell {id} particle list mismatch at version {v}").into());
    }
    Ok(v)
}

/// What an adapter implements. The harness calls `write` for every cell in
/// id order and `loaded` once, then `write` and `publish` per step.
pub trait SimWriter {
    fn write(&mut self, id: u32, field: &[u8; FIELD], particles: &[u8]) -> Result<()>;
    /// After the whole initial grid; must leave it durable.
    fn loaded(&mut self) -> Result<()> {
        self.publish()
    }
    /// One step: atomic and durable.
    fn publish(&mut self) -> Result<()>;
}
pub trait SimReader {
    /// Adopt the latest publication; reads until `end` see one snapshot.
    fn refresh(&mut self) -> Result<()>;
    fn read(&mut self, id: u32, field: &mut [u8; FIELD], particles: &mut Vec<u8>) -> Result<()>;
    fn end(&mut self) -> Result<()> {
        Ok(())
    }
}

pub fn candidates(engine: &str) -> Result<&'static [&'static str]> {
    Ok(match engine {
        "varlit" => vl::CANDIDATES,
        "sqlite" => sq::CANDIDATES,
        #[cfg(feature = "hdf5")]
        "hdf5" => h5::CANDIDATES,
        "parquet" => &["-"],
        _ => return Err(format!("unknown engine {engine}").into()),
    })
}
pub fn adapter_file(engine: &str, _cand: &str) -> &'static str {
    match engine {
        "varlit" => "src/sim/vl.rs",
        "sqlite" => "src/sim/sq.rs",
        "hdf5" => "src/sim/h5.rs",
        _ => "",
    }
}
fn target(engine: &str, dir: &Path) -> PathBuf {
    dir.join(format!("sim.{engine}"))
}
fn create(engine: &str, cand: &str, p: &Path) -> Result<Box<dyn SimWriter>> {
    match engine {
        "varlit" => vl::create(p, cand),
        "sqlite" => sq::create(p, cand),
        #[cfg(feature = "hdf5")]
        "hdf5" => h5::create(p, cand),
        "parquet" => Err("parquet: files are immutable; no in-place update (unsupported)".into()),
        _ => Err(format!("unknown engine {engine}").into()),
    }
}
fn open(engine: &str, cand: &str, p: &Path) -> Result<Box<dyn SimReader>> {
    match engine {
        "varlit" => vl::open(p, cand),
        "sqlite" => sq::open(p, cand),
        #[cfg(feature = "hdf5")]
        "hdf5" => h5::open(p, cand),
        _ => Err(format!("unknown engine {engine}").into()),
    }
}

pub fn run(engine: &str, dir: &Path) -> Result<Metrics> {
    let cand = cand();
    let cand = if cand.is_empty() {
        candidates(engine)?[0].to_string()
    } else {
        cand
    };
    let p = target(engine, dir);
    let mut m = Metrics::default();
    m.set("candidate", cand.as_str());
    m.set("cells", cells() as u64);

    let t = Timer::start();
    let mut w = create(engine, &cand, &p)?;
    let (mut field, mut list) = ([0u8; FIELD], Vec::new());
    for id in 0..cells() as u32 {
        fill_field(id, 0, 0, &mut field);
        fill_particles(id, 0, &mut list);
        w.write(id, &field, &list)?;
    }
    w.loaded()?;
    m.set("init_s", t.secs());
    let init_bytes = dir_bytes(dir);
    m.set("init_bytes", init_bytes);

    let exe = std::env::current_exe()?;
    let t = Timer::start();
    let mut kids = (0..readers())
        .map(|i| {
            std::process::Command::new(&exe)
                .args(["follow-sim", engine, dir.to_str().unwrap(), &i.to_string()])
                .env("FB_CAND", &cand)
                .spawn()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let kill = |kids: &mut Vec<std::process::Child>| {
        for k in kids.iter_mut() {
            let _ = k.kill();
            let _ = k.wait();
        }
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(1800);
    while !(0..readers()).all(|i| dir.join(format!("ready-{i}")).exists()) {
        let dead = kids.iter_mut().any(|k| matches!(k.try_wait(), Ok(Some(_))));
        if dead || std::time::Instant::now() > deadline {
            kill(&mut kids);
            return Err("followers did not start".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    m.set("reader_open_s", t.secs());

    let mut pubs = Vec::new();
    let mut stages = Vec::new();
    let start = std::time::Instant::now();
    let mut write = || -> Result<()> {
        let (mut field, mut list) = ([0u8; FIELD], Vec::new());
        for s in 1..=steps() {
            let ts = Timer::start();
            for id in step_cells(s) {
                fill_field(id, s, 0, &mut field);
                fill_particles(id, s, &mut list);
                w.write(id, &field, &list)?;
            }
            fill_field(0, s, mono_ns(), &mut field);
            fill_particles(0, s, &mut list);
            w.write(0, &field, &list)?;
            stages.push(ts.secs() * 1e3);
            let t = Timer::start();
            w.publish()?;
            pubs.push(t.secs() * 1e3);
        }
        Ok(())
    };
    if let Err(e) = write() {
        kill(&mut kids);
        return Err(e);
    }
    let wall = start.elapsed().as_secs_f64();
    for k in kids.iter_mut() {
        if !k.wait()?.success() {
            return Err("follower failed".into());
        }
    }
    drop(w);
    m.set("write_s", wall);
    m.set("steps_per_s", steps() as f64 / wall);
    pubs.sort_by(f64::total_cmp);
    m.set("publish_p50_ms", percentile(&pubs, 0.5));
    m.set("publish_p99_ms", percentile(&pubs, 0.99));
    stages.sort_by(f64::total_cmp);
    m.set("stage_p50_ms", percentile(&stages, 0.5));
    let (mut p50, mut p99, mut torn, mut obs, mut corrupt, mut retries) =
        (0f64, 0f64, 0u64, 0u64, 0u64, 0u64);
    let mut first_err = None::<String>;
    for i in 0..readers() {
        let f = dir.join(format!("sim-{i}.json"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f)?)?;
        let mut l: Vec<f64> = v["lags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap())
            .collect();
        l.sort_by(f64::total_cmp);
        p50 = p50.max(percentile(&l, 0.5));
        p99 = p99.max(percentile(&l, 0.99));
        torn += v["torn"].as_u64().unwrap();
        obs += v["observations"].as_u64().unwrap();
        corrupt += v["corrupt"].as_u64().unwrap_or(0);
        retries += v["retries"].as_u64().unwrap_or(0);
        if first_err.is_none() {
            first_err = v["first_error"].as_str().map(str::to_owned);
        }
        std::fs::remove_file(f)?;
        std::fs::remove_file(dir.join(format!("ready-{i}")))?;
    }
    if let Some(e) = first_err {
        eprintln!("first corrupt read: {e}");
    }
    m.set("lag_p50_ms", p50);
    m.set("lag_p99_ms", p99);
    m.set("torn", torn);
    m.set("corrupt", corrupt);
    m.set("retries", retries);
    m.set("observations", obs);
    m.set("writer_peak_rss_mb", peak_rss_mb());
    let bytes = dir_bytes(dir);
    m.set("bytes", bytes);
    m.set("growth_bytes", bytes as i64 - init_bytes as i64);
    m.set("readers", readers() as u64);
    m.set("steps", steps());
    Ok(m)
}

pub fn follower_main(engine: &str, dir: &Path, idx: usize) -> Result<()> {
    let cand = cand();
    let mut r = open(engine, &cand, &target(engine, dir))?;
    r.refresh()?;
    r.end()?;
    std::fs::write(dir.join(format!("ready-{idx}")), b"")?;
    let n = cells() as u64;
    let (mut last, mut torn, mut obs, mut corrupt, mut retries) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut first_err: Option<String> = None;
    let mut lags = Vec::new();
    let (mut field, mut list, mut want) = ([0u8; FIELD], Vec::new(), Vec::new());
    let mut rng = splitmix(idx as u64 + 7);
    // A cell's field and particle list versions, or why it could not be read.
    enum Got {
        Cell(u64, u64, u64),
        Retry,
        Bad,
    }
    let mut cell =
        |r: &mut Box<dyn SimReader>, id: u32, corrupt: &mut u64, first: &mut Option<String>| {
            let read = r.read(id, &mut field, &mut list);
            let checked = read.and_then(|()| {
                let (fv, extra) = check_field(id, &field)?;
                let pv = check_particles(id, &list, &mut want)?;
                Ok((fv, pv, extra))
            });
            match checked {
                Ok((fv, pv, extra)) => Got::Cell(fv, pv, extra),
                Err(e) if e.to_string() == RETRY => Got::Retry,
                Err(e) => {
                    *corrupt += 1;
                    first.get_or_insert_with(|| e.to_string());
                    Got::Bad
                }
            }
        };
    'poll: while last < steps() {
        if let Err(e) = r.refresh() {
            if e.to_string() != RETRY {
                corrupt += 1;
                first_err.get_or_insert_with(|| format!("refresh: {e}"));
            }
            let _ = r.end();
            std::thread::sleep(POLL);
            continue;
        }
        let (b, ts) = match cell(&mut r, 0, &mut corrupt, &mut first_err) {
            Got::Cell(fv, pv, extra) if fv == pv => (fv, extra),
            Got::Cell(..) => {
                torn += 1;
                let _ = r.end();
                continue;
            }
            Got::Retry => {
                retries += 1;
                let _ = r.end();
                continue;
            }
            Got::Bad => {
                let _ = r.end();
                std::thread::sleep(POLL);
                continue;
            }
        };
        if b == last {
            r.end()?;
            std::thread::sleep(POLL);
            continue;
        }
        let now = mono_ns();
        let mut bad = false;
        let randoms: Vec<u32> = (0..64)
            .map(|_| {
                rng = splitmix(rng);
                1 + (rng % (n - 1)) as u32
            })
            .collect();
        for (i, id) in step_cells(b).into_iter().chain(randoms).enumerate() {
            match cell(&mut r, id, &mut corrupt, &mut first_err) {
                // The step's own cells are at the step; any other cell is at
                // some step up to it, its field and particles at the same one.
                Got::Cell(fv, pv, _) => {
                    bad |= fv != pv || if i < ACTIVE { fv != b } else { fv > b }
                }
                Got::Retry => {
                    retries += 1;
                    let _ = r.end();
                    continue 'poll;
                }
                Got::Bad => bad = true,
            }
        }
        r.end()?;
        torn += u64::from(bad);
        obs += 1;
        lags.push(now.saturating_sub(ts) as f64 / 1e6);
        last = b;
    }
    let out = serde_json::json!({
        "lags": lags, "torn": torn, "observations": obs, "corrupt": corrupt,
        "retries": retries, "first_error": first_err,
    });
    std::fs::write(dir.join(format!("sim-{idx}.json")), out.to_string())?;
    Ok(())
}

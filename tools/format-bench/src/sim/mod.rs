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
//! - With `FB_OBJECTS=seq` or `FB_OBJECTS=scatter`, objects also appear and
//!   disappear: a quarter as many as cells exist after the load, and each
//!   step creates 512 new ones, updates 256 live ones and removes those
//!   whose life ends (a third of all objects die, 1 to 200 steps after
//!   they appear), so their number keeps growing. An object is a record of
//!   16 to 512 bytes under a 63-bit key: its number (`seq`, new keys at
//!   the end) or a hash of it (`scatter`, new keys anywhere). Followers
//!   also check that the step's new objects are there, its removed ones
//!   are gone, and 32 random objects exist exactly while they live.
//!
//! - Where a candidate also appends log records, followers count them in
//!   every snapshot and compare the count with the step cell 0 shows
//!   (`log_ahead`, `log_behind` out of `log_checked`).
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
/// Log records a `log...` candidate appends per step (`FB_SIM_LOG_EVENTS`).
pub fn log_events() -> u64 {
    std::env::var("FB_SIM_LOG_EVENTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64)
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

/// How new objects are keyed (`FB_OBJECTS`); `None` for no objects.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ObjectKeys {
    Seq,
    Scatter,
}
pub fn objects() -> Option<ObjectKeys> {
    match std::env::var("FB_OBJECTS").ok()?.as_str() {
        "seq" => Some(ObjectKeys::Seq),
        "scatter" => Some(ObjectKeys::Scatter),
        _ => None,
    }
}
pub const OBJ_BIRTHS: u64 = 512;
pub const OBJ_UPDATES: usize = 256;
const OBJ_MAX_LIFE: u64 = 200;
const OBJ_LOAD_PUBLISH: u64 = 1 << 16;
fn obj_initial() -> u64 {
    cells() as u64 / 4
}
/// Objects created up to and including step `s` (step 0 is the load).
pub fn obj_born_by(s: u64) -> u64 {
    obj_initial() + s * OBJ_BIRTHS
}
fn obj_created(o: u64) -> u64 {
    match o.checked_sub(obj_initial()) {
        None => 0,
        Some(after) => after / OBJ_BIRTHS + 1,
    }
}
/// The step that removes object `o`, if it ever dies.
fn obj_death(o: u64) -> Option<u64> {
    let r = splitmix(o ^ 0xDEAD_0B1E);
    r.is_multiple_of(3)
        .then(|| obj_created(o) + 1 + (r >> 8) % OBJ_MAX_LIFE)
}
fn obj_alive(o: u64, s: u64) -> bool {
    obj_created(o) <= s && obj_death(o).is_none_or(|d| s < d)
}
/// The key object `o` is stored under: 63 bits, so a signed 64-bit key
/// holds it too.
pub fn obj_key(o: u64, keys: ObjectKeys) -> u64 {
    match keys {
        ObjectKeys::Seq => o,
        ObjectKeys::Scatter => splitmix(o ^ 0x5CA7_7E12) >> 1,
    }
}
/// Object `o` as step `version` wrote it: the version, the object, then
/// 0 to 496 bytes.
pub fn fill_object(o: u64, version: u64, out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&o.to_le_bytes());
    let mut x = splitmix((o << 20) ^ version ^ 0x0B1E);
    let len = x % 497;
    for _ in 0..len {
        x = splitmix(x);
        out.push(x as u8);
    }
}
fn check_object(o: u64, b: &[u8], want: &mut Vec<u8>) -> Result<u64> {
    let v = u64::from_le_bytes(b.get(0..8).ok_or("object too short")?.try_into()?);
    fill_object(o, v, want);
    if b != &want[..] {
        return Err(format!("object {o} mismatch at version {v}").into());
    }
    Ok(v)
}
/// The objects each step removes, by step.
fn obj_deaths() -> Vec<Vec<u64>> {
    let steps = steps();
    let mut deaths = vec![Vec::new(); steps as usize + 1];
    for o in 0..obj_born_by(steps) {
        if let Some(d) = obj_death(o).filter(|&d| d <= steps) {
            deaths[d as usize].push(o);
        }
    }
    deaths
}
/// The live objects step `s` updates: created before it, alive at it.
fn obj_updates(s: u64) -> Vec<u64> {
    let born = obj_born_by(s - 1);
    let mut x = splitmix(s ^ 0x00BD_A7E5);
    let mut out = Vec::with_capacity(OBJ_UPDATES);
    let mut seen = std::collections::HashSet::with_capacity(OBJ_UPDATES);
    for _ in 0..OBJ_UPDATES * 4 {
        x = splitmix(x);
        let o = x % born;
        if obj_alive(o, s) && seen.insert(o) {
            out.push(o);
            if out.len() == OBJ_UPDATES {
                break;
            }
        }
    }
    out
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
    /// Puts what is published in place now (`FB_CHECKPOINT_EVERY`).
    fn checkpoint(&mut self) -> Result<()> {
        Err("explicit checkpoints are not supported by this adapter".into())
    }
    /// Stores object `key` (`FB_OBJECTS`), replacing the one there is.
    fn put_object(&mut self, _key: u64, _data: &[u8]) -> Result<()> {
        Err("objects are not supported by this adapter".into())
    }
    /// Removes object `key`.
    fn remove_object(&mut self, _key: u64) -> Result<()> {
        Err("objects are not supported by this adapter".into())
    }
    /// The engine's storage counters, where it has them (see
    /// [`crate::common::vl_stats`]).
    fn stats(&self) -> Option<serde_json::Value> {
        None
    }
}
pub trait SimReader {
    /// Adopt the latest publication; reads until `end` see one snapshot.
    fn refresh(&mut self) -> Result<()>;
    fn read(&mut self, id: u32, field: &mut [u8; FIELD], particles: &mut Vec<u8>) -> Result<()>;
    fn end(&mut self) -> Result<()> {
        Ok(())
    }
    /// Reads object `key` into `out`; `false` when there is none.
    fn read_object(&mut self, _key: u64, _out: &mut Vec<u8>) -> Result<bool> {
        Err("objects are not supported by this adapter".into())
    }
    /// How many log records the current snapshot shows, where the
    /// candidate writes log records; `None` otherwise. A step publishes
    /// [`log_events`] of them, so a snapshot at step `b` must show
    /// exactly `b` times as many: more or fewer is a view in which the log
    /// and the ring disagree.
    fn log_records(&mut self) -> Result<Option<u64>> {
        Ok(None)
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
    // A cell: its field and, on average, 40 particles.
    m.set(
        "logical_bytes",
        (cells() * (FIELD + PARTICLE * MAX_PARTICLES as usize / 2)) as u64,
    );

    let ph = Phase::start();
    let mut w = create(engine, &cand, &p)?;
    let (mut field, mut list) = ([0u8; FIELD], Vec::new());
    for id in 0..cells() as u32 {
        fill_field(id, 0, 0, &mut field);
        fill_particles(id, 0, &mut list);
        w.write(id, &field, &list)?;
    }
    let keys = objects();
    m.set("objects", format!("{keys:?}").as_str());
    if let Some(keys) = keys {
        for o in 0..obj_born_by(0) {
            fill_object(o, 0, &mut list);
            w.put_object(obj_key(o, keys), &list)?;
            if (o + 1) % OBJ_LOAD_PUBLISH == 0 {
                w.publish()?;
            }
        }
    }
    let deaths = keys.map(|_| obj_deaths()).unwrap_or_default();
    w.loaded()?;
    let init_s = ph.end(&mut m, "load", cells() as u64);
    m.set("init_s", init_s);
    set_stats(&mut m, "load", w.stats());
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
    let mut checkpoints = Vec::new();
    // FB_CHECKPOINT_EVERY=K: an explicit checkpoint after every K-th step.
    let every: u64 = std::env::var("FB_CHECKPOINT_EVERY")
        .ok()
        .map(|v| v.parse())
        .transpose()?
        .unwrap_or(0);
    let ph = Phase::start();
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
            if let Some(keys) = keys {
                for o in obj_born_by(s - 1)..obj_born_by(s) {
                    fill_object(o, s, &mut list);
                    w.put_object(obj_key(o, keys), &list)?;
                }
                for o in obj_updates(s) {
                    fill_object(o, s, &mut list);
                    w.put_object(obj_key(o, keys), &list)?;
                }
                for &o in &deaths[s as usize] {
                    w.remove_object(obj_key(o, keys))?;
                }
            }
            fill_field(0, s, mono_ns(), &mut field);
            fill_particles(0, s, &mut list);
            w.write(0, &field, &list)?;
            stages.push(ts.secs() * 1e3);
            let t = Timer::start();
            w.publish()?;
            pubs.push(t.secs() * 1e3);
            if every > 0 && s % every == 0 {
                let t = Timer::start();
                w.checkpoint()?;
                checkpoints.push(t.secs() * 1e3);
            } else {
                checkpoints.push(0.0);
            }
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
    ph.end_timed(&mut m, "write", steps(), wall);
    set_stats(&mut m, "end", w.stats());
    drop(w);
    m.set("write_s", wall);
    // FB_STEP_LOG=<file>: every step's staging, publish and explicit
    // checkpoint time, in order.
    if let Some(log) = std::env::var_os("FB_STEP_LOG") {
        let mut text = String::new();
        for ((stage, publish), checkpoint) in stages.iter().zip(&pubs).zip(&checkpoints) {
            text.push_str(&format!("{stage:.3} {publish:.3} {checkpoint:.3}\n"));
        }
        std::fs::write(log, text)?;
    }
    // Whole steps: staging, publish and the explicit checkpoint after it.
    let mut whole: Vec<f64> = stages
        .iter()
        .zip(&pubs)
        .zip(&checkpoints)
        .map(|((stage, publish), checkpoint)| stage + publish + checkpoint)
        .collect();
    whole.sort_by(f64::total_cmp);
    m.set("step_p50_ms", percentile(&whole, 0.5));
    m.set("step_p99_ms", percentile(&whole, 0.99));
    if every > 0 {
        m.set("checkpoint_sum_s", checkpoints.iter().sum::<f64>() / 1e3);
        checkpoints.sort_by(f64::total_cmp);
        m.set(
            "checkpoint_max_ms",
            checkpoints.last().copied().unwrap_or(0.0),
        );
    }
    m.set("steps_per_s", steps() as f64 / wall);
    pubs.sort_by(f64::total_cmp);
    m.set("publish_p50_ms", percentile(&pubs, 0.5));
    m.set("publish_p99_ms", percentile(&pubs, 0.99));
    m.set("publish_sum_s", pubs.iter().sum::<f64>() / 1e3);
    m.set("publish_max_ms", pubs.last().copied().unwrap_or(0.0));
    stages.sort_by(f64::total_cmp);
    m.set("stage_p50_ms", percentile(&stages, 0.5));
    m.set("stage_p99_ms", percentile(&stages, 0.99));
    m.set("stage_sum_s", stages.iter().sum::<f64>() / 1e3);
    m.set("stage_max_ms", stages.last().copied().unwrap_or(0.0));
    // How much of the staging time the slowest tenth of the steps took.
    let slow = stages.len() - stages.len() / 10;
    m.set(
        "stage_slowest_tenth_s",
        stages[slow..].iter().sum::<f64>() / 1e3,
    );
    let (mut p50, mut p99, mut torn, mut obs, mut corrupt, mut retries) =
        (0f64, 0f64, 0u64, 0u64, 0u64, 0u64);
    let mut first_err = None::<String>;
    let (mut log_checked, mut log_ahead, mut log_behind) = (0u64, 0u64, 0u64);
    let mut reports = Vec::new();
    for i in 0..readers() {
        let f = dir.join(format!("sim-{i}.json"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f)?)?;
        reports.push(v.clone());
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
        log_checked += v["log_checked"].as_u64().unwrap_or(0);
        log_ahead += v["log_ahead"].as_u64().unwrap_or(0);
        log_behind += v["log_behind"].as_u64().unwrap_or(0);
        if let Some(t) = v["first_log"].as_str() {
            eprintln!("first log/ring disagreement (follower {i}): {t}");
        }
        if first_err.is_none() {
            first_err = v["first_error"].as_str().map(str::to_owned);
        }
        if let Some(t) = v["first_torn"].as_str() {
            eprintln!("first torn read (follower {i}): {t}");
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
    m.set("log_checked", log_checked);
    m.set("log_ahead", log_ahead);
    m.set("log_behind", log_behind);
    follower_reads(&mut m, &reports);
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
    let mut first_torn: Option<String> = None;
    let mut lags = Vec::new();
    let (mut field, mut list, mut want) = ([0u8; FIELD], Vec::new(), Vec::new());
    let mut rng = splitmix(idx as u64 + 7);
    let mut meter = ReadMeter::default();
    let keys = objects();
    let deaths = keys.map(|_| obj_deaths()).unwrap_or_default();
    let (mut object, mut object_want) = (Vec::new(), Vec::new());
    let (mut log_ahead, mut log_behind, mut log_checked) = (0u64, 0u64, 0u64);
    let mut first_log: Option<String> = None;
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
        // The log records this snapshot shows, against the step its ring
        // generation is at: every snapshot, also one at a step already seen,
        // since the log can run ahead of the ring.
        match r.log_records() {
            Ok(Some(seen)) => {
                let want = log_events() * b;
                log_checked += 1;
                log_ahead += u64::from(seen > want);
                log_behind += u64::from(seen < want);
                if seen != want {
                    first_log.get_or_insert_with(|| {
                        format!("step {b}: {seen} log records, {want} expected")
                    });
                }
            }
            Ok(None) => {}
            Err(e) if e.to_string() == RETRY => {
                retries += 1;
                let _ = r.end();
                continue 'poll;
            }
            Err(e) => {
                corrupt += 1;
                first_err.get_or_insert_with(|| format!("log: {e}"));
            }
        }
        if b == last {
            r.end()?;
            std::thread::sleep(POLL);
            continue;
        }
        let now = mono_ns();
        let mut bad = false;
        let mut reads = 0u64;
        meter.begin();
        let randoms: Vec<u32> = (0..64)
            .map(|_| {
                rng = splitmix(rng);
                1 + (rng % (n - 1)) as u32
            })
            .collect();
        for (i, id) in step_cells(b).into_iter().chain(randoms).enumerate() {
            reads += 1;
            match cell(&mut r, id, &mut corrupt, &mut first_err) {
                // The step's own cells are at the step; any other cell is at
                // some step up to it, its field and particles at the same one.
                Got::Cell(fv, pv, _) => {
                    let wrong = fv != pv || if i < ACTIVE { fv != b } else { fv > b };
                    if wrong {
                        first_torn.get_or_insert_with(|| {
                            format!("step {b}: cell {id} field {fv} particles {pv}")
                        });
                    }
                    bad |= wrong
                }
                Got::Retry => {
                    retries += 1;
                    let _ = r.end();
                    continue 'poll;
                }
                Got::Bad => bad = true,
            }
        }
        if let Some(keys) = keys {
            // The step's new objects (every 32nd), the ones it removed (up
            // to 16) and 32 random ones: each there exactly while it lives,
            // at a version from its creation up to the step.
            let mut picks: Vec<u64> = (obj_born_by(b - 1)..obj_born_by(b)).step_by(32).collect();
            picks.extend(deaths[b as usize].iter().take(16));
            picks.extend((0..32).map(|_| {
                rng = splitmix(rng);
                rng % obj_born_by(b)
            }));
            for o in picks {
                reads += 1;
                match r.read_object(obj_key(o, keys), &mut object) {
                    Ok(found) => {
                        if found != obj_alive(o, b) {
                            first_torn.get_or_insert_with(|| {
                                format!(
                                    "step {b}: object {o} (created {}, dies {:?}) found {found}",
                                    obj_created(o),
                                    obj_death(o)
                                )
                            });
                            bad = true;
                            continue;
                        }
                        if !found {
                            continue;
                        }
                        match check_object(o, &object, &mut object_want) {
                            Ok(v) => {
                                if v > b || v < obj_created(o) {
                                    first_torn.get_or_insert_with(|| {
                                        format!("step {b}: object {o} at version {v}")
                                    });
                                    bad = true;
                                }
                            }
                            Err(e) => {
                                corrupt += 1;
                                first_err.get_or_insert_with(|| e.to_string());
                                bad = true;
                            }
                        }
                    }
                    Err(e) if e.to_string() == RETRY => {
                        retries += 1;
                        let _ = r.end();
                        continue 'poll;
                    }
                    Err(e) => {
                        corrupt += 1;
                        first_err.get_or_insert_with(|| e.to_string());
                        bad = true;
                    }
                }
            }
        }
        meter.end(reads);
        r.end()?;
        torn += u64::from(bad);
        obs += 1;
        lags.push(now.saturating_sub(ts) as f64 / 1e6);
        last = b;
    }
    let out = serde_json::json!({
        "lags": lags, "torn": torn, "observations": obs, "corrupt": corrupt,
        "retries": retries, "first_error": first_err, "first_torn": first_torn,
        "read_meter": meter.json(),
        "log_checked": log_checked, "log_ahead": log_ahead,
        "log_behind": log_behind, "first_log": first_log,
    });
    std::fs::write(dir.join(format!("sim-{idx}.json")), out.to_string())?;
    Ok(())
}

//! Shared helpers: deterministic data, timing, file accounting, metric output.
use std::{collections::BTreeMap, path::Path, time::Instant};

pub use crate::platform::{evict, mono_ns, peak_rss_mb, process_cpu_s};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic, incompressible payload for `seq`.
pub fn fill_payload(seq: u64, out: &mut [u8]) {
    for (i, c) in out.chunks_mut(8).enumerate() {
        let v = splitmix(seq.wrapping_mul(0x1_0000_0001).wrapping_add(i as u64)).to_le_bytes();
        c.copy_from_slice(&v[..c.len()]);
    }
}

pub fn fsync_dir(dir: &Path) -> Result<()> {
    crate::platform::sync_file(&std::fs::File::open(dir)?)?;
    Ok(())
}

pub fn fsync_file(path: &Path) -> Result<()> {
    crate::platform::sync_file(&std::fs::OpenOptions::new().read(true).open(path)?)?;
    Ok(())
}

/// Total *allocated* bytes of all files under `root` (sidecars included;
/// sparse preallocation is not counted).
pub fn dir_bytes(root: &Path) -> u64 {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let m = match e.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if m.is_dir() {
                n += dir_bytes(&e.path());
            } else {
                #[cfg(unix)]
                {
                    n += m.blocks() * 512;
                }
                // Off Unix the file length: sparse space counts as allocated.
                #[cfg(not(unix))]
                {
                    n += m.len();
                }
            }
        }
    }
    n
}

pub struct Timer(Instant);
impl Timer {
    pub fn start() -> Self {
        Self(Instant::now())
    }
    pub fn secs(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
}

/// Ordered metric map printed as one JSON line.
#[derive(Default)]
pub struct Metrics(pub BTreeMap<String, serde_json::Value>);
impl Metrics {
    pub fn set(&mut self, k: &str, v: impl Into<serde_json::Value>) {
        self.0.insert(k.to_string(), v.into());
    }
    pub fn print(&self) {
        let mut out = self.0.clone();
        out.entry("platform".to_string())
            .or_insert_with(crate::platform::caveats);
        println!("{}", serde_json::to_string(&out).unwrap());
    }
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

/// `<format>+trusted` selects `ReadValidation::TRUSTED` for every Varlit
/// reader (set once in main, inherited by follower processes via env).
pub fn trusted() -> bool {
    std::env::var_os("FB_TRUSTED").is_some()
}
pub fn vl_limits() -> varlit::ReadLimits {
    if trusted() {
        varlit::ReadLimits::MISSING.with_read_validation(varlit::ReadValidation::TRUSTED)
    } else {
        varlit::ReadLimits::MISSING
    }
}
pub fn vl_spec(spec: varlit::FormatSpec) -> varlit::FormatSpec {
    spec.with_resource_limits(vl_limits())
}
/// `spec` as a writer uses it: syncing under the run's `FB_DEVICE_FLUSH`.
pub fn vl_write(spec: varlit::FormatSpec) -> varlit::FormatSpec {
    spec.with_device_flush(crate::platform::device_flush())
}
pub fn vl_stream(mut o: varlit::StreamOptions) -> varlit::StreamOptions {
    o.limits = o.limits.overlay(vl_limits());
    o
}

/// A keyed read into a fresh caller-owned value; `what` names a missing key.
pub fn got<T: varlit::VarlitEmpty>(
    read: impl FnOnce(&mut T) -> varlit::Result<bool>,
    what: &'static str,
) -> Result<T> {
    let mut out = T::empty();
    if read(&mut out)? {
        Ok(out)
    } else {
        Err(what.into())
    }
}

/// The storage configuration an engine adapter was asked to use (one of the
/// names its scenario module lists as candidates). Empty = the first.
/// `spec` with `FB_CHECKPOINT_BYTES` as its bound on automatic checkpoints
/// (Varlit's matrix and keyed storage).
pub fn bounded(spec: varlit::FormatSpec) -> varlit::FormatSpec {
    match std::env::var("FB_CHECKPOINT_BYTES") {
        Ok(bytes) => spec.with_checkpoint_bytes(bytes.parse().expect("FB_CHECKPOINT_BYTES")),
        Err(_) => spec,
    }
}
pub fn cand() -> String {
    std::env::var("FB_CAND").unwrap_or_default()
}

/// Disk-health probe: 1000 x (4 KiB pwrite + fdatasync) on a fresh file.
/// Returns seconds. Independent of every scenario's configuration.
pub fn probe(dir: &Path) -> Result<f64> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    std::fs::create_dir_all(dir)?;
    let p = dir.join("probe.bin");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&p)?;
    let buf = [0x5au8; 4096];
    let t = Timer::start();
    for i in 0..1000u64 {
        #[cfg(unix)]
        f.write_all_at(&buf, i * 4096)?;
        #[cfg(windows)]
        f.seek_write(&buf, i * 4096)?;
        f.sync_data()?;
    }
    let s = t.secs();
    drop(f);
    std::fs::remove_file(&p)?;
    Ok(s)
}

/// Logical data size every scenario is scaled to, in GB (10^9 bytes), from
/// `FB_DATA_GB`; unset keeps each scenario's own default size. `FB_SMALL`
/// still selects the small smoke shapes and takes precedence.
pub fn data_gb() -> Option<f64> {
    if std::env::var_os("FB_SMALL").is_some() {
        return None;
    }
    std::env::var("FB_DATA_GB")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
}

/// Read and write calls, major faults and device bytes read, per operation,
/// since `from` (an [`crate::platform::io_calls`] reading):
/// `{what}_reads`, `{what}_writes`, `{what}_majflt`, `{what}_disk_bytes`.
pub fn io_per(m: &mut Metrics, what: &str, from: [u64; 4], ops: u64) {
    let now = crate::platform::io_calls();
    for (i, name) in ["reads", "writes", "majflt", "disk_bytes"]
        .iter()
        .enumerate()
    {
        let per = now[i].saturating_sub(from[i]) as f64 / ops.max(1) as f64;
        m.set(&format!("{what}_{name}"), per);
    }
}

/// One timed phase of a scenario (load, write, query): its I/O calls per
/// operation and its resident memory. Starting one resets the phase peak
/// resident set (Linux; see [`crate::platform::reset_phase_peak`]).
pub struct Phase {
    io: [u64; 4],
    t: Timer,
}
impl Phase {
    pub fn start() -> Self {
        crate::platform::reset_phase_peak();
        Self {
            io: crate::platform::io_calls(),
            t: Timer::start(),
        }
    }
    /// Records `{name}_reads`, ... per operation (see [`io_per`]),
    /// `{name}_ops`, `{name}_op_us` and, on Linux, `{name}_vmrss_mb` and
    /// `{name}_vmhwm_mb`; returns the phase's seconds.
    pub fn end(self, m: &mut Metrics, name: &str, ops: u64) -> f64 {
        let secs = self.t.secs();
        self.end_timed(m, name, ops, secs)
    }
    /// Seconds since the phase started.
    pub fn t_secs(&self) -> f64 {
        self.t.secs()
    }
    /// As [`Self::end`], with the phase's work timed by the caller (`secs`,
    /// returned): for a phase that also does untimed work.
    pub fn end_timed(self, m: &mut Metrics, name: &str, ops: u64, secs: f64) -> f64 {
        io_per(m, name, self.io, ops);
        m.set(&format!("{name}_ops"), ops);
        m.set(&format!("{name}_op_us"), secs * 1e6 / ops.max(1) as f64);
        if let Some((rss, hwm)) = crate::platform::rss_mb() {
            m.set(&format!("{name}_vmrss_mb"), rss);
            m.set(&format!("{name}_vmhwm_mb"), hwm);
        }
        secs
    }
}

/// Accumulates a follower's reads, their time and I/O calls, over whole
/// observations (one `begin` .. `end` each; an observation abandoned
/// without `end` is not counted).
#[derive(Default)]
pub struct ReadMeter {
    from: Option<([u64; 4], std::time::Instant)>,
    reads: u64,
    secs: f64,
    io: [u64; 4],
}
impl ReadMeter {
    pub fn begin(&mut self) {
        self.from = Some((crate::platform::io_calls(), std::time::Instant::now()));
    }
    /// Ends the observation `begin` started, which made `reads` reads.
    pub fn end(&mut self, reads: u64) {
        let Some((io, t)) = self.from.take() else {
            return;
        };
        self.secs += t.elapsed().as_secs_f64();
        let now = crate::platform::io_calls();
        for (sum, (now, was)) in self.io.iter_mut().zip(now.iter().zip(io)) {
            *sum += now.saturating_sub(was);
        }
        self.reads += reads;
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({"reads": self.reads, "read_s": self.secs, "read_io": self.io})
    }
}

/// Sets the followers' per-read time and I/O calls from the `read_meter`
/// ([`ReadMeter::json`]) of their reports: `follower_read_us`,
/// `follower_read_reads`, `follower_read_writes`, `follower_read_majflt`
/// and `follower_read_disk_bytes`, each per read over every follower.
pub fn follower_reads(m: &mut Metrics, reports: &[serde_json::Value]) {
    let (mut reads, mut secs, mut io) = (0u64, 0f64, [0u64; 4]);
    for v in reports {
        let Some(r) = v.get("read_meter") else {
            continue;
        };
        reads += r["reads"].as_u64().unwrap_or(0);
        secs += r["read_s"].as_f64().unwrap_or(0.0);
        let parts = r["read_io"].as_array().into_iter().flatten();
        for (sum, x) in io.iter_mut().zip(parts) {
            *sum += x.as_u64().unwrap_or(0);
        }
    }
    let per = |x: f64| x / reads.max(1) as f64;
    m.set("follower_reads", reads);
    m.set("follower_read_us", per(secs * 1e6));
    for (name, n) in ["reads", "writes", "majflt", "disk_bytes"].iter().zip(io) {
        m.set(&format!("follower_read_{name}"), per(n as f64));
    }
}

/// Varlit storage counters of a handle as JSON: its keyed storage
/// statistics (when it has keyed storage) and its engines' work counters.
pub fn vl_stats(
    keyed: Option<varlit::Result<varlit::KeyedStorageStats>>,
    storage: varlit::Result<varlit::StorageStats>,
) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    if let Some(Ok(k)) = keyed {
        for (name, v) in [
            ("generation", k.generation),
            ("keys", k.keys),
            ("live_bytes", k.live_bytes),
            ("heap_bytes", k.heap_bytes),
            ("free_region_bytes", k.free_region_bytes),
            ("leaf_pages", k.leaf_pages),
            ("index_pages", k.index_pages),
            ("height", k.height),
            ("lookups", k.lookups),
            ("page_hits", k.page_hits),
            ("page_loads", k.page_loads),
        ] {
            out.insert(name.into(), v.into());
        }
    }
    if let Ok(s) = storage {
        for (name, v) in [
            ("barriers", s.barriers),
            ("checkpoints", s.checkpoints),
            ("frames", s.frames),
            ("in_place_writes", s.in_place_writes),
            ("segments", s.segments),
            ("keyed_splits", s.keyed_splits),
            ("keyed_shifts", s.keyed_shifts),
            ("keyed_merges", s.keyed_merges),
            ("keyed_rounds", s.keyed_rounds),
            ("keyed_checkpoints", s.keyed_checkpoints),
            ("tile_reads", s.tile_reads),
        ] {
            out.insert(name.into(), v.into());
        }
    }
    serde_json::Value::Object(out)
}

/// Records engine counters `stats` (see [`vl_stats`]) under `{at}_stats`
/// and, flat, the keyed tree height and the pages visited (and read from
/// the file) per lookup when the counters have them.
pub fn set_stats(m: &mut Metrics, at: &str, stats: Option<serde_json::Value>) {
    let Some(stats) = stats else {
        return;
    };
    let get = |k: &str| stats.get(k).and_then(|v| v.as_u64());
    if let Some(h) = get("height") {
        m.set(&format!("{at}_height"), h);
    }
    let lookups = get("lookups").unwrap_or(0);
    if lookups > 0 {
        let (hits, loads) = (
            get("page_hits").unwrap_or(0),
            get("page_loads").unwrap_or(0),
        );
        m.set(
            &format!("{at}_pages_per_lookup"),
            (hits + loads) as f64 / lookups as f64,
        );
        m.set(
            &format!("{at}_page_loads_per_lookup"),
            loads as f64 / lookups as f64,
        );
    }
    m.set(&format!("{at}_stats"), stats);
}

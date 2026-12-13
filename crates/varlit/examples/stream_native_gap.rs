//! Measures the stream handles against the native handles on one append-only
//! log format both accept. Written for `docs/design/stream-into-native.md`.
//!
//! ```text
//! stream_native_gap open   <stream|native|marked|linked> <dir> <target_bytes> <payload_bytes>
//! stream_native_gap append <stream|native|marked|linked> <single|batch> <dir> <total_bytes> <payload_bytes> <sync_every_records> [native_batch_buffer_bytes]
//! ```
//!
//! `open` builds one file with the named handle's writer, then measures, on
//! that file: reader and writer open (page cache evicted, then warm), the
//! live heap and resident set a handle holds, a full sequential read, and a
//! reader following the writer. `append` writes one fresh file and reports
//! the throughput; a native batch stages in a caller-owned buffer of
//! `native_batch_buffer_bytes` (4 MiB when not given). Each prints one JSON object on a line. Linux only for the
//! I/O and memory counters; they read zero elsewhere.
//!
//! `marked` is the native handle on the same log declared with
//! `transaction_marker(on_flush, single_barrier)` and `crc32_with_header`, the
//! replacement the stream handles' deprecation notes name; its `sync` is
//! `commit_durable`. `linked` is the same with
//! `transaction_marker(on_flush, linked)` and plain `crc32`.
//!
//! Both handles get the same format, the same checksum setting, the same
//! records and the same `sync` cadence. The native handle is used through its
//! default `create_writer` / `open_writer` / `open_reader`.

#![allow(deprecated)] // exercises the deprecated stream handles

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;
use varlit::{BatchOptions, StreamOptions, VarlitEmpty, varlit_format};

varlit_format! {
    pub format GapLog {
        magic: b"GAPLOG01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        blocks {
            variable Rec(id = 1) {
                n: u64,
                payload: Vec<u8>,
            }
        }
    }
}

/// The same log under the commit policy the stream handles' notes point to:
/// a commit marker per durable commit, one barrier, checksummed headers.
mod marked {
    varlit::varlit_format! {
        pub format GapLog {
            magic: b"GAPLOGM1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(on_flush, single_barrier);
            blocks {
                variable Rec(id = 1) {
                    n: u64,
                    payload: Vec<u8>,
                }
            }
        }
    }

    impl Rec {
        pub fn like(record: &super::Rec) -> Self {
            Self {
                n: record.n,
                payload: record.payload.clone(),
            }
        }
    }
}

/// The same log with linked commits: a marker per durable commit carrying
/// the CRC of the bytes it commits, no record footer, one barrier.
mod linked {
    varlit::varlit_format! {
        pub format GapLog {
            magic: b"GAPLOGL1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32;
            commit: transaction_marker(on_flush, linked);
            blocks {
                variable Rec(id = 1) {
                    n: u64,
                    payload: Vec<u8>,
                }
            }
        }
    }

    impl Rec {
        pub fn like(record: &super::Rec) -> Self {
            Self {
                n: record.n,
                payload: record.payload.clone(),
            }
        }
    }
}

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(live, Relaxed);
        CALLS.fetch_add(1, Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            let live = LIVE.fetch_add(new_size - layout.size(), Relaxed) + new_size - layout.size();
            PEAK.fetch_max(live, Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Relaxed);
        }
        CALLS.fetch_add(1, Relaxed);
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

type AnyResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// `(rchar, syscr, read_bytes, syscw)` of this process: bytes asked for
/// through read calls, read calls, bytes fetched from the device, and write
/// calls.
fn io_counters() -> (u64, u64, u64, u64) {
    let text = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    (
        field("rchar:"),
        field("syscr:"),
        field("read_bytes:"),
        field("syscw:"),
    )
}

fn status_kib(name: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix(name))
        .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn reset_peaks() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    PEAK.store(LIVE.load(Relaxed), Relaxed);
}

#[cfg(target_os = "linux")]
fn evict(path: &Path) {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn posix_fadvise(fd: i32, offset: i64, len: i64, advice: i32) -> i32;
    }
    const POSIX_FADV_DONTNEED: i32 = 4;
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.sync_all();
        unsafe { posix_fadvise(file.as_raw_fd(), 0, 0, POSIX_FADV_DONTNEED) };
    }
}

#[cfg(not(target_os = "linux"))]
fn evict(_path: &Path) {}

/// One measured call: seconds, read bytes asked for, read calls, device
/// bytes read, write calls, live heap gained and still held when it returns,
/// peak heap above the start, allocator calls.
struct Sample {
    seconds: f64,
    rchar: u64,
    syscr: u64,
    device: u64,
    syscw: u64,
    heap_held: i64,
    heap_peak: u64,
    allocs: u64,
}

fn measure<T>(work: impl FnOnce() -> AnyResult<T>) -> AnyResult<(Sample, T)> {
    // What the probe itself reads is taken off: two reads in a row differ by
    // one probe.
    let first = io_counters();
    let second = io_counters();
    let probe = (second.0 - first.0, second.1 - first.1);
    let before = io_counters();
    // The heap counters are read inside the probes, so the probes' own
    // allocations are not counted.
    let live = LIVE.load(Relaxed);
    PEAK.store(live, Relaxed);
    let calls = CALLS.load(Relaxed);
    let start = Instant::now();
    let value = work()?;
    let seconds = start.elapsed().as_secs_f64();
    let heap_held = LIVE.load(Relaxed) as i64 - live as i64;
    let heap_peak = PEAK.load(Relaxed).saturating_sub(live) as u64;
    let allocs = (CALLS.load(Relaxed) - calls) as u64;
    let after = io_counters();
    Ok((
        Sample {
            seconds,
            rchar: (after.0 - before.0).saturating_sub(probe.0),
            syscr: (after.1 - before.1).saturating_sub(probe.1),
            device: after.2 - before.2,
            syscw: after.3 - before.3,
            heap_held,
            heap_peak,
            allocs,
        },
        value,
    ))
}

fn median(values: &mut [f64]) -> (f64, f64, f64) {
    values.sort_by(f64::total_cmp);
    (
        values[values.len() / 2],
        values[0],
        values[values.len() - 1],
    )
}

/// `"name": {"s": [median, min, max], "rchar": .., ...}` over `samples`.
fn summary(name: &str, samples: &[Sample]) -> String {
    let stat = |pick: &dyn Fn(&Sample) -> f64| {
        let mut values: Vec<f64> = samples.iter().map(pick).collect();
        let (mid, low, high) = median(&mut values);
        format!("[{mid:.6}, {low:.6}, {high:.6}]")
    };
    format!(
        "\"{name}\": {{\"runs\": {}, \"s\": {}, \"rchar\": {}, \"syscr\": {}, \"device\": {}, \"syscw\": {}, \
         \"heap_held\": {}, \"heap_peak\": {}, \"allocs\": {}}}",
        samples.len(),
        stat(&|sample| sample.seconds),
        stat(&|sample| sample.rchar as f64),
        stat(&|sample| sample.syscr as f64),
        stat(&|sample| sample.device as f64),
        stat(&|sample| sample.syscw as f64),
        stat(&|sample| sample.heap_held as f64),
        stat(&|sample| sample.heap_peak as f64),
        stat(&|sample| sample.allocs as f64),
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Handle {
    Stream,
    Native,
    Marked,
    Linked,
}

impl Handle {
    fn parse(text: &str) -> AnyResult<Self> {
        match text {
            "stream" => Ok(Self::Stream),
            "native" => Ok(Self::Native),
            "marked" => Ok(Self::Marked),
            "linked" => Ok(Self::Linked),
            _ => Err("handle: stream, native, marked or linked".into()),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Native => "native",
            Self::Marked => "marked",
            Self::Linked => "linked",
        }
    }
}

// Boxing a variant would add an allocation to the handle being measured.
#[allow(clippy::large_enum_variant)]
enum Writer {
    Stream(GapLogStreamWriter),
    Native(GapLogWriter),
    /// The record is converted once, when the writer is made.
    Marked(marked::GapLogWriter, marked::Rec),
    Linked(linked::GapLogWriter, linked::Rec),
}

impl Writer {
    fn create(handle: Handle, path: &Path, record: &Rec) -> AnyResult<Self> {
        Ok(match handle {
            Handle::Stream => Self::Stream(GapLog::create_stream_writer(
                path,
                StreamOptions::default(),
            )?),
            Handle::Native => Self::Native(GapLog::create_writer(path)?),
            Handle::Marked => Self::Marked(
                marked::GapLog::create_writer(path)?,
                marked::Rec::like(record),
            ),
            Handle::Linked => Self::Linked(
                linked::GapLog::create_writer(path)?,
                linked::Rec::like(record),
            ),
        })
    }
    fn open(handle: Handle, path: &Path, record: &Rec) -> AnyResult<Self> {
        Ok(match handle {
            Handle::Stream => {
                Self::Stream(GapLog::open_stream_writer(path, StreamOptions::default())?)
            }
            Handle::Native => Self::Native(GapLog::open_writer(path)?),
            Handle::Marked => Self::Marked(
                marked::GapLog::open_writer(path)?,
                marked::Rec::like(record),
            ),
            Handle::Linked => Self::Linked(
                linked::GapLog::open_writer(path)?,
                linked::Rec::like(record),
            ),
        })
    }
    fn push(&mut self, record: &Rec) -> AnyResult<()> {
        match self {
            Self::Stream(writer) => drop(writer.push_rec(record)?),
            Self::Native(writer) => drop(writer.push_rec(record)?),
            Self::Marked(writer, record) => drop(writer.push_rec(record)?),
            Self::Linked(writer, record) => drop(writer.push_rec(record)?),
        }
        Ok(())
    }
    /// `count` copies of `record` in one batch push. The stream writer stages
    /// in its own buffer; the native writer stages in `buffer`, which the
    /// caller owns.
    fn push_many(&mut self, record: &Rec, count: usize, buffer: &mut [u8]) -> AnyResult<()> {
        match self {
            Self::Stream(writer) => {
                writer
                    .push_recs(std::iter::repeat_n(record, count), BatchOptions::default())
                    .map_err(|error| error.source)?;
            }
            Self::Native(writer) => {
                writer
                    .push_recs_in(std::iter::repeat_n(record, count), buffer)
                    .map_err(|error| error.source)?;
            }
            Self::Marked(writer, record) => {
                writer
                    .push_recs_in(std::iter::repeat_n(&*record, count), buffer)
                    .map_err(|error| error.source)?;
            }
            Self::Linked(writer, record) => {
                writer
                    .push_recs_in(std::iter::repeat_n(&*record, count), buffer)
                    .map_err(|error| error.source)?;
            }
        }
        Ok(())
    }
    fn sync(&mut self) -> AnyResult<()> {
        match self {
            Self::Stream(writer) => writer.sync()?,
            Self::Native(writer) => {
                writer.sync()?;
            }
            // The replacement for a stream `sync`: one durable commit.
            Self::Marked(writer, _) => drop(writer.commit_durable()?),
            Self::Linked(writer, _) => drop(writer.commit_durable()?),
        }
        Ok(())
    }
}

#[allow(clippy::large_enum_variant)]
enum Reader {
    Stream(GapLogStreamReader),
    Native(GapLogReader),
    Marked(marked::GapLogReader),
    Linked(linked::GapLogReader),
}

impl Reader {
    fn open(handle: Handle, path: &Path) -> AnyResult<Self> {
        Ok(match handle {
            Handle::Stream => {
                Self::Stream(GapLog::open_stream_reader(path, StreamOptions::default())?)
            }
            Handle::Native => Self::Native(GapLog::open_reader(path)?),
            Handle::Marked => Self::Marked(marked::GapLog::open_reader(path)?),
            Handle::Linked => Self::Linked(linked::GapLog::open_reader(path)?),
        })
    }
    fn follow(&mut self) -> AnyResult<u64> {
        Ok(match self {
            Self::Stream(reader) => reader.follow()?,
            Self::Native(reader) => reader.follow()?,
            Self::Marked(reader) => reader.follow()?,
            Self::Linked(reader) => reader.follow()?,
        })
    }
    /// Decodes every `Rec` in file order and returns how many there were.
    fn read_all(&self) -> AnyResult<u64> {
        let mut records = 0u64;
        match self {
            Self::Stream(reader) => {
                let mut cursor = reader.recs_cursor()?;
                let mut record = Rec::empty();
                while cursor.next_into(&mut record)? {
                    records += 1;
                }
            }
            Self::Native(reader) => {
                let mut payload = Vec::new();
                let mut page: Vec<Rec> = (0..256).map(|_| Rec::empty()).collect();
                let mut at = reader.recs_page(&mut payload, &mut page)?;
                loop {
                    records += at.filled as u64;
                    let Some(next) = at.next else { break };
                    at = reader.recs_page_from(next, &mut payload, &mut page)?;
                }
            }
            Self::Marked(reader) => {
                let mut payload = Vec::new();
                let mut page: Vec<marked::Rec> = (0..256).map(|_| marked::Rec::empty()).collect();
                let mut at = reader.recs_page(&mut payload, &mut page)?;
                loop {
                    records += at.filled as u64;
                    let Some(next) = at.next else { break };
                    at = reader.recs_page_from(next, &mut payload, &mut page)?;
                }
            }
            Self::Linked(reader) => {
                let mut payload = Vec::new();
                let mut page: Vec<linked::Rec> = (0..256).map(|_| linked::Rec::empty()).collect();
                let mut at = reader.recs_page(&mut payload, &mut page)?;
                loop {
                    records += at.filled as u64;
                    let Some(next) = at.next else { break };
                    at = reader.recs_page_from(next, &mut payload, &mut page)?;
                }
            }
        }
        Ok(records)
    }
}

/// Records between syncs while a file is built: about 16 MiB of payload.
fn build_sync_every(payload: usize) -> usize {
    (16 * 1024 * 1024 / payload.max(1)).max(1)
}

fn build(handle: Handle, path: &Path, target: u64, record: &Rec) -> AnyResult<u64> {
    let every = build_sync_every(record.payload.len());
    let mut writer = Writer::create(handle, path, record)?;
    let mut buffer = vec![0u8; 4 << 20];
    let mut records = 0u64;
    while std::fs::metadata(path)?.len() < target {
        writer.push_many(record, every, &mut buffer)?;
        writer.sync()?;
        records += every as u64;
    }
    // End the file a fixed distance past its newest anchor, so the part an
    // open frames is the same at every size: half the 4 MiB spacing.
    const SPACING: u64 = 4 * 1024 * 1024;
    let step = (32 * 1024 / record.payload.len().max(1)).max(1);
    loop {
        let past = std::fs::metadata(path)?.len() % SPACING;
        if (SPACING / 2..SPACING / 2 + 256 * 1024).contains(&past) {
            break;
        }
        writer.push_many(record, step, &mut buffer)?;
        records += step as u64;
    }
    writer.sync()?;
    Ok(records)
}

fn open_command(args: &[String]) -> AnyResult<()> {
    let handle = Handle::parse(args.first().ok_or("handle")?)?;
    let dir = PathBuf::from(args.get(1).ok_or("dir")?);
    let target: u64 = args.get(2).ok_or("target bytes")?.parse()?;
    let payload: usize = args.get(3).ok_or("payload bytes")?.parse()?;
    let path = dir.join(format!("gap-{}-{target}-{payload}.varlit", handle.name()));
    let _ = std::fs::remove_file(&path);
    let record = Rec {
        n: 7,
        payload: vec![0xA5; payload],
    };
    let build_start = Instant::now();
    let records = build(handle, &path, target, &record)?;
    let build_seconds = build_start.elapsed().as_secs_f64();
    let file_bytes = std::fs::metadata(&path)?.len();
    let mut out = vec![
        format!("\"command\": \"open\", \"handle\": \"{}\"", handle.name()),
        format!("\"target_bytes\": {target}, \"payload\": {payload}"),
        format!("\"file_bytes\": {file_bytes}, \"records\": {records}"),
        format!(
            "\"bytes_per_record\": {:.2}, \"build_s\": {build_seconds:.3}",
            file_bytes as f64 / records as f64
        ),
    ];

    const COLD: usize = 5;
    const WARM: usize = 11;
    // A stream file is also what the native reader has to open if the stream
    // handles go: measured first, before any native writer touches the file.
    let mut readers = vec![(handle, format!("{}_reader", handle.name()))];
    if handle == Handle::Stream {
        readers.push((Handle::Native, "native_reader_on_stream_file".to_string()));
    }
    for (kind, label) in &readers {
        // The cross case walks the whole file, so it gets fewer runs.
        let (cold_runs, warm_runs) = if *kind == handle {
            (COLD, WARM)
        } else {
            (3, 3)
        };
        for (cold, runs) in [(true, cold_runs), (false, warm_runs)] {
            let mut samples = Vec::new();
            for _ in 0..runs {
                if cold {
                    evict(&path);
                }
                let (sample, reader) = measure(|| Reader::open(*kind, &path))?;
                drop(reader);
                samples.push(sample);
            }
            let temperature = if cold { "cold" } else { "warm" };
            out.push(summary(&format!("{label}_open_{temperature}"), &samples));
        }
    }
    // A full sequential read through each reader, warm.
    for (kind, label) in &readers {
        let reader = Reader::open(*kind, &path)?;
        let (sample, seen) = measure(|| reader.read_all())?;
        out.push(format!("\"{label}_read_all_records\": {seen}"));
        out.push(summary(&format!("{label}_read_all"), &[sample]));
    }
    for (cold, runs) in [(true, COLD), (false, WARM)] {
        let mut samples = Vec::new();
        for _ in 0..runs {
            if cold {
                evict(&path);
            }
            let (sample, writer) = measure(|| Writer::open(handle, &path, &record))?;
            drop(writer);
            samples.push(sample);
        }
        let temperature = if cold { "cold" } else { "warm" };
        out.push(summary(
            &format!("{}_writer_open_{temperature}", handle.name()),
            &samples,
        ));
    }

    // Memory a handle holds on this file: live heap, and resident set growth
    // over the open and over an append run through the open writer.
    reset_peaks();
    let rss_before = status_kib("VmRSS:");
    let live_before = LIVE.load(Relaxed);
    let mut reader = Reader::open(handle, &path)?;
    let reader_heap = LIVE.load(Relaxed) as i64 - live_before as i64;
    let live_before = LIVE.load(Relaxed);
    let mut writer = Writer::open(handle, &path, &record)?;
    let writer_heap = LIVE.load(Relaxed) as i64 - live_before as i64;
    let rss_open = status_kib("VmRSS:");
    out.push(format!(
        "\"reader_heap_held\": {reader_heap}, \"writer_heap_held\": {writer_heap}, \
         \"rss_before_kib\": {rss_before}, \"rss_after_opens_kib\": {rss_open}, \
         \"hwm_after_opens_kib\": {}",
        status_kib("VmHWM:")
    ));

    // Follow: the writer appends a small batch and syncs; the reader follows.
    const ROUNDS: usize = 200;
    const BATCH: usize = 100;
    // Reserved before the heap is read, so the samples are not counted.
    let mut follows = Vec::with_capacity(ROUNDS);
    let mut publishes = Vec::with_capacity(ROUNDS);
    let mut idle = Vec::with_capacity(ROUNDS);
    let live_before = LIVE.load(Relaxed);
    reset_peaks();
    for _ in 0..ROUNDS {
        let (publish, ()) = measure(|| {
            for _ in 0..BATCH {
                writer.push(&record)?;
            }
            writer.sync()
        })?;
        publishes.push(publish);
        let (sample, gained) = measure(|| reader.follow())?;
        if gained == 0 {
            return Err("follow adopted nothing after a sync".into());
        }
        follows.push(sample);
    }
    out.push(summary("publish_100_records_and_sync", &publishes));
    out.push(summary("follow_after_publish", &follows));
    for _ in 0..ROUNDS {
        let (sample, gained) = measure(|| reader.follow())?;
        if gained != 0 {
            return Err("idle follow adopted records".into());
        }
        idle.push(sample);
    }
    out.push(summary("follow_idle", &idle));
    out.push(format!(
        "\"heap_growth_over_follow_rounds\": {}, \"heap_peak_over_follow_rounds\": {}, \
         \"hwm_after_follow_kib\": {}",
        LIVE.load(Relaxed) as i64 - live_before as i64,
        PEAK.load(Relaxed).saturating_sub(live_before),
        status_kib("VmHWM:")
    ));
    drop(reader);
    drop(writer);
    // What mixing the families costs today, last because it changes the
    // file: a native writer takes a stream file over, then a stream reader
    // opens what it left.
    if handle == Handle::Stream {
        let (sample, writer) = measure(|| Writer::open(Handle::Native, &path, &record))?;
        drop(writer);
        out.push(summary("native_writer_on_stream_file_open", &[sample]));
        let (sample, reader) = measure(|| Reader::open(Handle::Stream, &path))?;
        drop(reader);
        out.push(summary("stream_reader_after_native_writer_open", &[sample]));
    }
    std::fs::remove_file(&path)?;
    let _ = std::fs::remove_file(path.with_extension("varlit.lock"));
    println!("{{{}}}", out.join(", "));
    Ok(())
}

fn append_command(args: &[String]) -> AnyResult<()> {
    let handle = Handle::parse(args.first().ok_or("handle")?)?;
    let batch = match args.get(1).ok_or("mode")?.as_str() {
        "single" => false,
        "batch" => true,
        _ => return Err("mode: single or batch".into()),
    };
    let dir = PathBuf::from(args.get(2).ok_or("dir")?);
    let total: u64 = args.get(3).ok_or("total bytes")?.parse()?;
    let payload: usize = args.get(4).ok_or("payload bytes")?.parse()?;
    let sync_every: usize = args
        .get(5)
        .ok_or("sync every records; 0 = at the end")?
        .parse()?;
    let batch_buffer: usize = match args.get(6) {
        Some(text) => text.parse()?,
        None => 4 << 20,
    };
    let path = dir.join(format!("gap-append-{}.varlit", handle.name()));
    let _ = std::fs::remove_file(&path);
    let record = Rec {
        n: 7,
        payload: vec![0xA5; payload],
    };
    // 80 bytes of header, footer and field framing go with each payload.
    let records = (total / (payload as u64 + 80)) as usize;
    let step = if sync_every == 0 { records } else { sync_every };
    let mut writer = Writer::create(handle, &path, &record)?;
    // The native batch push stages in a buffer its caller owns. It is
    // allocated before the counters are read, as the stream writer's is.
    let mut buffer = vec![
        0u8;
        if batch && handle != Handle::Stream {
            batch_buffer
        } else {
            0
        }
    ];
    reset_peaks();
    let live = LIVE.load(Relaxed);
    let calls = CALLS.load(Relaxed);
    let rss = status_kib("VmRSS:");
    let start = Instant::now();
    let mut written = 0usize;
    let mut syncs = 0u64;
    while written < records {
        let now = step.min(records - written);
        if batch {
            writer.push_many(&record, now, &mut buffer)?;
        } else {
            for _ in 0..now {
                writer.push(&record)?;
            }
        }
        writer.sync()?;
        syncs += 1;
        written += now;
    }
    let seconds = start.elapsed().as_secs_f64();
    let file_bytes = std::fs::metadata(&path)?.len();
    println!(
        "{{\"command\": \"append\", \"handle\": \"{}\", \"mode\": \"{}\", \"payload\": {payload}, \
         \"sync_every\": {sync_every}, \"records\": {records}, \"syncs\": {syncs}, \
         \"file_bytes\": {file_bytes}, \"s\": {seconds:.4}, \"records_per_s\": {:.0}, \
         \"mib_per_s\": {:.1}, \"heap_growth\": {}, \"heap_peak\": {}, \"allocs\": {}, \
         \"rss_growth_kib\": {}, \"hwm_kib\": {}}}",
        handle.name(),
        if batch { "batch" } else { "single" },
        records as f64 / seconds,
        file_bytes as f64 / seconds / 1048576.0,
        LIVE.load(Relaxed) as i64 - live as i64,
        PEAK.load(Relaxed).saturating_sub(live),
        CALLS.load(Relaxed) - calls,
        status_kib("VmRSS:") as i64 - rss as i64,
        status_kib("VmHWM:"),
    );
    drop(writer);
    std::fs::remove_file(&path)?;
    let _ = std::fs::remove_file(path.with_extension("varlit.lock"));
    Ok(())
}

fn main() -> AnyResult<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("open") => open_command(&args[1..]),
        Some("append") => append_command(&args[1..]),
        _ => Err("usage: stream_native_gap open|append ... (see the file header)".into()),
    }
}

//! The append log against a model, under every commit policy: pushes,
//! commits, flushes, syncs, reopens and readers in any order, with calls that
//! fail, processes that die and power that is cut in between.
//!
//! The model holds a history to what `docs/durability-model.md` promises:
//!
//! - what a completed `sync` or `commit_durable` covered is there after a
//!   power loss, and what a commit made visible is there after a crash of
//!   the process;
//! - a handle shows records that were pushed, whole, in order, and none
//!   after a missing one; under a transaction policy none after the last
//!   commit;
//! - a call that failed can be repeated, and an answer of `Ok` means the
//!   same after a failure as before one;
//! - an open that refuses a file leaves it as it was.
//!
//! This file is part of the target's own binary, and of the library for its
//! tests alone: see `faulty_storage.rs`.

use std::path::Path;

use varlit::{
    AnchorPolicy, CommitPolicy, FormatSpec, HashChain, IntegrityPolicy, LivenessPolicy, LogStorage,
    RecoveryPolicy, TransactionLimit, TransactionMarkerMode, VarlitBlock, VarlitEmpty, VarlitFile,
    VarlitWriter, varlit_format,
};
use varlit_fuzz::feature_damage::lend;

use crate::faulty_storage::{self as storage, Call, Loss};

varlit_format! {
    pub format FuzzAppendFormat {
        magic: b"FZAPPEND";
        version: 1;
        limits {
            file_len: 4_194_304;
            records: 4_096;
            index_bytes: 1_048_576;
            scan_bytes: 16_777_216;
            record_payload: 1_048_576;
            logical_payload: 1_048_576;
            materialized_bytes: 4_194_304;
            segments: 1_024;
            matrix_dimension: 16;
            matrix_cells: 256;
            matrix_bitmap: 65_536;
            matrix_crc: 65_536;
            matrix_metadata: 65_536;
            matrix_slot_region: 1_048_576;
            mmap: 4_194_304;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        blocks {
            fixed Count(id = 1) { value: u64, other: u64, }
            variable Text(id = 2) { value: u64, bytes: Vec<u8>, }
        }
    }
}

const MAX_OPERATIONS: usize = 80;
/// The operations of [`step`], for [`trace`].
const NAMES: [&str; 14] = [
    "count",
    "count",
    "count",
    "text",
    "text",
    "text",
    "batch",
    "metadata",
    "commit",
    "commit_durable",
    "flush",
    "sync",
    "check",
    "follow",
];
/// What a push of a long record holds: more than a chunk.
const LONG: usize = 66_000;

fn count(value: u64) -> Count {
    Count {
        value,
        other: !value,
    }
}

fn text(value: u64, len: usize) -> Text {
    Text {
        value,
        bytes: (0..len)
            .map(|at| (at as u64 * 7 + value * 13) as u8)
            .collect(),
    }
}

/// When a format's records become visible, and to whom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Visible {
    /// As they are written: no commit policy, or a footer per record.
    Written,
    /// By a publication of the log region, which `sync` makes.
    Region,
    /// By a commit marker, which `flush` writes too when `on_flush`, and
    /// `sync` when `linked` as well. A reader of a `linked` format waits for
    /// a durable one.
    Marker { on_flush: bool, linked: bool },
}

struct Format {
    spec: FormatSpec,
    visible: Visible,
    /// The writer commits on its own as it pushes.
    splits: bool,
    /// Recovery keeps an uncommitted tail, marked.
    keeps_tail: bool,
}

/// The format an input picks: a commit policy, and the options of `bits` it
/// can be declared with.
fn format(policy: u8, bits: u8) -> Format {
    use TransactionMarkerMode as Mode;
    let marker = |mode| CommitPolicy::TransactionMarker(mode);
    let (commit, region) = match policy % 9 {
        0 => (CommitPolicy::None, false),
        1 => (CommitPolicy::None, true),
        2 => (CommitPolicy::RecordFooter, false),
        3 => (marker(Mode::OnFlush), false),
        4 => (marker(Mode::Explicit), false),
        5 => (marker(Mode::OnFlushSingleBarrier), false),
        6 => (marker(Mode::ExplicitSingleBarrier), false),
        7 => (marker(Mode::OnFlushLinked), false),
        _ => (marker(Mode::ExplicitLinked), false),
    };
    let mut spec = FuzzAppendFormat::spec().with_log_storage(LogStorage::Linear);
    if commit.linked() {
        spec = spec.with_anchors(AnchorPolicy::every(12, true));
    }
    spec = spec.with_commit_policy(commit);
    if region {
        spec = spec
            .with_log_storage(LogStorage::Region)
            .with_ring_bytes(69_632);
        // One publication at a time instead of half the ring.
        if policy >= 128 {
            spec = spec.with_checkpoint_bytes(1);
        }
    }
    // An option the rest of the format refuses is left out.
    let take = |bit: u8, now: FormatSpec, with: FormatSpec| {
        let with = with.with_computed_schema_hash();
        if bits & (1 << bit) != 0 && with.validate().is_ok() {
            with
        } else {
            now
        }
    };
    let index = |now: FormatSpec| now.index_policy();
    let mut now = spec;
    now = take(
        0,
        now,
        now.with_index_policy(index(now).with_block_offset_chain(true)),
    );
    now = take(1, now, now.with_anchors(AnchorPolicy::every(12, true)));
    now = take(2, now, now.with_hash_chain(HashChain::custom(200)));
    now = take(
        3,
        now,
        now.with_transaction_limit(TransactionLimit::Bytes(4096)),
    );
    now = take(
        4,
        now,
        now.with_index_policy(index(now).with_segment_on_flush(true)),
    );
    now = take(
        5,
        now,
        now.with_index_policy(index(now).with_checkpoint_on_flush(true)),
    );
    let marking = now
        .with_liveness_policy(LivenessPolicy::FooterFlags)
        .with_recovery_policy(RecoveryPolicy::MarkTail);
    now = take(6, now, marking);
    now = take(
        7,
        now,
        now.with_index_policy(index(now).with_header_tails(true)),
    );
    if commit.linked() {
        now = take(6, now, now.with_integrity_policy(IntegrityPolicy::Crc32));
    }
    let spec = now.with_computed_schema_hash();
    spec.validate().expect("a valid format");
    Format {
        spec,
        visible: match commit {
            CommitPolicy::TransactionMarker(_) => Visible::Marker {
                on_flush: commit.marker_on_flush(),
                linked: commit.linked(),
            },
            _ if region => Visible::Region,
            _ => Visible::Written,
        },
        splits: spec.transaction_limit().bytes() == Some(4096),
        keeps_tail: spec.recovery_policy() == RecoveryPolicy::MarkTail,
    }
}

/// A record that was pushed. Its value is its number.
#[derive(Clone, Copy, Debug)]
struct Pushed {
    /// The bytes of a [`Text`]; `None` for a [`Count`].
    len: Option<usize>,
    /// Whether the push returned `Ok`: one that failed may have left its
    /// record or not.
    certain: bool,
}

/// What must be there and what may be. Each is the number of a record: every
/// certain one before it, or none from it on.
#[derive(Clone, Copy, Debug, Default)]
struct Marks {
    /// After a power loss.
    durable: usize,
    /// The same to a reader before a writer opened the file again: the end
    /// published last may be the one before.
    durable_shown: usize,
    /// After a crash of the process.
    kept: usize,
    /// To a reader.
    shown: usize,
    /// The most a commit may have covered.
    committed: usize,
    /// The most a reader may see.
    published: usize,
}

struct Model {
    format: Format,
    pushed: Vec<Option<Pushed>>,
    marks: Marks,
    /// Whether a barrier ever completed: without one a power loss may leave
    /// half a header.
    created: bool,
    /// A call of this handle failed, so later ones may.
    troubled: bool,
    /// A barrier failed since the last one that completed, so the order in
    /// which the file was written is not the order in which it is stored.
    disordered: bool,
    /// The file system dropped written pages: the file itself has holes past
    /// what is durable.
    holes: bool,
    /// A write failed inside the call that is being judged. A commit whose
    /// marker is stored succeeds even when the end it shows readers was not
    /// written: they stay at the end before it until the next one.
    unannounced: bool,
    /// The newest durable end that was written for readers.
    announced: usize,
    /// The newest of those that a barrier covered since.
    announced_stored: usize,
}

/// What a handle shows.
struct Shown {
    values: Vec<usize>,
}

impl Model {
    fn next(&self) -> usize {
        self.pushed.len()
    }

    fn marker(&self) -> bool {
        matches!(self.format.visible, Visible::Marker { .. })
    }

    /// Whether `sync` commits what was pushed. Under an explicit marker policy
    /// it stores the records and leaves them uncommitted.
    fn sync_commits(&self) -> bool {
        matches!(self.format.visible, Visible::Marker { on_flush: true, .. })
    }

    /// The records were committed, or a call that was to commit them failed.
    fn commit(&mut self, done: bool, durable: bool) {
        let end = self.next();
        self.marks.committed = end;
        let linked = matches!(self.format.visible, Visible::Marker { linked: true, .. });
        if !durable && !linked {
            self.marks.published = end;
        }
        if !done {
            return;
        }
        // Only a barrier looks for what the file system dropped.
        if !self.holes {
            self.marks.kept = end;
            if !linked && !durable && !self.unannounced {
                self.marks.shown = end;
            }
        }
        if durable {
            self.synced(end);
        }
    }

    /// A barrier completed over the records before `end`, and they were
    /// published.
    fn synced(&mut self, end: usize) {
        self.created = true;
        self.disordered = false;
        self.holes = false;
        if end > self.marks.durable {
            self.announced_stored = self.announced;
            self.marks.durable_shown = self.announced;
        }
        self.marks.durable = end;
        self.marks.kept = self.marks.kept.max(end);
        self.marks.published = self.marks.published.max(end);
        if !(self.unannounced && self.marker()) {
            self.marks.shown = self.marks.shown.max(end);
            self.announced = end;
        }
    }

    /// The file system dropped the pages it could not store, the end written
    /// for readers among them.
    fn lost_pages(&mut self) {
        self.holes = true;
        self.marks.kept = self.marks.durable;
        self.marks.shown = 0;
        self.announced = self.announced_stored;
    }

    /// Holds what a handle shows to the records that must be there and those
    /// that may be.
    fn hold(&self, shown: &Shown, least: usize, most: usize, who: &str) {
        let end = shown.values.last().map_or(0, |last| last + 1);
        assert!(
            shown.values.is_sorted_by(|a, b| a < b),
            "{who}: out of order: {:?}",
            shown.values
        );
        assert!(
            end <= most,
            "{who} shows record {} before a commit made it visible: {most}, {:?}",
            end - 1,
            self.marks
        );
        for (value, pushed) in self.pushed.iter().enumerate() {
            let there = shown.values.binary_search(&value).is_ok();
            match pushed {
                Some(pushed) if pushed.certain && value < end.max(least) => assert!(
                    there,
                    "{who} lost record {value} (required to {least}, shown to {end}): {:?}",
                    self.marks
                ),
                None => assert!(!there, "{who} shows record {value}, which was cut"),
                _ => {}
            }
        }
    }

    /// Takes over what a writer found after a reopen.
    fn recovered(&mut self, shown: &Shown) {
        for (value, pushed) in self.pushed.iter_mut().enumerate() {
            match pushed {
                Some(held) if shown.values.binary_search(&value).is_ok() => held.certain = true,
                _ => *pushed = None,
            }
        }
        let end = self.next();
        self.marks.kept = end;
        self.marks.committed = end;
        self.marks.published = end;
        self.marks.shown = end;
        self.announced = end;
        self.announced_stored = self.marks.durable_shown;
        self.troubled = false;
    }

    /// Reads every record a handle shows; each must be one that was pushed.
    fn show(&self, file: &VarlitFile) -> varlit::Result<Shown> {
        let (mut buffer, mut scratch) = (Vec::new(), Vec::new());
        let mut entries = Vec::new();
        let mut map = file.record_map(&mut buffer)?;
        while let Some(entry) = map.advance()? {
            entries.push(entry.clone());
            assert!(entries.len() <= 1 << 16, "the walk does not end");
        }
        drop(map);
        let (mut got_count, mut got_text) = (Count::empty(), Text::empty());
        let mut values = Vec::new();
        for entry in &entries {
            let (value, len) = match entry.block_id() {
                Count::ID => {
                    file.decode_block_into(entry, &mut scratch, &mut got_count)?;
                    assert_eq!(got_count, count(got_count.value), "a record never pushed");
                    (got_count.value, None)
                }
                Text::ID => {
                    file.decode_block_into(entry, &mut scratch, &mut got_text)?;
                    let len = got_text.bytes.len();
                    assert!(
                        got_text == text(got_text.value, len),
                        "a record never pushed: {}, {len} bytes",
                        got_text.value
                    );
                    (got_text.value, Some(len))
                }
                // The library's own record, or what a tear left of one that
                // was pushed.
                _ => {
                    file.read_payload_into(entry, &mut scratch)?;
                    continue;
                }
            };
            let value = value as usize;
            let pushed = self.pushed.get(value).copied().flatten();
            assert!(
                pushed.is_some_and(|pushed| pushed.len == len),
                "record {value} of {len:?} bytes was not pushed so: {pushed:?}"
            );
            values.push(value);
        }
        Ok(Shown { values })
    }
}

/// Prints the history of an input as it runs, when `APPEND_LOG_TRACE` is set:
/// for reading a crash. `APPEND_LOG_IMAGE` names a file that keeps what the
/// last crash of the history left.
fn trace(line: impl FnOnce() -> String) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("APPEND_LOG_TRACE").is_some()) {
        eprintln!("{}", line());
    }
}

/// The input, a byte at a time.
struct Input<'a>(&'a [u8]);

impl Input<'_> {
    fn byte(&mut self) -> u8 {
        let (first, rest) = self.0.split_first().unwrap_or((&0, &[]));
        self.0 = rest;
        *first
    }
}

fn open(spec: FormatSpec, path: &Path, route: u8) -> varlit::Result<VarlitFile> {
    let mut file = match route % 4 {
        0 => VarlitFile::open(spec, path)?,
        1 => VarlitFile::open_recover(spec, path)?,
        2 => VarlitFile::open_scan(spec, path)?,
        _ => VarlitWriter::open(spec, path)?.into_inner(),
    };
    lend(&mut file);
    Ok(file)
}

fn open_reader(spec: FormatSpec, path: &Path, route: u8) -> varlit::Result<VarlitFile> {
    let mut file = match route % 3 {
        0 => VarlitFile::open_readonly(spec, path)?,
        1 => VarlitFile::open_readonly_lazy_or_scan(spec, path)?,
        _ => VarlitFile::open_readonly_scan(spec, path)?,
    };
    lend(&mut file);
    Ok(file)
}

/// How a writer's use of the file ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Closed,
    Dropped,
    Killed,
    Power(Loss, u8),
}

/// Runs one history.
///
/// Two bytes choose the format, a third how a failed barrier behaves. Each
/// operation is a byte that chooses it and one that shapes it; an operation
/// that arms a fault applies it to the next one.
pub fn run(data: &[u8]) {
    let mut input = Input(data);
    let format = format(input.byte(), input.byte());
    let _watch = storage::watch(input.byte() & 1 != 0);
    let dir = tempfile::tempdir().expect("a scratch directory");
    let path = dir.path().join("log.varlit");
    let spec = format.spec;
    let mut file = VarlitFile::create(spec, &path).expect("create");
    lend(&mut file);
    trace(|| {
        format!(
            "{:?} {:?}",
            format.spec.commit_policy(),
            format.spec.index_policy()
        )
    });
    let mut model = Model {
        pushed: Vec::new(),
        marks: Marks::default(),
        // The creation of a region ends in a barrier; an append log is a header
        // no barrier covered.
        created: format.visible == Visible::Region,
        format,
        troubled: false,
        disordered: false,
        holes: false,
        unannounced: false,
        announced: 0,
        announced_stored: 0,
    };
    let mut file = Some(file);
    let mut follower: Option<(VarlitFile, usize)> = None;
    let mut armed: Option<(Call, u32, u32, bool)> = None;
    for _ in 0..MAX_OPERATIONS {
        if input.0.is_empty() {
            break;
        }
        let (op, shape) = (input.byte() % 20, input.byte());
        if op >= 18 {
            trace(|| format!("a fault, {op} {shape:#x}"));
            armed = Some((
                [Call::Write, Call::Sync, Call::Truncate, Call::Read][usize::from(shape % 4)],
                u32::from(shape >> 4),
                [1, 2, 1000, 1][usize::from(shape >> 2) % 4],
                op == 19,
            ));
            continue;
        }
        if let Some((call, after, run, short)) = armed.take()
            && op != 12
            && op != 13
        {
            storage::arm(call, after, run, short);
        }
        if op >= 14 {
            let end = match op {
                14 if shape & 4 == 0 => End::Closed,
                14 => End::Dropped,
                15 => End::Killed,
                16 => End::Power(Loss::Ordered, shape),
                _ => End::Power(Loss::Scattered, shape),
            };
            follower = None;
            let writer = file.take().expect("a writer");
            file = reopen(&mut model, writer, &path, end, shape);
            if file.is_none() {
                return;
            }
            continue;
        }
        let writer = file.as_mut().expect("a writer");
        step(&mut model, writer, op, shape);
        if op == 13 {
            follow(&mut model, &mut follower, &path, shape);
        }
    }
    drop(follower);
    let writer = file.take().expect("a writer");
    let _ = reopen(&mut model, writer, &path, End::Closed, 0);
}

/// One call on the writer.
fn step(model: &mut Model, file: &mut VarlitFile, op: u8, shape: u8) {
    let next = model.next();
    let on_flush = matches!(model.format.visible, Visible::Marker { on_flush: true, .. });
    let mut pushed = Vec::new();
    let result = match op {
        0..=2 => {
            pushed.push(None);
            file.push(&count(next as u64)).map(drop)
        }
        3..=5 => {
            let len = match shape {
                255 => LONG,
                shape => usize::from(shape) * usize::from(op - 2) * 5,
            };
            pushed.push(Some(len));
            file.push(&text(next as u64, len)).map(drop)
        }
        6 => {
            let records: Vec<Count> = (0..usize::from(shape % 12) + 1)
                .map(|at| count((next + at) as u64))
                .collect();
            pushed.resize(records.len(), None);
            let mut staging = [0; 160];
            file.push_batch::<Count, _>(&records, &mut staging)
                .map(drop)
                .map_err(varlit::Error::from)
        }
        7 => file
            .write_metadata("shape", &vec![shape; usize::from(shape)])
            .map(drop),
        8 if model.marker() => file.commit().map(drop),
        9 if model.marker() => file.commit_durable().map(drop),
        10 => file.flush().map(drop),
        8 | 9 | 11 => file.sync().map(drop),
        // A writer whose region lost pages is poisoned, and may read there what
        // a crash left before it: records of an earlier life of the file.
        12 if model.holes && model.format.visible == Visible::Region => Ok(()),
        12 => {
            match model.show(file) {
                Ok(shown) => {
                    let least = if model.holes {
                        model.marks.durable
                    } else {
                        next
                    };
                    model.hold(&shown, least, next, "the writer");
                }
                Err(error) => assert!(model.troubled, "the writer cannot read: {error}"),
            }
            Ok(())
        }
        _ => Ok(()),
    };
    let failed = storage::disarm() > 0;
    if let Err(error) = &result {
        assert!(
            failed || model.troubled,
            "operation {op} failed on its own: {error}"
        );
    }
    trace(|| format!("{next}: {} {shape} -> {result:?}", NAMES[usize::from(op)]));
    let done = result.is_ok();
    model.troubled |= failed || !done;
    model.unannounced = failed;
    for len in pushed {
        model.pushed.push(Some(Pushed { len, certain: done }));
    }
    let next = model.next();
    let durable = match op {
        9 => true,
        8 => !model.marker(),
        11 => true,
        _ => false,
    };
    if failed && !(done && durable) {
        model.disordered = true;
    }
    if storage::dropped_pages() && !(done && durable) {
        model.lost_pages();
    }
    match op {
        0..=7 if model.format.splits && model.marker() => {
            model.marks.committed = next;
            model.marks.published = next;
        }
        8 | 9 if model.marker() => model.commit(done, op == 9),
        10 if on_flush => model.commit(done, false),
        11 if model.sync_commits() => model.commit(done, true),
        10 if model.format.visible == Visible::Written && done && !model.holes => {
            model.marks.kept = next;
            model.marks.shown = next;
        }
        11 if model.marker() => {
            if done {
                model.synced(model.marks.kept);
            }
        }
        8 | 9 | 11 if done => model.synced(next),
        _ => {}
    }
    if !model.marker() {
        model.marks.committed = next;
        model.marks.published = next;
    }
}

/// Opens a reader beside the writer, or lets the open one follow.
fn follow(model: &mut Model, follower: &mut Option<(VarlitFile, usize)>, path: &Path, shape: u8) {
    let spec = model.format.spec;
    let seen = follower.as_ref().map_or(0, |(_, seen)| *seen);
    let opened = follower.is_none() || shape & 8 != 0;
    let result = if opened {
        open_reader(spec, path, shape).map(|file| *follower = Some((file, 0)))
    } else {
        let (file, _) = follower.as_mut().expect("a follower");
        file.follow().map(drop)
    };
    let shown = result.and_then(|()| model.show(&follower.as_ref().expect("a follower").0));
    match shown {
        Ok(shown) => {
            // What it saw may be among what the file system dropped since.
            let seen = if opened || model.holes { 0 } else { seen };
            let least = model.marks.shown.max(seen);
            model.hold(&shown, least, model.marks.published, "a reader");
            follower.as_mut().expect("a follower").1 = shown.values.last().map_or(0, |v| v + 1);
        }
        Err(error) => {
            assert!(model.holes || model.troubled, "a reader: {error}");
            *follower = None;
        }
    }
}

/// Ends the writer's use of the file and opens it again. `None` when an open
/// refused it and was allowed to.
fn reopen(
    model: &mut Model,
    writer: VarlitFile,
    path: &Path,
    end: End,
    shape: u8,
) -> Option<VarlitFile> {
    let spec = model.format.spec;
    let next = model.next();
    let on_flush = matches!(model.format.visible, Visible::Marker { on_flush: true, .. });
    match end {
        End::Closed => {
            let result = writer.close();
            let failed = storage::disarm() > 0;
            model.disordered |= failed;
            model.unannounced = failed;
            match result {
                Ok(()) if model.sync_commits() => model.commit(true, true),
                Ok(()) if model.marker() => model.synced(model.marks.kept),
                Ok(()) => model.synced(next),
                Err(error) => {
                    assert!(failed || model.troubled, "close failed on its own: {error}");
                    if on_flush {
                        model.commit(false, false);
                    }
                }
            }
        }
        End::Dropped => {
            drop(writer);
            model.disordered |= storage::disarm() > 0;
            if on_flush {
                model.commit(false, false);
            }
        }
        End::Killed | End::Power(..) => {
            let fault = storage::suspend();
            storage::die(|| drop(writer));
            if let End::Power(loss, seed) = end {
                storage::cut_power(path, loss, seed);
            }
            storage::resume(fault);
        }
    }
    if storage::dropped_pages() {
        model.lost_pages();
    }
    trace(|| format!("{next}: {end:?}, holes {}, {:?}", model.holes, model.marks));
    let power = matches!(end, End::Power(..));
    let mut least = if power {
        model.marks.durable
    } else {
        model.marks.kept
    };
    let most = if model.format.keeps_tail {
        next
    } else {
        model.marks.committed
    };
    // Whether an open may refuse the file.
    let refusable = if power && !model.created {
        true
    } else if power || model.holes {
        let ordered = matches!(end, End::Power(Loss::Ordered, _)) && !model.disordered;
        model.format.visible == Visible::Written && !ordered
    } else {
        false
    };
    // Under a fault an open may fail, and must not make the file worse.
    if storage::is_armed() {
        let opened = open(spec, path, shape >> 3).and_then(|file| Ok((model.show(&file)?, file)));
        let failed = storage::disarm() > 0;
        match opened {
            Ok((shown, _)) => model.hold(&shown, least, most, "a writer opened under a fault"),
            Err(error) => assert!(
                failed || refusable || model.format.visible == Visible::Written,
                "an open: {error}"
            ),
        }
        if storage::dropped_pages() {
            // Every open syncs what it found before it goes on.
            model.lost_pages();
            least = model.marks.durable;
        }
        model.disordered = true;
    }
    let refusable = refusable || (model.holes && model.format.visible == Visible::Written);
    let before = std::fs::read(path).expect("read");
    if matches!(end, End::Power(..))
        && let Some(copy) = std::env::var_os("APPEND_LOG_IMAGE")
    {
        std::fs::write(copy, &before).expect("write a copy of the file");
    }
    let reader = open_reader(spec, path, shape).and_then(|file| model.show(&file));
    match &reader {
        Ok(shown) => {
            let least = if power || model.holes {
                model.marks.durable_shown
            } else {
                model.marks.shown
            };
            model.hold(shown, least, next, "a reader after the crash");
        }
        // It checks no payload as it opens, so it can meet a record a power
        // loss tore.
        Err(error) => assert!(
            power || model.holes || model.troubled,
            "a reader refused: {error}"
        ),
    }
    assert!(
        std::fs::read(path).expect("read") == before,
        "a reader changed the file"
    );
    // Without a commit marker only `open_recover` ends the file before a
    // record that is cut short; every other route refuses it.
    let route = shape >> 3;
    let torn = model.format.visible == Visible::Written && (power || model.holes);
    let mut opened = open(spec, path, route);
    for route in [route, 1] {
        let Err(error) = &opened else { break };
        assert!(
            refusable || (torn && route % 4 != 1),
            "a writer refused the file after {end:?}, route {route}: {error}; {:?}",
            model.marks
        );
        assert!(
            std::fs::read(path).expect("read") == before,
            "an open that refused the file changed it: {error}"
        );
        if route % 4 != 1 {
            opened = open(spec, path, 1);
        }
    }
    let file = opened.ok()?;
    let shown = match model.show(&file) {
        Ok(shown) => shown,
        Err(error) => {
            assert!(refusable, "a writer cannot read what it opened: {error}");
            return None;
        }
    };
    trace(|| format!("reopened with {:?}", shown.values));
    model.hold(&shown, least, most, "a writer after the crash");
    model.recovered(&shown);
    model.holes = false;
    // Every reader sees what the writer found.
    let reader = open_reader(spec, path, shape >> 1).expect("a reader beside the writer");
    let seen = model.show(&reader).expect("a reader reads");
    if !matches!(model.format.visible, Visible::Marker { linked: true, .. }) {
        assert_eq!(
            seen.values, shown.values,
            "a reader and the writer disagree"
        );
    }
    if !refusable && let Err(error) = file.verify_all() {
        panic!("the reopened file does not verify: {error}");
    }
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::run;
    use varlit_fuzz::append_log_seeds::{FOUND, histories};

    #[test]
    fn a_history_of_every_format() {
        for (_, data) in histories() {
            run(&data);
        }
    }

    #[test]
    fn the_histories_that_failed_once() {
        for (_, data) in FOUND {
            run(data);
        }
    }
}

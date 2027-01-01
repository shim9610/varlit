//! A process that dies while a keyed merge or compaction publishes its output.
//!
//! `merge_keyed_files`, `compact_keyed_files` and `compact_keyed_file` write
//! the result to a temp beside the output and publish it with one rename. A
//! child process runs the operation and is aborted once the temp exists and
//! is still empty, and at each traced point around the rename and the
//! directory syncs. Before the rename the output must be what it was, byte
//! for byte, or absent; after it, the whole result. The inputs must not
//! change, and the operation must succeed when it is run again.
//!
//! An abort keeps the page cache, so this pins the publication protocol
//! against a dying process, not against a power cut.
#![cfg(all(unix, feature = "__test-fault-injection"))]

#[path = "support/pages.rs"]
mod pages;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use varlit::scalable_fault::{FAULT_ENV, TRACE_ENV, arm_from_env};
use varlit::{VarlitBlock, VarlitEmpty, VarlitFile, VarlitMerge, varlit_format};

const CHILD_ENV: &str = "VARLIT_MERGE_CRASH_CHILD";
const OPERATION_ENV: &str = "VARLIT_MERGE_CRASH_OPERATION";
const TARGET_ENV: &str = "VARLIT_MERGE_CRASH_TARGET";
const DIR_ENV: &str = "VARLIT_MERGE_CRASH_DIR";
const WINDOW_ENV: &str = "VARLIT_MERGE_CRASH_WINDOW";
const POINTS: [&str; 2] = ["replace.atomic", "replace.parent_sync"];

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct Account {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct AccountOp {
    #[varlit(field_id = 1)]
    name: String,
}

impl VarlitMerge for Account {
    type Op = AccountOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.name = op.name;
        Ok(())
    }
}

varlit_format! {
    struct Keyed {
        magic: b"VMRGCRSH";
        version: 1;
        endian: little;
        integrity: crc32;
        blocks: [Account, AccountOp];
    }
}

fn spec() -> varlit::FormatSpec {
    Keyed::spec().with_read_limits(
        Keyed::spec()
            .read_limits()
            .with_integrity_verification(varlit::IntegrityVerification::AtOpen),
    )
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    Merge,
    CompactFiles,
    CompactFile,
}

impl Operation {
    const ALL: [Self; 3] = [Self::Merge, Self::CompactFiles, Self::CompactFile];

    /// The values the operation leaves, by key.
    fn expected(self) -> Vec<(u32, String)> {
        let values: &[(u32, &str)] = match self {
            Self::Merge | Self::CompactFiles => &[
                (2, "second"),
                (3, "op in base"),
                (4, "op in delta"),
                (6, "first"),
                (7, "delta"),
            ],
            Self::CompactFile => &[
                (1, "first"),
                (2, "second"),
                (3, "op in base"),
                (4, "first"),
                (6, "first"),
            ],
        };
        owned(values)
    }
}

/// What the output path names when the operation starts.
#[derive(Clone, Copy, Debug)]
enum Target {
    Existing,
    Absent,
    /// The base file itself.
    Base,
}

impl Target {
    const ALL: [Self; 3] = [Self::Existing, Self::Absent, Self::Base];

    fn output(self, dir: &Path) -> PathBuf {
        match self {
            Self::Existing | Self::Absent => dir.join("output.vl"),
            Self::Base => base(dir),
        }
    }
}

fn parse<T: Copy + std::fmt::Debug>(all: &[T], variable: &str) -> T {
    let name = std::env::var(variable).expect(variable);
    *all.iter()
        .find(|value| format!("{value:?}") == name)
        .unwrap_or_else(|| panic!("unknown {variable} {name:?}"))
}

fn owned(values: &[(u32, &str)]) -> Vec<(u32, String)> {
    values
        .iter()
        .map(|(id, name)| (*id, (*name).to_owned()))
        .collect()
}

fn base(dir: &Path) -> PathBuf {
    dir.join("base.vl")
}

fn delta(dir: &Path) -> PathBuf {
    dir.join("delta.vl")
}

fn account(id: u32, name: &str) -> Account {
    Account {
        id,
        name: name.into(),
    }
}

fn op(name: &str) -> AccountOp {
    AccountOp { name: name.into() }
}

/// A base and a delta with superseded values, deletes and ops, and for
/// [`Target::Existing`] an output that shares no value with any result.
fn build(target: Target, dir: &Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(Keyed::spec(), base(dir))?;
    for id in 1..=6 {
        file.push(&account(id, "first"))?;
    }
    file.push(&account(2, "second"))?;
    file.push_op::<Account>(&3, &op("op in base"))?;
    file.delete::<Account>(&5)?;
    file.sync()?;
    drop(file);

    let mut file = VarlitFile::create(Keyed::spec(), delta(dir))?;
    file.delete::<Account>(&1)?;
    file.push_op::<Account>(&4, &op("op in delta"))?;
    file.push(&account(7, "delta"))?;
    file.sync()?;
    drop(file);

    if matches!(target, Target::Existing) {
        let mut file = VarlitFile::create(Keyed::spec(), target.output(dir))?;
        for id in 40..60 {
            file.push(&account(id, "previous"))?;
        }
        file.sync()?;
    }
    Ok(())
}

fn operate(operation: Operation, target: Target, dir: &Path) -> varlit::Result<()> {
    let (base, delta, output) = (base(dir), delta(dir), target.output(dir));
    match operation {
        Operation::Merge => {
            varlit::merge_keyed_files::<Account, _>(Keyed::spec(), &base, &[&delta], &output)
        }
        Operation::CompactFiles => {
            varlit::compact_keyed_files::<Account, _>(Keyed::spec(), &base, &[&delta], &output)
        }
        Operation::CompactFile => {
            varlit::compact_keyed_file::<Account, _>(Keyed::spec(), &base, &output)
        }
    }
}

/// Every value a verifying open reads, sorted by key. The keyed lookup must
/// agree with the records, and an output holds one record per key.
fn result_values(path: &Path) -> varlit::Result<Vec<(u32, String)>> {
    let file = VarlitFile::open_readonly(spec(), path)?;
    let mut values = Vec::new();
    let blocks = crate::pages::all_blocks!(file, Account)?;
    let mut cursor = blocks.cursor();
    let mut record = Account::empty();
    while cursor.next_into(&mut record)? {
        values.push((record.id, record.name.clone()));
    }
    values.sort();
    let keyed = file.keyed_blocks::<Account>()?;
    assert_eq!(keyed.len(), values.len(), "keys and records differ");
    let mut found = Account::empty();
    for (id, name) in &values {
        assert!(keyed.get(id, &mut found)?, "key {id} is not found");
        assert_eq!(&found.name, name, "key {id}");
    }
    Ok(values)
}

/// Where the child dies.
#[derive(Clone, Debug)]
enum Death {
    /// It does not: the traced reference run.
    None,
    /// The temp was created and nothing was written to it.
    TempCreated,
    /// A traced fault point, as `abort:<point>:<occurrence>`.
    Point(String),
}

fn run_child(
    operation: Operation,
    target: Target,
    dir: &Path,
    death: &Death,
    trace: &Path,
) -> std::process::ExitStatus {
    let mut command = Command::new(std::env::current_exe().expect("locate the test executable"));
    command
        .args(["--ignored", "--exact", "merge_crash_child"])
        .env(CHILD_ENV, "1")
        .env(OPERATION_ENV, format!("{operation:?}"))
        .env(TARGET_ENV, format!("{target:?}"))
        .env(DIR_ENV, dir)
        .env(TRACE_ENV, trace)
        .env_remove(WINDOW_ENV)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match death {
        Death::None => command.env(FAULT_ENV, "trace"),
        Death::TempCreated => command.env(FAULT_ENV, "trace").env(WINDOW_ENV, "1"),
        Death::Point(selection) => command.env(FAULT_ENV, selection),
    };
    command.status().expect("run the child")
}

/// The points the child passed, in order, each with its occurrence.
fn passed(trace: &Path) -> Vec<(String, u64)> {
    std::fs::read_to_string(trace)
        .expect("read the trace")
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), 3, "malformed trace line {line:?}");
            let occurrence = fields[2].parse().expect("occurrence");
            (fields[1].to_owned(), occurrence)
        })
        .collect()
}

/// Names in `dir` that belong to a rewrite temp, with the process id cut out.
fn rewrite_leftovers(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .expect("list the directory")
        .map(|entry| entry.expect("directory entry").file_name())
        .map(|name| name.into_string().expect("a test file name"))
        .filter(|name| name.contains(".rewrite."))
        .map(|name| {
            let (head, tail) = name.split_once(".rewrite.").expect("filtered above");
            let (_, tail) = tail.split_once('.').expect("process id");
            format!("{head}.rewrite.<pid>.{tail}")
        })
        .collect();
    names.sort();
    names
}

fn abort_when_the_temp_is_created(point: &'static str, _path: &Path) {
    if point == "rewrite_temp.created" {
        std::process::abort();
    }
}

#[test]
#[ignore = "runs only as the child of the crash test"]
fn merge_crash_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    // No core file for a deliberate abort.
    unsafe extern "C" {
        fn setrlimit(resource: i32, limit: *const [u64; 2]) -> i32;
    }
    const RLIMIT_CORE: i32 = 4;
    let none = [0u64, 0u64];
    // SAFETY: the pointer names a live `rlimit`-shaped pair for the call.
    let _ = unsafe { setrlimit(RLIMIT_CORE, &raw const none) };
    let operation = parse(&Operation::ALL, OPERATION_ENV);
    let target = parse(&Target::ALL, TARGET_ENV);
    let dir = PathBuf::from(std::env::var_os(DIR_ENV).expect("directory"));
    if std::env::var_os(WINDOW_ENV).is_some() {
        VarlitFile::set_publication_window_hook(Some(abort_when_the_temp_is_created));
    }
    let _armed = arm_from_env().expect("arm the fault points");
    operate(operation, target, &dir).expect("the operation");
}

/// Runs one death in a fresh directory and checks what it leaves.
/// `published` says whether the rename came before the death.
fn check_death(operation: Operation, target: Target, death: &Death, published: bool) {
    use std::os::unix::process::ExitStatusExt;
    const SIGABRT: i32 = 6;

    let context = format!("{operation:?} onto {target:?}, {death:?}");
    let root = tempfile::tempdir().expect("root");
    let dir = root.path().join("data");
    std::fs::create_dir(&dir).expect("data directory");
    build(target, &dir).expect("build");
    let output = target.output(&dir);
    let old_output = std::fs::read(&output).ok();
    assert_eq!(old_output.is_none(), matches!(target, Target::Absent));
    // The base is an input too, unless the operation replaces it.
    let inputs: Vec<_> = [base(&dir), delta(&dir)]
        .into_iter()
        .filter(|input| *input != output)
        .map(|input| (std::fs::read(&input).expect("read an input"), input))
        .collect();
    let check_inputs = |when: &str| {
        for (before, input) in &inputs {
            let after = std::fs::read(input).expect("read an input");
            assert!(*before == after, "{context}: {input:?} changed {when}");
        }
    };

    let trace = root.path().join("trace.tsv");
    let status = run_child(operation, target, &dir, death, &trace);
    assert_eq!(status.signal(), Some(SIGABRT), "{context}: {status}");

    let check_output = |when: &str| {
        if published {
            let values =
                result_values(&output).unwrap_or_else(|error| panic!("{context} {when}: {error}"));
            assert_eq!(values, operation.expected(), "{context} {when}");
        } else {
            let left = std::fs::read(&output).ok();
            assert!(left == old_output, "{context}: the output changed {when}");
        }
    };
    check_output("by the crash");
    check_inputs("by the crash");
    let left = rewrite_leftovers(&dir);

    // The dead process still claims the output until its lock is cleared.
    let refused = operate(operation, target, &dir);
    assert!(
        matches!(refused, Err(varlit::Error::WriterLockHeld(_))),
        "{context}: {refused:?}"
    );
    varlit::clear_stale_writer_lock(&output, varlit::WriterLockBreakPolicy::BreakIfProcessAbsent)
        .unwrap_or_else(|error| panic!("{context}: {error}"));
    check_output("by clearing the lock");

    operate(operation, target, &dir).unwrap_or_else(|error| panic!("{context}: rerun: {error}"));
    let values = result_values(&output).unwrap_or_else(|error| panic!("{context}: {error}"));
    assert_eq!(values, operation.expected(), "{context}: rerun");
    check_inputs("by the rerun");
    // Printed and not asserted: what a dead process leaves beside the output
    // is not documented.
    println!(
        "{context}: published {published}, left {left:?}, after the rerun {:?}",
        rewrite_leftovers(&dir)
    );
}

fn check_every_death(target: Target) {
    let mut aborts = 0;
    for operation in Operation::ALL {
        let root = tempfile::tempdir().expect("root");
        let dir = root.path().join("data");
        std::fs::create_dir(&dir).expect("data directory");
        build(target, &dir).expect("build");
        let trace = root.path().join("trace.tsv");
        let status = run_child(operation, target, &dir, &Death::None, &trace);
        assert!(status.success(), "{operation:?} onto {target:?}: {status}");
        let output = target.output(&dir);
        let values = result_values(&output).expect("the reference result");
        assert_eq!(values, operation.expected(), "{operation:?}");
        assert_eq!(rewrite_leftovers(&dir), Vec::<String>::new());

        let passed = passed(&trace);
        println!("{operation:?} onto {target:?} passed {passed:?}");
        for point in POINTS {
            assert!(
                passed.iter().any(|(name, _)| name == point),
                "{operation:?} onto {target:?} never reached {point}"
            );
        }
        // The point is passed once on each side of the one rename.
        let renames = passed.iter().filter(|(name, _)| name == POINTS[0]);
        assert_eq!(renames.count(), 2, "{operation:?} onto {target:?}");
        let renamed = passed
            .iter()
            .position(|passed| *passed == (POINTS[0].to_owned(), 2))
            .expect("the point after the rename");

        check_death(operation, target, &Death::TempCreated, false);
        aborts += 1;
        for (index, (point, occurrence)) in passed.iter().enumerate() {
            let death = Death::Point(format!("abort:{point}:{occurrence}"));
            check_death(operation, target, &death, index >= renamed);
            aborts += 1;
        }
    }
    println!("{target:?}: {aborts} aborts");
    // Three operations, each with the temp's creation and both sides of the
    // rename and of the directory sync after it.
    assert!(aborts >= 15, "only {aborts} aborts ran");
}

#[test]
fn a_process_dying_while_it_replaces_an_output_leaves_the_old_or_the_whole_new_one() {
    check_every_death(Target::Existing);
}

#[test]
fn a_process_dying_while_it_creates_an_output_leaves_none_or_a_whole_one() {
    check_every_death(Target::Absent);
}

#[test]
fn a_process_dying_while_it_replaces_its_own_base_leaves_the_base_or_the_whole_result() {
    check_every_death(Target::Base);
}

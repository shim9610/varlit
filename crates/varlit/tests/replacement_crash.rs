//! A process that dies while a writer publishes a replacement generation.
//!
//! `replace_block` and `defragment` build the next generation in a temp
//! beside the file and publish it with one rename. A child process runs the
//! operation and is aborted at each traced point around the rename and around
//! the directory sync that follows it. Whatever is left must open as the old
//! generation or as the new one, whole, and a later writer must be able to
//! take the file over and append.
//!
//! An abort keeps the page cache, so this pins the publication protocol
//! against a dying process, not against a power cut.
#![cfg(all(unix, feature = "__test-fault-injection"))]

#[path = "support/pages.rs"]
mod pages;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use varlit::scalable_fault::{FAULT_ENV, TRACE_ENV, arm_from_env};
use varlit::{VarlitBlock, VarlitEmpty, varlit_format};

const CHILD_ENV: &str = "VARLIT_REPLACEMENT_CRASH_CHILD";
const SCENARIO_ENV: &str = "VARLIT_REPLACEMENT_CRASH_SCENARIO";
const PATH_ENV: &str = "VARLIT_REPLACEMENT_CRASH_PATH";
const POINTS: [&str; 2] = ["replace.atomic", "replace.parent_sync"];

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 10, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 11, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    text: String,
}

varlit_format! {
    pub struct Crashed {
        magic: b"VREPCRSH";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Reading, Note];
    }
}

fn spec() -> varlit::FormatSpec {
    Crashed::spec().with_read_limits(
        Crashed::spec()
            .read_limits()
            .with_integrity_verification(varlit::IntegrityVerification::AtOpen),
    )
}

#[derive(Clone, Copy, Debug)]
enum Scenario {
    Defragment,
    ReplaceBlock,
}

impl Scenario {
    const ALL: [Self; 2] = [Self::Defragment, Self::ReplaceBlock];

    const fn name(self) -> &'static str {
        match self {
            Self::Defragment => "defragment",
            Self::ReplaceBlock => "replace-block",
        }
    }

    fn parse(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|scenario| scenario.name() == name)
            .unwrap_or_else(|| panic!("unknown scenario {name:?}"))
    }
}

/// The generation every scenario starts from, with three records marked dead.
fn build(path: &Path) -> varlit::Result<()> {
    let mut writer = varlit::VarlitWriter::create(Crashed::spec(), path)?;
    let mut offsets = Vec::new();
    for value in 0..10u64 {
        offsets.push(writer.push_info(&Reading { value })?.record_offset);
        writer.push(&Note {
            text: format!("note {value}"),
        })?;
    }
    writer.commit()?;
    for index in [3usize, 4, 7] {
        writer.mark_record_dead(offsets[index])?;
    }
    writer.commit()?;
    writer.sync()?;
    Ok(())
}

fn operate(scenario: Scenario, path: &Path) -> varlit::Result<()> {
    let mut writer = varlit::VarlitWriter::open(Crashed::spec(), path)?;
    match scenario {
        Scenario::Defragment => {
            writer.defragment()?;
        }
        Scenario::ReplaceBlock => {
            writer.replace_block(2, &Reading { value: 1_000 })?;
        }
    }
    writer.sync()?;
    Ok(())
}

/// What a verifying open reads: the readings in file order, the same
/// readings by the block chain, and the notes.
#[derive(Debug, PartialEq)]
struct Content {
    readings: Vec<u64>,
    chain: Vec<u64>,
    notes: Vec<String>,
}

fn content(path: &Path) -> varlit::Result<Content> {
    let file = varlit::VarlitFile::open_readonly(spec(), path)?;
    let mut readings = Vec::new();
    let blocks = crate::pages::all_blocks!(file, Reading)?;
    let mut cursor = blocks.cursor();
    let mut reading = Reading::empty();
    while cursor.next_into(&mut reading)? {
        readings.push(reading.value);
    }
    let mut chain = Vec::new();
    for entry in file.block_chain(Reading::ID)? {
        let entry = entry?;
        let mut scratch = Vec::new();
        file.decode_block_into(&entry, &mut scratch, &mut reading)?;
        chain.push(reading.value);
    }
    chain.reverse();
    let mut notes = Vec::new();
    let blocks = crate::pages::all_blocks!(file, Note)?;
    let mut cursor = blocks.cursor();
    let mut note = Note::empty();
    while cursor.next_into(&mut note)? {
        notes.push(note.text.clone());
    }
    Ok(Content {
        readings,
        chain,
        notes,
    })
}

fn run_child(scenario: Scenario, path: &Path, selection: &str, trace: &Path) -> bool {
    Command::new(std::env::current_exe().expect("locate the test executable"))
        .args(["--ignored", "--exact", "replacement_crash_child"])
        .env(CHILD_ENV, "1")
        .env(SCENARIO_ENV, scenario.name())
        .env(PATH_ENV, path)
        .env(FAULT_ENV, selection)
        .env(TRACE_ENV, trace)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run the child")
        .success()
}

/// How often the child passed each point, from its trace.
fn occurrences(trace: &Path) -> Vec<(String, u64)> {
    let mut counts = std::collections::BTreeMap::<String, u64>::new();
    for line in std::fs::read_to_string(trace)
        .expect("read the trace")
        .lines()
    {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(fields.len(), 3, "malformed trace line {line:?}");
        *counts.entry(fields[1].to_owned()).or_default() += 1;
    }
    counts.into_iter().collect()
}

#[test]
#[ignore = "runs only as the child of the crash test"]
fn replacement_crash_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    // No core file for a deliberate abort.
    unsafe extern "C" {
        fn setrlimit(resource: i32, limit: *const [u64; 2]) -> i32;
    }
    const RLIMIT_CORE: i32 = 4;
    // SAFETY: the pointer names a live `rlimit`-shaped pair for the call.
    let none = [0u64, 0u64];
    let _ = unsafe { setrlimit(RLIMIT_CORE, &raw const none) };
    let scenario = Scenario::parse(&std::env::var(SCENARIO_ENV).expect("scenario"));
    let path = PathBuf::from(std::env::var_os(PATH_ENV).expect("path"));
    let _armed = arm_from_env().expect("arm the fault points");
    operate(scenario, &path).expect("the operation");
}

#[test]
fn a_process_dying_while_a_replacement_is_published_leaves_one_whole_generation() {
    let mut aborts = 0;
    for scenario in Scenario::ALL {
        let root = tempfile::tempdir().expect("root");
        // The two generations a crash may leave, from an undisturbed run.
        let reference = root.path().join("reference.varlit");
        build(&reference).expect("build");
        let old = content(&reference).expect("old generation");
        let trace = root.path().join("trace.tsv");
        assert!(
            run_child(scenario, &reference, "trace", &trace),
            "{scenario:?}: the traced run failed"
        );
        let new = content(&reference).expect("new generation");
        assert_ne!(old, new, "{scenario:?} changed nothing");

        let traced = occurrences(&trace);
        for point in POINTS {
            assert!(
                traced.iter().any(|(name, _)| name == point),
                "{scenario:?} never reached {point}"
            );
        }
        for (point, count) in traced {
            if !POINTS.contains(&point.as_str()) {
                continue;
            }
            for occurrence in 1..=count {
                let run = root.path().join(format!("{point}-{occurrence}"));
                std::fs::create_dir(&run).expect("run directory");
                let path = run.join("data.varlit");
                build(&path).expect("build");
                let selection = format!("abort:{point}:{occurrence}");
                assert!(
                    !run_child(scenario, &path, &selection, &run.join("trace.tsv")),
                    "{scenario:?} {selection}: the child was not aborted"
                );
                aborts += 1;

                let left = content(&path)
                    .unwrap_or_else(|error| panic!("{scenario:?} {selection}: {error}"));
                assert!(
                    left == old || left == new,
                    "{scenario:?} {selection}: neither generation: {left:?}"
                );

                // The dead writer's lock is stale; a new writer takes over.
                varlit::clear_stale_writer_lock(
                    &path,
                    varlit::WriterLockBreakPolicy::BreakIfProcessAbsent,
                )
                .unwrap_or_else(|error| panic!("{scenario:?} {selection}: {error}"));
                let mut writer = varlit::VarlitWriter::open(Crashed::spec(), &path)
                    .unwrap_or_else(|error| panic!("{scenario:?} {selection}: {error}"));
                writer.push(&Reading { value: 77 }).expect("append");
                writer.commit().expect("commit");
                writer.sync().expect("sync");
                drop(writer);
                let after = content(&path).expect("after the append");
                let mut expected = left.readings.clone();
                expected.push(77);
                assert_eq!(after.readings, expected, "{scenario:?} {selection}");
                assert_eq!(after.chain, expected, "{scenario:?} {selection}");
                assert_eq!(after.notes, left.notes, "{scenario:?} {selection}");
            }
        }
    }
    assert!(aborts >= 8, "only {aborts} aborts ran");
}

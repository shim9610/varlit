//! The temp a rewrite writes beside the file, cut short: by a write that
//! fails, and by a write that ends the process.
//!
//! `replace_block`, `replace_fixed`, `replace_rewrite`, `defragment`,
//! `merge_keyed_files` and `compact_keyed_file` write the whole result to a
//! temp and rename it over the target. `docs/durability-model.md` says that
//! an error other than the typed post-publication ones means publication did
//! not happen and the original generation still stands. So whatever byte of
//! the temp the failure lands on, the target must not change.
//! `tests/replacement_crash.rs` and `tests/merge_crash.rs` cover a process
//! that dies around the rename; here it dies while the temp is written.
#![cfg(target_os = "linux")]

#[path = "support/io_limit.rs"]
mod io_limit;

use std::path::{Path, PathBuf};

use io_limit::{die_at, is_efbig, isolated, kill_arguments, killed, limited, rewrite_temps};
use varlit::{
    Error, FormatSpec, VarlitBlock, VarlitFile, VarlitMerge, WriterLockBreakPolicy, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    text: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable", key = "id")]
struct Account {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "variable")]
struct Rename {
    #[varlit(field_id = 1)]
    name: String,
}

impl VarlitMerge for Account {
    type Op = Rename;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.name = op.name;
        Ok(())
    }
}

varlit_format! {
    struct Footed {
        magic: b"IORWFOOT";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: [block_offset_chain, header_tails];
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Reading, Note];
    }
}

varlit_format! {
    struct Bare {
        magic: b"IORWBARE";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: scan_on_open;
        log_storage: linear;
        blocks: [Reading, Note];
    }
}

varlit_format! {
    struct Keyed {
        magic: b"IORWKEYD";
        version: 1;
        endian: little;
        integrity: crc32;
        log_storage: linear;
        blocks: [Account, Rename];
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Operation {
    ReplaceBlock,
    Defragment,
    ReplaceFixed,
    ReplaceRewrite,
    Merge,
    Compact,
}

const REWRITES: [Operation; 4] = [
    Operation::ReplaceBlock,
    Operation::Defragment,
    Operation::ReplaceFixed,
    Operation::ReplaceRewrite,
];
const MERGES: [Operation; 2] = [Operation::Merge, Operation::Compact];

fn spec(operation: Operation) -> FormatSpec {
    match operation {
        Operation::ReplaceBlock | Operation::Defragment => Footed::spec(),
        Operation::ReplaceFixed | Operation::ReplaceRewrite => Bare::spec(),
        Operation::Merge | Operation::Compact => Keyed::spec(),
    }
}

/// The file the operation publishes over.
fn target(directory: &Path) -> PathBuf {
    directory.join("target.vl")
}

fn note(text: impl std::fmt::Display) -> Note {
    Note {
        text: text.to_string(),
    }
}

const LONG: &str = "a replacement longer than the note it stands in for";

fn build_rewrite(operation: Operation, path: &Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(spec(operation), path)?;
    for value in 0..20 {
        let info = file.push_info(&Reading { value })?;
        file.push(&note(value))?;
        if operation == Operation::Defragment && value % 3 == 1 {
            file.mark_record_dead(info.record_offset)?;
        }
    }
    if spec(operation).commit_policy().is_transaction_marker() {
        file.commit_durable()?;
    } else {
        file.sync()?;
    }
    file.close()
}

fn rewrite(operation: Operation, file: &mut VarlitFile) -> varlit::Result<()> {
    match operation {
        Operation::ReplaceBlock => file.replace_block(1, &note(LONG)).map(drop),
        Operation::Defragment => file.defragment().map(drop),
        Operation::ReplaceFixed => file.replace_fixed(2, &Reading { value: 1_000 }).map(drop),
        Operation::ReplaceRewrite => file.replace_rewrite(1, &note(LONG)).map(drop),
        Operation::Merge | Operation::Compact => unreachable!("not a rewrite of an open file"),
    }
}

type Content = (Vec<u64>, Vec<String>);

/// What the file holds after the operation (`done`) or before it, plus
/// `appended` readings.
fn expected(operation: Operation, done: bool, appended: &[u64]) -> Content {
    let mut readings: Vec<u64> = (0..20).collect();
    let mut notes: Vec<String> = (0..20).map(|value| value.to_string()).collect();
    if done {
        match operation {
            Operation::ReplaceBlock | Operation::ReplaceRewrite => notes[1] = LONG.into(),
            Operation::Defragment => readings.retain(|value| value % 3 != 1),
            Operation::ReplaceFixed => readings[2] = 1_000,
            Operation::Merge | Operation::Compact => unreachable!(),
        }
    }
    readings.extend(appended);
    (readings, notes)
}

fn content(file: &VarlitFile) -> varlit::Result<Content> {
    let mut readings: Vec<Reading> = Vec::new();
    let mut notes: Vec<Note> = Vec::new();
    file.decode_blocks_into(&mut readings)?;
    file.decode_blocks_into(&mut notes)?;
    file.verify_all()?;
    Ok((
        readings.iter().map(|reading| reading.value).collect(),
        notes.into_iter().map(|note| note.text).collect(),
    ))
}

fn append(file: &mut VarlitFile, value: u64) -> varlit::Result<()> {
    file.push(&Reading { value })?;
    file.flush()?;
    file.sync().map(drop)
}

/// The offsets a temp of `len` bytes is cut at: the file header's bytes and
/// the last ones, and a sample of the rest.
fn cuts(len: u64, step: usize) -> Vec<u64> {
    let mut cuts: Vec<u64> = (0..len).step_by(step).collect();
    cuts.extend([1, 7, 8, len - 9, len - 1]);
    cuts.sort_unstable();
    cuts.dedup();
    cuts
}

/// The length of the file the operation publishes.
fn published_len(operation: Operation, directory: &Path) -> varlit::Result<u64> {
    let path = target(directory);
    build_rewrite(operation, &path)?;
    let mut file = VarlitFile::open(spec(operation), &path)?;
    rewrite(operation, &mut file)?;
    file.close()?;
    Ok(std::fs::metadata(&path)?.len())
}

#[test]
fn a_rewrite_whose_temp_cannot_be_written_leaves_the_file_and_the_writer_as_they_were() {
    isolated(
        "a_rewrite_whose_temp_cannot_be_written_leaves_the_file_and_the_writer_as_they_were",
        || {
            for operation in REWRITES {
                failed_rewrites(operation).expect("the trials");
            }
        },
    );
}

fn failed_rewrites(operation: Operation) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = target(directory.path());
    let spec = spec(operation);
    let len = published_len(operation, directory.path())?;
    for cut in cuts(len, 37) {
        let context = format!("{operation:?} cut at {cut} of {len}");
        build_rewrite(operation, &path)?;
        let mut file = VarlitFile::open(spec, &path)?;
        let before = std::fs::read(&path)?;
        let failed = limited(cut, || rewrite(operation, &mut file));
        assert!(
            failed.as_ref().is_err_and(is_efbig),
            "{context}: {failed:?}"
        );
        assert!(
            std::fs::read(&path)? == before,
            "{context}: the file changed"
        );
        assert_eq!(
            rewrite_temps(directory.path()),
            Vec::<String>::new(),
            "{context}"
        );
        assert_eq!(
            content(&file)?,
            expected(operation, false, &[]),
            "{context}"
        );

        // The writer still appends, and the same call then succeeds.
        append(&mut file, 77)?;
        assert_eq!(
            content(&file)?,
            expected(operation, false, &[77]),
            "{context}"
        );
        rewrite(operation, &mut file)?;
        append(&mut file, 78)?;
        assert_eq!(
            content(&file)?,
            expected(operation, true, &[77, 78]),
            "{context}"
        );
        file.close()?;
        assert_eq!(rewrite_temps(directory.path()), Vec::<String>::new());
        let file = VarlitFile::open_readonly(spec, &path)?;
        assert_eq!(
            content(&file)?,
            expected(operation, true, &[77, 78]),
            "{context}"
        );
    }
    Ok(())
}

fn build_merge(directory: &Path) -> varlit::Result<()> {
    let account = |id: u32, name: &str| Account {
        id,
        name: name.into(),
    };
    let mut file = VarlitFile::create(Keyed::spec(), directory.join("base.vl"))?;
    for id in 0..12 {
        file.push(&account(id, "base"))?;
    }
    file.delete::<Account>(&5)?;
    file.sync()?;
    file.close()?;
    let mut file = VarlitFile::create(Keyed::spec(), directory.join("delta.vl"))?;
    file.push(&account(3, "delta"))?;
    file.push_op::<Account>(
        &4,
        &Rename {
            name: "renamed".into(),
        },
    )?;
    file.delete::<Account>(&6)?;
    file.sync()?;
    file.close()?;
    let mut file = VarlitFile::create(Keyed::spec(), target(directory))?;
    file.push(&account(99, "previous"))?;
    file.sync()?;
    file.close()
}

fn merge(operation: Operation, directory: &Path) -> varlit::Result<()> {
    let base = directory.join("base.vl");
    let output = target(directory);
    match operation {
        Operation::Merge => varlit::merge_keyed_files::<Account, _>(
            Keyed::spec(),
            &base,
            &[&directory.join("delta.vl")],
            &output,
        ),
        _ => varlit::compact_keyed_file::<Account, _>(Keyed::spec(), &base, &output),
    }
}

fn check_merged(operation: Operation, directory: &Path, context: &str) -> varlit::Result<()> {
    let file = VarlitFile::open_readonly(Keyed::spec(), target(directory))?;
    file.verify_all()?;
    let mut accounts: Vec<Account> = Vec::new();
    file.decode_blocks_into(&mut accounts)?;
    let mut found: Vec<_> = accounts.into_iter().map(|a| (a.id, a.name)).collect();
    found.sort();
    let merging = operation == Operation::Merge;
    let expected: Vec<_> = (0..12)
        .filter(|id| *id != 5 && !(merging && *id == 6))
        .map(|id| match id {
            3 if merging => (id, "delta".to_owned()),
            4 if merging => (id, "renamed".to_owned()),
            _ => (id, "base".to_owned()),
        })
        .collect();
    assert_eq!(found, expected, "{context}");
    Ok(())
}

fn files(directory: &Path) -> Vec<(&'static str, Vec<u8>)> {
    ["base.vl", "delta.vl", "target.vl"]
        .into_iter()
        .map(|name| (name, std::fs::read(directory.join(name)).expect("read")))
        .collect()
}

#[test]
fn a_merge_whose_temp_cannot_be_written_leaves_every_file_as_it_was() {
    isolated(
        "a_merge_whose_temp_cannot_be_written_leaves_every_file_as_it_was",
        || {
            for operation in MERGES {
                failed_merges(operation).expect("the trials");
            }
        },
    );
}

/// The lock marker of the output is written under the same limit, so the
/// smallest cuts fail there instead of in the temp.
fn failed_merges(operation: Operation) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let directory = directory.path();
    build_merge(directory)?;
    merge(operation, directory)?;
    let len = std::fs::metadata(target(directory))?.len();
    build_merge(directory)?;
    let before = files(directory);
    for cut in cuts(len, 11) {
        let context = format!("{operation:?} cut at {cut} of {len}");
        let failed = limited(cut, || merge(operation, directory));
        assert!(
            failed.as_ref().is_err_and(is_efbig),
            "{context}: {failed:?}"
        );
        assert!(files(directory) == before, "{context}: a file changed");
        assert_eq!(rewrite_temps(directory), Vec::<String>::new(), "{context}");
    }
    // Nothing the failures left stands in the way of the merge.
    merge(operation, directory)?;
    check_merged(operation, directory, "after the failures")
}

/// Child and parent of the kill trials share this test: the child runs one
/// operation and dies in the write that reaches the given byte.
#[test]
fn a_process_killed_while_it_writes_the_temp_leaves_the_old_file() -> varlit::Result<()> {
    const TEST: &str = "a_process_killed_while_it_writes_the_temp_leaves_the_old_file";
    let all = REWRITES.into_iter().chain(MERGES);
    if let Some(arguments) = kill_arguments() {
        let operation = all
            .into_iter()
            .find(|operation| format!("{operation:?}") == arguments[0])
            .expect("an operation");
        let directory = PathBuf::from(&arguments[1]);
        let cut = arguments[2].parse().expect("an offset");
        if MERGES.contains(&operation) {
            die_at(cut);
            return merge(operation, &directory);
        }
        let mut file = VarlitFile::open(spec(operation), target(&directory))?;
        die_at(cut);
        return rewrite(operation, &mut file);
    }
    for operation in all {
        let merging = MERGES.contains(&operation);
        let build = |directory: &Path| {
            if merging {
                build_merge(directory)
            } else {
                build_rewrite(operation, &target(directory))
            }
        };
        let root = tempfile::tempdir()?;
        let len = if merging {
            build(root.path())?;
            merge(operation, root.path())?;
            std::fs::metadata(target(root.path()))?.len()
        } else {
            published_len(operation, root.path())?
        };
        for cut in [0, 1, 40, len / 4, len / 2, len * 3 / 4, len - 1] {
            let context = format!("{operation:?} killed at {cut} of {len}");
            let root = tempfile::tempdir()?;
            let directory = root.path();
            build(directory)?;
            let path = target(directory);
            let before = std::fs::read(&path)?;
            let name = format!("{operation:?}");
            let place = directory.to_str().expect("a UTF-8 directory");
            assert!(
                killed(TEST, &[&name, place, &cut.to_string()]),
                "{context}: the child finished"
            );

            let left = std::fs::read(&path)?;
            // An open writer sets the liveness block in the header; nothing
            // past the header may differ.
            if merging {
                assert!(left == before, "{context}: the target changed");
            } else {
                assert_eq!(left.len(), before.len(), "{context}");
                let file = VarlitFile::open_readonly(spec(operation), &path)?;
                assert_eq!(
                    content(&file)?,
                    expected(operation, false, &[]),
                    "{context}"
                );
                // The temp is what died half written.
                let temps = rewrite_temps(directory);
                assert_eq!(temps.len(), 1, "{context}: {temps:?}");
                assert_eq!(
                    std::fs::metadata(directory.join(&temps[0]))?.len(),
                    cut,
                    "{context}"
                );
            }

            // The dead process still holds the marker until it is cleared.
            let policy = WriterLockBreakPolicy::BreakIfProcessAbsent;
            if merging {
                varlit::clear_stale_writer_lock(&path, policy)?;
                merge(operation, directory)?;
                check_merged(operation, directory, &context)?;
            } else {
                assert!(
                    matches!(
                        VarlitFile::open(spec(operation), &path),
                        Err(Error::WriterLockHeld(_))
                    ),
                    "{context}"
                );
                varlit::clear_stale_writer_lock(&path, policy)?;
                let mut file = VarlitFile::open(spec(operation), &path)?;
                rewrite(operation, &mut file)?;
                append(&mut file, 78)?;
                file.close()?;
                let file = VarlitFile::open_readonly(spec(operation), &path)?;
                assert_eq!(
                    content(&file)?,
                    expected(operation, true, &[78]),
                    "{context}"
                );
            }
        }
    }
    Ok(())
}

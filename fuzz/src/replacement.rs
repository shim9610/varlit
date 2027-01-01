//! Replacing records of an append log against a model: `replace`,
//! `replace_block`, `replace_fixed`, `replace_rewrite` and `defragment`, on
//! every kind of format that can be declared for them, with pushes, commits,
//! reopens and readers of an earlier generation in between.
//!
//! The model holds a history to this:
//!
//! - a replacement changes the one record it names, and only it: every other
//!   record keeps its value, its place in the order and its sequence, and a
//!   record not yet committed stays so;
//! - `defragment` removes the records marked dead and no other;
//! - a call that refuses leaves the file as it was, byte for byte;
//! - a reader opened before keeps reading the generation it opened;
//! - what follows on the new generation (pushes, commits, every way to open
//!   it) works as on the old one.

use std::path::Path;

use varlit::{
    AnchorPolicy, BlockKind, CommitPolicy, Endian, Error, FormatSpec, IntegrityPolicy,
    LivenessPolicy, LogStorage, RecoveryPolicy, TransactionMarkerMode, VarlitBlock, VarlitEmpty,
    VarlitFile, varlit_format,
};

varlit_format! {
    pub format FuzzReplaceFormat {
        magic: b"FZREPLAC";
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
            fixed Level(id = 1) { value: u64, other: u64, }
            variable Memo(id = 2, key = [key]) { key: u16, value: u64, bytes: Vec<u8>, }
        }
    }
}

const MAX_OPERATIONS: usize = 48;

/// The format an input picks: a commit policy, and the options of `bits` it
/// can be declared with.
fn format(policy: u8, bits: u8) -> FormatSpec {
    use TransactionMarkerMode as Mode;
    let commit = match policy % 7 {
        0 | 1 => CommitPolicy::None,
        2 => CommitPolicy::RecordFooter,
        3 => CommitPolicy::TransactionMarker(Mode::OnFlush),
        4 => CommitPolicy::TransactionMarker(Mode::Explicit),
        5 => CommitPolicy::TransactionMarker(Mode::ExplicitSingleBarrier),
        _ => CommitPolicy::TransactionMarker(Mode::ExplicitLinked),
    };
    let mut now = FuzzReplaceFormat::spec().with_log_storage(LogStorage::Linear);
    if commit.linked() {
        now = now.with_anchors(AnchorPolicy::every(12, true));
    }
    now = now.with_commit_policy(commit);
    if policy >= 128 {
        now = now.with_endian(Endian::Big);
    }
    // An option the rest of the format refuses is left out.
    let mut take = |bit: u8, with: fn(FormatSpec) -> FormatSpec| {
        let with = with(now).with_computed_schema_hash();
        if bits & (1 << bit) != 0 && with.validate().is_ok() {
            now = with;
        }
    };
    take(0, |now| {
        now.with_index_policy(now.index_policy().with_block_offset_chain(true))
    });
    take(1, |now| now.with_anchors(AnchorPolicy::every(12, true)));
    take(2, |now| {
        now.with_index_policy(now.index_policy().with_keyed_offset_chain(true))
    });
    take(3, |now| {
        now.with_index_policy(now.index_policy().with_open_digest_on_flush(true))
    });
    take(4, |now| {
        now.with_index_policy(now.index_policy().with_segment_on_flush(true))
    });
    take(5, |now| {
        now.with_index_policy(now.index_policy().with_checkpoint_on_flush(true))
    });
    take(6, |now| {
        now.with_liveness_policy(LivenessPolicy::FooterFlags)
            .with_recovery_policy(RecoveryPolicy::TruncateTail)
    });
    take(7, |now| {
        now.with_index_policy(now.index_policy().with_header_tails(true))
    });
    if policy & 64 != 0 {
        let bare = now
            .with_integrity_policy(IntegrityPolicy::Crc32)
            .with_computed_schema_hash();
        if bare.validate().is_ok() {
            now = bare;
        }
    }
    let spec = now.with_computed_schema_hash();
    spec.validate().expect("a valid format");
    spec
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Level(Level),
    Memo(Memo),
}

#[derive(Clone, Debug, PartialEq)]
struct Record {
    value: Value,
    sequence: u64,
    dead: bool,
}

fn level(value: u64) -> Level {
    Level {
        value,
        other: !value,
    }
}

fn memo(value: u64, len: usize) -> Memo {
    Memo {
        key: (value % 5) as u16,
        value,
        bytes: (0..len).map(|at| (value as usize ^ at) as u8).collect(),
    }
}

/// The records of `file` in order, each decoded.
fn records(file: &VarlitFile) -> varlit::Result<Vec<Record>> {
    let mut entries = vec![varlit::RecordIndexEntry::EMPTY; 7];
    let (mut scratch, mut all) = (Vec::new(), Vec::new());
    let mut page = file.index_entries(&mut entries)?;
    loop {
        for entry in &entries[..page.filled] {
            let value = match entry.block_id() {
                Level::ID => {
                    let mut out = Level::empty();
                    file.decode_block_into(entry, &mut scratch, &mut out)?;
                    Value::Level(out)
                }
                Memo::ID => {
                    let mut out = Memo::empty();
                    file.decode_block_into(entry, &mut scratch, &mut out)?;
                    Value::Memo(out)
                }
                _ => continue,
            };
            all.push(Record {
                value,
                sequence: entry.sequence(),
                dead: entry.is_dead(),
            });
        }
        match page.next {
            Some(next) => page = file.index_entries_from(next, &mut entries)?,
            None => return Ok(all),
        }
    }
}

fn check(file: &VarlitFile, expected: &[Record], what: &str) {
    let got = records(file).unwrap_or_else(|error| panic!("{what}: {error}"));
    assert_eq!(got, expected, "{what}");
}

/// Every way to open the file shows the committed records.
fn check_opens(spec: FormatSpec, path: &Path, expected: &[Record]) {
    let read = VarlitFile::open_readonly(spec, path).expect("a reader");
    check(&read, expected, "a reader");
    read.verify_all().expect("a sound file");
    let read = VarlitFile::open_readonly_lazy_or_scan(spec, path).expect("a lazy reader");
    check(&read, expected, "a lazy reader");
    let read = VarlitFile::open_readonly_scan(spec, path).expect("a scanning reader");
    check(&read, expected, "a scanning reader");
}

/// The place in `records` of the `index`-th record of a block.
fn place(records: &[Record], fixed: bool, index: usize) -> Option<usize> {
    let of_kind = |record: &Record| matches!(record.value, Value::Level(_)) == fixed;
    (0..records.len())
        .filter(|&at| of_kind(&records[at]))
        .nth(index)
}

fn replace<T: varlit::VarlitReplaceBlock>(
    file: &mut VarlitFile,
    how: u8,
    index: usize,
    block: &T,
) -> varlit::Result<u64> {
    match how % 4 {
        0 => file.replace(index, block),
        1 => file.replace_block(index, block).map(|info| info.sequence),
        2 if T::KIND == BlockKind::Fixed => file.replace_fixed(index, block),
        _ => file.replace_rewrite(index, block),
    }
}

/// Runs one history: two bytes pick the format, and each two after them are an
/// operation and its argument.
pub fn run(data: &[u8]) {
    let [policy, bits, operations @ ..] = data else {
        return;
    };
    let spec = format(*policy, *bits);
    let marker = matches!(spec.commit_policy(), CommitPolicy::TransactionMarker(_));
    let dir = tempfile::tempdir().expect("a scratch directory");
    let path = dir.path().join("replace.varlit");
    let mut file = VarlitFile::create(spec, &path).expect("a new file");
    let (mut now, mut committed) = (Vec::<Record>::new(), 0usize);
    let mut old: Option<(VarlitFile, Vec<Record>)> = None;
    // Whether that reader's generation is still the file's.
    let mut old_is_current = false;
    let mut next = 0u64;

    for operation in operations.as_chunks::<2>().0.iter().take(MAX_OPERATIONS) {
        let [op, arg] = *operation;
        next += 1;
        match op % 10 {
            0 | 1 => {
                let value = if op % 10 == 0 {
                    Value::Level(level(next))
                } else {
                    Value::Memo(memo(next, usize::from(arg) * usize::from(1 + op / 64)))
                };
                let sequence = match &value {
                    Value::Level(block) => file.push(block),
                    Value::Memo(block) => file.push_keyed(block),
                }
                .expect("a push");
                assert!(
                    now.iter().all(|record| record.sequence < sequence),
                    "sequence {sequence} given before"
                );
                now.push(Record {
                    value,
                    sequence,
                    dead: false,
                });
            }
            2 => {
                if marker {
                    file.commit_durable().expect("a commit");
                } else {
                    file.sync().expect("a sync");
                }
                committed = now.len();
                check_opens(spec, &path, &now);
            }
            3 => {
                if marker {
                    now.truncate(committed);
                }
                drop(file);
                file = match arg % 3 {
                    0 => VarlitFile::open(spec, &path),
                    1 => VarlitFile::open_recover(spec, &path),
                    _ => VarlitFile::open_scan(spec, &path),
                }
                .expect("a reopened file");
                committed = now.len();
            }
            4 => {
                // Marking needs a footer to mark, and a settled record.
                let live = usize::from(arg) % now.len().max(1);
                if live < committed
                    && spec.liveness_policy() == LivenessPolicy::FooterFlags
                    && !spec.commit_policy().linked()
                {
                    let mut entries = vec![varlit::RecordIndexEntry::EMPTY; 4096];
                    let page = file.index_entries(&mut entries).expect("the index");
                    let offset = entries[..page.filled]
                        .iter()
                        .find(|entry| entry.sequence() == now[live].sequence)
                        .expect("the record")
                        .record_offset();
                    file.mark_record_dead(offset).expect("a mark");
                    now[live].dead = true;
                    // Made in place, where a reader of this generation sees it.
                    // It has not followed: a later record is not in it.
                    if let Some((_, expected)) = old.as_mut().filter(|_| old_is_current)
                        && let Some(seen) = expected.get_mut(live)
                    {
                        seen.dead = true;
                    }
                }
            }
            5 => {
                old = None;
                if committed == now.len() && !now.is_empty() {
                    file.sync().expect("a sync");
                    let read = VarlitFile::open_readonly(spec, &path).expect("a reader");
                    check(&read, &now, "a reader");
                    old = Some((read, now.clone()));
                    old_is_current = true;
                }
            }
            6 => {
                let before = std::fs::read(&path).expect("the file");
                match file.defragment() {
                    Ok(report) => {
                        old_is_current = false;
                        let dead = now.iter().filter(|record| record.dead).count();
                        assert_eq!(report.records_dropped, dead);
                        committed -= now[..committed].iter().filter(|r| r.dead).count();
                        now.retain(|record| !record.dead);
                    }
                    Err(error) => refused(&path, &before, true, &error),
                }
            }
            _ => {
                let fixed = op & 64 == 0;
                let index = usize::from(arg) % 9;
                let target = place(&now, fixed, index);
                let before = std::fs::read(&path).expect("the file");
                let (value, result) = if fixed {
                    let block = level(next);
                    let result = replace(&mut file, op / 10, index, &block);
                    (Value::Level(block), result)
                } else {
                    // Mostly under its own key: another is refused.
                    let mut block = memo(next, usize::from(arg) * 3);
                    if let (Some(at), true) = (target, arg < 240)
                        && let Value::Memo(was) = &now[at].value
                    {
                        block.key = was.key;
                    }
                    let result = replace(&mut file, op / 10, index, &block);
                    (Value::Memo(block), result)
                };
                match result {
                    Ok(sequence) => {
                        old_is_current = false;
                        let at = target.expect("a record that was replaced is there");
                        // `replace_block` keeps the sequence; the others take
                        // a new one.
                        assert!(
                            sequence == now[at].sequence
                                || now.iter().all(|record| record.sequence < sequence),
                            "a replacement took sequence {sequence}"
                        );
                        now[at] = Record {
                            value,
                            sequence,
                            dead: now[at].dead,
                        };
                    }
                    Err(error) => refused(&path, &before, target.is_some(), &error),
                }
                if committed == now.len() || !marker {
                    check_opens(spec, &path, &now);
                } else {
                    check_opens(spec, &path, &now[..committed]);
                }
            }
        }
        check(&file, &now, "the writer");
        if let Some((read, expected)) = &old {
            check(read, expected, "a reader of an earlier generation");
        }
    }
    if marker {
        file.commit_durable().expect("a commit");
    }
    file.close().expect("a close");
    check_opens(spec, &path, &now);
    let file = VarlitFile::open(spec, &path).expect("a reopened file");
    check(&file, &now, "a reopened file");
    drop((file, old));
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .expect("the directory")
        .map(|entry| entry.expect("an entry").file_name())
        .filter(|name| !name.to_string_lossy().starts_with("replace.varlit"))
        .collect();
    assert!(left.is_empty(), "files left behind: {left:?}");
}

/// A call that refused changed nothing, and refused for what the format or
/// the arguments are.
fn refused(path: &Path, before: &[u8], found: bool, error: &Error) {
    // No record at the index.
    let none = matches!(error, Error::UnexpectedEof) && !found;
    assert!(
        none || matches!(
            error,
            Error::InvalidFormatSpec(_) | Error::ReplacementKeyMismatch { .. }
        ),
        "refused with {error:?}"
    );
    let after = std::fs::read(path).expect("the file");
    assert!(before == after, "a refused call changed the file: {error}");
}

/// A history for each kind of format, for the corpus and the tests.
pub fn seeds() -> Vec<(String, Vec<u8>)> {
    let mut all = Vec::new();
    for policy in [0, 2, 3, 4, 5, 6, 64, 130] {
        for bits in [0, 1, 2, 4, 8, 16, 32, 64, 128, 0x7f, 0xff] {
            let mut data = vec![policy, bits];
            for round in 0..3u8 {
                data.extend([0, 0, 1, 40, 0, 0, 1, 200, 1, 7, 2, 0, 5, 0]);
                data.extend([7, round, 77, round, 17, round, 87, 1 + round, 27, 0, 97, 2]);
                data.extend([4, round * 2, 6, 0, 1, 90, 77, 3, 2, 0, 3, round]);
            }
            all.push((format!("history-{policy}-{bits}"), data));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_history_of_every_format() {
        for (name, data) in super::seeds() {
            println!("{name}");
            super::run(&data);
        }
    }
}

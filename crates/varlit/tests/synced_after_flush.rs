//! What a `sync` covered is not taken for a torn transaction.
//!
//! `flush` and `commit` write a commit marker before any barrier, so the
//! marker cannot say that what precedes it reached the disk. A `sync` after
//! it completes that barrier and appends nothing. Damage to a record it
//! covered is damage: no open may cut it, or the transactions after it, as
//! what a power loss left.

use std::path::Path;

use varlit::{FormatSpec, RecoveryPolicy, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Row {
    id: u64,
    body: [u8; 32],
}

fn row(id: u64) -> Row {
    Row {
        id,
        body: [id as u8 ^ 0x5a; 32],
    }
}

varlit_format! {
    struct Plain {
        magic: b"SYNCFLS1";
        version: 1;
        endian: little;
        integrity: crc32_with_header;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        blocks: [Row];
    }
}

varlit_format! {
    struct Single {
        magic: b"SYNCFLS2";
        version: 1;
        endian: little;
        integrity: crc32_with_header;
        index: block_offset_chain;
        commit: transaction_marker(on_flush, single_barrier);
        blocks: [Row];
    }
}

varlit_format! {
    struct Linked {
        magic: b"SYNCFLS3";
        version: 1;
        endian: little;
        integrity: crc32_with_header;
        index: block_offset_chain;
        commit: transaction_marker(on_flush, linked);
        blocks: [Row];
    }
}

const ROWS: u64 = 9;
/// Odd, and small against a 32-byte header.
const STEP: usize = 3;

/// How the file ends after its three flushed transactions.
#[derive(Clone, Copy, Debug)]
enum Ending {
    /// One `sync` over all of them.
    Synced,
    /// The last of them by `commit_durable`.
    Durable,
    /// A `sync`, then one more flushed transaction no barrier covered.
    FlushedAfter,
}

struct Written {
    offsets: Vec<u64>,
    /// The end of what the last barrier covered.
    synced: usize,
}

fn write(spec: FormatSpec, path: &Path, ending: Ending) -> varlit::Result<Written> {
    let mut file = VarlitFile::create(spec, path)?;
    let mut offsets = Vec::new();
    for id in 0..ROWS {
        offsets.push(file.push_info(&row(id))?.record_offset);
        if id + 1 == ROWS && matches!(ending, Ending::Durable) {
            file.commit_durable()?;
        } else if id % 3 == 2 {
            file.flush()?;
        }
    }
    file.sync()?;
    let synced = usize::try_from(std::fs::metadata(path)?.len()).unwrap();
    if matches!(ending, Ending::FlushedAfter) {
        for id in ROWS..ROWS + 3 {
            offsets.push(file.push_info(&row(id))?.record_offset);
        }
        file.flush()?;
    }
    drop(file);
    Ok(Written { offsets, synced })
}

type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
const OPENS: [(&str, Open); 6] = [
    ("open", |spec, path| VarlitFile::open(spec, path)),
    ("open_scan", |spec, path| VarlitFile::open_scan(spec, path)),
    ("open_lazy_or_scan", |spec, path| {
        VarlitFile::open_lazy_or_scan(spec, path)
    }),
    ("open_recover", |spec, path| {
        VarlitFile::open_recover(spec, path)
    }),
    ("open_recover, truncate_tail", |spec, path| {
        VarlitFile::open_recover(
            spec.with_recovery_policy(RecoveryPolicy::TruncateTail),
            path,
        )
    }),
    ("open_readonly", |spec, path| {
        VarlitFile::open_readonly(spec, path)
    }),
];

/// Every byte of what the barrier covered is damaged in turn. An open either
/// refuses the file and leaves it as it was, or shows every record the
/// barrier covered, the damaged one as an error; none cuts or hides them.
fn damage_everything_synced(name: &str, spec: FormatSpec, ending: Ending) -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("damaged");
    let written = write(spec, &path, ending)?;
    let whole = std::fs::read(&path)?;
    let log = usize::try_from(written.offsets[0]).unwrap();
    let (mut refused, mut accepted) = (0, 0);
    for at in (log..written.synced).step_by(STEP) {
        for (route, open) in OPENS {
            let context = format!("{name} {ending:?} {route}, byte {at}");
            let mut damaged = whole.clone();
            damaged[at] ^= 0x41;
            std::fs::write(&path, &damaged)?;
            match open(spec, &path) {
                Ok(file) => {
                    accepted += 1;
                    let mut read = Row::empty();
                    for (id, offset) in written.offsets[..ROWS as usize].iter().enumerate() {
                        let hit = (*offset as usize..*offset as usize + record_len(&written))
                            .contains(&at);
                        match file.read_block_at::<Row>(*offset, &mut Vec::new(), &mut read) {
                            Ok(_) if !hit => assert_eq!(read, row(id as u64), "{context}"),
                            Ok(_) => panic!("{context}: the damaged record was read"),
                            Err(_) => assert!(hit, "{context}: record {id} is lost"),
                        }
                    }
                }
                Err(_) => refused += 1,
            }
            assert!(
                std::fs::read(&path)?.get(log..written.synced)
                    == Some(&damaged[log..written.synced]),
                "{context}: synced bytes were cut or changed"
            );
        }
    }
    assert!(refused > 0 && accepted > 0, "{name}: {refused} {accepted}");
    Ok(())
}

/// Two records of one transaction follow each other.
fn record_len(written: &Written) -> usize {
    usize::try_from(written.offsets[1] - written.offsets[0]).unwrap()
}

fn every_ending(name: &str, spec: FormatSpec) -> varlit::Result<()> {
    for ending in [Ending::Synced, Ending::Durable, Ending::FlushedAfter] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("whole");
        let written = write(spec, &path, ending)?;
        for (route, open) in OPENS {
            let file = open(spec, &path)?;
            let mut read = Row::empty();
            for (id, offset) in written.offsets[..ROWS as usize].iter().enumerate() {
                file.read_block_at::<Row>(*offset, &mut Vec::new(), &mut read)?;
                assert_eq!(read, row(id as u64), "{name} {ending:?} {route}");
            }
        }
        damage_everything_synced(name, spec, ending)?;
    }
    Ok(())
}

#[test]
fn damage_to_what_a_barrier_covered_is_not_cut_or_hidden() -> varlit::Result<()> {
    every_ending("plain", Plain::spec())
}

#[test]
fn damage_to_what_a_barrier_covered_is_not_cut_or_hidden_with_one_barrier() -> varlit::Result<()> {
    every_ending("single_barrier", Single::spec())
}

#[test]
fn damage_to_what_a_barrier_covered_is_not_cut_or_hidden_when_linked() -> varlit::Result<()> {
    every_ending("linked", Linked::spec())
}

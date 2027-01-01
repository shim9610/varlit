//! What a whole-file rewrite leaves when the step after its publication
//! fails.
//!
//! `replace_rewrite` and `defragment` write a new generation beside the file
//! and rename it into place. The rename is the publication; the sync of the
//! parent directory that makes it durable comes after it. A failure of that
//! sync is not a failure of the rewrite: the path already names the new
//! generation, so the error has to say so and the writer has to continue on
//! the file the path names. A publication whose outcome is unknown is the
//! other case: the writer cannot know which generation it holds and must
//! stop.

#![cfg(feature = "__test-fault-injection")]

use std::path::Path;
use std::sync::Mutex;

use varlit::{Error, FormatSpec, IntegrityVerification, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Tick {
    step: u64,
}

varlit_format! {
    struct Plain {
        magic: b"GPUBPLN1";
        version: 1;
        endian: little;
        integrity: crc32;
        log_storage: linear;
        blocks: [Tick];
    }
}

varlit_format! {
    struct Live {
        magic: b"GPUBLIV1";
        version: 1;
        endian: little;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Tick];
    }
}

// The injected failures are counted per process.
static FAULTS: Mutex<()> = Mutex::new(());

fn ticks(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out = Vec::new();
    let mut page = vec![Tick { step: 0 }; 4];
    let mut payload = Vec::new();
    let mut from = None;
    loop {
        let got = match from {
            None => file.blocks::<Tick>(&mut payload, &mut page)?,
            Some(from) => file.blocks_from::<Tick>(from, &mut payload, &mut page)?,
        };
        out.extend(page[..got.filled].iter().map(|tick| tick.step));
        match got.next {
            Some(next) => from = Some(next),
            None => return Ok(out),
        }
    }
}

/// What the path shows to a reader that verifies every record as it opens.
fn published(spec: FormatSpec, path: &Path) -> varlit::Result<Vec<u64>> {
    let verifying = spec.with_read_limits(
        spec.read_limits()
            .with_integrity_verification(IntegrityVerification::AtOpen),
    );
    let file = VarlitFile::open_readonly(verifying, path)?;
    file.verify_all()?;
    let seen = ticks(&file)?;
    assert_eq!(ticks(&VarlitFile::open_readonly_scan(spec, path)?)?, seen);
    assert_eq!(
        ticks(&VarlitFile::open_readonly_lazy_or_scan(spec, path)?)?,
        seen
    );
    Ok(seen)
}

fn names(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        // The writer's lock file lives beside the data file.
        .filter(|name| !name.ends_with(".lock"))
        .collect();
    names.sort();
    names
}

/// A plain file of ticks 1, 2, 3, synced.
fn plain(path: &Path) -> varlit::Result<VarlitFile> {
    let mut file = VarlitFile::create(Plain::spec(), path)?;
    for step in 1..=3 {
        file.push(&Tick { step })?;
    }
    file.sync()?;
    Ok(file)
}

/// A liveness file of ticks 1..=4 in two commits, with 2 and 3 dead.
fn live(path: &Path) -> varlit::Result<VarlitFile> {
    let mut file = VarlitFile::create(Live::spec(), path)?;
    let mut offsets = Vec::new();
    for step in 1..=4 {
        offsets.push(file.push_info(&Tick { step })?.record_offset);
        if step % 2 == 0 {
            file.commit_durable()?;
        }
    }
    file.mark_record_dead(offsets[1])?;
    file.mark_record_dead(offsets[2])?;
    file.commit_durable()?;
    Ok(file)
}

#[test]
fn a_whole_file_replacement_published_before_a_failed_parent_sync_is_kept() -> varlit::Result<()> {
    let _faults = FAULTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("rewrite.varlit");
    let mut file = plain(&path)?;
    let before = std::fs::read(&path)?;

    VarlitFile::inject_parent_sync_failures(1);
    match file.replace_rewrite(1, &Tick { step: 20 }) {
        Err(Error::PublishedButParentSyncPending { path: named, .. }) => {
            assert!(named.ends_with("varlit"), "{named}");
        }
        other => panic!("{other:?}"),
    }

    // The path names the new generation, and nothing else is left beside it.
    assert!(std::fs::read(&path)? != before);
    assert_eq!(published(Plain::spec(), &path)?, [1, 20, 3]);
    assert_eq!(names(&path), ["rewrite.varlit"]);

    // The handle reads and appends to the file the path names.
    assert_eq!(ticks(&file)?, [1, 20, 3]);
    file.push(&Tick { step: 4 })?;
    file.sync()?;
    assert_eq!(published(Plain::spec(), &path)?, [1, 20, 3, 4]);

    // The failure was the one injected: the same call now succeeds.
    file.replace_rewrite(0, &Tick { step: 10 })?;
    assert_eq!(ticks(&file)?, [10, 20, 3, 4]);
    drop(file);
    assert_eq!(published(Plain::spec(), &path)?, [10, 20, 3, 4]);
    Ok(())
}

#[test]
fn a_defragment_published_before_a_failed_parent_sync_is_kept() -> varlit::Result<()> {
    let _faults = FAULTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("defragment.varlit");
    let mut file = live(&path)?;
    let before = std::fs::read(&path)?;
    // A dead record stays in the file, and in what it shows, until a
    // defragment drops it.
    assert_eq!(ticks(&file)?, [1, 2, 3, 4]);

    VarlitFile::inject_parent_sync_failures(1);
    match file.defragment() {
        Err(Error::PublishedButParentSyncPending { path: named, .. }) => {
            assert!(named.ends_with("varlit"), "{named}");
        }
        other => panic!("{:?}", other.map(drop)),
    }

    // The dead records are gone from the file the path names.
    let after = std::fs::read(&path)?;
    assert!(after.len() < before.len());
    assert_eq!(published(Live::spec(), &path)?, [1, 4]);
    assert_eq!(names(&path), ["defragment.varlit"]);

    assert_eq!(ticks(&file)?, [1, 4]);
    file.push(&Tick { step: 5 })?;
    file.commit_durable()?;
    assert_eq!(published(Live::spec(), &path)?, [1, 4, 5]);

    // Nothing is dead any more, so a second pass drops nothing.
    let report = file.defragment()?;
    assert_eq!(report.records_dropped, 0);
    drop(file);
    assert_eq!(published(Live::spec(), &path)?, [1, 4, 5]);
    let writer = VarlitFile::open(Live::spec(), &path)?;
    assert_eq!(ticks(&writer)?, [1, 4, 5]);
    Ok(())
}

/// After a publication of unknown outcome the writer refuses everything and
/// the new generation is kept beside the file for whoever reconciles them.
fn assert_stopped(
    file: &mut VarlitFile,
    spec: FormatSpec,
    path: &Path,
    before: &[u8],
    expected: &[u64],
) -> varlit::Result<()> {
    assert!(std::fs::read(path)? == before, "the file changed");
    let beside = names(path);
    assert_eq!(beside.len(), 2, "{beside:?}");
    assert!(
        beside.iter().any(|name| name.contains(".rewrite.")),
        "{beside:?}"
    );
    assert!(matches!(
        file.push(&Tick { step: 77 }),
        Err(Error::WriterPoisoned(_))
    ));
    assert!(matches!(
        file.replace_rewrite(0, &Tick { step: 77 }),
        Err(Error::WriterPoisoned(_))
    ));
    assert!(matches!(
        file.defragment().map(drop),
        Err(Error::WriterPoisoned(_))
    ));
    assert!(std::fs::read(path)? == before, "a refused call wrote");
    assert_eq!(published(spec, path)?, expected);
    Ok(())
}

#[test]
fn a_whole_file_replacement_of_unknown_outcome_stops_the_writer() -> varlit::Result<()> {
    let _faults = FAULTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("rewrite.varlit");
    let mut file = plain(&path)?;
    let before = std::fs::read(&path)?;

    VarlitFile::inject_replace_indeterminate_failures(1);
    match file.replace_rewrite(1, &Tick { step: 20 }) {
        Err(Error::ReplacePublicationIndeterminate { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert_stopped(&mut file, Plain::spec(), &path, &before, &[1, 2, 3])
}

#[test]
fn a_defragment_of_unknown_outcome_stops_the_writer() -> varlit::Result<()> {
    let _faults = FAULTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("defragment.varlit");
    let mut file = live(&path)?;
    let before = std::fs::read(&path)?;

    VarlitFile::inject_replace_indeterminate_failures(1);
    match file.defragment() {
        Err(Error::ReplacePublicationIndeterminate { .. }) => {}
        other => panic!("{:?}", other.map(drop)),
    }
    assert_stopped(&mut file, Live::spec(), &path, &before, &[1, 2, 3, 4])
}

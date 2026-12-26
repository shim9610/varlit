//! A copy-on-write replacement keeps the single-writer lock on the object it
//! publishes from the moment the object takes the writer's pathname.
//!
//! A replacement (`replace_block`, `replace_rewrite`, `replace_fixed`,
//! `defragment`) renames its temp over the writer's path and then reopens the
//! path. The object lock used to be taken on the reopened handle, after the
//! rename (on Windows, from before `ReplaceFileW`, which needs the temp
//! closed): in between, the published object was the writer's file and was
//! not locked. A second writer that opened it through a hard link in that
//! window (whose path-derived marker is a different file) acquired it while
//! the first writer was alive, and the first writer's rebind then failed with
//! `PublishedButRebindFailed` and poisoned it.
//!
//! The window is a few instructions wide, so the tests do not race it: the
//! `__test-fault-injection` publication-window hook runs exactly there and
//! makes the second writer's attempt. Hard links need NTFS on Windows, which
//! the test directory is on wherever these tests run.

#![cfg(feature = "__test-fault-injection")]
#![allow(unexpected_cfgs)]

use std::path::Path;
use std::sync::Mutex;

use varlit::{Error, VarlitBlock, varlit_format};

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

// Writes a record footer, so `replace_block` and `defragment` serve it.
varlit_format! {
    pub struct Footered {
        magic: b"VWLGF";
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

// No footer: `replace_fixed` for the fixed block, `replace_rewrite` otherwise.
// Both are refused on a file with a log region, so this format keeps the
// append log.
varlit_format! {
    pub struct Plain {
        magic: b"VWLGP";
        version: 1;
        endian: little;
        schema_hash: computed;
        log_storage: linear;
        integrity: crc32;
        index: scan_on_open;
        commit: none;
        blocks: [Reading, Note];
    }
}

/// What the second writer's open answered inside the window, as text so the
/// hook can be a plain `fn`. `None` until the hook runs.
static SECOND_WRITER: Mutex<Option<String>> = Mutex::new(None);
/// The spec the second writer opens with, set by each test before it arms
/// the hook.
static SECOND_SPEC: Mutex<Option<varlit::FormatSpec>> = Mutex::new(None);

const ALIAS_NAME: &str = "alias.varlit";

/// A second writer, between the rename and the first writer's reopen, opens
/// the published object through a fresh hard link to the writer's path.
fn open_a_second_writer_through_a_hard_link(point: &'static str, path: &Path) {
    if point != "replace.published" {
        return;
    }
    let alias = path
        .parent()
        .expect("the path has a parent directory")
        .join(ALIAS_NAME);
    std::fs::hard_link(path, &alias).expect("link the published object");
    let spec = SECOND_SPEC
        .lock()
        .expect("spec lock")
        .expect("the test set the spec");
    let answer = match varlit::VarlitWriter::open(spec, &alias) {
        Ok(writer) => {
            drop(writer);
            String::from("acquired")
        }
        Err(error) => format!("{error:?}"),
    };
    *SECOND_WRITER.lock().expect("answer lock") = Some(answer);
}

/// Clears this thread's hook when the test leaves, pass or fail.
struct HookGuard;

impl HookGuard {
    fn arm(hook: fn(&'static str, &Path)) -> Self {
        varlit::VarlitFile::set_publication_window_hook(Some(hook));
        Self
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        varlit::VarlitFile::set_publication_window_hook(None);
    }
}

/// The statics are shared, so the tests take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn build(spec: varlit::FormatSpec, footered: bool, path: &Path) -> varlit::Result<Vec<u64>> {
    let mut writer = varlit::VarlitWriter::create(spec, path)?;
    let mut offsets = Vec::new();
    writer.push(&Note {
        text: String::from("note"),
    })?;
    for value in 0..4 {
        offsets.push(writer.push_info(&Reading { value })?.record_offset);
    }
    if footered {
        writer.commit()?;
    } else {
        writer.flush()?;
    }
    writer.sync()?;
    drop(writer);
    Ok(offsets)
}

fn assert_no_second_writer_during_publication(
    spec: varlit::FormatSpec,
    footered: bool,
    replace: impl FnOnce(&mut varlit::VarlitWriter, &[u64]) -> varlit::Result<()>,
) -> varlit::Result<()> {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *SECOND_WRITER.lock().expect("answer lock") = None;
    *SECOND_SPEC.lock().expect("spec lock") = Some(spec);
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("writer.varlit");
    let offsets = build(spec, footered, &path)?;

    let mut writer = varlit::VarlitWriter::open(spec, &path)?;
    let result = {
        let _hook = HookGuard::arm(open_a_second_writer_through_a_hard_link);
        replace(&mut writer, &offsets)
    };

    let answer = SECOND_WRITER
        .lock()
        .expect("answer lock")
        .take()
        .expect("the hook did not run: the fixture proves nothing");
    assert!(
        answer.starts_with("WriterLockHeld"),
        "a second writer opened the published generation while the first was alive: {answer}",
    );
    result.expect("the replacement publishes and the writer keeps its file");
    // The writer goes on writing to what it published, and still holds it.
    writer.push(&Reading { value: 7 })?;
    writer.sync()?;
    let refused = varlit::VarlitWriter::open(spec, directory.path().join(ALIAS_NAME))
        .expect_err("the published generation stays locked after the rebind");
    assert!(
        matches!(refused, Error::WriterLockHeld(_)),
        "expected WriterLockHeld, got {refused:?}",
    );
    drop(writer);
    // Released on drop: the file opens for writing straight away.
    drop(varlit::VarlitWriter::open(spec, &path)?);
    Ok(())
}

#[test]
fn replace_block_keeps_the_published_generation_locked() -> varlit::Result<()> {
    assert_no_second_writer_during_publication(Footered::spec(), true, |writer, _| {
        writer
            .replace_block(
                0,
                &Note {
                    text: String::from("a much longer replacement"),
                },
            )
            .map(|_| ())
    })
}

#[test]
fn defragment_keeps_the_published_generation_locked() -> varlit::Result<()> {
    assert_no_second_writer_during_publication(Footered::spec(), true, |writer, offsets| {
        writer.mark_record_dead(offsets[1])?;
        writer.commit()?;
        writer.defragment().map(|_| ())
    })
}

#[test]
fn replace_rewrite_keeps_the_published_generation_locked() -> varlit::Result<()> {
    assert_no_second_writer_during_publication(Plain::spec(), false, |writer, _| {
        writer
            .replace_rewrite(
                0,
                &Note {
                    text: String::from("a much longer replacement"),
                },
            )
            .map(|_| ())
    })
}

#[test]
fn replace_fixed_keeps_the_published_generation_locked() -> varlit::Result<()> {
    assert_no_second_writer_during_publication(Plain::spec(), false, |writer, _| {
        writer.replace_fixed(1, &Reading { value: 99 }).map(|_| ())
    })
}

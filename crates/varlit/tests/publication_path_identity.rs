//! A publication must act on the file object it created, not on whatever its
//! pathname names a moment later.
//!
//! Two places used a pathname twice and trusted it to name the same object
//! both times:
//!
//! * a keyed merge or compaction created its rewrite temp exclusively, closed
//!   it, and opened the same name again to write the output. A name swapped in
//!   between for a symbolic link to another file had that file truncated and
//!   rewritten;
//! * a replacement (`replace_block`, `replace_rewrite`, `replace_fixed`,
//!   `defragment`) renamed its temp over the writer's path and then reopened
//!   the path. A different file of the same format renamed there in between
//!   became the writer's file, lock and all, and was written to.
//!
//! Both windows are a few instructions wide, so the tests do not race them.
//! The `__test-fault-injection` publication-window hook runs at the exact point
//! between the two uses and changes the directory entry there.

#![cfg(all(unix, feature = "__test-fault-injection"))]
#![allow(unexpected_cfgs)]

use std::path::Path;

use varlit::{Error, VarlitBlock, VarlitEmpty, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 711, version = 1, kind = "variable", key = "key")]
struct KeyedValue {
    #[varlit(field_id = 1)]
    key: u64,
    #[varlit(field_id = 2)]
    payload: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 712, version = 1, kind = "variable")]
struct KeyedOp {
    #[varlit(field_id = 1)]
    rename_to: String,
}

impl varlit::VarlitMerge for KeyedValue {
    type Op = KeyedOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.payload = op.rename_to;
        Ok(())
    }
}

varlit_format! {
    pub struct KeyedFormat {
        magic: b"VPIDK";
        version: 1;
        endian: little;
        blocks: [KeyedValue, KeyedOp];
    }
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

fn write_keyed_input(path: &Path, keys: u64, tag: &str) -> varlit::Result<()> {
    let mut file = KeyedFormat::create(path)?;
    for key in 0..keys {
        file.push(&KeyedValue {
            key,
            payload: format!("{tag}-{key}"),
        })?;
    }
    file.flush()?;
    Ok(())
}

/// Every name in `directory` that is neither a test input nor a lock marker of
/// one, sorted.
fn names(directory: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

const VICTIM_NAME: &str = "victim.bin";
const VICTIM_BYTES: &[u8] = b"bytes that belong to somebody else and must stay as they are\n";
const MOVED_ASIDE_NAME: &str = "moved-aside";

/// What someone who can rename entries in the output's directory does between
/// the temp's creation and its use: moves the temp aside and leaves a symbolic
/// link to another file under its name.
fn swap_rewrite_temp_for_a_link_to_the_victim(point: &'static str, temp: &Path) {
    if point != "rewrite_temp.created" {
        return;
    }
    let directory = temp.parent().expect("the temp has a parent directory");
    std::fs::rename(temp, directory.join(MOVED_ASIDE_NAME)).expect("move the temp aside");
    std::os::unix::fs::symlink(directory.join(VICTIM_NAME), temp)
        .expect("link the victim under the temp's name");
}

fn assert_swapped_rewrite_temp_is_refused(
    run: impl Fn(&Path, &Path, &Path) -> varlit::Result<()>,
    output_exists: bool,
) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let base = directory.path().join("base.varlit");
    let delta = directory.path().join("delta.varlit");
    let output = directory.path().join("output.varlit");
    let victim = directory.path().join(VICTIM_NAME);
    write_keyed_input(&base, 8, "base")?;
    write_keyed_input(&delta, 4, "delta")?;
    std::fs::write(&victim, VICTIM_BYTES)?;
    if output_exists {
        write_keyed_input(&output, 2, "previous")?;
    }
    let output_before = std::fs::read(&output).ok();

    let result = {
        let _hook = HookGuard::arm(swap_rewrite_temp_for_a_link_to_the_victim);
        run(&base, &delta, &output)
    };

    assert_eq!(
        std::fs::read(&victim)?,
        VICTIM_BYTES,
        "the file the swapped name pointed at was written through the link",
    );
    assert!(
        directory.path().join(MOVED_ASIDE_NAME).exists(),
        "the hook did not run: the fixture proves nothing",
    );
    let error = result.expect_err("a rewrite temp whose name was swapped must not be published");
    assert!(
        matches!(&error, Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound),
        "expected the refusal to publish a name that stopped naming the temp, got {error:?}",
    );
    assert_eq!(
        std::fs::read(&output).ok(),
        output_before,
        "a refused merge must leave the output as it was",
    );
    assert!(
        !std::fs::symlink_metadata(&output).is_ok_and(|metadata| metadata.is_symlink()),
        "the link was published as the output",
    );
    let leftovers: Vec<String> = names(directory.path())?
        .into_iter()
        .filter(|name| name.contains(".rewrite."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "the refused merge left rewrite artifacts behind: {leftovers:?}",
    );

    // The refusal is not sticky: the same call works once nothing interferes.
    run(&base, &delta, &output)?;
    let merged = KeyedFormat::open_readonly(&output)?;
    let values = merged.keyed_blocks::<KeyedValue>()?;
    assert_eq!(values.len(), 8);
    let mut value = KeyedValue::empty();
    assert!(values.get(&3, &mut value)?);
    assert_eq!(value.payload, "delta-3");
    assert_eq!(std::fs::read(&victim)?, VICTIM_BYTES);
    Ok(())
}

#[test]
fn merge_does_not_write_through_a_swapped_rewrite_temp_name() -> varlit::Result<()> {
    assert_swapped_rewrite_temp_is_refused(
        |base, delta, output| {
            varlit::merge_keyed_files::<KeyedValue, _>(KeyedFormat::spec(), base, &[delta], output)
        },
        false,
    )
}

#[test]
fn merge_over_an_existing_output_does_not_write_through_a_swapped_rewrite_temp_name()
-> varlit::Result<()> {
    assert_swapped_rewrite_temp_is_refused(
        |base, delta, output| {
            varlit::merge_keyed_files::<KeyedValue, _>(KeyedFormat::spec(), base, &[delta], output)
        },
        true,
    )
}

#[test]
fn compaction_does_not_write_through_a_swapped_rewrite_temp_name() -> varlit::Result<()> {
    assert_swapped_rewrite_temp_is_refused(
        |base, delta, output| {
            varlit::compact_keyed_files::<KeyedValue, _>(
                KeyedFormat::spec(),
                base,
                &[delta],
                output,
            )
        },
        false,
    )
}

// ---------------------------------------------------------------------------
// Replacement: the writer must follow the object it published.
// ---------------------------------------------------------------------------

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

// Writes a record footer, so `replace_block` and `defragment` serve it. Their
// rebind writes the liveness bit and the published end at once.
varlit_format! {
    pub struct Footered {
        magic: b"VPIDF";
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
// Both are refused on a file with a log region, which a computed hash gives a
// new file by default, so this format keeps the append log.
varlit_format! {
    pub struct Plain {
        magic: b"VPIDP";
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

const DECOY_NAME: &str = "decoy.varlit";

/// What someone who can rename entries in the writer's directory does between
/// the publication and the writer's reopen: renames another file of the same
/// format over the path.
fn swap_published_path_for_the_decoy(point: &'static str, path: &Path) {
    if point != "replace.published" {
        return;
    }
    let directory = path.parent().expect("the path has a parent directory");
    std::fs::rename(directory.join(DECOY_NAME), path).expect("rename the decoy over the path");
}

fn build(
    spec: varlit::FormatSpec,
    footered: bool,
    path: &Path,
    base: u64,
) -> varlit::Result<Vec<u64>> {
    let mut writer = varlit::VarlitWriter::create(spec, path)?;
    let mut offsets = Vec::new();
    writer.push(&Note {
        text: format!("note {base}"),
    })?;
    for value in base..base + 4 {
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

fn assert_writer_refuses_a_swapped_published_path(
    spec: varlit::FormatSpec,
    footered: bool,
    replace: impl FnOnce(&mut varlit::VarlitWriter, &[u64]) -> varlit::Result<()>,
) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("writer.varlit");
    let decoy = directory.path().join(DECOY_NAME);
    let offsets = build(spec, footered, &path, 0)?;
    // Same format and a valid file, so the header check the reopen always made
    // cannot tell it from the replacement.
    build(spec, footered, &decoy, 100)?;
    let decoy_bytes = std::fs::read(&decoy)?;

    let mut writer = varlit::VarlitWriter::open(spec, &path)?;
    let result = {
        let _hook = HookGuard::arm(swap_published_path_for_the_decoy);
        replace(&mut writer, &offsets)
    };

    assert!(
        !decoy.exists(),
        "the hook did not run: the fixture proves nothing",
    );
    assert_eq!(
        std::fs::read(&path)?,
        decoy_bytes,
        "the writer wrote to the file that was renamed over its path",
    );
    let error = result.expect_err("the writer must not rebind to a different file object");
    let Error::PublishedButRebindFailed { source, .. } = &error else {
        panic!("expected PublishedButRebindFailed, got {error:?}");
    };
    assert!(
        matches!(&**source, Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound),
        "expected the refusal of a path that stopped naming the replacement, got {source:?}",
    );
    let poisoned = writer
        .push(&Reading { value: 7 })
        .expect_err("a writer that could not rebind must be poisoned");
    assert!(
        matches!(poisoned, Error::WriterPoisoned(_)),
        "expected WriterPoisoned, got {poisoned:?}",
    );
    drop(writer);
    assert_eq!(
        std::fs::read(&path)?,
        decoy_bytes,
        "dropping the poisoned writer wrote to the file that was renamed over its path",
    );
    // Nothing of the writer's claim is left on the substituted file: it opens
    // for writing straight away.
    drop(varlit::VarlitWriter::open(spec, &path)?);
    Ok(())
}

#[test]
fn replace_block_does_not_rebind_to_a_swapped_path() -> varlit::Result<()> {
    assert_writer_refuses_a_swapped_published_path(Footered::spec(), true, |writer, _| {
        writer
            .replace_block(
                0,
                &Note {
                    text: "a much longer replacement".into(),
                },
            )
            .map(|_| ())
    })
}

#[test]
fn defragment_does_not_rebind_to_a_swapped_path() -> varlit::Result<()> {
    assert_writer_refuses_a_swapped_published_path(Footered::spec(), true, |writer, offsets| {
        writer.mark_record_dead(offsets[1])?;
        writer.commit()?;
        writer.defragment().map(|_| ())
    })
}

#[test]
fn replace_rewrite_does_not_rebind_to_a_swapped_path() -> varlit::Result<()> {
    assert_writer_refuses_a_swapped_published_path(Plain::spec(), false, |writer, _| {
        writer
            .replace_rewrite(
                0,
                &Note {
                    text: "a much longer replacement".into(),
                },
            )
            .map(|_| ())
    })
}

#[test]
fn replace_fixed_does_not_rebind_to_a_swapped_path() -> varlit::Result<()> {
    assert_writer_refuses_a_swapped_published_path(Plain::spec(), false, |writer, _| {
        writer.replace_fixed(1, &Reading { value: 99 }).map(|_| ())
    })
}

/// The check compares objects, not names: an undisturbed replacement still
/// rebinds, and the writer goes on appending to what it published.
#[test]
fn an_undisturbed_replacement_still_rebinds() -> varlit::Result<()> {
    fn observe_only(_: &'static str, _: &Path) {}
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("writer.varlit");
    build(Footered::spec(), true, &path, 0)?;
    let mut writer = varlit::VarlitWriter::open(Footered::spec(), &path)?;
    let _hook = HookGuard::arm(observe_only);
    writer.replace_block(
        0,
        &Note {
            text: "a much longer replacement".into(),
        },
    )?;
    writer.push(&Reading { value: 4 })?;
    writer.commit()?;
    writer.sync()?;
    drop(writer);
    drop(varlit::VarlitFile::open_readonly(Footered::spec(), &path)?);
    Ok(())
}

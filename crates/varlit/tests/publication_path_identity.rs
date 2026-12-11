//! A keyed merge or compaction must write the file object it created, not
//! whatever its temporary name names a moment later.
//!
//! The merge created its rewrite temp exclusively, closed it, and opened the
//! same name again to write the output. A name swapped in between for a
//! symbolic link to another file had that file truncated and rewritten.
//!
//! The window is a few instructions wide, so the tests do not race it. The
//! `__test-fault-injection` publication-window hook runs at the exact point
//! between the two uses and changes the directory entry there.

#![cfg(all(unix, feature = "__test-fault-injection", feature = "integrity"))]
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

//! The write of the `<file>.lock` marker failing, or its writer dying in it.
//!
//! The marker is diagnostic; the lock itself is the operating system's lock
//! on the file object (`docs/durability-model.md`). But a marker with any
//! byte in it is refused as `WriterLockHeld` under the default policy, so an
//! acquisition that failed must leave none, or the file could not be opened
//! again until somebody cleared a claim nobody holds.
#![cfg(target_os = "linux")]

#[path = "support/io_limit.rs"]
mod io_limit;

use std::path::{Path, PathBuf};

use io_limit::{die_at, is_efbig, isolated, kill_arguments, killed, limited};
use varlit::{Error, VarlitBlock, VarlitFile, WriterLockBreakPolicy, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Plain {
        magic: b"IOLOCKMK";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        blocks: [Reading];
    }
}

// A header longer than a lock marker, and nothing after it.
varlit_format! {
    struct Long {
        magic: b"IOLOCKLG";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: header_tails;
        commit: transaction_marker(on_flush);
        blocks: [Reading];
    }
}

fn values(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out: Vec<Reading> = Vec::new();
    file.decode_blocks_into(&mut out)?;
    Ok(out.iter().map(|reading| reading.value).collect())
}

fn marker_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    name.into()
}

/// Bytes in the marker: `0` when it is empty or absent.
fn marker_len(path: &Path) -> u64 {
    std::fs::metadata(marker_path(path)).map_or(0, |metadata| metadata.len())
}

/// A file with two records, and the length its writer's marker has.
fn build(path: &Path) -> varlit::Result<u64> {
    let mut file = VarlitFile::create(Plain::spec(), path)?;
    let marker = marker_len(path);
    assert!(marker > 0);
    file.push(&Reading { value: 1 })?;
    file.push(&Reading { value: 2 })?;
    file.sync()?;
    file.close()?;
    assert_eq!(marker_len(path), 0, "a release empties the marker");
    Ok(marker)
}

#[test]
fn an_open_whose_marker_cannot_be_written_fails_and_holds_nothing() {
    isolated(
        "an_open_whose_marker_cannot_be_written_fails_and_holds_nothing",
        || failed_markers().expect("the trials"),
    );
}

fn failed_markers() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("open.varlit");
    let marker = build(&path)?;
    for cut in 0..marker {
        let context = format!("cut at {cut} of {marker}");
        let before = std::fs::read(&path)?;
        let opened = limited(cut, || VarlitFile::open(Plain::spec(), &path));
        let error = opened.err().unwrap_or_else(|| panic!("{context}: opened"));
        assert!(is_efbig(&error), "{context}: {error:?}");
        assert_eq!(marker_len(&path), 0, "{context}: a marker was left");
        assert!(
            std::fs::read(&path)? == before,
            "{context}: the file changed"
        );

        // Creating over the file fails before it truncates it.
        let created = limited(cut, || VarlitFile::create(Plain::spec(), &path));
        let error = created
            .err()
            .unwrap_or_else(|| panic!("{context}: created"));
        assert!(is_efbig(&error), "{context}: {error:?}");
        assert_eq!(marker_len(&path), 0, "{context}: a marker was left");
        assert!(
            std::fs::read(&path)? == before,
            "{context}: the file changed"
        );

        // And a path that does not exist is not created.
        let absent = directory.path().join("absent.varlit");
        let created = limited(cut, || VarlitFile::create_new(Plain::spec(), &absent));
        let error = created
            .err()
            .unwrap_or_else(|| panic!("{context}: created"));
        assert!(is_efbig(&error), "{context}: {error:?}");
        assert_eq!(marker_len(&absent), 0, "{context}");
        assert!(!absent.exists(), "{context}");

        // No lock is held: a second handle opens at once, in this process.
        let file = VarlitFile::open(Plain::spec(), &path)?;
        assert_eq!(values(&file)?, [1, 2], "{context}");
        file.close()?;
    }
    // Past the marker the same open succeeds and appends.
    let mut file = VarlitFile::open(Plain::spec(), &path)?;
    file.push(&Reading { value: 3 })?;
    file.sync()?;
    assert_eq!(values(&file)?, [1, 2, 3]);
    Ok(())
}

#[test]
fn a_create_whose_header_cannot_be_written_fails_and_can_be_repeated() {
    isolated(
        "a_create_whose_header_cannot_be_written_fails_and_can_be_repeated",
        || failed_creates().expect("the trials"),
    );
}

/// Every byte of a header alone, and a sample of a file whose create also
/// lays out a log region.
fn failed_creates() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("create.varlit");
    for (spec, sample) in [(Long::spec(), false), (Plain::spec(), true)] {
        let file = VarlitFile::create(spec, &path)?;
        let marker = marker_len(&path);
        // As the create left it: a release may change the file again.
        let len = std::fs::metadata(&path)?.len();
        file.close()?;
        assert!(marker < len, "a create writes {len} bytes");
        let step = if sample { (len - marker) / 12 } else { 1 };
        let mut failures = 0;
        for cut in (marker..len).step_by(usize::try_from(step).expect("a step")) {
            let context = format!("cut at {cut} of {len}");
            std::fs::remove_file(&path)?;
            match limited(cut, || VarlitFile::create(spec, &path)) {
                Ok(file) => drop(file),
                Err(error) => {
                    assert!(is_efbig(&error), "{context}: {error:?}");
                    failures += 1;
                }
            }
            assert_eq!(marker_len(&path), 0, "{context}: a marker was left");
            let mut file = VarlitFile::create(spec, &path)?;
            file.push(&Reading { value: 9 })?;
            file.flush()?;
            file.sync()?;
            file.close()?;
            let file = VarlitFile::open_readonly(spec, &path)?;
            assert_eq!(values(&file)?, [9], "{context}");
        }
        println!("{failures} creates of {len} bytes failed");
        assert!(failures > 0, "no create failed");
    }
    Ok(())
}

/// The child dies in the marker's write. What it leaves is refused by
/// default and taken over by any policy that breaks a stale lock.
#[test]
fn a_process_killed_in_the_marker_write_leaves_a_claim_a_policy_breaks() -> varlit::Result<()> {
    const TEST: &str = "a_process_killed_in_the_marker_write_leaves_a_claim_a_policy_breaks";
    if let Some(arguments) = kill_arguments() {
        die_at(arguments[1].parse().expect("an offset"));
        return VarlitFile::open(Plain::spec(), &arguments[0]).map(drop);
    }
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("killed.varlit");
    let marker = build(&path)?;
    let place = path.to_str().expect("a UTF-8 path");
    // The child writes the marker twice, one byte longer the second time,
    // so the last cut falls in the second write.
    for cut in [0, 1, 13, 14, 19, marker / 2, marker - 2, marker - 1] {
        let context = format!("killed at {cut} of {marker}");
        let before = std::fs::read(&path)?;
        assert!(killed(TEST, &[place, &cut.to_string()]), "{context}");
        assert_eq!(marker_len(&path), cut, "{context}");
        assert!(
            std::fs::read(&path)? == before,
            "{context}: the file changed"
        );
        if cut > 0 {
            assert!(
                matches!(
                    VarlitFile::open(Plain::spec(), &path),
                    Err(Error::WriterLockHeld(_))
                ),
                "{context}"
            );
        }
        let file = VarlitFile::open_with_lock_policy(
            Plain::spec(),
            &path,
            WriterLockBreakPolicy::BreakIfProcessAbsent,
        )?;
        assert_eq!(values(&file)?, [1, 2], "{context}");
        file.close()?;
    }
    Ok(())
}

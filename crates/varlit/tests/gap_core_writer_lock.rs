//! `WriterLockBreakPolicy::BreakIfProcessAbsentAndOlderThan`: a leftover
//! writer lock is broken only when its process is gone *and* the marker is
//! old enough. Either condition alone must leave the lock in place.

#[path = "support/pages.rs"]
mod pages;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use varlit::{Error, VarlitBlock, WriterLockBreakPolicy, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Sample {
    value: u64,
}

varlit_format! {
    pub struct Locked {
        magic: b"GCWLOCK1";
        version: 1;
        endian: little;
        schema_hash: computed;
        blocks: [Sample];
    }
}

const HOUR: Duration = Duration::from_secs(3_600);
const POLICY: WriterLockBreakPolicy = WriterLockBreakPolicy::BreakIfProcessAbsentAndOlderThan(HOUR);

fn lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    PathBuf::from(lock)
}

fn now_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Leaves the marker a writer of process `process_id` would have left.
fn write_lock(path: &Path, process_id: u32, created_unix_ms: u64) -> Vec<u8> {
    let marker = format!(
        "varve-lock-v1\npid={process_id}\ncreated_unix_ms={created_unix_ms}\ntarget={}\n",
        path.display()
    )
    .into_bytes();
    std::fs::write(lock_path(path), &marker).expect("write lock marker");
    marker
}

/// The id of a process that has already exited.
fn exited_process_id() -> u32 {
    let mut child = Command::new(std::env::current_exe().expect("current exe"))
        .arg("--list")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let id = child.id();
    assert!(child.wait().expect("wait").success());
    id
}

fn build(dir: &Path) -> PathBuf {
    let path = dir.join("locked.varlit");
    let mut file = Locked::create(&path).expect("create");
    file.push(&Sample { value: 5 }).expect("push");
    file.sync().expect("sync");
    drop(file);
    assert!(
        Locked::spec()
            .inspect_writer_lock(&path)
            .expect("inspect")
            .is_none()
    );
    path
}

fn assert_kept(path: &Path, marker: &[u8], what: &str) {
    let data = std::fs::read(path).expect("read data");
    assert!(
        matches!(
            Locked::spec().open_with_lock_policy(path, POLICY),
            Err(Error::WriterLockBreakRefused(_))
        ),
        "{what}: opening must be refused"
    );
    assert!(
        matches!(
            Locked::clear_stale_writer_lock(path, POLICY),
            Err(Error::WriterLockBreakRefused(_))
        ),
        "{what}: clearing must be refused"
    );
    assert_eq!(
        std::fs::read(lock_path(path)).expect("read lock"),
        marker,
        "{what}: the marker is untouched"
    );
    assert!(
        std::fs::read(path).expect("read data") == data,
        "{what}: the file is untouched"
    );
}

#[test]
fn a_lock_of_a_live_process_is_kept_however_old() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = build(dir.path());
    let marker = write_lock(&path, std::process::id(), 0);
    assert_kept(&path, &marker, "live and old");
    let marker = write_lock(&path, std::process::id(), now_ms());
    assert_kept(&path, &marker, "live and young");
}

#[test]
fn a_young_lock_of_an_absent_process_is_kept() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = build(dir.path());
    let marker = write_lock(&path, exited_process_id(), now_ms());
    assert_kept(&path, &marker, "absent and young");
    // Just under the age.
    let marker = write_lock(
        &path,
        exited_process_id(),
        now_ms() - (HOUR.as_millis() as u64 - 60_000),
    );
    assert_kept(&path, &marker, "absent and almost old enough");
}

#[test]
fn an_old_lock_of_an_absent_process_is_broken() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = build(dir.path());

    write_lock(
        &path,
        exited_process_id(),
        now_ms() - HOUR.as_millis() as u64 - 1_000,
    );
    {
        let mut file = Locked::spec().open_with_lock_policy(&path, POLICY)?;
        let info = Locked::spec()
            .inspect_writer_lock(&path)?
            .expect("the new writer's lock");
        assert_eq!(info.process_id, std::process::id());
        file.push(&Sample { value: 6 })?;
        file.sync()?;
    }
    assert_eq!(Locked::spec().inspect_writer_lock(&path)?, None);
    let samples = crate::pages::all_blocks!(Locked::open_readonly(&path)?, Sample)?;
    assert_eq!(samples.0, [Sample { value: 5 }, Sample { value: 6 }]);

    // The same decision without opening the data file.
    write_lock(&path, exited_process_id(), 0);
    Locked::clear_stale_writer_lock(&path, POLICY)?;
    assert_eq!(Locked::spec().inspect_writer_lock(&path)?, None);
    Ok(())
}

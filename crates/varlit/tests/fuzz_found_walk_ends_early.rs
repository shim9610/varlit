//! A damaged payload length inside the log, in a file that is opened from an
//! anchor. The open does not read the damaged record, so the checks of the
//! records are what finds it: `verify_all` and the record walk. In a format
//! without record footers a length that runs past the committed end ends the
//! walk as if the file ended there.

use varlit::{
    AnchorPolicy, CommitPolicy, FormatSpec, TransactionMarkerMode, VarlitBlock, VarlitFile,
    varlit_format,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Log {
        magic: b"FZFOUND4";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        blocks: [Reading];
    }
}

/// A file of a hundred readings, a commit after every tenth, whose reading
/// 50 has a payload length 65,536 bytes too long.
fn damaged(policy: CommitPolicy) -> varlit::Result<(FormatSpec, tempfile::TempDir)> {
    let spec = Log::spec()
        .with_commit_policy(policy)
        .with_anchors(AnchorPolicy::every(11, true))
        .with_computed_schema_hash();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("log.varlit");
    let mut file = VarlitFile::create(spec, &path)?;
    let mut sequence = 0;
    for value in 0..100 {
        let info = file.push_info(&Reading { value })?;
        if value == 50 {
            sequence = info.sequence;
        }
        if value % 10 == 9 {
            if matches!(policy, CommitPolicy::None) {
                file.sync()?;
            } else {
                file.commit_durable()?;
            }
        }
    }
    file.close()?;
    let mut bytes = std::fs::read(&path)?;
    let mut start = [0; 16];
    start[0] = 1;
    start[4] = 1;
    start[8..].copy_from_slice(&sequence.to_le_bytes());
    let record = bytes
        .windows(16)
        .position(|window| window == start)
        .expect("reading 50 is stored whole");
    bytes[record + 18] = 1;
    std::fs::write(&path, &bytes)?;
    Ok((spec, dir))
}

fn check(policy: CommitPolicy) -> TestResult {
    let (spec, dir) = damaged(policy)?;
    let path = dir.path().join("log.varlit");
    let Ok(file) = VarlitFile::open_readonly(spec, &path) else {
        // An open that finds the damage has done its part.
        return Ok(());
    };
    let verified = file.verify_all();
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer)?;
    let walked = map.fill().map(|_| ());
    let found = map.entries().len();
    let count = file.record_count()?;
    assert!(
        verified.is_err() && (walked.is_err() || found == count),
        "of {count} records verify_all passed {verified:?}, a walk ended {walked:?} after {found}"
    );
    Ok(())
}

#[test]
fn a_damaged_length_is_reported_in_a_file_of_linked_commits() -> TestResult {
    check(CommitPolicy::TransactionMarker(
        TransactionMarkerMode::ExplicitLinked,
    ))
}

#[test]
fn a_damaged_length_is_reported_in_a_file_with_footers() -> TestResult {
    check(CommitPolicy::TransactionMarker(
        TransactionMarkerMode::Explicit,
    ))
}

#[test]
fn a_damaged_length_is_reported_in_a_file_without_commits() -> TestResult {
    check(CommitPolicy::None)
}

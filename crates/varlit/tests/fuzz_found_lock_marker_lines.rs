//! A lock marker that is zero bytes and then text no varlit writer leaves.

use std::time::Duration;

use varlit::{Error, VarlitBlock, VarlitFile, WriterLockBreakPolicy, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Locked {
        magic: b"FZFOUND6";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        blocks: [Reading];
    }
}

/// The part after the zeros is the end of a marker: at most the rest of one
/// line and the whole lines after it. Lines before those are not.
#[test]
#[ignore = "BUG: a marker of zeros, empty lines and any text counts as one cut short"]
fn zeros_and_then_other_lines_are_not_a_marker_cut_short() {
    let dir = tempfile::tempdir().expect("a directory");
    let path = dir.path().join("locked.varlit");
    let file = VarlitFile::create(Locked::spec(), &path).expect("create");
    file.close().expect("close");
    let lock = dir.path().join("locked.varlit.lock");
    let policy = WriterLockBreakPolicy::BreakIfOlderThan(Duration::from_secs(3600));
    for marker in [&b"\0\n\n\nnotes of someone else\n"[..], b"\0\n\n"] {
        std::fs::write(&lock, marker).expect("write");
        let opened = VarlitFile::open_with_lock_policy(Locked::spec(), &path, policy);
        assert!(
            matches!(opened, Err(Error::WriterLockMalformed(_))),
            "{:?} was removed",
            String::from_utf8_lossy(marker)
        );
        assert_eq!(std::fs::read(&lock).expect("read"), marker);
    }
}

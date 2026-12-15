//! Keyed storage in a format whose record payload limit is below the 1 MiB
//! unit overflow regions are sized in, but holds the ring: a publication
//! that streams past the ring finishes, the file stays bounded, and a ring
//! that may not grow past the limit streams instead.
// The test formats declare `integrity: crc32`.

use std::time::Duration;
use varlit::*;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "name")]
struct Entry {
    #[varlit(field_id = 1)]
    name: String,
    #[varlit(field_id = 2)]
    value: u32,
}

varlit_format! { struct SmallLimit {
    magic: b"KEYSMLIM"; version: 1; endian: little; integrity: crc32;
    limits { record_payload: 70_000; }
    blocks: [Entry];
} }

fn spec() -> FormatSpec {
    SmallLimit::spec().with_keyed_storage(KeyedStorage::IN_PLACE)
}

fn name(n: u32) -> String {
    format!("{n:05}{}", "k".repeat(195))
}

/// Runs `work` on another thread and fails the test if it has not
/// finished in two minutes, rather than hang the suite.
fn within_two_minutes(work: impl FnOnce() -> varlit::Result<()> + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    match finished.recv_timeout(Duration::from_secs(120)) {
        Ok(result) => result.unwrap(),
        Err(_) => panic!("the keyed writer did not finish in two minutes"),
    }
}

/// Removes of long keys end rounds that stream past the minimal ring into
/// overflow regions. Each new region becomes the head of the region list,
/// staged next: a region with no room left for the head appended another,
/// without end, and the file grew until the disk was full.
#[test]
fn removes_that_stream_past_the_ring_finish() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("removes");
    let check = path.clone();
    within_two_minutes(move || {
        let mut file = VarlitFile::create(spec(), &path)?;
        for n in 0..3000u32 {
            file.put_keyed(&Entry {
                name: name(n),
                value: n,
            })?;
        }
        file.sync()?;
        for n in (100..2900u32).filter(|n| n % 5 != 0 && n % 7 != 0) {
            assert!(file.remove_keyed::<Entry>(&name(n))?);
        }
        file.sync()?;
        Ok(())
    });
    let len = std::fs::metadata(&check).unwrap().len();
    assert!(len < 16 << 20, "the file grew to {len} bytes");
    let file = VarlitFile::open_readonly(spec(), &check).unwrap();
    let mut out = Entry {
        name: String::new(),
        value: 0,
    };
    let mut seen = Vec::new();
    file.range_keyed::<Entry, _>(.., &mut out, &mut |entry| {
        seen.push(entry.value);
        Ok(true)
    })
    .unwrap();
    let want: Vec<u32> = (0..3000u32)
        .filter(|n| !(100..2900).contains(n) || n % 5 == 0 || n % 7 == 0)
        .collect();
    assert_eq!(seen, want);
}

/// One publication much larger than the ring, on a ring that may not grow:
/// a segment's record would pass the record limit, so what does not fit
/// streams into overflow regions, and the publication is whole after a
/// reopen.
#[test]
fn a_publication_larger_than_the_ring_streams_within_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large");
    let check = path.clone();
    within_two_minutes(move || {
        let mut file = VarlitFile::create(spec(), &path)?;
        let entries: Vec<Entry> = (0..4000u32)
            .map(|n| Entry {
                name: name(n),
                value: n,
            })
            .collect();
        file.put_keyed_many(&entries)?;
        file.sync()?;
        Ok(())
    });
    let file = VarlitFile::open_readonly(spec(), &check).unwrap();
    assert_eq!(file.keyed_storage_stats().unwrap().keys, 4000);
    let mut out = Entry {
        name: String::new(),
        value: 0,
    };
    for n in [0, 1999, 3999] {
        assert!(file.get_keyed::<Entry>(&name(n), &mut out).unwrap());
        assert_eq!(out.value, n);
    }
}

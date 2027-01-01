//! Keyed storage in a format whose record payload limit is below the 1 MiB
//! unit overflow regions are sized in, but holds the ring: a publication
//! that streams past the ring finishes, the file stays bounded, and a ring
//! that may not grow past the limit streams instead; and a range replace
//! whose removed keys do not fit the handle's read buffer at once.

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

/// The value a record of the walk below holds: kept keys get `n + 1`.
fn kept(n: u32) -> bool {
    n.is_multiple_of(5) || n.is_multiple_of(7)
}

/// A replace whose removed keys do not all fit in the handle's read buffer
/// (the 70,000-byte record limit and 4 KiB more) is walked in several
/// passes: the counts and the records are those of the model, with the
/// kept keys between passes counted once. Keys are of one length, so the
/// model's string order is the encoded order (a string key's encoding
/// starts with its length).
#[test]
fn a_range_walked_in_several_passes_counts_each_key_once() -> varlit::Result<()> {
    let added = |n: u32| format!("{n:05}{}", "n".repeat(195));
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("passes");
    let mut file = VarlitFile::create(spec(), &path)?;
    let mut model = std::collections::BTreeMap::new();
    for n in 0..3000u32 {
        file.put_keyed(&Entry {
            name: name(n),
            value: n,
        })?;
        model.insert(name(n), n);
    }
    file.sync()?;
    let range = name(100)..name(2900);
    let before: Vec<u32> = (100..2900).collect();
    let removed = before.iter().filter(|n| !kept(**n)).count() as u64;
    // Each gathered key takes its 200 bytes and an 8-byte length.
    assert!(
        removed * (200 + 8) > 3 * (70_000 + 4096),
        "the walk must need more than three passes"
    );
    let mut ops = KeyedBatch::<Entry>::new(
        spec(),
        Vec::with_capacity(1 << 20),
        Vec::with_capacity(4096),
    )?;
    for n in before.iter().copied().filter(|n| kept(*n)) {
        ops.push(&Entry {
            name: name(n),
            value: n + 1,
        })?;
        model.insert(name(n), n + 1);
    }
    for n in 150..154u32 {
        ops.push(&Entry {
            name: added(n),
            value: 9,
        })?;
        model.insert(added(n), 9);
    }
    for n in before.iter().copied().filter(|n| !kept(*n)) {
        model.remove(&name(n));
    }
    let report = file.replace_keyed_range::<Entry, _>(range, &mut ops)?;
    let replaced = before.len() as u64 - removed;
    assert_eq!(
        (report.stored, report.replaced, report.removed),
        (replaced + 4, replaced, removed)
    );
    file.sync()?;
    drop(file);
    let file = VarlitFile::open_readonly(spec(), &path)?;
    let mut out = Entry {
        name: String::new(),
        value: 0,
    };
    let mut seen = Vec::new();
    file.range_keyed::<Entry, _>(.., &mut out, &mut |entry| {
        seen.push((entry.name.clone(), entry.value));
        Ok(true)
    })?;
    assert_eq!(seen, model.into_iter().collect::<Vec<_>>());
    Ok(())
}

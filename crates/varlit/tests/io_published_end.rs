//! Failed and half-written slots of the two alternating header blocks: the
//! header tails (`VBTT`) and the published end (`VPUB`).
//!
//! Documented (`docs/spec.md`, "Published End" and "Header-Tail Table And
//! Liveness Block"): each block has two checksummed slots written in turn, so
//! a torn write leaves the previous slot, which names an end no larger. The
//! header tails are written best-effort: their failure is not reported, and
//! an open whose slots do not describe the file scans it instead.
#![cfg(target_os = "linux")]

#[path = "support/io_limit.rs"]
mod io_limit;
#[path = "support/published_end.rs"]
mod published_end;

use std::path::Path;

use io_limit::{is_efbig, isolated, limited, torn};
use varlit::{Error, FormatSpec, LazyOpenSource, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    value: u64,
}

varlit_format! {
    struct Tails {
        magic: b"IOPETAIL";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        recovery: truncate_tail;
        index: header_tails;
        commit: transaction_marker(on_flush);
        blocks: [Sample];
    }
}

varlit_format! {
    struct Linked {
        magic: b"IOPELINK";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        recovery: truncate_tail;
        index: [scan_on_open];
        commit: transaction_marker(explicit, linked);
        blocks: [Sample];
    }
}

/// `VPUB`'s two slots.
const PUBLISHED: usize = 2 * 24;

fn push(file: &mut VarlitFile, values: std::ops::Range<u64>) -> varlit::Result<()> {
    for value in values {
        file.push(&Sample { value })?;
    }
    Ok(())
}

fn values(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out: Vec<Sample> = Vec::new();
    file.decode_blocks_into(&mut out)?;
    Ok(out.iter().map(|sample| sample.value).collect())
}

fn read(spec: FormatSpec, path: &Path) -> varlit::Result<Vec<u64>> {
    values(&VarlitFile::open_readonly(spec, path)?)
}

fn upto(end: u64) -> Vec<u64> {
    (0..end).collect()
}

/// The header tails' payload: `magic | len u32 | payload`.
fn tails_region(bytes: &[u8]) -> std::ops::Range<usize> {
    let magic = bytes
        .windows(4)
        .position(|window| window == b"VBTT")
        .expect("the header holds the tails");
    let len = u32::from_le_bytes(bytes[magic + 4..magic + 8].try_into().unwrap()) as usize;
    magic + 8..magic + 8 + len
}

/// Checks a `Tails` file against a scan: the same end, newest record and
/// values whichever route the open takes. Returns the route.
fn check_tails(path: &Path, expected: &[u64], context: &str) -> varlit::Result<LazyOpenSource> {
    let scanned = VarlitFile::open_readonly(Tails::spec(), path)?;
    assert_eq!(values(&scanned)?, expected, "{context}: scanned");
    let (file, source) = VarlitFile::open_readonly_lazy_or_scan_with_report(Tails::spec(), path)?;
    assert_eq!(
        file.block_tail_offset(Sample::ID),
        scanned.block_tail_offset(Sample::ID),
        "{context}: {source:?} disagrees with the scan"
    );
    Ok(source)
}

#[test]
fn a_failed_header_tails_write_is_silent_and_the_next_open_is_right() {
    isolated(
        "a_failed_header_tails_write_is_silent_and_the_next_open_is_right",
        || failed_tails_writes().expect("the trials"),
    );
}

/// An idle `flush` rewrites one tails slot and nothing else, so a limit
/// inside the region cuts exactly that write.
fn failed_tails_writes() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("tails.varlit");
    let (mut cuts, mut lazy, mut scanned) = (0, 0, 0);
    // Whichever slot the write goes to, one of the two trials hits it.
    for idle_flushes in [0, 1] {
        let mut file = VarlitFile::create(Tails::spec(), &path)?;
        file.close()?;
        let region = tails_region(&std::fs::read(&path)?);
        // A step no field length is a multiple of.
        for limit in region.clone().step_by(5) {
            let context = format!("{idle_flushes} idle flushes, limit {limit}");
            std::fs::remove_file(&path)?;
            file = VarlitFile::create(Tails::spec(), &path)?;
            push(&mut file, 0..5)?;
            file.flush()?;
            for _ in 0..idle_flushes {
                file.flush()?;
            }
            let before = std::fs::read(&path)?;
            // Documented as best-effort: the commit already happened.
            limited(limit as u64, || file.flush())?;
            let after = std::fs::read(&path)?;
            assert!(before[..region.start] == after[..region.start], "{context}");
            assert!(before[region.end..] == after[region.end..], "{context}");
            cuts += usize::from(before != after);
            match check_tails(&path, &upto(5), &context)? {
                LazyOpenSource::HeaderTails => lazy += 1,
                LazyOpenSource::FullScan => scanned += 1,
                other => panic!("{context}: {other:?}"),
            }

            // A later commit on the same handle: whichever slot it wrote,
            // the open finds that commit's end.
            push(&mut file, 5..8)?;
            file.flush()?;
            check_tails(&path, &upto(8), &context)?;
            // A commit after which this handle's slot fails again, with the
            // records already in the file.
            push(&mut file, 8..9)?;
            file.flush()?;
            limited(limit as u64, || file.flush())?;
            check_tails(&path, &upto(9), &context)?;
            file.close()?;
            let mut file = VarlitFile::open(Tails::spec(), &path)?;
            push(&mut file, 9..10)?;
            file.flush()?;
            file.close()?;
            check_tails(&path, &upto(10), &context)?;
            VarlitFile::open_readonly(Tails::spec(), &path)?.verify_all()?;
        }
    }
    println!("tails: {cuts} writes cut, {lazy} lazy opens, {scanned} scans");
    assert!(cuts > 0, "no write was cut inside the region");
    Ok(())
}

/// A writer that dies in the slot write after its records are in the file:
/// every cut of either block's write, and the commit after it.
#[test]
fn a_half_written_slot_after_the_records_still_opens_to_the_right_end() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn.varlit");
    let mut routes = (0, 0);
    // Each number of commits before the torn one makes it write the other
    // slot; with none, the slot is the block's first.
    for commits in 0..3u64 {
        let mut file = VarlitFile::create(Tails::spec(), &path)?;
        for commit in 0..commits {
            push(&mut file, commit..commit + 1)?;
            file.flush()?;
        }
        let before = std::fs::read(&path)?;
        push(&mut file, commits..commits + 1)?;
        file.flush()?;
        let after = std::fs::read(&path)?;
        file.close()?;

        let tails = tails_region(&after);
        let published = published_end::slots_at(&after).expect("a published end");
        let published = published..published + PUBLISHED;
        // The writes in order: the records, the tails slot, the end's slot.
        for (region, others) in [(&tails, Some(&published)), (&published, None)] {
            let old = &before[region.clone()];
            let new = &after[region.clone()];
            for cut in 0..=region.len() {
                let context = format!("{commits} commits, {region:?} cut at {cut}");
                let mut bytes = after.clone();
                bytes[region.clone()].copy_from_slice(&torn(old, new, cut));
                if let Some(later) = others {
                    bytes[later.clone()].copy_from_slice(&before[later.clone()]);
                }
                std::fs::write(&path, &bytes)?;

                // A reader stops at a commit the writer finished: this one
                // or the one before.
                let seen = read(Tails::spec(), &path)?;
                assert!(
                    seen == upto(commits) || seen == upto(commits + 1),
                    "{context}: a reader saw {seen:?}"
                );
                match check_tails(&path, &seen, &context)? {
                    LazyOpenSource::HeaderTails => routes.0 += 1,
                    LazyOpenSource::FullScan => routes.1 += 1,
                    other => panic!("{context}: {other:?}"),
                }

                // The next writer keeps the commit and adds one.
                let mut file = VarlitFile::open(Tails::spec(), &path)?;
                assert_eq!(values(&file)?, upto(commits + 1), "{context}: a writer");
                push(&mut file, commits + 1..commits + 2)?;
                file.flush()?;
                file.close()?;
                check_tails(&path, &upto(commits + 2), &context)?;
            }
        }
    }
    println!("torn slots: {} lazy opens, {} scans", routes.0, routes.1);
    Ok(())
}

#[test]
fn a_failed_published_end_write_is_reported_and_the_next_commit_publishes() {
    isolated(
        "a_failed_published_end_write_is_reported_and_the_next_commit_publishes",
        || failed_linked_publications().expect("the trials"),
    );
}

/// A linked `commit` writes its marker and publishes nothing; the
/// `commit_durable` that follows appends nothing and publishes the end, so
/// the slot is its only write.
fn failed_linked_publications() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("linked.varlit");
    let mut cuts = 0;
    for commits in 1..3u64 {
        drop(VarlitFile::create(Linked::spec(), &path)?);
        let at = published_end::slots_at(&std::fs::read(&path)?).expect("a published end");
        for cut in 0..PUBLISHED {
            let context = format!("{commits} commits, cut at {cut}");
            let mut file = VarlitFile::create(Linked::spec(), &path)?;
            for commit in 0..commits {
                push(&mut file, commit..commit + 1)?;
                file.commit_durable()?;
            }
            push(&mut file, commits..commits + 1)?;
            file.commit()?;
            let before = std::fs::read(&path)?;
            let result = limited((at + cut) as u64, || file.commit_durable());
            let after = std::fs::read(&path)?;
            match result {
                // The commit is in the file; only its publication failed.
                Err(error @ Error::CommittedButDurabilityUnproven { .. }) => {
                    assert!(is_efbig(&error), "{context}: {error:?}");
                    cuts += usize::from(before != after);
                    assert_eq!(read(Linked::spec(), &path)?, upto(commits), "{context}");
                }
                // The limit lies past the slot this commit wrote.
                Ok(_) => assert_eq!(read(Linked::spec(), &path)?, upto(commits + 1)),
                Err(other) => panic!("{context}: {other:?}"),
            }
            if cut % 2 == 0 {
                // Repeating the same call publishes it.
                file.commit_durable()?;
                assert_eq!(read(Linked::spec(), &path)?, upto(commits + 1), "{context}");
            }
            push(&mut file, commits + 1..commits + 2)?;
            file.commit_durable()?;
            assert_eq!(read(Linked::spec(), &path)?, upto(commits + 2), "{context}");
            file.close()?;
            let file = VarlitFile::open(Linked::spec(), &path)?;
            assert_eq!(values(&file)?, upto(commits + 2), "{context}");
        }
    }
    assert!(cuts > 0, "no write was cut inside a slot");
    Ok(())
}

#[test]
fn a_writer_open_that_cannot_publish_the_end_fails_and_a_later_one_succeeds() {
    isolated(
        "a_writer_open_that_cannot_publish_the_end_fails_and_a_later_one_succeeds",
        || failed_opens().expect("the trials"),
    );
}

/// An open finds records past the published end, as a crash between the
/// marker and the slot leaves them, and publishes them. The lock marker is
/// written under the same limit, so the slots must lie past its length for
/// the slot to be the write that fails.
fn failed_opens() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("open.varlit");
    let mut file = VarlitFile::create(Tails::spec(), &path)?;
    push(&mut file, 0..3)?;
    file.flush()?;
    let old = std::fs::read(&path)?;
    push(&mut file, 3..5)?;
    file.flush()?;
    let mut bytes = std::fs::read(&path)?;
    let marker = std::fs::metadata(directory.path().join("open.varlit.lock"))?.len();
    file.close()?;
    let at = published_end::slots_at(&bytes).expect("a published end");
    assert!(marker > 0 && marker < at as u64, "{marker} and {at}");
    bytes[at..at + PUBLISHED].copy_from_slice(&old[at..at + PUBLISHED]);

    let mut failures = 0;
    for cut in 0..PUBLISHED {
        std::fs::write(&path, &bytes)?;
        let opened = limited((at + cut) as u64, || VarlitFile::open(Tails::spec(), &path));
        match opened {
            Err(error) => {
                assert!(is_efbig(&error), "cut at {cut}: {error:?}");
                failures += 1;
                let left = std::fs::read(&path)?;
                assert!(left[..at] == bytes[..at], "cut at {cut}");
                assert!(left[at + PUBLISHED..] == bytes[at + PUBLISHED..]);
                assert_eq!(read(Tails::spec(), &path)?, upto(3), "cut at {cut}");
            }
            Ok(file) => drop(file),
        }
        let mut file = VarlitFile::open(Tails::spec(), &path)?;
        assert_eq!(values(&file)?, upto(5), "cut at {cut}");
        assert_eq!(read(Tails::spec(), &path)?, upto(5), "cut at {cut}");
        push(&mut file, 5..6)?;
        file.flush()?;
        file.close()?;
        assert_eq!(read(Tails::spec(), &path)?, upto(6), "cut at {cut}");
    }
    assert!(failures > 0, "no open failed");
    Ok(())
}

/// Outside `linked`, the slot is written best-effort after its barrier: a
/// failure is not reported, readers stay at the previous end, and the next
/// publication moves it. An injected barrier failure leaves a commit whose
/// only missing write is the slot, so `sync` writes nothing past the header.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn an_unreported_published_end_failure_hides_the_commit_until_the_next_one() {
    isolated(
        "an_unreported_published_end_failure_hides_the_commit_until_the_next_one",
        || failed_quiet_publications().expect("the trials"),
    );
}

#[cfg(feature = "__test-fault-injection")]
fn failed_quiet_publications() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("quiet.varlit");
    drop(VarlitFile::create(Tails::spec(), &path)?);
    let at = published_end::slots_at(&std::fs::read(&path)?).expect("a published end");
    let mut hidden = 0;
    for cut in 0..PUBLISHED {
        let mut file = VarlitFile::create(Tails::spec(), &path)?;
        push(&mut file, 0..2)?;
        file.commit_durable()?;
        push(&mut file, 2..3)?;
        VarlitFile::inject_commit_durability_failures(1);
        let failed = file.commit_durable();
        VarlitFile::inject_commit_durability_failures(0);
        assert!(matches!(
            failed,
            Err(Error::CommittedButDurabilityUnproven { .. })
        ));
        assert_eq!(read(Tails::spec(), &path)?, upto(2), "cut at {cut}");

        limited((at + cut) as u64, || file.sync())?;
        let seen = read(Tails::spec(), &path)?;
        assert!(seen == upto(2) || seen == upto(3), "cut at {cut}: {seen:?}");
        hidden += usize::from(seen == upto(2));

        push(&mut file, 3..4)?;
        file.commit_durable()?;
        check_tails(&path, &upto(4), &format!("cut at {cut}"))?;
        file.close()?;
        check_tails(&path, &upto(4), &format!("cut at {cut}, closed"))?;
    }
    assert!(hidden > 0, "no slot write failed");
    Ok(())
}

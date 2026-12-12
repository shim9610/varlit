//! A publication that a writer's recovery rejected stays rejected.
//!
//! A `sync` of keyed storage whose pages are written into space the file
//! already held pays one barrier: the page bytes, the frame of checks and
//! the commit frame are pending together, and a crash may keep the frames
//! and lose some of the bytes. The writer that opens the file next reads the
//! bytes back, finds they do not match and adopts the publication before.
//! These tests build that file on disk, then let the next writer put the
//! same value again without a `sync`, and require every later open to show
//! the publication before: the frames of the rejected one must not count
//! once its bytes are there.

#![cfg(feature = "integrity")]

use std::path::Path;

use varlit::{FormatSpec, VarlitFile, varlit_format};

/// The ring every file here has: small, so its publications are put in
/// place, and their pages freed for reuse, after a few of them.
const RING_BYTES: u64 = 131_072;

varlit_format! {
    pub format Store {
        magic: b"REJECTED";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        ring_bytes: 131_072;
        blocks {
            variable Item(id = 1, key = [key]) {
                key: u64,
                value: Vec<u8>,
            }
        }
    }
}

fn spec() -> FormatSpec {
    Store::spec()
}

/// The key of a short value every publication changes, and the first of
/// the keys of long values: each publication adds one, long enough to be
/// kept in pages of its own.
const SHORT: u64 = 1;
const LONG: u64 = 100;
const LONG_BYTES: usize = 6000;
/// The bytes of the long value a crash loses.
const PIECE: usize = 512;

/// A value of `len` bytes that depends on `seed` and repeats nowhere: no
/// stretch of it is found in a value of another seed or elsewhere in itself.
fn body(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

fn long(seed: u64) -> Item {
    Item {
        key: LONG + seed,
        value: body(seed, LONG_BYTES),
    }
}

fn short(seed: u64) -> Item {
    Item {
        key: SHORT,
        value: body(seed, 24),
    }
}

/// The value `file` shows for `key`.
fn value(file: &VarlitFile, key: u64) -> varlit::Result<Option<Vec<u8>>> {
    let mut out = Item {
        key: 0,
        value: Vec::new(),
    };
    Ok(file.get_keyed::<Item>(&key, &mut out)?.then_some(out.value))
}

/// Where `needle` is in `bytes`, when it is there once.
fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    let mut found = bytes
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(at, _)| at);
    let at = found.next()?;
    found.next().is_none().then_some(at)
}

/// Where the ring record's payload starts: at the first of its two header
/// slots.
fn ring_base(bytes: &[u8]) -> usize {
    let slots: Vec<usize> = (0..bytes.len() - 4)
        .filter(|&at| &bytes[at..at + 4] == b"VRNG")
        .collect();
    assert_eq!(slots.len(), 2, "one ring of two header slots");
    assert_eq!(slots[1] - slots[0], 128);
    slots[0]
}

/// The file a crash leaves when the publication that took the file from
/// `before` to `after` kept its frames and lost the `len` bytes it wrote in
/// place at `at`: the ring header slots are those of `before` (the header
/// that names a publication is written after its barrier), and the lost
/// bytes are what the file held before.
fn crashed(before: &[u8], after: &[u8], at: usize, len: usize) -> Vec<u8> {
    let mut file = after.to_vec();
    let base = ring_base(after);
    file[base..base + 256].copy_from_slice(&before[base..base + 256]);
    file[at..at + len].copy_from_slice(&before[at..at + len]);
    file
}

/// What [`rejected_file`] built.
struct Rejected {
    /// The seed of the values the publication before the rejected one
    /// holds, and of the values the rejected one holds.
    shown: u64,
    lost: u64,
}

/// Builds, at `path`, a file whose newest publication (a new long value,
/// and the short one staged through the ring) crashed with its frames kept
/// and bytes of the long value lost. Rounds of the same two puts are
/// published until one writes the long value's pages straight into a block
/// of pages the file already held, under a check.
fn rejected_file(path: &Path, scratch: &Path) -> varlit::Result<Rejected> {
    let mut writer = spec().create_writer(scratch)?;
    for round in 1..400u64 {
        let before = std::fs::read(scratch)?;
        writer.put_keyed(&long(round))?;
        writer.put_keyed(&short(round))?;
        writer.sync()?;
        let after = std::fs::read(scratch)?;
        // Bytes of the long value, written once, outside the ring, in
        // space the file held: bytes a check covers.
        let wrote = body(round, LONG_BYTES);
        let base = ring_base(&after);
        let in_ring = |at: usize| (base..base + RING_BYTES as usize).contains(&at);
        // The value is cut into pages somewhere: a stretch that lies whole
        // in one page.
        let Some((piece, at)) = (1024..LONG_BYTES - PIECE)
            .step_by(PIECE)
            .map(|from| &wrote[from..from + PIECE])
            .find_map(|piece| Some((piece, find(&after, piece)?)))
            .filter(|(_, at)| !in_ring(*at))
        else {
            continue;
        };
        if before.len() != after.len() || round < 2 {
            continue;
        }
        let file = crashed(&before, &after, at, piece.len());
        std::fs::write(path, &file)?;
        // The crash this models needs the publication to have paid one
        // barrier: then its frames name the page, and a writer's open drops
        // it. A publication of two barriers made the page durable first.
        let opened = spec().open_writer(path)?;
        let dropped = value(opened.file(), SHORT)? == Some(body(round - 1, 24));
        drop(opened);
        std::fs::write(path, &file)?;
        if dropped {
            // The scratch file is left as the round published it, closed
            // cleanly.
            drop(writer);
            return Ok(Rejected {
                shown: round - 1,
                lost: round,
            });
        }
    }
    panic!("no publication wrote a page of the long value in place under a check");
}

/// What every open of a file must show while the rejected publication
/// stays rejected: the values of the publication before it, and not the
/// long value the rejected one added.
fn shows(file: &VarlitFile, built: &Rejected, what: &str) -> varlit::Result<()> {
    assert!(
        value(file, SHORT)? == Some(body(built.shown, 24)),
        "{what}: the short value"
    );
    assert!(
        value(file, LONG + built.shown)? == Some(body(built.shown, LONG_BYTES)),
        "{what}: the long value before"
    );
    assert!(
        value(file, LONG + built.lost)?.is_none(),
        "{what}: the long value of the rejected publication"
    );
    Ok(())
}

/// Opens the storage engine of a writer handle without changing anything:
/// a writable handle opens it when the handle opens, and a recovery runs
/// then; the call leaves the file as the open left it.
fn open_engine(writer: &mut varlit::VarlitWriter) -> varlit::Result<()> {
    assert!(!writer.remove_keyed::<Item>(&u64::MAX)?, "no such key");
    Ok(())
}

#[test]
fn a_value_a_rejected_publication_staged_does_not_appear_when_its_page_is_written_again()
-> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (scratch, first, second) = (
        dir.path().join("scratch"),
        dir.path().join("first"),
        dir.path().join("second"),
    );
    let built = rejected_file(&first, &scratch)?;
    // A reader shows the publication before, and writes nothing.
    let at_crash = std::fs::read(&first)?;
    {
        let reader = spec().open_reader(&first)?;
        shows(reader.file(), &built, "a reader of the crashed file")?;
    }
    assert!(std::fs::read(&first)? == at_crash, "a reader wrote");
    // The writer that opens the file rejects the publication, puts the same
    // long value again, into the same pages, and stops before its sync.
    {
        let mut writer = spec().open_writer(&first)?;
        open_engine(&mut writer)?;
        shows(writer.file(), &built, "the writer that rejects")?;
        writer.put_keyed(&long(built.lost))?;
        // What the file holds now is what a crash here leaves at most.
        std::fs::copy(&first, &second)?;
    }
    // The lost page's bytes are whole in the file now.
    let now = std::fs::read(&second)?;
    let lost = body(built.lost, LONG_BYTES);
    assert!(
        (1024..LONG_BYTES - PIECE)
            .step_by(PIECE)
            .filter(|from| find(&now, &lost[*from..from + PIECE]).is_some())
            .count()
            >= 6,
        "the pages were not written again"
    );
    {
        let reader = spec().open_reader(&second)?;
        shows(reader.file(), &built, "a reader after the replay")?;
    }
    let mut writer = spec().open_writer(&second)?;
    open_engine(&mut writer)?;
    shows(
        writer.file(),
        &built,
        "a publication no writer made was adopted",
    )?;
    // The writer goes on and publishes its own.
    writer.put_keyed(&Item {
        key: 3,
        value: body(3, 40),
    })?;
    writer.sync()?;
    drop(writer);
    for reader in [spec().open_reader(&second)?, spec().open_reader(&second)?] {
        shows(reader.file(), &built, "after the next publication")?;
        assert!(value(reader.file(), 3)? == Some(body(3, 40)));
    }
    let writer = spec().open_recover_writer(&second)?;
    shows(writer.file(), &built, "a recovering writer")?;
    Ok(())
}

/// The same through `open_recover_writer`, and the rejection is made once:
/// the open that rejects writes over the rejected frames, in the ring and
/// nowhere else; the open after it writes nothing, and the open of a file
/// closed cleanly writes no frame.
#[test]
fn a_recovering_writer_rejects_once_and_a_clean_open_writes_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let (scratch, first) = (dir.path().join("scratch"), dir.path().join("first"));
    let built = rejected_file(&first, &scratch)?;
    let at_crash = std::fs::read(&first)?;
    {
        let mut writer = spec().open_recover_writer(&first)?;
        open_engine(&mut writer)?;
        shows(writer.file(), &built, "the writer that rejects")?;
    }
    let rejected = std::fs::read(&first)?;
    assert_eq!(rejected.len(), at_crash.len());
    let base = ring_base(&rejected);
    // Frames start a page into the ring record, after its header slots.
    assert!(
        rejected[base + 4096..base + RING_BYTES as usize]
            != at_crash[base + 4096..base + RING_BYTES as usize],
        "the rejection wrote over no frame"
    );
    for (at, (now, then)) in rejected.iter().zip(&at_crash).enumerate() {
        assert!(
            now == then || (base..base + RING_BYTES as usize).contains(&at),
            "byte {at} outside the ring changed"
        );
    }
    {
        let mut writer = spec().open_recover_writer(&first)?;
        open_engine(&mut writer)?;
        shows(writer.file(), &built, "the open after")?;
    }
    assert!(
        std::fs::read(&first)? == rejected,
        "an open with nothing to reject wrote"
    );
    // A file closed cleanly: its writer's open writes no frame. The first
    // open of keyed storage after a publication raises the ring's mark,
    // which is one header slot; the open after it writes nothing at all.
    let clean = std::fs::read(&scratch)?;
    let reopen = || -> varlit::Result<Vec<u8>> {
        let mut writer = spec().open_writer(&scratch)?;
        open_engine(&mut writer)?;
        assert!(value(writer.file(), SHORT)? == Some(body(built.lost, 24)));
        assert!(value(writer.file(), LONG + built.lost)? == Some(body(built.lost, LONG_BYTES)));
        drop(writer);
        Ok(std::fs::read(&scratch)?)
    };
    let opened = reopen()?;
    let base = ring_base(&clean);
    assert_eq!(opened.len(), clean.len());
    for (at, (now, then)) in opened.iter().zip(&clean).enumerate() {
        assert!(
            now == then || (base..base + 256).contains(&at),
            "a clean open wrote byte {at}, outside the ring header"
        );
    }
    assert!(reopen()? == opened, "the second clean open wrote");
    Ok(())
}

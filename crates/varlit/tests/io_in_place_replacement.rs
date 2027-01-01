//! `replace_fixed_in_place_exclusive` failing, or its writer dying, inside
//! any of its writes.
//!
//! The call retires the header tails when the format has them, raises the
//! sequence in every later anchor's summary, and then overwrites the
//! record's header and its payload: separate writes, in that order, with no
//! barrier between them. No document promises that the replacement is atomic
//! under a crash; `docs/durability-model.md` ("The unsafe exclusive in-place
//! replacement method ...") only says that it gives no snapshot guarantee.
//! What is checked is what the record checksum is for: the target reads as
//! the old value, the new one or a refusal, never as anything else, and
//! every other record reads as it was whenever the file opens.
//!
//! A replacement takes a new sequence. A header cut inside the sequence can
//! hold one another record already has, and then an open refuses the whole
//! file. Those cuts are counted and printed.
#![cfg(target_os = "linux")]

#[path = "support/io_limit.rs"]
mod io_limit;

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;

use io_limit::{is_efbig, isolated, limited};
use varlit::{
    AnchorPolicy, Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Row {
    id: u64,
    low: u64,
    high: u64,
}

varlit_format! {
    struct Bare {
        magic: b"IOINBARE";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: scan_on_open;
        log_storage: linear;
        blocks: [Row];
    }
}

varlit_format! {
    struct Tails {
        magic: b"IOINTAIL";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        index: header_tails;
        commit: transaction_marker(on_flush);
        blocks: [Row];
    }
}

const RECORDS: u64 = 300;
const TARGET: usize = 2;
/// A native record's header (`docs/spec.md`).
const HEADER: usize = 32;

fn formats() -> [(&'static str, FormatSpec); 4] {
    [
        ("marked", Tails::spec().with_anchors(AnchorPolicy::NONE)),
        ("bare", Bare::spec().with_anchors(AnchorPolicy::NONE)),
        (
            "anchored",
            Bare::spec().with_anchors(AnchorPolicy::every(13, true)),
        ),
        (
            "tails",
            Tails::spec().with_anchors(AnchorPolicy::every(13, true)),
        ),
    ]
}

fn row(id: u64) -> Row {
    Row {
        id,
        low: id * 3,
        high: !id,
    }
}

fn replacement() -> Row {
    Row {
        id: 0x1112_1314_1516_1718,
        low: 0x2122_2324_2526_2728,
        high: 0x3132_3334_3536_3738,
    }
}

struct Built {
    /// Where each record's header is, as the file's logical offsets.
    offsets: Vec<u64>,
    payload: u64,
}

fn build(spec: FormatSpec, path: &Path) -> varlit::Result<Built> {
    let mut file = VarlitFile::create(spec, path)?;
    let mut offsets = Vec::new();
    let mut payload = 0;
    for id in 0..RECORDS {
        let info = file.push_info(&row(id))?;
        if id as usize == TARGET {
            payload = info.record_offset + HEADER as u64;
        }
        offsets.push(info.record_offset);
    }
    if spec.commit_policy().is_transaction_marker() {
        // The marker names every record before it as durable, so damage
        // there is refused rather than cut (`docs/durability-model.md`,
        // "What a marker proves").
        file.commit_durable()?;
    } else {
        file.sync()?;
    }
    file.close()?;
    Ok(Built { offsets, payload })
}

fn replace(file: &mut VarlitFile) -> varlit::Result<u64> {
    // SAFETY: the calling test holds the only handle on the file, and no
    // mapping or view of it exists.
    unsafe { file.replace_fixed_in_place_exclusive(TARGET, &replacement()) }
}

/// The bytes the replacement changes, one range for each write, in the order
/// the writes are made.
fn writes(before: &[u8], after: &[u8], built: &Built) -> Vec<Range<usize>> {
    assert_eq!(before.len(), after.len());
    let header = built.offsets[TARGET] as usize;
    let payload = built.payload as usize;
    let end = payload + 3 * 8;
    let mut below = Vec::new();
    let mut above: Vec<Range<usize>> = Vec::new();
    for at in (0..before.len()).filter(|at| before[*at] != after[*at]) {
        if (header..end).contains(&at) {
            continue;
        }
        let list = if at < header { &mut below } else { &mut above };
        match list.last_mut() {
            // Anchors are 8 KiB apart; what one write changes is closer.
            Some(last) if at - last.end < 512 => last.end = at + 1,
            _ => list.push(at..at + 1),
        }
    }
    let mut writes = below;
    writes.extend(above);
    writes.push(header..header + HEADER);
    writes.push(payload..end);
    writes
}

/// What a file left by an interrupted replacement reads as.
fn classify(
    spec: FormatSpec,
    path: &Path,
    built: &Built,
    context: &str,
) -> varlit::Result<&'static str> {
    let refusal = |error: &Error| {
        matches!(
            error,
            Error::ChecksumMismatch { .. } | Error::InvalidCanonicalEncoding(_)
        )
    };
    let file = match VarlitFile::open_readonly(spec, path) {
        Ok(file) => file,
        Err(error) if refusal(&error) => return Ok("file refused"),
        Err(other) => panic!("{context}: {other:?}"),
    };
    let mut read = Row::empty();
    let mut scratch = Vec::new();
    for (id, offset) in built.offsets.iter().enumerate() {
        if id != TARGET {
            file.read_block_at::<Row>(*offset, &mut scratch, &mut read)?;
            assert_eq!(read, row(id as u64), "{context}: record {id}");
        }
    }
    let target = file.read_block_at::<Row>(built.offsets[TARGET], &mut scratch, &mut read);
    Ok(match target {
        Ok(_) if read == row(TARGET as u64) => "old",
        Ok(_) if read == replacement() => "new",
        Ok(_) => panic!("{context}: the target reads as {read:?}"),
        Err(error) if refusal(&error) => "target refused",
        Err(other) => panic!("{context}: {other:?}"),
    })
}

/// A writer that opens what is left either refuses it or appends to it, and
/// what it appended reads back beside the rest.
fn append_after(spec: FormatSpec, path: &Path, built: &Built, context: &str) -> varlit::Result<()> {
    let first = classify(spec, path, built, context)?;
    let mut file = match VarlitFile::open(spec, path) {
        Ok(file) => file,
        Err(Error::ChecksumMismatch { .. } | Error::InvalidCanonicalEncoding(_)) => return Ok(()),
        Err(other) => panic!("{context}: a writer: {other:?}"),
    };
    let offset = file.push_info(&row(RECORDS))?.record_offset;
    file.flush()?;
    file.sync()?;
    file.close()?;
    assert_eq!(
        classify(spec, path, built, context)?,
        first,
        "{context}: after an append"
    );
    let file = VarlitFile::open_readonly(spec, path)?;
    let mut read = Row::empty();
    file.read_block_at::<Row>(offset, &mut Vec::new(), &mut read)?;
    assert_eq!(read, row(RECORDS), "{context}: the appended record");
    Ok(())
}

struct Images {
    built: Built,
    before: Vec<u8>,
    after: Vec<u8>,
    writes: Vec<Range<usize>>,
}

/// The bytes on each side of the replacement, both taken from an open
/// writer, and its writes.
fn images(spec: FormatSpec, path: &Path) -> varlit::Result<Images> {
    let built = build(spec, path)?;
    let mut file = VarlitFile::open(spec, path)?;
    let before = std::fs::read(path)?;
    replace(&mut file)?;
    let after = std::fs::read(path)?;
    file.close()?;
    let writes = writes(&before, &after, &built);
    Ok(Images {
        built,
        before,
        after,
        writes,
    })
}

/// Where to cut a write: every byte of the record's own two, every eighth
/// and the last of the longer ones before them.
fn cuts(write: &Range<usize>) -> impl Iterator<Item = usize> + use<> {
    let len = write.len();
    (0..=len).filter(move |cut| len <= HEADER || cut.is_multiple_of(8) || *cut + 1 >= len)
}

#[test]
fn a_half_done_in_place_replacement_never_reads_as_a_mixture() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn.varlit");
    for (name, spec) in formats() {
        let Images {
            built,
            before,
            after,
            writes,
        } = images(spec, &path)?;
        println!("{name}: writes {writes:?}");
        let anchors = writes
            .iter()
            .filter(|write| write.start > built.payload as usize);
        assert_eq!(
            anchors.count() > 0,
            spec.effective_anchors() != AnchorPolicy::NONE,
            "{name}"
        );
        let mut outcomes: BTreeMap<(usize, &str), usize> = BTreeMap::new();
        for (index, write) in writes.iter().enumerate() {
            for cut in cuts(write) {
                let context = format!("{name}: write {index} cut at {cut}");
                let mut bytes = before.clone();
                for done in &writes[..index] {
                    bytes[done.clone()].copy_from_slice(&after[done.clone()]);
                }
                let part = write.start..write.start + cut;
                bytes[part.clone()].copy_from_slice(&after[part]);
                std::fs::write(&path, &bytes)?;
                let outcome = classify(spec, &path, &built, &context)?;
                *outcomes.entry((index, outcome)).or_default() += 1;
                append_after(spec, &path, &built, &context)?;
            }
        }
        println!("{name}: (write, outcome) {outcomes:?}");
        // Before the record's own writes the old value stands, and the last
        // cut is the whole replacement.
        let record = writes.len() - 2;
        assert!(
            outcomes
                .keys()
                .all(|(index, outcome)| *index >= record || *outcome == "old"),
            "{name}: {outcomes:?}"
        );
        assert!(outcomes.contains_key(&(record + 1, "new")), "{name}");
    }
    Ok(())
}

#[test]
fn a_failed_in_place_replacement_is_reported_and_leaves_no_mixture() {
    isolated(
        "a_failed_in_place_replacement_is_reported_and_leaves_no_mixture",
        || failed_replacements().expect("the trials"),
    );
}

fn failed_replacements() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("failed.varlit");
    for (name, spec) in formats() {
        let Images {
            built,
            before,
            writes,
            ..
        } = images(spec, &path)?;
        let (mut refusing, mut usable) = (0, 0);
        let limits = writes.iter().flat_map(|write| {
            cuts(write)
                .filter(|cut| *cut < write.len())
                .map(|cut| write.start + cut)
        });
        for limit in limits {
            let context = format!("{name}: limit {limit}");
            std::fs::write(&path, &before)?;
            let mut file = VarlitFile::open(spec, &path)?;
            let failed = limited(limit as u64, || replace(&mut file));
            assert!(
                failed.as_ref().is_err_and(is_efbig),
                "{context}: {failed:?}"
            );
            // The writer either refuses from here on or still works.
            match file.push(&row(RECORDS)) {
                Err(Error::WriterPoisoned(_)) => {
                    refusing += 1;
                    assert!(matches!(replace(&mut file), Err(Error::WriterPoisoned(_))));
                    assert!(matches!(file.sync(), Err(Error::WriterPoisoned(_))));
                    drop(file);
                }
                Ok(_) => {
                    usable += 1;
                    replace(&mut file)?;
                    file.flush()?;
                    file.sync()?;
                    file.close()?;
                    assert_eq!(classify(spec, &path, &built, &context)?, "new", "{context}");
                    continue;
                }
                Err(other) => panic!("{context}: {other:?}"),
            }
            classify(spec, &path, &built, &context)?;
            append_after(spec, &path, &built, &context)?;
        }
        println!("{name}: {refusing} failures left the writer refusing, {usable} usable");
        assert!(refusing > 0, "{name}");
    }
    Ok(())
}

/// `docs/durability-model.md`, "What a marker proves": "What the last barrier
/// covered is kept." Here `sync` covered every record. Its marker was written
/// by the `flush` before it, so it names nothing as proven, and a header the
/// replacement left half written reads as a transaction torn by a power loss:
/// the next writer open cuts the whole transaction and reports success.
#[test]
fn an_interrupted_in_place_replacement_loses_no_other_synced_record() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("synced.varlit");
    let spec = Tails::spec();
    let mut file = VarlitFile::create(spec, &path)?;
    let mut offsets = Vec::new();
    for id in 0..10 {
        offsets.push(file.push_info(&row(id))?.record_offset);
    }
    file.flush()?;
    file.sync()?;
    file.close()?;

    let mut file = VarlitFile::open(spec, &path)?;
    let before = std::fs::read(&path)?;
    replace(&mut file)?;
    let after = std::fs::read(&path)?;
    file.close()?;
    // The writer died between the header and the payload.
    let cut = offsets[TARGET] as usize + HEADER;
    std::fs::write(&path, io_limit::torn(&before, &after, cut))?;

    match VarlitFile::open(spec, &path) {
        Ok(file) => file.close()?,
        Err(error) => println!("a writer open refuses: {error:?}"),
    }
    let file = VarlitFile::open_readonly(spec, &path)?;
    let mut read = Row::empty();
    for id in (0..10).filter(|id| *id != TARGET) {
        file.read_block_at::<Row>(offsets[id], &mut Vec::new(), &mut read)?;
        assert_eq!(read, row(id as u64));
    }
    Ok(())
}

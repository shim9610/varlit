//! A write of the editable header region that fails, or that a dying writer
//! leaves half done, at every byte of the region.
//!
//! The region is a single copy rewritten in place by one write
//! (`write_header_block`, `remove_header_block`, `seal_header_slots`). What
//! is documented (`docs/spec.md`, "Editable Header Region") is when a read
//! verifies the region's checksum: always under `rolling`, once sealed under
//! `sealed`, never under `none`. So under `rolling`, and for the write that
//! seals, a half-written region must read as the old blocks, the new ones or
//! a refusal. Without verification a mixture of the two can be read; that is
//! counted and printed here, not asserted. The records are no part of the
//! region and must read back in every case.
#![cfg(target_os = "linux")]

#[path = "support/io_limit.rs"]
mod io_limit;

use std::path::Path;

use io_limit::{is_efbig, isolated, limited, torn};
use varlit::{
    Error, FormatSpec, HeaderSlotIntegrity, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct Watermark {
    #[varlit(field_id = 1)]
    label: String,
    #[varlit(field_id = 2)]
    at: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable")]
struct Owner {
    #[varlit(field_id = 1)]
    name: String,
}

macro_rules! region_format {
    ($name:ident, $magic:literal, $integrity:ident) => {
        varlit_format! {
            struct $name {
                magic: $magic;
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32;
                header_slots {
                    capacity: 128;
                    integrity: $integrity;
                    blocks: [Watermark, Owner];
                }
                blocks: [Sample, Watermark, Owner];
            }
        }
    };
}

region_format!(Exempt, b"IOHSNONE", none);
region_format!(Rolling, b"IOHSROLL", rolling);
region_format!(Sealed, b"IOHSSEAL", sealed);

const CAPACITY: usize = 128;
/// `version | flags | capacity | used | checksum` before the entries.
const PREFIX: usize = 16;
const REGION: usize = PREFIX + CAPACITY;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// The same block, longer, so every later entry moves.
    Set,
    /// A block that was not there.
    Add,
    /// The first entry, so the second moves over it.
    Remove,
    Seal,
}

/// The blocks a region holds, and whether it is sealed.
type State = (Option<Watermark>, Option<Owner>, bool);

fn watermark(label: &str, at: u64) -> Watermark {
    Watermark {
        label: label.into(),
        at,
    }
}

fn owner(name: &str) -> Owner {
    Owner { name: name.into() }
}

fn apply(file: &mut VarlitFile, change: Change) -> varlit::Result<()> {
    match change {
        Change::Set => file.write_header_block(&watermark("a longer label", 0x0203_0405)),
        Change::Add => file.write_header_block(&owner("added")),
        Change::Remove => file.remove_header_block::<Watermark>(),
        Change::Seal => file.seal_header_slots(),
    }
}

fn state(file: &VarlitFile) -> varlit::Result<State> {
    let sealed = file.header_slots_sealed()?;
    let mut first = Watermark::empty();
    let mut second = Owner::empty();
    let first = file.read_header_block(&mut first)?.then_some(first);
    let second = file.read_header_block(&mut second)?.then_some(second);
    Ok((first, second, sealed))
}

fn values(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out: Vec<Sample> = Vec::new();
    file.decode_blocks_into(&mut out)?;
    Ok(out.iter().map(|sample| sample.value).collect())
}

fn build(spec: FormatSpec, path: &Path, change: Change) -> varlit::Result<()> {
    let mut file = VarlitFile::create(spec, path)?;
    for value in 0..5 {
        file.push(&Sample { value })?;
    }
    file.write_header_block(&watermark("old", 7))?;
    if change != Change::Add {
        file.write_header_block(&owner("somebody"))?;
    }
    file.sync()?;
    file.close()
}

/// The offset of the region's payload in the file.
fn region_at(bytes: &[u8]) -> usize {
    let mut magic = [0u8; 8];
    magic[..4].copy_from_slice(b"VHSL");
    magic[4..].copy_from_slice(&(REGION as u32).to_le_bytes());
    bytes
        .windows(8)
        .position(|window| window == magic)
        .expect("the header holds the region")
        + 8
}

fn cases() -> Vec<(FormatSpec, Change)> {
    let mut cases = Vec::new();
    for spec in [Exempt::spec(), Rolling::spec(), Sealed::spec()] {
        for change in [Change::Set, Change::Add, Change::Remove] {
            cases.push((spec, change));
        }
    }
    cases.push((Sealed::spec(), Change::Seal));
    cases
}

/// Whether the reads of a region this change left half written verify it.
fn verified(spec: FormatSpec, change: Change) -> bool {
    spec.header_slots().integrity == HeaderSlotIntegrity::Rolling || change == Change::Seal
}

struct Images {
    before: Vec<u8>,
    after: Vec<u8>,
    old: State,
    new: State,
}

/// The file on each side of the change, and what each reads as.
fn images(spec: FormatSpec, path: &Path, change: Change) -> varlit::Result<Images> {
    build(spec, path, change)?;
    let mut file = VarlitFile::open(spec, path)?;
    let before = std::fs::read(path)?;
    let old = state(&file)?;
    apply(&mut file, change)?;
    let new = state(&file)?;
    let after = std::fs::read(path)?;
    file.close()?;
    assert_ne!(old, new, "{change:?}");
    assert_eq!(before.len(), after.len());
    let at = region_at(&before);
    let outside = |bytes: &[u8]| (bytes[..at].to_vec(), bytes[at + REGION..].to_vec());
    assert!(
        outside(&before) == outside(&after),
        "{change:?} writes nothing but the region"
    );
    Ok(Images {
        before,
        after,
        old,
        new,
    })
}

/// How many cuts read as each outcome.
#[derive(Debug, Default)]
struct Outcomes {
    old: usize,
    new: usize,
    refused: usize,
    mixed: usize,
}

impl Outcomes {
    /// `verified` says a refusal must be the region's own; bytes nothing
    /// verified may fail in the block's decoder instead.
    fn count(&mut self, read: varlit::Result<State>, images: &Images, verified: bool) {
        match read {
            Ok(state) if state == images.old => self.old += 1,
            Ok(state) if state == images.new => self.new += 1,
            Ok(_) => self.mixed += 1,
            Err(Error::ChecksumMismatch { .. } | Error::InvalidCompressionHeader) => {
                self.refused += 1;
            }
            Err(other) => {
                assert!(!verified, "unexpected refusal {other:?}");
                self.refused += 1;
            }
        }
    }
}

/// A writer that dies after any prefix of the write: `after` up to the cut.
#[test]
fn a_half_written_region_reads_as_old_new_or_a_refusal_where_it_is_verified() -> varlit::Result<()>
{
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn.varlit");
    for (spec, change) in cases() {
        let images = images(spec, &path, change)?;
        let at = region_at(&images.before);
        let mut outcomes = Outcomes::default();
        for cut in 0..=REGION {
            std::fs::write(&path, torn(&images.before, &images.after, at + cut))?;
            let file = VarlitFile::open_readonly(spec, &path)?;
            assert_eq!(values(&file)?, [0, 1, 2, 3, 4], "{change:?} cut at {cut}");
            outcomes.count(state(&file), &images, verified(spec, change));
            drop(file);

            // A writer takes the file over, and its records are unharmed.
            let mut file = VarlitFile::open(spec, &path)?;
            file.push(&Sample { value: 5 })?;
            file.sync()?;
            file.close()?;
            let file = VarlitFile::open_readonly(spec, &path)?;
            assert_eq!(values(&file)?, [0, 1, 2, 3, 4, 5], "{change:?}: {cut}");
        }
        println!(
            "{:?} {change:?}: {outcomes:?}",
            spec.header_slots().integrity
        );
        // The whole of either write is readable as itself.
        assert!(outcomes.old >= 1 && outcomes.new >= 1, "{outcomes:?}");
        if verified(spec, change) {
            assert_eq!(outcomes.mixed, 0, "{change:?}: {outcomes:?}");
        }
    }
    Ok(())
}

/// The kernel stops the write at every byte. The caller gets the I/O error,
/// the handle still answers from one whole generation, and the same call
/// repeated on the same handle completes.
#[test]
fn a_failed_region_write_is_reported_and_can_be_repeated() {
    isolated(
        "a_failed_region_write_is_reported_and_can_be_repeated",
        || failed_region_writes().expect("the trials"),
    );
}

fn failed_region_writes() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("failed.varlit");
    for (spec, change) in cases() {
        let images = images(spec, &path, change)?;
        let at = region_at(&images.before);
        let mut outcomes = Outcomes::default();
        // Every byte where the checksum decides, and the prefix and first
        // entry of the regions nothing verifies.
        let every = |cut: &usize| verified(spec, change) || *cut < 48 || cut.is_multiple_of(8);
        for cut in (0..REGION).filter(every) {
            let context = format!("{change:?} cut at {cut}");
            std::fs::write(&path, &images.before)?;
            let mut file = VarlitFile::open(spec, &path)?;
            let opened = std::fs::read(&path)?;
            let failed = limited((at + cut) as u64, || apply(&mut file, change));
            assert!(
                failed.as_ref().is_err_and(is_efbig),
                "{context}: {failed:?}"
            );
            // The write really was cut there, in place, below the end of the
            // file.
            let mut expected = opened;
            expected[at..at + cut].copy_from_slice(&images.after[at..at + cut]);
            assert!(
                std::fs::read(&path)? == expected,
                "{context}: the file is not the write's prefix"
            );
            // The handle answers from the region it holds in memory.
            let held = state(&file)?;
            assert!(held == images.old || held == images.new, "{context}");
            assert_eq!(values(&file)?, [0, 1, 2, 3, 4], "{context}");
            // What another handle reads meanwhile.
            outcomes.count(
                state(&VarlitFile::open_readonly(spec, &path)?),
                &images,
                verified(spec, change),
            );

            // Records still append, and the same change goes through.
            file.push(&Sample { value: 5 })?;
            apply(&mut file, change)?;
            file.sync()?;
            file.close()?;
            let file = VarlitFile::open_readonly(spec, &path)?;
            assert_eq!(state(&file)?, images.new, "{context}: repeated");
            assert_eq!(values(&file)?, [0, 1, 2, 3, 4, 5], "{context}: repeated");
        }
        if verified(spec, change) {
            assert_eq!(outcomes.mixed, 0, "{change:?}: {outcomes:?}");
        }
    }
    Ok(())
}

varlit_format! {
    struct OnlyBlock {
        magic: b"IOSLOTS9";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        header_slots {
            capacity: 128;
            integrity: rolling;
            blocks: [Watermark];
        }
        blocks: [Sample, Watermark];
    }
}

/// A writer that died inside a write of a `rolling` region leaves one that
/// does not verify. The region's only block can be written, or removed, over
/// it, wherever the write stopped.
#[test]
fn a_half_written_region_of_one_block_can_be_written_again() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("again.varlit");
    let spec = OnlyBlock::spec();
    let mut file = VarlitFile::create(spec, &path)?;
    file.write_header_block(&watermark("old", 1))?;
    file.push(&Sample { value: 1 })?;
    file.close()?;
    let before = std::fs::read(&path)?;
    let mut file = VarlitFile::open(spec, &path)?;
    file.write_header_block(&watermark("a longer one", 2))?;
    file.close()?;
    let after = std::fs::read(&path)?;
    let at = region_at(&before);
    let mut damaged = 0;
    for cut in at..at + PREFIX + 128 {
        std::fs::write(&path, torn(&before, &after, cut))?;
        for remove in [false, true] {
            let mut read = Watermark::empty();
            let mut file = VarlitFile::open(spec, &path)?;
            match file.read_header_block(&mut read) {
                Ok(found) => assert!(
                    found && (read == watermark("old", 1) || read == watermark("a longer one", 2)),
                    "cut at {cut}: a mixture was read"
                ),
                Err(Error::ChecksumMismatch { .. }) => damaged += 1,
                Err(error) => return Err(error),
            }
            if remove {
                file.remove_header_block::<Watermark>()?;
            } else {
                file.write_header_block(&watermark("again", 9))?;
            }
            file.close()?;
            let file = VarlitFile::open_readonly(spec, &path)?;
            assert_eq!(file.read_header_block(&mut read)?, !remove, "cut at {cut}");
            assert!(remove || read == watermark("again", 9), "cut at {cut}");
            assert_eq!(values(&file)?, [1], "cut at {cut}");
            drop(file);
            std::fs::write(&path, torn(&before, &after, cut))?;
        }
    }
    assert!(damaged > 0);
    Ok(())
}

/// With a second block declared, the write would have to drop that block
/// unsaid or vouch for bytes nothing verified: it is refused, and nothing is
/// written.
#[test]
fn a_half_written_region_of_two_blocks_refuses_a_write_of_one() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("two.varlit");
    let images = images(Rolling::spec(), &path, Change::Set)?;
    let at = region_at(&images.before);
    let half = torn(&images.before, &images.after, at + PREFIX + 20);
    std::fs::write(&path, &half)?;
    let mut file = VarlitFile::open(Rolling::spec(), &path)?;
    assert!(matches!(
        file.write_header_block(&watermark("again", 9)),
        Err(Error::ChecksumMismatch { .. })
    ));
    assert!(matches!(
        file.remove_header_block::<Watermark>(),
        Err(Error::ChecksumMismatch { .. })
    ));
    file.close()?;
    let region = at..at + PREFIX + 128;
    assert!(std::fs::read(&path)?[region.clone()] == half[region]);
    Ok(())
}

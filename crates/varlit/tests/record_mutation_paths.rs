//! `replace_block` and `mark_record_dead` on the paths the other suites leave
//! out: a format with index checkpoints, a refused or failed publication, and
//! a mark that proves its record boundary from an anchor.

#[path = "support/pages.rs"]
mod pages;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use varlit::__private::INDEX_BLOCK_ID;
use varlit::{AnchorPolicy, Error, FormatSpec, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 31, version = 1, kind = "fixed")]
struct Tick {
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 32, version = 1, kind = "variable")]
struct Note {
    text: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 40, version = 1, kind = "fixed")]
struct GrowthBlock {
    value: u32,
}

// The declaration `checkpoint_growth.rs` reads the checkpointed fixture with.
varlit_format! {
    struct GrowthFormat {
        magic: b"GROWTH00";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        index: checkpoint_on_flush;
        blocks: [GrowthBlock];
    }
}

varlit_format! {
    struct PlainFormat {
        magic: b"VMUTPLN1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        log_storage: linear;
        blocks: [Tick, Note];
    }
}

varlit_format! {
    struct AnchoredFormat {
        magic: b"VMUTANC1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        log_storage: linear;
        blocks: [Tick, Note];
    }
}

/// Publication faults are armed process-wide, so every test that publishes a
/// generation holds this.
static PUBLICATION: Mutex<()> = Mutex::new(());

fn publication() -> MutexGuard<'static, ()> {
    PUBLICATION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn note(text: &str) -> Note {
    Note {
        text: text.to_owned(),
    }
}

fn ticks(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    Ok(crate::pages::all_blocks!(file, Tick)?
        .iter()
        .map(|tick| tick.value)
        .collect())
}

fn notes(file: &VarlitFile) -> varlit::Result<Vec<String>> {
    Ok(crate::pages::all_blocks!(file, Note)?
        .iter()
        .map(|note| note.text.clone())
        .collect())
}

fn growth_values(file: &VarlitFile) -> varlit::Result<Vec<u32>> {
    Ok(crate::pages::all_blocks!(file, GrowthBlock)?
        .iter()
        .map(|block| block.value)
        .collect())
}

/// The length-limit refusal in `error`, whether it is the error itself or the
/// cause an I/O error carries.
fn length_limit(error: &Error) -> Option<(u64, u64)> {
    let inner = match error {
        Error::Io(io) => io.get_ref()?.downcast_ref::<Error>()?,
        direct => direct,
    };
    match inner {
        Error::LimitExceeded {
            resource: "file length",
            actual,
            limit,
        } => Some((*actual, *limit)),
        _ => None,
    }
}

/// Names in `directory` other than `path`'s own and its lock marker.
fn strays(directory: &Path, path: &Path) -> Vec<String> {
    let own = path.file_name().unwrap().to_string_lossy().into_owned();
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| *name != own && *name != format!("{own}.lock"))
        .collect();
    names.sort();
    names
}

/// A file written before 0.13, when a flush still wrote an index checkpoint.
fn checkpointed_fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/checkpointed-v0.13-pre.varlit")
}

#[test]
fn replace_block_keeps_a_checkpointed_file_readable_by_every_open() -> varlit::Result<()> {
    let _publication = publication();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("checkpointed.varlit");
    std::fs::copy(checkpointed_fixture(), &path)?;
    let spec = GrowthFormat::spec();

    let mut writer = spec.open(&path)?;
    let before = crate::pages::all_entries!(writer);
    let checkpoints = |entries: &[varlit::RecordIndexEntry]| {
        entries
            .iter()
            .filter(|entry| entry.block_id() == INDEX_BLOCK_ID)
            .count()
    };
    assert_eq!(checkpoints(&before), 3, "the fixture holds checkpoints");
    let old = before
        .iter()
        .filter(|entry| entry.block_id() == GrowthBlock::ID)
        .nth(5)
        .unwrap()
        .clone();

    let info = writer.replace_block(5, &GrowthBlock { value: 4242 })?;
    assert_eq!(info.sequence, old.sequence());
    assert_eq!(info.record_offset, old.record_offset());
    assert_eq!(info.old_payload_len, old.payload_len());
    assert_eq!(info.new_payload_len, old.payload_len());
    assert_eq!(info.new_physical_len, info.old_physical_len);

    // The same records at the same places, checkpoints included.
    let after = crate::pages::all_entries!(writer);
    assert_eq!(after.len(), before.len());
    for (old, new) in before.iter().zip(&after) {
        assert_eq!(new.block_id(), old.block_id());
        assert_eq!(new.sequence(), old.sequence());
        assert_eq!(new.record_offset(), old.record_offset());
        assert_eq!(new.payload_len(), old.payload_len());
    }
    writer.push(&GrowthBlock { value: 64 })?;
    writer.flush()?;
    drop(writer);

    let mut expected: Vec<u32> = (0..65).collect();
    expected[5] = 4242;
    for scan in [false, true] {
        let reader = if scan {
            VarlitFile::open_readonly_scan(spec, &path)?
        } else {
            VarlitFile::open_readonly(spec, &path)?
        };
        assert_eq!(growth_values(&reader)?, expected, "scan {scan}");
        assert_eq!(
            checkpoints(&crate::pages::all_entries!(reader)),
            3,
            "scan {scan}"
        );
        assert_eq!(reader.record_count()?, before.len() + 1, "scan {scan}");
    }
    assert_eq!(strays(directory.path(), &path), Vec::<String>::new());
    Ok(())
}

#[test]
fn a_replacement_past_the_file_length_limit_is_refused_and_leaves_the_file_alone()
-> varlit::Result<()> {
    let _publication = publication();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("bounded.varlit");
    let spec = PlainFormat::spec().with_anchors(AnchorPolicy::NONE);
    let mut writer = spec.create(&path)?;
    writer.push(&note("short"))?;
    writer.push(&Tick { value: 7 })?;
    writer.sync()?;
    drop(writer);
    let before = std::fs::read(&path)?;

    // The file fits its limit exactly; a longer note does not.
    let len = before.len() as u64;
    let bounded = spec.with_read_limits(spec.read_limits().with_max_file_len(len));
    let mut writer = bounded.open(&path)?;
    // Opening for writing updates the header in place; compare from here.
    let before = std::fs::read(&path)?;
    let error = writer
        .replace_block(0, &note("longer than before"))
        .unwrap_err();
    // The longer note is 13 bytes longer, and so is the file it would make.
    assert_eq!(length_limit(&error), Some((len + 13, len)), "{error:?}");
    assert!(
        std::fs::read(&path)? == before,
        "the refusal changed the file"
    );
    assert_eq!(strays(directory.path(), &path), Vec::<String>::new());

    // Nothing was published, so the writer goes on: a same-length note fits.
    writer.replace_block(0, &note("SHORT"))?;
    assert_eq!(notes(&writer)?, ["SHORT"]);
    assert_eq!(ticks(&writer)?, [7]);
    assert_eq!(std::fs::metadata(&path)?.len(), len);
    assert_eq!(strays(directory.path(), &path), Vec::<String>::new());
    Ok(())
}

#[cfg(feature = "__test-fault-injection")]
#[test]
fn replace_block_reports_a_pending_parent_sync_and_moves_to_the_published_generation()
-> varlit::Result<()> {
    let _publication = publication();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("pending.varlit");
    let spec = PlainFormat::spec();
    let mut writer = spec.create(&path)?;
    writer.push(&note("old"))?;
    writer.push(&Tick { value: 1 })?;
    writer.sync()?;

    VarlitFile::inject_parent_sync_failures(1);
    let error = writer
        .replace_block(0, &note("new and longer"))
        .unwrap_err();
    match &error {
        Error::PublishedButParentSyncPending { path: reported, .. } => {
            assert_eq!(Path::new(reported), path.as_path());
        }
        other => panic!("expected PublishedButParentSyncPending, got {other:?}"),
    }

    // The pathname already names the new generation.
    let reader = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(notes(&reader)?, ["new and longer"]);
    assert_eq!(ticks(&reader)?, [1]);
    drop(reader);

    // The writer moved with it: what it appends next is in the same file.
    writer.push(&Tick { value: 2 })?;
    writer.sync()?;
    drop(writer);
    let reader = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(notes(&reader)?, ["new and longer"]);
    assert_eq!(ticks(&reader)?, [1, 2]);
    assert_eq!(strays(directory.path(), &path), Vec::<String>::new());
    Ok(())
}

#[cfg(feature = "__test-fault-injection")]
#[test]
fn replace_block_poisons_the_writer_when_its_publication_is_indeterminate() -> varlit::Result<()> {
    let _publication = publication();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("indeterminate.varlit");
    let spec = PlainFormat::spec();
    let mut writer = spec.create(&path)?;
    writer.push(&note("old"))?;
    writer.push(&Tick { value: 1 })?;
    writer.sync()?;
    let before = std::fs::read(&path)?;

    VarlitFile::inject_replace_indeterminate_failures(1);
    let error = writer
        .replace_block(0, &note("new and longer"))
        .unwrap_err();
    assert!(
        matches!(error, Error::ReplacePublicationIndeterminate { .. }),
        "{error:?}"
    );

    // The fault fires before the rename: the path still names the old bytes,
    // and the new generation is kept beside it for reconciliation.
    assert!(
        std::fs::read(&path)? == before,
        "the path names other bytes"
    );
    let kept = strays(directory.path(), &path);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].contains(".rewrite."), "{kept:?}");

    for refused in [
        writer.replace_block(0, &note("again")).map(drop),
        writer.push(&Tick { value: 2 }).map(drop),
        writer.sync().map(drop),
    ] {
        assert!(
            matches!(refused, Err(Error::WriterPoisoned(_))),
            "{refused:?}"
        );
    }
    drop(writer);
    assert!(
        std::fs::read(&path)? == before,
        "the path names other bytes"
    );
    let reader = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(notes(&reader)?, ["old"]);
    Ok(())
}

fn anchored_spec() -> FormatSpec {
    // An 8 KiB spacing, so a small fixture crosses many anchors.
    AnchoredFormat::spec().with_anchors(AnchorPolicy::every(13, true))
}

const PAIRS: u64 = 400;

/// Writes `PAIRS` ticks and notes; returns the offset of every tick.
fn write_anchored(path: &Path) -> varlit::Result<Vec<u64>> {
    let mut writer = anchored_spec().create(path)?;
    let mut offsets = Vec::new();
    for i in 0..PAIRS {
        offsets.push(writer.push_info(&Tick { value: i })?.record_offset);
        writer.push(&note(&"n".repeat((i % 200) as usize)))?;
        if i % 50 == 49 {
            writer.flush()?;
        }
    }
    writer.flush()?;
    Ok(offsets)
}

/// The byte positions at which two equally long byte strings differ.
fn differing(before: &[u8], after: &[u8]) -> Vec<usize> {
    assert_eq!(before.len(), after.len());
    (0..before.len())
        .filter(|at| before[*at] != after[*at])
        .collect()
}

#[test]
fn a_mark_past_the_first_anchor_changes_only_the_flag_word_of_its_record() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("anchored.varlit");
    let offsets = write_anchored(&path)?;
    let before = std::fs::read(&path)?;
    assert!(
        before.len() > 6 * 8192,
        "the fixture is {} bytes: too short to cross anchors",
        before.len()
    );

    let mut writer = anchored_spec().open(&path)?;
    // Late, early, and late again behind the first: each is its own proof.
    for pair in [350usize, 20, 390, 351] {
        let target = offsets[pair];
        assert!(!writer.record_is_dead(target)?);
        writer.mark_record_dead(target)?;
        assert!(writer.record_is_dead(target)?, "tick {pair}");
    }
    // A repeated mark is not a second write.
    writer.mark_record_dead(offsets[350])?;
    writer.flush()?;
    drop(writer);

    // Four records were marked, and one bit of each one's footer changed.
    let after = std::fs::read(&path)?;
    let changed = differing(&before, &after);
    assert_eq!(changed.len(), 4, "{changed:?}");
    for at in &changed {
        assert_eq!(before[*at] ^ after[*at], 1, "byte {at}");
    }

    let reader = VarlitFile::open_readonly_scan(anchored_spec(), &path)?;
    let dead: Vec<u64> = crate::pages::all_entries!(reader)
        .iter()
        .filter(|entry| entry.is_dead())
        .map(|entry| entry.record_offset())
        .collect();
    assert_eq!(
        dead,
        [offsets[20], offsets[350], offsets[351], offsets[390]]
    );
    assert_eq!(
        ticks(&reader)?,
        (0..PAIRS).collect::<Vec<_>>(),
        "a dead record is still read"
    );
    Ok(())
}

#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_mark_past_an_anchor_frames_from_that_anchor_and_not_from_the_start() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("bounded-walk.varlit");
    let offsets = write_anchored(&path)?;
    let mut writer = anchored_spec().open(&path)?;
    let total = writer.record_count()? as u64;
    assert!(total > 2 * PAIRS);

    // The first mark of a handle has no cached boundary to start from.
    let framed = VarlitFile::records_framed();
    writer.mark_record_dead(offsets[300])?;
    let framed = VarlitFile::records_framed() - framed;
    assert!(
        framed < 150,
        "marking one record framed {framed} of {total} records"
    );
    assert!(writer.record_is_dead(offsets[300])?);
    Ok(())
}

#[test]
fn a_mark_between_record_boundaries_past_an_anchor_is_refused_without_writing() -> varlit::Result<()>
{
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("interior.varlit");
    let offsets = write_anchored(&path)?;
    let mut writer = anchored_spec().open(&path)?;
    // Opening for writing updates the header in place; compare from here.
    let before = std::fs::read(&path)?;

    // Inside a record's header, inside the payload of the note that follows
    // it, and one byte short of the next record.
    for interior in [
        offsets[350] + 1,
        offsets[350] + 80,
        offsets[351] - 1,
        offsets[20] + 3,
    ] {
        let error = writer.mark_record_dead(interior).unwrap_err();
        assert!(
            matches!(
                error,
                Error::InvalidCanonicalEncoding("offset is not a native record boundary")
            ),
            "offset {interior}: {error:?}"
        );
        assert!(
            std::fs::read(&path)? == before,
            "the refusal at {interior} changed the file"
        );
    }
    // The refusals left the handle able to mark a real record.
    writer.mark_record_dead(offsets[351])?;
    assert!(writer.record_is_dead(offsets[351])?);
    assert!(!writer.record_is_dead(offsets[350])?);
    Ok(())
}

#[test]
fn a_replacement_past_the_file_length_limit_is_reported_as_the_limit_error() -> varlit::Result<()> {
    let _publication = publication();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("typed-limit.varlit");
    let spec = PlainFormat::spec().with_anchors(AnchorPolicy::NONE);
    let mut writer = spec.create(&path)?;
    writer.push(&note("short"))?;
    writer.sync()?;
    drop(writer);
    let len = std::fs::metadata(&path)?.len();

    let bounded = spec.with_read_limits(spec.read_limits().with_max_file_len(len));
    let mut writer = bounded.open(&path)?;
    // An append past the limit is the typed error.
    let error = writer.push(&Tick { value: 1 }).unwrap_err();
    assert!(
        matches!(
            error,
            Error::LimitExceeded {
                resource: "file length",
                ..
            }
        ),
        "{error:?}"
    );
    // So should a replacement past it be.
    let error = writer
        .replace_block(0, &note("longer than before"))
        .unwrap_err();
    assert!(
        matches!(
            error,
            Error::LimitExceeded {
                resource: "file length",
                ..
            }
        ),
        "{error:?}"
    );
    Ok(())
}

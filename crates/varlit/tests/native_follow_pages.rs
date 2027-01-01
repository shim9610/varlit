//! A native reader tails a file in pages and verifies it with progress.
//!
//! `Page::resume` is where a paged walk stopped, also at the end of the file;
//! after `follow` a read from it returns only the records published since.
//! `verify_all_with_progress` reports progress and stops on cancellation.

use std::path::Path;

use varlit::{
    Error, FormatSpec, ScanCancellationToken, ScanOptions, ScanProgress, ScanProgressPhase,
    varlit_format,
};

varlit_format! {
    pub format Tail {
        magic: b"TAILPAGE";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        commit: transaction_marker(on_flush, single_barrier);
        blocks {
            variable Event(id = 1) {
                step: u64,
                what: Vec<u8>,
            }
            variable Note(id = 2) {
                text: Vec<u8>,
            }
        }
    }
}

fn spec() -> FormatSpec {
    Tail::spec()
}

fn event(step: u64) -> Event {
    Event {
        step,
        what: vec![step as u8; 1 + (step as usize % 7)],
    }
}

fn push_events(
    writer: &mut varlit::VarlitWriter,
    steps: std::ops::Range<u64>,
) -> varlit::Result<()> {
    for step in steps {
        writer.push(&event(step))?;
        if step % 3 == 0 {
            writer.push(&Note {
                text: b"between".to_vec(),
            })?;
        }
    }
    writer.flush()?;
    writer.sync().map(|_| ())
}

/// Reads every `Event` from `from` (the start when `None`) in pages of two,
/// and returns their steps and the cursor to resume from.
fn read_events(
    reader: &varlit::VarlitReader,
    from: Option<varlit::PageCursor>,
) -> varlit::Result<(Vec<u64>, varlit::PageCursor)> {
    let mut steps = Vec::new();
    let mut payload = Vec::new();
    let mut page = [event(0), event(0)];
    let mut at = from;
    loop {
        let read = match at {
            Some(from) => reader.blocks_from::<Event>(from, &mut payload, &mut page)?,
            None => reader.blocks::<Event>(&mut payload, &mut page)?,
        };
        steps.extend(page[..read.filled].iter().map(|event| event.step));
        match read.next {
            Some(next) => at = Some(next),
            None => return Ok((steps, read.resume)),
        }
    }
}

fn path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("tail.vl")
}

fn create(path: &Path) -> varlit::Result<varlit::VarlitWriter> {
    spec().create_writer(path)
}

#[test]
fn a_reader_resumes_after_follow_with_only_the_new_records() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = path(&dir);
    let mut writer = create(&path)?;
    push_events(&mut writer, 0..10)?;

    let mut reader = spec().open_reader(&path)?;
    let (steps, resume) = read_events(&reader, None)?;
    assert_eq!(steps, (0..10).collect::<Vec<_>>());
    assert_eq!(resume.offset(), reader.committed_len());

    // Nothing new: resuming at the end returns nothing.
    let (steps, again) = read_events(&reader, Some(resume))?;
    assert!(steps.is_empty());
    assert_eq!(again, resume);

    push_events(&mut writer, 10..15)?;
    let before = reader.committed_len();
    assert!(reader.follow()? > 0);
    assert!(reader.committed_len() > before);

    let (steps, resume) = read_events(&reader, Some(resume))?;
    assert_eq!(steps, (10..15).collect::<Vec<_>>());
    assert_eq!(resume.offset(), reader.committed_len());

    push_events(&mut writer, 15..16)?;
    reader.follow()?;
    let (steps, _) = read_events(&reader, Some(resume))?;
    assert_eq!(steps, vec![15]);
    Ok(())
}

#[test]
fn records_written_and_not_yet_published_are_not_read() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = path(&dir);
    let mut writer = create(&path)?;
    push_events(&mut writer, 0..4)?;
    let mut reader = spec().open_reader(&path)?;
    let (_, resume) = read_events(&reader, None)?;

    // Pushed, not flushed: no commit marker, so nothing to adopt.
    writer.push(&event(4))?;
    assert_eq!(reader.follow()?, 0);
    let (steps, same) = read_events(&reader, Some(resume))?;
    assert!(steps.is_empty());
    assert_eq!(same, resume);

    writer.flush()?;
    writer.sync()?;
    reader.follow()?;
    let (steps, _) = read_events(&reader, Some(resume))?;
    assert_eq!(steps, vec![4]);
    Ok(())
}

#[test]
fn verify_with_progress_counts_what_verify_all_counts() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = path(&dir);
    let mut writer = create(&path)?;
    push_events(&mut writer, 0..40)?;
    let reader = spec().open_reader(&path)?;

    let mut seen: Vec<ScanProgress> = Vec::new();
    let options = ScanOptions::default().with_progress(
        varlit::ScanProgressOptions::default().with_every_records(std::num::NonZeroU64::new(5)),
    );
    let verified = reader.verify_all_with_progress(options, |progress| seen.push(progress))?;
    assert_eq!(verified, reader.verify_all()?);
    assert!(verified >= 40);

    let first = seen.first().expect("a started report");
    let last = seen.last().expect("a complete report");
    assert_eq!(first.phase, ScanProgressPhase::Started);
    assert_eq!(last.phase, ScanProgressPhase::Complete);
    assert_eq!(last.records, verified as u64);
    assert!(seen.len() > 2, "running reports every five records");
    assert!(
        seen.windows(2)
            .all(|pair| pair[0].current_offset <= pair[1].current_offset)
    );
    assert!(last.current_offset <= reader.committed_len());
    Ok(())
}

#[test]
fn a_cancelled_verify_stops_with_its_progress() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = path(&dir);
    let mut writer = create(&path)?;
    push_events(&mut writer, 0..40)?;
    let reader = spec().open_reader(&path)?;

    let token = ScanCancellationToken::new();
    let options = ScanOptions::default()
        .with_progress(
            varlit::ScanProgressOptions::default().with_every_records(std::num::NonZeroU64::new(1)),
        )
        .with_cancellation(&token);
    let result = reader.verify_all_with_progress(options, |progress| {
        if progress.records == 10 {
            token.cancel();
        }
    });
    match result {
        Err(Error::ScanCancelled { progress }) => assert_eq!(progress.records, 10),
        other => panic!("expected a cancelled scan, got {other:?}"),
    }
    // Nothing was changed: a full pass still succeeds.
    assert!(reader.verify_all()? >= 40);
    Ok(())
}

#[test]
fn snapshot_status_reports_what_follow_then_adopts() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = path(&dir);
    let mut writer = create(&path)?;
    push_events(&mut writer, 0..5)?;
    let mut reader = spec().open_reader(&path)?;
    let (_, resume) = read_events(&reader, None)?;

    let idle = reader.snapshot_status()?;
    assert_eq!(idle.committed_len, reader.committed_len());
    assert_eq!((idle.records_behind, idle.bytes_behind), (0, 0));

    push_events(&mut writer, 5..9)?;
    // Written and not committed: not counted.
    writer.push(&event(9))?;
    let status = reader.snapshot_status()?;
    assert!(status.records_behind >= 4, "{status:?}");
    assert!(status.bytes_behind > 0);
    // Asking adopts nothing, and asking again gives the same answer.
    assert_eq!(status.committed_len, reader.committed_len());
    assert_eq!(reader.snapshot_status()?, status);
    let (steps, _) = read_events(&reader, Some(resume))?;
    assert!(steps.is_empty());

    let before = reader.committed_len();
    assert_eq!(reader.follow()?, status.bytes_behind);
    assert_eq!(reader.committed_len(), before + status.bytes_behind);
    let (steps, _) = read_events(&reader, Some(resume))?;
    assert_eq!(steps, (5..9).collect::<Vec<_>>());

    let after = reader.snapshot_status()?;
    assert_eq!((after.records_behind, after.bytes_behind), (0, 0));

    drop(writer);
    Ok(())
}

#[test]
fn snapshot_status_then_follow_on_an_unmarked_format() -> varlit::Result<()> {
    varlit_format! {
        pub format Loose {
            magic: b"TAILLOOS";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            // Visible once written: the append log.
            log_storage: linear;
            commit: record_footer;
            blocks {
                variable Line(id = 1) { n: u64, }
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("loose.vl");
    let mut writer = Loose::spec().create_writer(&path)?;
    writer.push(&Line { n: 0 })?;
    writer.sync()?;
    let mut reader = Loose::spec().open_reader(&path)?;
    for n in 1..4 {
        writer.push(&Line { n })?;
    }
    writer.flush()?;
    let status = reader.snapshot_status()?;
    assert_eq!(status.records_behind, 3);
    assert_eq!(reader.follow()?, status.bytes_behind);
    let after = reader.snapshot_status()?;
    assert_eq!((after.records_behind, after.bytes_behind), (0, 0));
    // Idle: nothing new, and the follow after an idle status adopts nothing.
    assert_eq!(reader.follow()?, 0);
    Ok(())
}

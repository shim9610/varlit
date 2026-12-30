//! `sync` and `close` commit under `transaction_marker(on_flush)`: what they
//! return success for is there at the next open. Under an explicit policy
//! only a commit commits.

#![allow(dead_code)] // the readers and writers each format declares

use std::path::Path;

use varlit::{CommitOutcome, FormatSpec, VarlitFile, VarlitWriter, varlit_format};

macro_rules! declare {
    ($name:ident, $magic:literal, $commit:ident $(, $mode:ident)?) => {
        varlit_format! {
            pub format $name {
                magic: $magic;
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32_with_header;
                log_storage: linear;
                commit: transaction_marker($commit $(, $mode)?);
                blocks {
                    fixed Tick(id = 4) {
                        step: u64,
                    }
                }
            }
        }
    };
}

mod flushed {
    use super::*;
    declare!(Log, b"SYNCOM01", on_flush);
}
mod single {
    use super::*;
    declare!(Log, b"SYNCOM02", on_flush, single_barrier);
}
mod linked {
    use super::*;
    declare!(Log, b"SYNCOM03", on_flush, linked);
}
mod explicit {
    use super::*;
    declare!(Log, b"SYNCOM04", explicit);
}

fn specs() -> [(&'static str, FormatSpec, bool); 4] {
    [
        ("on_flush", flushed::Log::spec(), true),
        ("single_barrier", single::Log::spec(), true),
        ("linked", linked::Log::spec(), true),
        ("explicit", explicit::Log::spec(), false),
    ]
}

fn push(writer: &mut VarlitWriter, step: u64) -> varlit::Result<()> {
    writer.push(&flushed::Tick { step }).map(drop)
}

/// The steps a reader and then a writer open find.
fn kept(spec: FormatSpec, path: &Path) -> varlit::Result<Vec<u64>> {
    let steps = |file: &VarlitFile| {
        file.verify_all()?;
        let mut ticks = [const { flushed::Tick { step: 0 } }; 8];
        let page = file.blocks(&mut Vec::new(), &mut ticks)?;
        let steps = ticks[..page.filled].iter().map(|tick| tick.step);
        Ok::<_, varlit::Error>(steps.collect::<Vec<_>>())
    };
    let read = steps(spec.open_reader(path)?.file())?;
    assert_eq!(steps(spec.open_writer(path)?.file())?, read);
    Ok(read)
}

#[test]
fn what_a_sync_or_a_close_stored_is_there_at_the_next_open() -> varlit::Result<()> {
    for (name, spec, commits) in specs() {
        for close in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("log");
            let mut writer = spec.create_writer(&path)?;
            push(&mut writer, 0)?;
            writer.commit_durable()?;
            push(&mut writer, 1)?;
            if close {
                writer.close()?;
            } else {
                let outcome = writer.sync()?;
                let committed = matches!(outcome, CommitOutcome::Committed(_));
                assert_eq!(committed, commits, "{name}: {outcome:?}");
                // Nothing new: the next one commits nothing.
                let again = writer.sync()?;
                assert!(matches!(again, CommitOutcome::NotCommitted), "{name}");
                drop(writer);
            }
            let expected: &[u64] = if commits { &[0, 1] } else { &[0] };
            assert_eq!(kept(spec, &path)?, expected, "{name}, close {close}");
        }
    }
    Ok(())
}

#[test]
fn a_flush_before_a_sync_leaves_it_nothing_to_commit() -> varlit::Result<()> {
    for (name, spec, _) in specs().into_iter().filter(|(_, _, commits)| *commits) {
        let dir = tempfile::tempdir()?;
        let mut files = Vec::new();
        for flush in [false, true] {
            let path = dir.path().join(format!("log{flush}"));
            let mut writer = spec.create_writer(&path)?;
            for step in 0..3 {
                push(&mut writer, step)?;
                if flush {
                    writer.flush()?;
                }
                writer.sync()?;
            }
            writer.close()?;
            assert_eq!(kept(spec, &path)?, [0, 1, 2], "{name}");
            files.push(std::fs::metadata(&path)?.len());
        }
        assert_eq!(files[0], files[1], "{name}: one marker per transaction");
    }
    Ok(())
}

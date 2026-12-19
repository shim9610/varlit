//! A replacement must not carry the old file's published end into the new
//! generation (#197).
//!
//! `replace_block`, `replace_rewrite` and `defragment` write the new
//! generation's header from the handle's cached header extensions. The `VPUB`
//! published-end block in that cache is the one read when the handle opened:
//! the writer moves the end in the file, not in the cache. A new generation
//! that copied it named an end measured against the old file, so a crash
//! after the rename and before the rebind republished the end (or a power loss
//! before the rebind's slot write reached the disk) left readers bounded at a
//! stale offset, hiding durable records.
//!
//! `replace_rewrite` refuses the transaction-marker formats whose native
//! writers publish an end, so it is covered by the unit test of the shared
//! header reset (`a_replacement_header_carries_no_published_end`).
//!
//! `replace_fixed` copies the live file byte for byte, published end included;
//! the copy is the same length, so that end is still right. What it must not
//! do is leave its writer unable to publish later commits, which the second
//! test checks for every route.
//!
//! The first test captures the file's bytes at the `"replace.published"` window
//! (after the rename, before the rebind), and writes them back after the writer
//! is dropped: exactly the state a crash there leaves, without leaking the
//! handle. It needs the `__test-fault-injection` feature for the hook. The
//! `Live` format checks record CRCs, so the file needs the `integrity` feature.

#![cfg(feature = "integrity")]

#[path = "support/pages.rs"]
mod pages;

use std::path::Path;
#[cfg(feature = "__test-fault-injection")]
use std::sync::Mutex;

use varlit::{VarlitBlock, VarlitEmpty, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 10, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    pub struct Live {
        magic: b"VRPUBEN1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Reading];
    }
}

varlit_format! {
    pub struct Plain {
        magic: b"VRPUBEN2";
        version: 1;
        endian: little;
        schema_hash: computed;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        blocks: [Reading];
    }
}

#[cfg(feature = "__test-fault-injection")]
/// The file's bytes as they were at the `"replace.published"` window.
static CAPTURED: Mutex<Option<Vec<u8>>> = Mutex::new(None);

#[cfg(feature = "__test-fault-injection")]
fn capture(point: &'static str, path: &Path) {
    if point == "replace.published" {
        *CAPTURED.lock().unwrap() = Some(std::fs::read(path).unwrap());
    }
}

#[cfg(feature = "__test-fault-injection")]
/// Clears this thread's hook when the test leaves, pass or fail.
struct HookGuard;

#[cfg(feature = "__test-fault-injection")]
impl HookGuard {
    fn arm() -> Self {
        CAPTURED.lock().unwrap().take();
        varlit::VarlitFile::set_publication_window_hook(Some(capture));
        Self
    }
}

#[cfg(feature = "__test-fault-injection")]
impl Drop for HookGuard {
    fn drop(&mut self) {
        varlit::VarlitFile::set_publication_window_hook(None);
    }
}

fn values(spec: varlit::FormatSpec, path: &Path) -> varlit::Result<Vec<u64>> {
    let file = varlit::VarlitFile::open_readonly(spec, path)?;
    let blocks = crate::pages::all_blocks!(file, Reading)?;
    let mut all = Vec::new();
    let mut item = Reading::empty();
    let mut cursor = blocks.cursor();
    while cursor.next_into(&mut item)? {
        all.push(item.value);
    }
    Ok(all)
}

#[cfg(feature = "__test-fault-injection")]
#[derive(Clone, Copy, Debug)]
enum Route {
    Defragment,
    ReplaceBlock,
}

#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_replacement_does_not_publish_the_end_its_handle_opened_with() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    for route in [Route::Defragment, Route::ReplaceBlock] {
        let spec = match route {
            Route::Defragment => Live::spec(),
            Route::ReplaceBlock => Plain::spec(),
        };
        let path = directory.path().join(format!("{route:?}.varlit"));
        // The first session publishes the end after record 9.
        let mut writer = varlit::VarlitFile::create(spec, &path)?;
        for value in 0..10 {
            writer.push(&Reading { value })?;
        }
        writer.flush()?;
        writer.close()?;

        // The second session's handle caches that end when it opens, then
        // moves it in the file with durable records 10..19.
        let mut writer = varlit::VarlitFile::open(spec, &path)?;
        let mut offsets = Vec::new();
        for value in 10..20 {
            offsets.push(writer.push_info(&Reading { value })?.record_offset);
        }
        writer.flush()?;
        writer.sync()?;
        let expected: Vec<u64> = match route {
            Route::Defragment => {
                for offset in &offsets[..5] {
                    writer.mark_record_dead(*offset)?;
                }
                writer.flush()?;
                writer.sync()?;
                (0..10).chain(15..20).collect()
            }
            Route::ReplaceBlock => std::iter::once(100).chain(1..20).collect(),
        };

        let guard = HookGuard::arm();
        match route {
            Route::Defragment => {
                writer.defragment()?;
            }
            Route::ReplaceBlock => {
                writer.replace_block(0, &Reading { value: 100 })?;
            }
        }
        drop(guard);
        assert_eq!(
            values(spec, &path)?,
            expected,
            "{route:?}: after the rebind"
        );
        let crashed = CAPTURED
            .lock()
            .unwrap()
            .take()
            .expect("the replacement reached its publication window");
        writer.close()?;

        // A crash between the rename and the rebind's published end.
        std::fs::write(&path, &crashed)?;
        assert_eq!(
            values(spec, &path)?,
            expected,
            "{route:?}: the new generation as the rename left it"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Any {
    Defragment,
    ReplaceBlock,
    ReplaceFixed,
}

/// After any replacement the writer goes on publishing its commits: records
/// pushed and flushed after the rebind are visible to a new reader.
#[test]
fn a_replacement_keeps_publishing_later_commits() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    for route in [Any::Defragment, Any::ReplaceBlock, Any::ReplaceFixed] {
        let spec = match route {
            Any::Defragment => Live::spec(),
            Any::ReplaceBlock | Any::ReplaceFixed => Plain::spec(),
        };
        let path = directory.path().join(format!("{route:?}-later.varlit"));
        let mut writer = varlit::VarlitFile::create(spec, &path)?;
        for value in 0..10 {
            writer.push(&Reading { value })?;
        }
        writer.flush()?;
        writer.close()?;

        let mut writer = varlit::VarlitFile::open(spec, &path)?;
        let mut offsets = Vec::new();
        for value in 10..20 {
            offsets.push(writer.push_info(&Reading { value })?.record_offset);
        }
        writer.flush()?;
        writer.sync()?;
        let mut expected: Vec<u64> = match route {
            Any::Defragment => {
                for offset in &offsets[..5] {
                    writer.mark_record_dead(*offset)?;
                }
                writer.flush()?;
                writer.sync()?;
                writer.defragment()?;
                (0..10).chain(15..20).collect()
            }
            Any::ReplaceBlock => {
                writer.replace_block(0, &Reading { value: 100 })?;
                std::iter::once(100).chain(1..20).collect()
            }
            Any::ReplaceFixed => {
                writer.replace_fixed(0, &Reading { value: 100 })?;
                std::iter::once(100).chain(1..20).collect()
            }
        };
        assert_eq!(
            values(spec, &path)?,
            expected,
            "{route:?}: after the rebind"
        );
        for value in 20..25 {
            writer.push(&Reading { value })?;
        }
        writer.flush()?;
        writer.sync()?;
        expected.extend(20..25);
        assert_eq!(
            values(spec, &path)?,
            expected,
            "{route:?}: commits after the replacement"
        );
        writer.close()?;
    }
    Ok(())
}

/// The offset of the first `VPUB` slot in `bytes`.
fn published_end_slots(bytes: &[u8]) -> usize {
    let magic = bytes
        .windows(4)
        .position(|window| window == b"VPUB")
        .expect("the file has a published end block");
    // `magic[4] | len u32 | version u16 | reserved u16 | reserved u32`.
    magic + 8 + 8
}

/// A replacement leaves both slots blank, and the writer's rebind then writes
/// one of them. A crash that tears that first write leaves one blank slot and
/// one that fails its checksum: the answer before the write was the blank
/// block's, which bounds no reader, and a torn write must not hide more than
/// that. Read as damaged instead, the block kept a fresh reader at the start
/// of the log, and every record of the new generation was hidden until a
/// writer opened the file again.
#[test]
fn a_torn_first_slot_write_after_a_replacement_hides_nothing() -> varlit::Result<()> {
    const SLOT: usize = 24;
    let directory = tempfile::tempdir()?;
    for route in [Any::Defragment, Any::ReplaceBlock] {
        let spec = match route {
            Any::Defragment => Live::spec(),
            _ => Plain::spec(),
        };
        let path = directory.path().join(format!("{route:?}-torn.varlit"));
        let mut writer = varlit::VarlitFile::create(spec, &path)?;
        let mut offsets = Vec::new();
        for value in 0..10 {
            offsets.push(writer.push_info(&Reading { value })?.record_offset);
        }
        writer.flush()?;
        writer.sync()?;
        let expected: Vec<u64> = match route {
            Any::Defragment => {
                writer.mark_record_dead(offsets[3])?;
                writer.flush()?;
                writer.sync()?;
                writer.defragment()?;
                (0..10).filter(|value| *value != 3).collect()
            }
            _ => {
                writer.replace_block(0, &Reading { value: 100 })?;
                std::iter::once(100).chain(1..10).collect()
            }
        };
        // The file as the rebind left it: one slot written, the other blank.
        let mut bytes = std::fs::read(&path)?;
        writer.close()?;
        let slots = published_end_slots(&bytes);
        let blank = [0u8; SLOT];
        let written = match (
            bytes[slots..slots + SLOT] == blank,
            bytes[slots + SLOT..slots + 2 * SLOT] == blank,
        ) {
            (true, false) => slots + SLOT,
            (false, true) => slots,
            other => panic!("{route:?}: expected one blank slot, found {other:?}"),
        };
        // The crash: the second half of the written slot never landed.
        bytes[written + SLOT / 2..written + SLOT].fill(0);
        std::fs::write(&path, &bytes)?;
        assert_eq!(values(spec, &path)?, expected, "{route:?}: a fresh reader");
        // The next writer republishes the end and the records stay.
        let writer = varlit::VarlitFile::open(spec, &path)?;
        writer.close()?;
        assert_eq!(
            values(spec, &path)?,
            expected,
            "{route:?}: after the next writer"
        );
    }
    Ok(())
}

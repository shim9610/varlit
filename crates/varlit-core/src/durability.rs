//! How far a durable sync reaches: into the drive's own write cache, or only
//! to the drive.
//!
//! On Linux, FreeBSD and Windows a file sync (`fdatasync`/`fsync`,
//! `FlushFileBuffers`) already asks the drive to flush its write cache, so the
//! two settings behave alike there. On Apple platforms a plain `fsync(2)`
//! hands the data to the drive without flushing its cache; only
//! `fcntl(F_FULLFSYNC)` does, at several milliseconds per call on typical
//! hardware. Rust's `File::sync_data`/`sync_all` use `F_FULLFSYNC` there.
//! [`DeviceFlush`] chooses between the two.

#![allow(unsafe_code)]

use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};

/// Whether a durable sync also flushes the drive's write cache.
///
/// This is runtime policy, like [`crate::ReadLimits`]: it is not stored in a
/// file, not part of the schema hash, and two handles of the same file may
/// differ. It affects only Apple platforms; see the module documentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DeviceFlush {
    /// Flush the drive's write cache too (`F_FULLFSYNC` on Apple platforms):
    /// a completed sync survives power loss on drives that honour the flush.
    /// The default.
    #[default]
    Full,
    /// Stop at the operating system's plain sync (`fsync(2)` on Apple
    /// platforms): the data has left the OS, but may still sit in the
    /// drive's volatile cache, so a power loss can lose or reorder writes
    /// the sync reported complete. This is SQLite's default on macOS
    /// (`PRAGMA fullfsync=OFF`). Elsewhere it behaves as [`Self::Full`].
    Os,
}

impl DeviceFlush {
    /// Whether this setting changes anything on the platform this build
    /// targets.
    pub const fn differs_on_this_platform() -> bool {
        cfg!(any(target_os = "macos", target_os = "ios"))
    }
}

#[cfg(test)]
std::thread_local! {
    /// The length of the file at each sync of this thread, in order.
    static SYNCED_LENGTHS: std::cell::RefCell<Vec<u64>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the file length at each sync this thread made since the last call.
#[cfg(test)]
pub(crate) fn take_synced_lengths() -> Vec<u64> {
    SYNCED_LENGTHS.with(std::cell::RefCell::take)
}

/// Makes `file`'s data durable under `flush`.
pub(crate) fn sync_data(file: &File, flush: DeviceFlush) -> std::io::Result<()> {
    #[cfg(test)]
    note_sync(file)?;
    match flush {
        DeviceFlush::Full => file.sync_data(),
        DeviceFlush::Os => os_sync(file, false),
    }
}

/// Makes `file`'s data and metadata durable under `flush`.
pub(crate) fn sync_all(file: &File, flush: DeviceFlush) -> std::io::Result<()> {
    #[cfg(test)]
    note_sync(file)?;
    match flush {
        DeviceFlush::Full => file.sync_all(),
        DeviceFlush::Os => os_sync(file, true),
    }
}

#[cfg(test)]
fn note_sync(file: &File) -> std::io::Result<()> {
    let len = file.metadata()?.len();
    SYNCED_LENGTHS.with(|lengths| lengths.borrow_mut().push(len));
    Ok(())
}

/// A plain `fsync(2)` on Apple platforms, which `std` replaces with
/// `F_FULLFSYNC`. Data and metadata are both synced: Apple has no separate
/// data-only sync that skips the drive flush.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn os_sync(file: &File, _metadata: bool) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    loop {
        // SAFETY: `fsync` takes a file descriptor and touches no memory; the
        // descriptor is valid for as long as `file` is borrowed.
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Elsewhere the standard sync already is the operating system's sync.
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn os_sync(file: &File, metadata: bool) -> std::io::Result<()> {
    if metadata {
        file.sync_all()
    } else {
        file.sync_data()
    }
}

/// Offsets below this are tracked apart from the rest: the header's slots are
/// rewritten at every publication, the log grows at its end, and one range
/// over both would be the whole file.
const HEAD: u64 = 64 * 1024;

/// The bytes one call moves when a failed barrier's writes are made again.
const REWRITE_CHUNK: usize = 16 * 1024;

/// One range covering every write noted since it was last cleared. Empty when
/// `start >= end`.
#[derive(Debug)]
struct Written {
    start: AtomicU64,
    end: AtomicU64,
}

impl Written {
    const fn new(start: u64, end: u64) -> Self {
        Self {
            start: AtomicU64::new(start),
            end: AtomicU64::new(end),
        }
    }

    #[inline]
    fn note(&self, start: u64, end: u64) {
        if start < self.start.load(Relaxed) {
            self.start.store(start, Relaxed);
        }
        if end > self.end.load(Relaxed) {
            self.end.store(end, Relaxed);
        }
    }

    fn clear(&self) {
        self.start.store(u64::MAX, Relaxed);
        self.end.store(0, Relaxed);
    }
}

/// What a writer's file may hold that storage does not, so that a barrier
/// asked for again after one that failed does what it says.
///
/// When a barrier fails, Linux reports the error once and calls the pages it
/// could not write clean. The next barrier then succeeds without writing them.
/// So a failed barrier here writes every byte it was to cover again, from the
/// file as it reads: the pages are waiting to be written once more, and the
/// next barrier, of this handle or of one opened later, stores them or fails.
///
/// A file system may also drop the pages it could not write, and the file then
/// reads as storage has it. What was lost is no longer there to write again;
/// [`Self::failed`] tells the owner to check what the file holds before it
/// acknowledges anything.
///
/// Until its first barrier a handle counts the whole file as unsynced: an
/// earlier writer may have left bytes it never synced.
///
/// One writer owns the file, so the atomics order nothing: they let the
/// writes, which take `&self`, note where they went.
#[derive(Debug)]
pub(crate) struct Unsynced {
    head: Written,
    rest: Written,
    /// [`HEALTHY`], [`FAILED`] or [`REWRITE_PENDING`].
    state: AtomicU8,
    /// A barrier failed, and the owner has not looked at what the file holds
    /// since ([`Self::checked`]). A barrier that completes does not clear it:
    /// it may be one of a rollback, which acknowledges nothing.
    unchecked: AtomicBool,
}

const HEALTHY: u8 = 0;
/// The last barrier failed; what it was to cover was written again.
const FAILED: u8 = 1;
/// The last barrier failed and so did writing again.
const REWRITE_PENDING: u8 = 2;

impl Unsynced {
    pub(crate) const fn everything() -> Self {
        Self {
            head: Written::new(0, HEAD),
            rest: Written::new(HEAD, u64::MAX),
            state: AtomicU8::new(HEALTHY),
            unchecked: AtomicBool::new(false),
        }
    }

    /// Notes a write of physical `offset..end`, before it is made: one that
    /// fails half-way has written too.
    #[inline]
    pub(crate) fn note(&self, offset: u64, end: u64) {
        if offset < HEAD {
            self.head.note(offset, end.min(HEAD));
        }
        if end > HEAD {
            self.rest.note(offset.max(HEAD), end);
        }
    }

    /// Whether a barrier failed since the owner last checked the file.
    pub(crate) fn failed(&self) -> bool {
        self.unchecked.load(Relaxed)
    }

    /// Whether no barrier completed since one failed.
    pub(crate) fn outstanding(&self) -> bool {
        self.failed() || self.state.load(Relaxed) != HEALTHY
    }

    /// The owner checked that the file holds what it wrote.
    pub(crate) fn checked(&self) {
        self.unchecked.store(false, Relaxed);
    }

    /// Runs `barrier` over `file`, and makes a failed one repeatable.
    pub(crate) fn sync(
        &self,
        file: &File,
        barrier: impl FnOnce(&File) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if self.state.load(Relaxed) == REWRITE_PENDING {
            self.write_again(file)?;
            self.state.store(FAILED, Relaxed);
        }
        let result = barrier(file);
        match result {
            Ok(()) => {
                self.head.clear();
                self.rest.clear();
                self.state.store(HEALTHY, Relaxed);
            }
            Err(_) => self.barrier_failed(file),
        }
        result
    }

    /// Writes again what a barrier that failed was to cover. A failure to do
    /// so is reported by the next barrier, which tries first.
    #[cold]
    pub(crate) fn barrier_failed(&self, file: &File) {
        self.unchecked.store(true, Relaxed);
        let state = match self.write_again(file) {
            Ok(()) => FAILED,
            Err(_) => REWRITE_PENDING,
        };
        self.state.store(state, Relaxed);
    }

    /// Writes the noted ranges again and puts the handle's cursor back: the
    /// layout writer appends at it, `is_hole` moves it, and on Windows so do
    /// reads and writes at an offset.
    fn write_again(&self, file: &File) -> std::io::Result<()> {
        use std::io::{Seek, SeekFrom};
        let mut cursor = file;
        let before = cursor.stream_position()?;
        let written = self.write_ranges(file);
        cursor.seek(SeekFrom::Start(before))?;
        written
    }

    fn write_ranges(&self, file: &File) -> std::io::Result<()> {
        let len = file.metadata()?.len();
        let mut buffer = [0u8; REWRITE_CHUNK];
        for written in [&self.head, &self.rest] {
            let mut at = written.start.load(Relaxed);
            let end = written.end.load(Relaxed).min(len);
            while at < end {
                let chunk = &mut buffer[..crate::width::bounded(end - at, REWRITE_CHUNK)];
                crate::primary_file::read_exact_at(file, at, chunk)?;
                // A hole reads as zeros from storage too, and writing them
                // would fill it.
                if chunk.iter().any(|byte| *byte != 0) || !is_hole(file, at, chunk.len())? {
                    crate::primary_file::write_all_at(file, at, chunk)?;
                }
                at += chunk.len() as u64;
            }
        }
        Ok(())
    }
}

/// Whether the file system holds no data for `len` bytes at `at`. `false`
/// where it cannot say. Moves the handle's cursor.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn is_hole(file: &File, at: u64, len: usize) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    let Ok(offset) = libc::off_t::try_from(at) else {
        return Ok(false);
    };
    // SAFETY: `lseek` takes a file descriptor and touches no memory; the
    // descriptor is valid for as long as `file` is borrowed.
    let data = unsafe { libc::lseek(file.as_raw_fd(), offset, libc::SEEK_DATA) };
    let past = std::io::Error::last_os_error();
    Ok(match u64::try_from(data) {
        Ok(data) => data >= at + len as u64,
        // No data from here to the end of the file.
        Err(_) => past.raw_os_error() == Some(libc::ENXIO),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn is_hole(_file: &File, _at: u64, _len: usize) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed barrier writes again only what was noted, leaves a hole a
    /// hole, and the next one clears the note.
    #[test]
    fn a_failed_barrier_writes_again_what_it_was_to_cover() -> std::io::Result<()> {
        use std::io::{Seek, SeekFrom};
        let dir = tempfile::tempdir()?;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.path().join("f"))?;
        let end = 8 * 1024 * 1024;
        crate::primary_file::write_all_at(&file, 10, b"head")?;
        crate::primary_file::write_all_at(&file, end, b"tail")?;
        file.seek(SeekFrom::Start(7))?;
        let unsynced = Unsynced::everything();
        let ranges = |unsynced: &Unsynced| {
            [&unsynced.head, &unsynced.rest].map(|w| (w.start.load(Relaxed), w.end.load(Relaxed)))
        };
        // An earlier writer may have left bytes it never synced.
        assert_eq!(ranges(&unsynced), [(0, HEAD), (HEAD, u64::MAX)]);
        let refuse = |_: &File| Err(std::io::ErrorKind::Other.into());
        assert!(unsynced.sync(&file, refuse).is_err());
        assert!(unsynced.failed());
        assert_eq!(file.stream_position()?, 7, "the cursor is put back");
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let kept = file.metadata()?.blocks() * 512;
            assert!(kept < end / 2, "the hole was filled: {kept} bytes");
        }
        let mut read = [0; 4];
        crate::primary_file::read_exact_at(&file, 10, &mut read)?;
        assert_eq!(&read, b"head");
        crate::primary_file::read_exact_at(&file, end, &mut read)?;
        assert_eq!(&read, b"tail");

        unsynced.sync(&file, |_| Ok(()))?;
        assert!(
            unsynced.failed(),
            "a barrier that completed is not a look at the file"
        );
        unsynced.checked();
        assert!(!unsynced.failed());
        unsynced.note(HEAD - 2, HEAD + 3);
        assert_eq!(ranges(&unsynced), [(HEAD - 2, HEAD), (HEAD, HEAD + 3)]);
        unsynced.sync(&file, |_| Ok(()))?;
        assert_eq!(ranges(&unsynced), [(u64::MAX, 0); 2]);
        Ok(())
    }

    #[test]
    fn both_settings_sync_a_written_file() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("f");
        std::fs::write(&path, b"bytes")?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        for flush in [DeviceFlush::Full, DeviceFlush::Os] {
            sync_data(&file, flush)?;
            sync_all(&file, flush)?;
        }
        Ok(())
    }
}

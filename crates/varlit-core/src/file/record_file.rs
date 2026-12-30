//! The file handle records are read and written through, with the counters tests use to observe its I/O.
use super::{
    Error, RecordOverwrite, ReservedIndexRows, ReservedIndexSlot, Result, opened_file_identity,
};
use crate::FormatSpec;
use crate::primary_file::AnchorSource;
use crate::primary_file::{PrimaryFile, RecordsAnchor};
use crate::snapshot::WrittenThrough;
use std::fs::File;
use std::io::{Seek, SeekFrom};

/// What an appended record's payload is: bytes in memory, or `prefix`
/// followed by zeros up to `len` bytes, written without a buffer that size.
#[derive(Clone, Copy)]
pub(crate) enum AppendPayload<'a> {
    Bytes(&'a [u8]),
    Zeroed {
        prefix: &'a [u8],
        len: u64,
    },
    /// `len` bytes left unwritten: the file reads them as zeros, and a file
    /// system with sparse files allocates nothing for them. Anchors inside
    /// the range are still written.
    Hole {
        len: u64,
    },
}

impl AppendPayload<'_> {
    pub(crate) fn len(&self) -> super::Result<u64> {
        match self {
            Self::Bytes(bytes) => Ok(bytes.len() as u64),
            Self::Zeroed { prefix, len } if prefix.len() as u64 <= *len => Ok(*len),
            Self::Zeroed { .. } => Err(super::Error::InvalidCanonicalEncoding(
                "zeroed record prefix longer than the record",
            )),
            Self::Hole { len } => Ok(*len),
        }
    }

    /// The payload bytes a checksum covers: none past the prefix of a zeroed
    /// payload, which only in-place records (whose checksum leaves the
    /// payload out) use.
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Zeroed { prefix, .. } => prefix,
            Self::Hole { .. } => &[],
        }
    }
}

#[cfg(any(test, feature = "__test-fault-injection"))]
std::thread_local! {
    /// `fstat`s this thread has issued through [`RecordFile::metadata`].
    ///
    /// Fault-testing hook only. The append path must not advance it: it
    /// takes the end of file from the snapshot the writer already
    /// maintains, and `append_record_at_end`'s `SEEK_END` check is what
    /// keeps that value honest.
    static RECORD_FILE_METADATA_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static RECORD_FILE_SEEKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static HEADER_REGION_WRITES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts one [`RecordFile::overwrite_header_region`] write on this thread.
/// Inert outside tests and without the `__test-fault-injection` feature.
#[inline]
fn count_header_region_write() {
    #[cfg(any(test, feature = "__test-fault-injection"))]
    HEADER_REGION_WRITES.with(|count| count.set(count.get().saturating_add(1)));
}

/// Reads and clears this thread's header-region write count.
#[cfg(any(test, feature = "__test-fault-injection"))]
pub(super) fn take_header_region_writes() -> u64 {
    HEADER_REGION_WRITES.with(|count| count.replace(0))
}

/// Counts one `lseek` this type issued on its own handle.
///
/// The append path's per-record `stream_position` was invisible to
/// `an_append_window_issues_no_metadata_syscall`, which counts `metadata`
/// only — so the syscall the PERF work removed had a twin the regression
/// test could not see.
#[inline]
fn count_record_file_seek() {
    #[cfg(any(test, feature = "__test-fault-injection"))]
    RECORD_FILE_SEEKS.with(|count| count.set(count.get().saturating_add(1)));
}

/// Reads and clears this thread's `RecordFile` seek count.
#[cfg(any(test, feature = "__test-fault-injection"))]
pub(super) fn take_record_file_seeks() -> u64 {
    RECORD_FILE_SEEKS.with(|count| count.replace(0))
}

/// Counts one `RecordFile::metadata` syscall on this thread. Inert outside
/// tests and without the `__test-fault-injection` feature.
#[inline]
fn count_metadata_call() {
    #[cfg(any(test, feature = "__test-fault-injection"))]
    RECORD_FILE_METADATA_CALLS.with(|count| count.set(count.get().saturating_add(1)));
}

/// Reads and clears this thread's `RecordFile::metadata` syscall count.
#[cfg(any(test, feature = "__test-fault-injection"))]
pub(super) fn take_record_file_metadata_calls() -> u64 {
    RECORD_FILE_METADATA_CALLS.with(|count| count.replace(0))
}

/// The record handle, and the one place that may move its file offset.
///
/// The writes that leave this module are pinned by
/// `enforcement_gates::the_primary_record_handle_is_only_written_through_its_four_gated_operations`:
/// [`RecordFile::append_record_at_end`], which seeks to the end itself, and
/// its batch form [`RecordFile::append_records_at_end`];
/// [`RecordFile::overwrite_indexed_record`], which consumes a
/// `RecordOverwrite`; and [`RecordFile::overwrite_header_region`], which
/// writes a fixed-length region of the file header and no record byte.
///
/// # Why there is no cached cursor here
///
/// There was one, to spare the append path an `lseek` per record, and it
/// was unsound: `VarlitFile::snapshot` is a `try_clone` of this same handle,
/// and `try_clone` shares the *open file description* — so it shares the
/// offset. Everything derived from that snapshot moves the number this
/// type would have been claiming to know:
///
/// - `SnapshotFile::cursor_at` seeks its `BufReader` (the layout scan), and
/// - `try_clone_file` hands a sharing duplicate to `validate_generation_index`
///   (every `replace_*`) and to `verify_matrix_metadata`, both of which seek it,
/// - and on Windows `SnapshotFile::read_exact_at` is `seek_read`, which moves
///   the offset on **every positional read** — including from another thread,
///   under `&self`, while this handle is exclusively borrowed. No
///   invalidate-on-handout scheme can cover that one.
///
/// So the offset is not this type's to cache. The append path pays no
/// `lseek` for it anyway, because it no longer asks: the only consumer was
/// the rollback cursor, and `rollback_append` now restores the end of file
/// it truncates back to — a number it already holds.
#[derive(Debug)]
pub struct RecordFile {
    file: PrimaryFile,
    /// The CRC of the bytes appended since a linked commit marker, kept as
    /// they are written so the next marker does not read them back. `None`
    /// until a linked writer starts a link, and again after anything other
    /// than an append touches the link.
    link: Option<LinkCrc>,
}

/// A running link CRC: every logical byte appended in `[start, end)`.
#[derive(Clone, Debug)]
struct LinkCrc {
    start: u64,
    end: u64,
    hasher: crc32fast::Hasher,
}

impl RecordFile {
    pub(super) fn new(file: PrimaryFile) -> Self {
        Self { file, link: None }
    }

    /// Starts a running link CRC at `at`, the end of a linked marker.
    pub(super) fn begin_link(&mut self, at: u64) {
        self.link = Some(LinkCrc {
            start: at,
            end: at,
            hasher: crc32fast::Hasher::new(),
        });
    }

    /// The CRC of `[start, end)` when every byte of it went through this
    /// handle's appends since [`Self::begin_link`]; `None` otherwise, and the
    /// caller reads the link back.
    pub(super) fn link_crc(&self, start: u64, end: u64) -> Option<u32> {
        self.link
            .as_ref()
            .filter(|link| link.start == start && link.end == end)
            .map(|link| link.hasher.clone().finalize())
    }

    /// Extends the running link with bytes appended at `offset`; a write
    /// anywhere but its end drops it.
    fn note_link(&mut self, offset: u64, parts: &[&[u8]], zeros: u64) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        if offset != link.end {
            self.link = None;
            return;
        }
        let mut end = offset;
        for part in parts {
            link.hasher.update(part);
            end += part.len() as u64;
        }
        let mut left = zeros;
        static ZEROS: [u8; 4096] = [0; 4096];
        while left > 0 {
            let n = crate::width::bounded(left, ZEROS.len());
            link.hasher.update(&ZEROS[..n]);
            left -= n as u64;
        }
        link.end = end + zeros;
    }

    /// Drops the running link when a write other than an append lands in it.
    fn touch_link(&mut self, offset: u64) {
        if self.link.as_ref().is_some_and(|link| offset < link.end) {
            self.link = None;
        }
    }

    /// Takes over the `VPUB` block whose slots are at `slots_at`: later
    /// [`Self::publish_end`] calls continue after its newest slot.
    pub(super) fn adopt_published_end(&mut self, slots_at: u64) -> Result<()> {
        self.file.adopt_writer_published(slots_at)
    }

    /// Reads the taken over `VPUB` block again: what it holds is what the
    /// next [`Self::publish_end`] compares with. A block that lost its only
    /// slot bounds no reader, so the end this handle published is written
    /// again. Nothing without a block.
    pub(super) fn adopt_published_end_again(&mut self) -> Result<()> {
        let Some(before) = self.file.writer_published() else {
            return Ok(());
        };
        self.file.adopt_writer_published(before.slots_at)?;
        if self.published_end().is_none() {
            self.file.write_published_end(before.end, before.durable)?;
        }
        Ok(())
    }

    /// The end the newest slot publishes, when the handle owns a `VPUB`
    /// block whose newest slot is active.
    pub(super) fn published_end(&self) -> Option<u64> {
        self.file
            .writer_published()
            .and_then(|published| published.end)
    }

    /// Publishes `end` as the end readers may adopt: one write of the slot
    /// after the newest, through the header-region gate. Nothing when the
    /// handle owns no `VPUB` block or `end` is already published.
    /// `durable` names the newest commit marker when a completed barrier
    /// covers it with everything before it
    /// ([`crate::published_end::Slot::durable_marker`]).
    pub(super) fn publish_end(&mut self, end: u64, durable: Option<u64>) -> Result<()> {
        if self.barrier_has_failed() {
            // The newest slot may be gone. The next one goes over the older
            // of what the file holds, not over the only one left.
            self.adopt_published_end_again()?;
        }
        if self.file.writer_published().is_some_and(|p| {
            p.end != Some(end) || durable.is_some_and(|marker| p.durable != Some(marker))
        }) {
            count_header_region_write();
        }
        self.file.write_published_end(Some(end), durable)
    }

    /// Withdraws a published end: one write of an inactive slot after the
    /// newest, so readers read to the end of the file again. Nothing when the
    /// handle owns no `VPUB` block or the newest slot is already inactive.
    pub(super) fn withdraw_published_end(&mut self) -> Result<()> {
        if self
            .file
            .writer_published()
            .is_some_and(|p| p.end.is_some())
        {
            count_header_region_write();
        }
        self.file.write_published_end(None, None)
    }

    #[cfg(test)]
    pub(super) fn metadata(&self) -> std::io::Result<std::fs::Metadata> {
        self.file.raw().metadata()
    }

    /// The logical length of the file: the append log without anchors.
    pub(super) fn len(&self) -> std::io::Result<u64> {
        count_metadata_call();
        self.file.len()
    }

    /// The file's size on disk, anchors included: what a rewrite reports as
    /// bytes before and after. Lends no handle.
    pub(super) fn physical_len(&self) -> std::io::Result<u64> {
        Ok(self.file.raw().metadata()?.len())
    }

    /// The file's permissions, which a rewrite's replacement inherits.
    pub(super) fn permissions(&self) -> std::io::Result<std::fs::Permissions> {
        Ok(self.file.raw().metadata()?.permissions())
    }

    pub(super) fn anchor_layout(&self) -> Option<crate::anchor::AnchorLayout> {
        self.file.layout()
    }

    /// Asks the kernel where this handle's offset is.
    ///
    /// Test-only, and deliberately: no production path reads this. Its one
    /// caller was the rollback cursor, which is where the cache above came
    /// from — see that type's documentation for why it could not stay.
    #[cfg(test)]
    pub(super) fn stream_position(&mut self) -> std::io::Result<u64> {
        count_record_file_seek();
        self.file.stream_position()
    }

    /// Moves the handle's cursor. Reads and cursor restoration only: this
    /// type implements no write that follows the cursor.
    pub(super) fn seek_to(&mut self, offset: u64) -> std::io::Result<u64> {
        count_record_file_seek();
        self.file.seek(SeekFrom::Start(offset))
    }

    /// Drops what a failed append left past `len`, durably: see
    /// [`PrimaryFile::cut`](crate::primary_file::PrimaryFile::cut). An append
    /// that failed before it wrote pays no sync.
    pub(super) fn cut(&mut self, len: u64) -> std::io::Result<()> {
        self.touch_link(len);
        if self.file.len()? > len {
            self.file.cut(len)
        } else {
            self.file.set_len(len)
        }
    }

    pub(super) fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.file)
    }

    pub(super) fn sync_all(&self) -> std::io::Result<()> {
        self.file.sync_all()
    }

    pub(super) fn sync_data(&self) -> std::io::Result<()> {
        self.file.sync_data()
    }

    /// See [`PrimaryFile::barrier_is_outstanding`].
    pub(super) fn barrier_is_outstanding(&self) -> bool {
        self.file.barrier_is_outstanding()
    }

    /// Whether the last barrier failed; see
    /// [`PrimaryFile::barrier_has_failed`].
    pub(super) fn barrier_has_failed(&self) -> bool {
        self.file.barrier_has_failed()
    }

    /// Reads the file header again, which must be the one a handle of `spec`
    /// opened: `header_len` bytes long.
    pub(super) fn check_header(&mut self, spec: FormatSpec, header_len: u64) -> Result<()> {
        let at = self.file.stream_position()?;
        let read = super::read_file_header(spec, &mut self.file);
        self.file.seek(SeekFrom::Start(at))?;
        if read? != header_len {
            return Err(Error::InvalidCanonicalEncoding(
                "the file header is not the one this handle opened",
            ));
        }
        Ok(())
    }

    /// [`PrimaryFile::checked_after_barrier`].
    pub(super) fn checked_after_barrier(&self) {
        self.file.checked_after_barrier();
    }

    /// Tells the handle that a caller's barrier over [`Self::barrier_file`]
    /// failed.
    pub(super) fn caller_barrier_failed(&self) {
        self.file.raw_barrier_failed();
    }

    /// OS-object identity bytes of the open handle.
    ///
    /// Returned as bytes rather than as a `&File` on purpose: `&File`
    /// implements `Write`, so lending one out would reopen exactly the hole
    /// this module closes.
    pub(super) fn object_identity(&self) -> Result<Vec<u8>> {
        opened_file_identity(self.file.raw())
    }

    /// Appends one record at the current end of file.
    ///
    /// Seeks to the end itself and refuses if that is not `expected_offset`
    /// — the offset the caller budgeted, checked against limits and
    /// recorded in its rollback snapshot. A caller cannot use this to write
    /// into an already-indexed record even by passing an arbitrary offset.
    ///
    /// # Why it takes the reservation token
    ///
    /// Shape A is *"authoritative disk write, then fallible mirror
    /// update"*. Holding a [`ReservedIndexSlot`] is proof that the resident
    /// index has already been charged against `ReadLimitKey::IndexBytes`
    /// and `try_reserve`d for this record, so the only work left for the
    /// mirror after this write is an infallible `push`. Demanding it here
    /// is what makes the ordering a compile-time property: an append helper
    /// written next month cannot reach this function at all until it has
    /// done the fallible half, and the reservation therefore cannot be
    /// moved below the write. The token is zero-sized and is borrowed, not
    /// consumed, because the caller still needs it to install the entry
    /// afterwards.
    ///
    /// # Why it returns a [`WrittenThrough`]
    ///
    /// This function owns the offset the write actually went to and every
    /// byte count it wrote, so the fact "the file physically reaches
    /// `offset + bytes`" is created here, inside the module that owns the
    /// raw handle. Handing it back as a witness is what lets the caller
    /// rebind its snapshot without an `fstat` — see
    /// [`crate::snapshot::SnapshotFile::with_written_len`]. It is built
    /// from `offset`, the value `SEEK_END` returned, not from
    /// `expected_offset`: it describes where the bytes went, not where
    /// they were meant to go.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn append_record_at_end(
        &mut self,
        _reserved: &ReservedIndexSlot,
        expected_offset: u64,
        header_bytes: &[u8],
        payload: AppendPayload<'_>,
        footer: Option<&[u8]>,
        summary: Option<&dyn crate::anchor::SummarySource>,
        after_header: impl FnOnce() -> Result<()>,
    ) -> Result<WrittenThrough> {
        // The writer's own end of file is the append offset. The handle holds
        // the object lock and every byte is written positionally, so asking
        // the kernel for the length on every record (an `fstat` each) checked
        // nothing the lock does not already guarantee.
        let offset = expected_offset;
        let payload_len = payload.len()?;
        let end = [
            header_bytes.len() as u64,
            payload_len,
            footer.map_or(0, <[u8]>::len) as u64,
        ]
        .into_iter()
        .try_fold(offset, u64::checked_add)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "appended record extent",
        })?;
        // Before the first byte: a zeroed or hole payload extends the file
        // without a write of its own.
        self.file.admit_end(Some(end))?;
        // The record header carries its sequence at bytes 8..16, little-endian.
        let sequence = header_bytes.get(8..16).map_or(0, |bytes| {
            u64::from_le_bytes(bytes.try_into().expect("eight bytes"))
        });
        let records = [(offset, sequence)];
        let mut anchors = RecordsAnchor {
            records: &records,
            end,
            summary,
        };
        let header_end = offset + header_bytes.len() as u64;
        let footer_bytes = footer.unwrap_or(&[]);
        // A record that fits one page goes down in one write: header, payload
        // and footer staged on the stack, no allocation. A larger one is
        // written in its parts, where the copy would cost more than the
        // system calls it saves.
        const STAGED: usize = 4096;
        match payload {
            AppendPayload::Bytes(bytes)
                if header_bytes.len() + bytes.len() + footer_bytes.len() <= STAGED =>
            {
                let total = header_bytes.len() + bytes.len() + footer_bytes.len();
                let mut staged = [0u8; STAGED];
                staged[..header_bytes.len()].copy_from_slice(header_bytes);
                staged[header_bytes.len()..header_bytes.len() + bytes.len()].copy_from_slice(bytes);
                staged[header_bytes.len() + bytes.len()..total].copy_from_slice(footer_bytes);
                self.file
                    .write_all_at(offset, &staged[..total], &mut anchors)?;
                after_header()?;
            }
            AppendPayload::Bytes(bytes) => {
                self.file.write_all_at(offset, header_bytes, &mut anchors)?;
                after_header()?;
                self.file.write_all_at(header_end, bytes, &mut anchors)?;
            }
            AppendPayload::Zeroed { prefix, len } => {
                self.file.write_all_at(offset, header_bytes, &mut anchors)?;
                after_header()?;
                self.file.write_all_at(header_end, prefix, &mut anchors)?;
                // The rest is zeros, written from one static page.
                static ZEROS: [u8; 64 * 1024] = [0; 64 * 1024];
                let mut at = header_end + prefix.len() as u64;
                let payload_end = header_end + len;
                while at < payload_end {
                    let n = crate::width::bounded(payload_end - at, ZEROS.len());
                    self.file.write_all_at(at, &ZEROS[..n], &mut anchors)?;
                    at += n as u64;
                }
            }
            AppendPayload::Hole { len } => {
                // Before the first byte past the hole is written, or NTFS
                // fills the hole.
                self.file.mark_sparse();
                self.file.write_all_at(offset, header_bytes, &mut anchors)?;
                after_header()?;
                // Only the anchors the range reaches: the footer below
                // extends the file over the rest.
                self.file.write_anchors_in(header_end, len, &mut anchors)?;
                // With no footer to write after it, the hole must still be
                // part of the file.
                if footer.is_none_or(<[u8]>::is_empty) {
                    let end = header_end + len;
                    if self.file.unbounded_len()? < end {
                        self.file.set_len(end)?;
                    }
                }
            }
        }
        let footer_at = header_end + payload_len;
        if !footer_bytes.is_empty()
            && !matches!(payload, AppendPayload::Bytes(bytes)
                if header_bytes.len() + bytes.len() + footer_bytes.len() <= STAGED)
        {
            self.file
                .write_all_at(footer_at, footer_bytes, &mut anchors)?;
        }
        if let AppendPayload::Hole { len } = payload {
            // After the bytes past the hole are in the file: extending the
            // file over the hole is what makes APFS fill it.
            self.file.release_hole(header_end, len);
        }
        if self.link.is_some() {
            match payload {
                AppendPayload::Bytes(bytes) => {
                    self.note_link(offset, &[header_bytes, bytes, footer_bytes], 0);
                }
                AppendPayload::Zeroed { prefix, len } => {
                    self.note_link(offset, &[header_bytes, prefix], len - prefix.len() as u64);
                    self.note_link(footer_at, &[footer_bytes], 0);
                }
                AppendPayload::Hole { len } => {
                    self.note_link(offset, &[header_bytes], len);
                    self.note_link(footer_at, &[footer_bytes], 0);
                }
            }
        }
        let written = end;
        Ok(WrittenThrough::after_write(written))
    }

    /// Appends several whole records, already framed in `bytes`, at the
    /// current end of file: [`Self::append_record_at_end`] for a batch.
    ///
    /// The same append and the same preconditions. `expected_offset` is the
    /// end of file the caller budgeted and holds in its rollback snapshot,
    /// and the [`ReservedIndexRows`] is the proof that every record in
    /// `bytes` already has its directory row reserved, so nothing fallible
    /// is left for the mirror after this write. `anchors` describes the
    /// record spanning each anchor the write reaches and the state before
    /// it, from the staged bytes themselves.
    ///
    /// The bytes go down in one positional write, split only where an anchor
    /// sits inside them.
    pub(super) fn append_records_at_end(
        &mut self,
        _reserved: &ReservedIndexRows,
        expected_offset: u64,
        bytes: &[u8],
        anchors: &mut dyn AnchorSource,
        after_write: impl FnOnce() -> Result<()>,
    ) -> Result<WrittenThrough> {
        let end = expected_offset.checked_add(bytes.len() as u64).ok_or(
            Error::ResourceArithmeticOverflow {
                resource: "appended record extent",
            },
        )?;
        self.file.write_all_at(expected_offset, bytes, anchors)?;
        self.note_link(expected_offset, &[bytes], 0);
        after_write()?;
        Ok(WrittenThrough::after_write(end))
    }

    /// Rewrites an already-indexed record's header and payload in place.
    ///
    /// Takes the [`RecordOverwrite`] by value; producing one performs the
    /// version refusal  and drops the block's keyed-tail map ,
    /// both strictly before the first byte reaches disk.
    /// Overwrites a fixed-length region *inside the file header*.
    ///
    /// The third gated write, and the only one that does not touch a
    /// record. It exists for `IndexPolicy::header_tails`, whose region is
    /// written at create and rewritten at every commit point; the region's
    /// length never changes, so this never moves a record.
    ///
    /// Safe against the append cursor for the reason nothing here caches
    /// one: `append_record_at_end` re-seeks `SeekFrom::End(0)` on every
    /// call, and every read is positional. A single `write_all` is
    /// deliberate — on Linux a `write()` to a regular file is taken under
    /// the inode lock, so a concurrent unlocked reader sees the slot whole
    /// or not at all. Windows offers no equivalent, which is why every slot
    /// carries its own checksum.
    pub(super) fn overwrite_header_region(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        count_header_region_write();
        // The header precedes every anchor.
        self.file.overwrite_at(offset, bytes)?;
        Ok(())
    }

    /// Overwrites a record footer's trailing mutable word, and nothing
    /// else.
    ///
    /// The fourth gated write, and the narrowest: it takes a fixed
    /// four-byte array rather than a slice, so it cannot be handed a run
    /// of record bytes by mistake, and the offset it is given is checked
    /// by the caller against a footer it has just framed.
    ///
    /// Positional writes leave shared read cursors untouched. Append still
    /// rechecks EOF independently. Partial writes and interruptions are handled
    /// before success is returned; the four-byte word remains advisory and
    /// is not a transactional durability boundary.
    /// Overwrites bytes inside a matrix storage record. Those records keep
    /// their payload out of the record checksum and their framing never
    /// changes, so anchors and their summaries stay valid.
    pub(super) fn overwrite_matrix_bytes(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.touch_link(offset);
        self.file.overwrite_at(offset, bytes)
    }

    /// Fills `buf` from logical `offset`, past any snapshot this handle holds:
    /// matrix storage is read where it is, its ring says what is published.
    /// [`PrimaryFile::will_need`] for a logical range.
    pub(super) fn will_need(&self, offset: u64, len: u64) {
        self.file.will_need(offset, len);
    }

    pub(super) fn read_logical_exact(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            match self.file.read_at(&mut buf[done..], offset + done as u64) {
                Ok(0) => return Err(Error::UnexpectedEof),
                Ok(n) => done += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// The primary handle, for a caller's durability barrier.
    pub(super) fn barrier_file(&mut self) -> &mut File {
        self.file.raw_mut()
    }

    pub(super) fn overwrite_record_mutable_flags(
        &mut self,
        offset: u64,
        bytes: [u8; 4],
    ) -> Result<()> {
        // An anchor the word happens to span stays as it is.
        self.touch_link(offset);
        self.file.overwrite_at(offset, &bytes)?;
        Ok(())
    }

    pub(super) fn overwrite_indexed_record(
        &mut self,
        write: RecordOverwrite,
        sequence: u64,
        header_bytes: &[u8],
        payload: &[u8],
    ) -> Result<()> {
        // In place: anchors inside the record were written with it and stay.
        // Every later summary counted the record's old sequence in its
        // high-water mark, so each is raised to the new one first: a crash
        // between the two leaves a mark above every sequence in the file,
        // which only skips sequences, never one below a record that has it.
        self.touch_link(write.record_offset());
        self.file
            .raise_summary_sequences_from(write.record_offset(), sequence)?;
        self.file
            .overwrite_at(write.record_offset(), header_bytes)?;
        self.file.overwrite_at(write.payload_offset(), payload)?;
        Ok(())
    }
}

impl super::publication::PreviousGeneration for RecordFile {
    #[cfg(windows)]
    fn copy_access_control_to(&self, to: &File) -> std::io::Result<()> {
        super::publication::copy_access_control(self.file.raw(), to)
    }
}

//! Bounded scan staging; caller-owned Vec APIs explicitly retain their owned
//! result limits. Ordinary opens and follows use temporary fixed-width rows.
use super::*;
use crate::spill_rows::SpillRows;

pub(super) trait ScanBuffer: RecordDirectory {
    fn reset(&mut self);
    fn reserve_entry(&mut self, spec: FormatSpec) -> Result<()>;
    fn push_entry(&mut self, entry: RecordIndexEntry) -> Result<()>;
    fn finish(&mut self, spec: FormatSpec, scanned: &mut ScannedIndex) -> Result<()>;
    fn checkpoint_limits(&self, spec: FormatSpec, prefix: &[u8]) -> Result<()>;
    fn segments(
        &mut self,
        spec: FormatSpec,
        file: &mut crate::primary_file::PrimaryFile,
        start: u64,
        end: u64,
    ) -> Result<Option<ScannedIndex>>;
    fn entries(
        &self,
    ) -> impl DoubleEndedIterator<Item = Result<RecordIndexEntry>> + ExactSizeIterator + '_ {
        (0..self.record_count()).map(|at| self.record_at(at))
    }
    fn last_entry(&self) -> Result<Option<RecordIndexEntry>> {
        self.record_count()
            .checked_sub(1)
            .map(|at| self.record_at(at))
            .transpose()
    }
}
impl ScanBuffer for Vec<RecordIndexEntry> {
    fn reset(&mut self) {
        self.clear();
    }
    fn reserve_entry(&mut self, spec: FormatSpec) -> Result<()> {
        reserve_scanned_entry(spec, self)
    }
    fn push_entry(&mut self, entry: RecordIndexEntry) -> Result<()> {
        self.push(entry);
        Ok(())
    }
    fn finish(&mut self, spec: FormatSpec, scanned: &mut ScannedIndex) -> Result<()> {
        validate_unique_sequences(self)?;
        if spec.commit_policy.is_transaction_marker() {
            self.truncate(committed_prefix_len(self).unwrap_or(0));
            for entry in self.iter_mut() {
                entry.committed = true;
            }
            scanned.commit_boundary_applied(self)?;
        }
        Ok(())
    }
    fn checkpoint_limits(&self, spec: FormatSpec, prefix: &[u8]) -> Result<()> {
        check_index_checkpoint_limits(spec, prefix)
    }
    fn segments(
        &mut self,
        spec: FormatSpec,
        file: &mut crate::primary_file::PrimaryFile,
        start: u64,
        end: u64,
    ) -> Result<Option<ScannedIndex>> {
        match walk_segment_chain(spec, file, start, self, end) {
            Ok(scanned) => Ok(Some(scanned)),
            Err(error @ Error::MissingResourceLimit { .. })
            | Err(error @ Error::TrustedUnboundedRequiresExplicitApi { .. }) => Err(error),
            Err(_) => {
                self.clear();
                Ok(None)
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct BufferedScan {
    rows: SpillRows<77>,
    committed: bool,
    kept: usize,
    marker_seen: bool,
    suffix: Vec<RecordIndexEntry>, // at most SEGMENT and DIGEST after a marker
    previous: Option<u64>,
    sequences: Option<SequenceSet>,
}
impl BufferedScan {
    pub(super) fn new(spec: FormatSpec) -> Self {
        Self::with_budget(resident_index::slot_budget(spec))
    }
    fn with_budget(budget: usize) -> Self {
        Self {
            rows: SpillRows::new(budget),
            committed: false,
            kept: 0,
            marker_seen: false,
            suffix: Vec::new(),
            previous: None,
            sequences: None,
        }
    }
    /// A publication replay needs empty logical state, not a second allocation
    /// of the same staging capacity. SpillRows truncation hides every old row
    /// and clears cached reads; subsequent spills overwrite the abandoned tail.
    /// A reset does the same, so a handle's staging is allocated once.
    /// How many of the framed rows a follow adopts: those up to the commit
    /// point under a transaction-marker policy, every row under any other.
    pub(super) fn adoptable_records(&self, spec: FormatSpec) -> usize {
        if spec.commit_policy.is_transaction_marker() {
            self.kept
        } else {
            self.rows.len()
        }
    }
    pub(super) fn rewind_for_replay(&mut self) {
        self.rows.truncate(0);
        self.committed = false;
        self.kept = 0;
        self.marker_seen = false;
        self.suffix.clear();
        self.previous = None;
        self.sequences = None;
    }
    pub(super) fn encode(entry: &RecordIndexEntry) -> [u8; 77] {
        let mut row = [0; 77];
        row[..4].copy_from_slice(&entry.block_id.to_le_bytes());
        row[4..6].copy_from_slice(&entry.block_version.to_le_bytes());
        row[6..8].copy_from_slice(&entry.flags.to_le_bytes());
        for (at, value) in [
            (8, entry.sequence),
            (16, entry.record_offset),
            (24, entry.payload_offset),
            (32, entry.payload_len),
            (48, entry.footer_offset.unwrap_or(0)),
            (56, entry.prev_same_block_offset.unwrap_or(0)),
            (64, entry.prev_same_key_offset.unwrap_or(0)),
        ] {
            row[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        row[40..44].copy_from_slice(&entry.checksum.to_le_bytes());
        row[44..48].copy_from_slice(&entry.uncompressed_len_hint.to_le_bytes());
        row[72] = u8::from(entry.committed);
        row[73..77].copy_from_slice(&entry.mutable_flags.to_le_bytes());
        row
    }
    pub(super) fn remember_sequence(index: &mut SequenceSet, sequence: u64) -> Result<()> {
        index.insert(sequence)
    }
}
impl crate::sealed::Directory for BufferedScan {}
impl RecordDirectory for BufferedScan {
    fn record_count(&self) -> usize {
        self.rows.len()
    }
    fn record_at(&self, position: usize) -> Result<RecordIndexEntry> {
        let row = self.rows.get(position)?.ok_or(Error::UnexpectedEof)?;
        let mut entry = read_index_entry_payload(&row, 3);
        entry.mutable_flags = u32::from_le_bytes(row[73..77].try_into().unwrap());
        entry.committed |= self.committed;
        Ok(entry)
    }
}
impl ScanBuffer for BufferedScan {
    fn reset(&mut self) {
        // The staging buffer is kept: a follower stages every run it adopts
        // here, and building it again each time would allocate on every
        // follow. It never holds more than `budget`; past that it spills.
        self.rewind_for_replay();
    }
    fn reserve_entry(&mut self, spec: FormatSpec) -> Result<()> {
        spec.read_limits
            .check(ReadLimitKey::Records, self.rows.len() as u64 + 1)?;
        self.rows.reserve_one()?;
        Ok(())
    }
    fn push_entry(&mut self, entry: RecordIndexEntry) -> Result<()> {
        if self.sequences.is_none() && self.previous.is_some_and(|prev| prev >= entry.sequence) {
            let mut index = SequenceSet::new()?;
            for old in self.entries() {
                Self::remember_sequence(&mut index, old?.sequence)?;
            }
            self.sequences = Some(index);
        }
        if let Some(index) = &mut self.sequences {
            Self::remember_sequence(index, entry.sequence)?;
        }
        self.previous = Some(entry.sequence);
        if entry.block_id == COMMIT_BLOCK_ID {
            self.marker_seen = true;
            self.kept = self.rows.len() + 1;
            self.suffix.clear();
        } else if self.marker_seen
            && self.kept == self.rows.len()
            && ((entry.block_id == SEGMENT_BLOCK_ID && self.suffix.is_empty())
                || (entry.block_id == OPEN_DIGEST_BLOCK_ID
                    && self
                        .suffix
                        .last()
                        .is_none_or(|e| e.block_id == SEGMENT_BLOCK_ID)))
        {
            self.kept += 1;
            self.suffix.push(entry.clone());
        }
        self.rows.push_reserved(Self::encode(&entry));
        Ok(())
    }
    fn finish(&mut self, spec: FormatSpec, scanned: &mut ScannedIndex) -> Result<()> {
        if spec.commit_policy.is_transaction_marker() {
            self.rows.truncate(self.kept);
            self.committed = true;
            // The scan already captured every prefix tail at the marker. Only
            // the optional two bookkeeping records can extend that boundary.
            scanned.commit_boundary_applied(&self.suffix)?;
        }
        self.sequences = None;
        Ok(())
    }
    fn checkpoint_limits(&self, spec: FormatSpec, prefix: &[u8]) -> Result<()> {
        check_index_checkpoint_limits_for(spec, prefix, false)
    }
    fn segments(
        &mut self,
        spec: FormatSpec,
        file: &mut crate::primary_file::PrimaryFile,
        start: u64,
        end: u64,
    ) -> Result<Option<ScannedIndex>> {
        // Preserve the existing fast route while its decoded array fits the
        // staging budget. A larger chain falls back to bounded framing.
        let mut bounded_spec = spec;
        // Internal buffer sizing must preserve the entrypoint's trusted token.
        // Public overlay builders intentionally clear that authorization.
        bounded_spec.read_limits.max_index_bytes =
            crate::ReadLimit::Finite(resident_index::buffer_bytes(spec) as u64);
        let mut entries = Vec::new();
        let Some(scanned) = entries.segments(bounded_spec, file, start, end)? else {
            return Ok(None);
        };
        for entry in entries {
            self.rows.push(Self::encode(&entry))?;
        }
        Ok(Some(scanned))
    }
}

/// A private pending range. A resumed range is only a discovery hint: before
/// publishing a commit found across calls, follow validates the current range
/// again. No staged entry or checksum verdict is published from the cache.
#[derive(Debug)]
pub(super) struct FollowScan {
    pub(super) progress: Option<ScanProgress>,
    pub(super) rows: BufferedScan,
    pub(super) observed_len: u64,
    pub(super) observed_modified: Option<SystemTime>,
    pub(super) writer_marker: Option<File>,
    pub(super) writer_epoch: Option<WriterCacheEpoch>,
    /// The window every scan of this follower reads through.
    pub(super) window: ScanWindow,
    marker_path: PathBuf,
}
impl FollowScan {
    pub(super) fn new(spec: FormatSpec, from: u64, path: &Path) -> Result<Self> {
        let mut marker_path = OsString::new();
        marker_path
            .try_reserve_exact(path.as_os_str().len().saturating_add(5))
            .map_err(|_| Error::AllocationFailed {
                resource: "follow marker path",
                requested: path.as_os_str().len().saturating_add(5) as u64,
            })?;
        marker_path.push(path.as_os_str());
        marker_path.push(".lock");
        let marker_path = PathBuf::from(marker_path);
        let marker = open_follow_marker(&marker_path);
        let writer_epoch = marker.as_ref().and_then(writer_cache_epoch);
        let mut progress = ScanProgress::new(spec, from, 0, Some(from))?;
        progress.scanned.reserve_tails(&spec)?;
        Ok(Self {
            progress: Some(progress),
            rows: BufferedScan::new(spec),
            observed_len: from,
            observed_modified: None,
            writer_marker: marker,
            writer_epoch,
            window: ScanWindow::new()?,
            marker_path,
        })
    }
    pub(super) fn epoch(&mut self) -> Option<WriterCacheEpoch> {
        // Open the current marker while retaining the previous object pin.
        // Thus unlink/recreate cannot reuse the old object's identity.
        let marker = open_follow_marker(&self.marker_path);
        let epoch = marker.as_ref().and_then(writer_cache_epoch);
        self.writer_marker = marker;
        epoch
    }
}
fn open_follow_marker(path: &Path) -> Option<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use crate::win32::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT};
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        // Every follow reopens the marker by name, so this must not allocate.
        let file = match open_short_absolute_for_read(path, FILE_FLAG_OPEN_REPARSE_POINT) {
            Some(opened) => opened.ok()?,
            None => {
                options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
                options.open(path).ok()?
            }
        };
        let metadata = file.metadata().ok()?;
        (metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
            .then_some(file)
    }
    #[cfg(not(windows))]
    {
        let file = options.open(path).ok()?;
        file.metadata().ok()?.is_file().then_some(file)
    }
}

/// Opens `path` for reading as `OpenOptions::new().read(true)
/// .custom_flags(flags).open(path)` does, without the heap buffer std converts
/// the path into.
///
/// std hands `CreateFileW` an absolute path shorter than `LEGACY_MAX_PATH`
/// (248 UTF-16 units with the terminating NUL) unchanged, so encoding such a
/// path into a stack buffer and making the same call opens the same object
/// with the same access, sharing and flags. `None` when std would rewrite the
/// path first (a relative path, or a longer one, which it makes absolute and
/// verbatim) or refuse it (an interior NUL); the caller then opens through
/// std, which allocates as it always has.
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "opens a file through CreateFileW with a stack-encoded path"
)]
fn open_short_absolute_for_read(path: &Path, flags: u32) -> Option<std::io::Result<File>> {
    use crate::win32::{
        CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ,
        OPEN_EXISTING,
    };
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;

    const LEGACY_MAX_PATH: usize = 248;
    const SEP: u16 = b'\\' as u16;
    const ALT_SEP: u16 = b'/' as u16;
    const COLON: u16 = b':' as u16;
    let mut wide = [0u16; LEGACY_MAX_PATH];
    let mut len = 0;
    for unit in path.as_os_str().encode_wide() {
        // Keep the units and the NUL after them below LEGACY_MAX_PATH.
        if unit == 0 || len + 2 >= LEGACY_MAX_PATH {
            return None;
        }
        wide[len] = unit;
        len += 1;
    }
    // The forms std passes through as they are: a drive letter followed by
    // `:\` or `:/`, and anything starting with two separators (UNC, `\\?\`,
    // `\\.\`).
    let unchanged = match &wide[..len] {
        [drive, COLON, SEP | ALT_SEP, ..] => *drive != SEP && *drive != ALT_SEP,
        [SEP | ALT_SEP, SEP | ALT_SEP, ..] => true,
        _ => false,
    };
    if !unchanged {
        return None;
    }
    // SAFETY: `wide` is NUL-terminated (`len` stops at least one unit short
    // of its end, and the array starts zeroed) and outlives the call; the
    // security attributes and template are null, as std passes them.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    // INVALID_HANDLE_VALUE.
    if handle as isize == -1 {
        return Some(Err(std::io::Error::last_os_error()));
    }
    // SAFETY: a handle CreateFileW just opened, owned by nothing else.
    Some(Ok(unsafe { File::from_raw_handle(handle.cast()) }))
}

/// The sequences a scan has seen, for refusing a duplicate once they are no
/// longer in increasing order.
///
/// New sequences gather in a bounded in-memory batch and go into the scratch
/// tree one batch at a time. The tree copies every page an update touches, so
/// one update per record rewrote a leaf and its ancestors for every record —
/// several 4 KiB pages each, never reclaimed. A sorted batch touches each
/// leaf once.
pub(crate) struct SequenceSet {
    index: crate::scratch_index::ScratchIndex,
    pending: std::collections::BTreeSet<u64>,
}

impl std::fmt::Debug for SequenceSet {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SequenceSet")
            .field("pending", &self.pending.len())
            .finish()
    }
}

/// Sequences held in memory before a batch goes to the tree: 64 Ki of them,
/// a few MiB at most.
const SEQUENCE_BATCH: usize = 64 * 1024;

impl SequenceSet {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            index: crate::scratch_index::ScratchIndex::new(0)?,
            pending: std::collections::BTreeSet::new(),
        })
    }

    /// Records `sequence`, refusing one already seen.
    pub(crate) fn insert(&mut self, sequence: u64) -> Result<()> {
        let duplicate = || Error::InvalidCanonicalEncoding("duplicate native record sequence");
        if self.pending.contains(&sequence) || self.index.get(&sequence.to_be_bytes())?.is_some() {
            return Err(duplicate());
        }
        self.pending.insert(sequence);
        if self.pending.len() >= SEQUENCE_BATCH {
            let mut batch = std::collections::BTreeMap::new();
            for sequence in std::mem::take(&mut self.pending) {
                let mut key = Vec::new();
                key.try_reserve_exact(8)
                    .map_err(|_| Error::AllocationFailed {
                        resource: "sequence key",
                        requested: 8,
                    })?;
                key.extend_from_slice(&sequence.to_be_bytes());
                batch.insert(key, [0; 52]);
            }
            self.index.apply(&batch)?;
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod short_path_open_tests {
    use super::*;
    use crate::win32::FILE_FLAG_OPEN_REPARSE_POINT;

    #[test]
    fn a_short_absolute_path_opens_without_std_and_others_defer_to_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = std::path::absolute(dir.path().join("marker.lock"))?;
        std::fs::write(&path, b"marker")?;
        let opened = open_short_absolute_for_read(&path, FILE_FLAG_OPEN_REPARSE_POINT)
            .expect("a short absolute path takes the stack route")?;
        assert_eq!(opened.metadata()?.len(), 6);
        let missing = open_short_absolute_for_read(
            &path.with_file_name("missing.lock"),
            FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .expect("a short absolute path takes the stack route");
        assert_eq!(
            missing.err().map(|error| error.kind()),
            Some(std::io::ErrorKind::NotFound)
        );
        assert!(open_short_absolute_for_read(Path::new("relative.lock"), 0).is_none());
        let long = dir.path().join("d".repeat(250));
        assert!(open_short_absolute_for_read(&long, 0).is_none());
        Ok(())
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;

    #[test]
    fn replay_rewinds_rows_and_commit_state_before_reusing_storage() -> Result<()> {
        let spec = FormatSpec::builder()
            .magic(b"VREPLAY1")
            .build()?
            .with_resource_limits(crate::ReadLimits::STANDARD);
        let mut scan = BufferedScan::new(spec);
        let mut entry = read_index_entry_payload(&[0; 73], 3);
        entry.block_id = 1;
        entry.sequence = 7;
        entry.record_offset = 100;
        scan.reserve_entry(spec)?;
        scan.push_entry(entry.clone())?;
        scan.committed = true;
        scan.kept = 1;
        scan.marker_seen = true;
        scan.suffix.push(entry);
        scan.rewind_for_replay();
        assert_eq!(scan.record_count(), 0);
        assert!(!scan.committed && !scan.marker_seen);
        assert_eq!(scan.kept, 0);
        assert!(scan.suffix.is_empty() && scan.previous.is_none() && scan.sequences.is_none());
        let mut next = read_index_entry_payload(&[0; 73], 3);
        next.block_id = 2;
        next.sequence = 0;
        next.record_offset = 1000;
        scan.reserve_entry(spec)?;
        scan.push_entry(next)?;
        assert_eq!(scan.record_count(), 1);
        let observed = scan.record_at(0)?;
        assert_eq!(
            (observed.block_id, observed.sequence, observed.record_offset),
            (2, 0, 1000)
        );
        assert!(!observed.committed);
        assert!(scan.record_at(1).is_err());
        Ok(())
    }
}

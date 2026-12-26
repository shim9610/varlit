// The values file operations report: block events, append and replacement
// info, recovery and defragmentation reports, writer lock information.
// Included by `file.rs`, whose module it shares.

/// One record as a scan reports it: its block id and version, its sequence, and where
/// the record and its payload are in the file.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BlockEvent {
    pub block_id: u32,
    pub block_version: u16,
    pub sequence: u64,
    pub record_offset: u64,
    pub payload_offset: u64,
    pub payload_len: u64,
}

/// Where an append put its record: the sequence, the record, payload and footer
/// offsets, the offsets of the previous record of the same block and of the same key
/// when the record stores them, and whether the record is committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AppendInfo {
    pub sequence: u64,
    pub record_offset: u64,
    pub payload_offset: u64,
    pub payload_len: u64,
    pub footer_offset: Option<u64>,
    pub prev_same_block_offset: Option<u64>,
    pub prev_same_key_offset: Option<u64>,
    pub committed: bool,
}

/// What a [`VarlitFile::replace_keyed_range`] did to the records of the
/// range it replaced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReplaceReport {
    /// Records the batch stored: one per key whose last operation is a put.
    pub stored: u64,
    /// Of those, keys that held a record before, now replaced.
    pub replaced: u64,
    /// Records in the range whose key the batch does not put, removed.
    pub removed: u64,
}

/// What a [`VarlitFile::defragment`] actually did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DefragmentReport {
    /// Records marked dead that the new generation does not contain.
    pub records_dropped: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

/// What a record replacement changed: the record's sequence and offset, and its
/// payload and physical lengths before and after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReplacementInfo {
    pub sequence: u64,
    pub record_offset: u64,
    pub old_payload_len: u64,
    pub new_payload_len: u64,
    pub old_physical_len: u64,
    pub new_physical_len: u64,
}

impl ReplacementInfo {
    /// Translates a record offset from before the replacement to after it: offsets up to the
    /// replaced record are unchanged, later ones move by the change in its physical length.
    ///
    /// Fails with [`Error::ResourceArithmeticOverflow`] when the result is out of range.
    pub fn translate_record_offset(&self, old: u64) -> Result<u64> {
        if old <= self.record_offset {
            return Ok(old);
        }
        if self.new_physical_len >= self.old_physical_len {
            old.checked_add(self.new_physical_len - self.old_physical_len)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "replacement record offset",
                })
        } else {
            old.checked_sub(self.old_physical_len - self.new_physical_len)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "replacement record offset",
                })
        }
    }
}

impl From<&RecordIndexEntry> for BlockEvent {
    fn from(entry: &RecordIndexEntry) -> Self {
        Self {
            block_id: entry.block_id,
            block_version: entry.block_version,
            sequence: entry.sequence,
            record_offset: entry.record_offset,
            payload_offset: entry.payload_offset,
            payload_len: entry.payload_len,
        }
    }
}

/// What a recovery open did: the file length before and after it, and the number of
/// records it kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RecoveryReport {
    pub original_len: u64,
    pub recovered_len: u64,
    pub records_preserved: usize,
}

/// The contents of a writer lock marker: the marker's path, the file it belongs to,
/// and the process id and creation time (Unix milliseconds) recorded in it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WriterLockInfo {
    pub path: PathBuf,
    pub target_path: PathBuf,
    pub process_id: u32,
    pub created_unix_ms: u64,
}

/// When an existing writer lock marker may be cleared. `Refuse`, the default of the
/// ordinary opens, never clears one; the other variants clear it only when the
/// recorded process is absent, the marker is older than the duration, or both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriterLockBreakPolicy {
    Refuse,
    BreakIfProcessAbsent,
    BreakIfOlderThan(Duration),
    BreakIfProcessAbsentAndOlderThan(Duration),
}

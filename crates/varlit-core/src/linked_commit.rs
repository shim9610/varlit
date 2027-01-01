//! Linked commits: the commit marker of `transaction_marker(_, linked)`.
//!
//! A linked marker is a stream sync marker in commit-marker form. It names
//! where its link starts (the end of the previous marker) and how long the
//! link is, and it carries the CRC-32 of every logical byte in the link,
//! headers included. A record therefore needs no footer to be checked: the
//! marker that commits it covers it.
//!
//! The writer keeps two promises (see `docs/design/linked-commits.md`):
//!
//! - Every published end is written after a barrier, so a reader adopts it
//!   without checking anything.
//! - A durable commit that would leave more than
//!   [`crate::LINKED_COMMIT_BOUND`] bytes between the previous durable end and
//!   its own end makes its published end durable before it returns.
//!
//! An acknowledged durable commit therefore ends within the bound of the
//! published end a crash leaves behind, and a writer open checks only that
//! window: [`committed_end`]. Nothing an open does grows with the file or
//! with any transaction.
//!
//! Everything here reads through a snapshot with stack buffers: the commit
//! path that computes a link's CRC allocates nothing.

use crate::{Error, Result, snapshot::SnapshotFile};

/// The payload's magic.
pub(crate) const MAGIC: &[u8; 4] = b"VCM3";
/// `magic[4] | flags u32 | start u64 | len u64 | crc u32 | check u32`.
pub(crate) const PAYLOAD_LEN: usize = 32;
/// The commit asked for durability: its barrier precedes any later commit.
pub(crate) const DURABLE: u32 = 0x1;
/// `crc` holds the link's CRC. Set for links of at most the bound.
pub(crate) const CHECKED: u32 = 0x2;
const KNOWN_FLAGS: u32 = DURABLE | CHECKED;

/// Bytes read and hashed at a time. On the stack: a commit hashes its link
/// without allocating.
const CHUNK: usize = 16 * 1024;

/// A decoded linked marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LinkedMarker {
    pub(crate) flags: u32,
    pub(crate) start: u64,
    pub(crate) len: u64,
    pub(crate) crc: u32,
}

impl LinkedMarker {
    pub(crate) fn encode(self) -> [u8; PAYLOAD_LEN] {
        let mut bytes = [0u8; PAYLOAD_LEN];
        bytes[0..4].copy_from_slice(MAGIC);
        bytes[4..8].copy_from_slice(&self.flags.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.start.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.len.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.crc.to_le_bytes());
        let check = crc32fast::hash(&bytes[..28]);
        bytes[28..32].copy_from_slice(&check.to_le_bytes());
        bytes
    }

    /// `None` unless the payload is a whole, self-consistent linked marker.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != PAYLOAD_LEN || &bytes[0..4] != MAGIC {
            return None;
        }
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        let long = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
        if crc32fast::hash(&bytes[..28]) != word(28) {
            return None;
        }
        let flags = word(4);
        if flags & !KNOWN_FLAGS != 0 {
            return None;
        }
        Some(Self {
            flags,
            start: long(8),
            len: long(16),
            crc: word(24),
        })
    }

    pub(crate) const fn durable(self) -> bool {
        self.flags & DURABLE != 0
    }

    pub(crate) const fn checked(self) -> bool {
        self.flags & CHECKED != 0
    }
}

/// The CRC-32 of the logical bytes `[start, end)` of `snapshot`, read in
/// stack-sized chunks.
pub(crate) fn link_crc(snapshot: &SnapshotFile, start: u64, end: u64) -> Result<u32> {
    let mut hasher = crc32fast::Hasher::new();
    let mut buffer = [0u8; CHUNK];
    let mut at = start;
    while at < end {
        let take = crate::width::bounded(end - at, CHUNK);
        snapshot.read_exact_at(at, &mut buffer[..take])?;
        hasher.update(&buffer[..take]);
        at += take as u64;
    }
    Ok(hasher.finalize())
}

/// Reads and decodes the linked marker of the commit record `entry`. `None`
/// when the record is not one.
fn read_marker(
    snapshot: &SnapshotFile,
    entry: &crate::file::RecordIndexEntry,
) -> Result<Option<LinkedMarker>> {
    if entry.payload_len != PAYLOAD_LEN as u64 {
        return Ok(None);
    }
    let mut payload = [0u8; PAYLOAD_LEN];
    snapshot.read_exact_at(entry.payload_offset, &mut payload)?;
    Ok(LinkedMarker::decode(&payload))
}

/// Whether the record `entry` holds a marker in verifies whole. The payload
/// checks itself, and not the header and footer around it, which a power loss
/// can tear on their own.
fn marker_record_verifies(
    spec: crate::FormatSpec,
    snapshot: &SnapshotFile,
    entry: &crate::file::RecordIndexEntry,
) -> Result<bool> {
    let mut whole = [0u8; 4 * PAYLOAD_LEN];
    let Some(whole) = entry
        .whole_record_len()
        .and_then(|len| whole.get_mut(..len))
    else {
        return Ok(false);
    };
    snapshot.read_exact_at(entry.record_offset, whole)?;
    match entry.payload_from_whole(spec, snapshot, whole) {
        Ok(_) => Ok(true),
        Err(Error::Io(error)) => Err(Error::Io(error)),
        Err(_) => Ok(false),
    }
}

/// Where the committed prefix of a linked-commit file ends, for a writer
/// that opens it.
///
/// `published` is the published end (or the start of the append log when
/// nothing was published), a boundary every byte before which was behind a
/// barrier. Frames forward from it through at most
/// [`crate::LINKED_COMMIT_BOUND`] bytes and returns the end of the last
/// marker that verifies with its link. Framing stops at the first record that does
/// not frame, the first marker that does not verify or carries no CRC, and
/// the window's end; what lies past that was never acknowledged as durable.
///
/// One case is damage, not a torn tail. A marker flagged durable is written
/// before its barrier and no later commit starts until that barrier
/// completes, so when a durable marker's link fails and a later marker
/// frames, the failed bytes were durable: that is reported as
/// [`Error::ChecksumMismatch`] instead of being cut away.
pub(crate) fn committed_end(
    spec: crate::FormatSpec,
    snapshot: &SnapshotFile,
    header_len: u64,
    published: u64,
) -> Result<u64> {
    if published >= snapshot.len() {
        return Ok(published);
    }
    let limit = published.saturating_add(crate::LINKED_COMMIT_BOUND);
    let mut scanner = crate::file::NativeStreamScanner::at_offset_framing_only(
        spec,
        snapshot.clone(),
        header_len,
        published,
    )?;
    let mut committed = published;
    // A durable marker whose link failed: any later marker is damage.
    let mut failed_durable: Option<u64> = None;
    loop {
        let entry = match scanner.next_entry_framing_all() {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(Error::Io(error)) => return Err(Error::Io(error)),
            // Bytes that do not frame end the committed prefix.
            Err(_) => break,
        };
        let end = entry.checked_physical_end()?;
        if end > limit {
            break;
        }
        if entry.block_id != crate::file::COMMIT_BLOCK_ID {
            continue;
        }
        let marker = read_marker(snapshot, &entry)?;
        if let Some(offset) = failed_durable {
            if marker.is_some() {
                return Err(Error::ChecksumMismatch { offset });
            }
            continue;
        }
        let verified = match marker {
            Some(marker)
                if marker.checked()
                    && marker.start == committed
                    && entry.record_offset.checked_sub(committed) == Some(marker.len) =>
            {
                marker_record_verifies(spec, snapshot, &entry)?
                    && link_crc(snapshot, committed, entry.record_offset)? == marker.crc
            }
            _ => false,
        };
        if verified {
            committed = end;
            continue;
        }
        match marker {
            Some(marker) if marker.durable() => failed_durable = Some(entry.record_offset),
            _ => break,
        }
    }
    Ok(committed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_round_trips_and_damage_is_refused() {
        let marker = LinkedMarker {
            flags: DURABLE | CHECKED,
            start: 4096,
            len: 1234,
            crc: 0xdead_beef,
        };
        let bytes = marker.encode();
        assert_eq!(LinkedMarker::decode(&bytes), Some(marker));
        for index in 0..PAYLOAD_LEN {
            let mut damaged = bytes;
            damaged[index] ^= 1;
            assert_eq!(LinkedMarker::decode(&damaged), None, "byte {index}");
        }
        assert_eq!(LinkedMarker::decode(&bytes[..31]), None);
        let unknown = LinkedMarker {
            flags: 0x4,
            ..marker
        }
        .encode();
        assert_eq!(LinkedMarker::decode(&unknown), None);
    }
}

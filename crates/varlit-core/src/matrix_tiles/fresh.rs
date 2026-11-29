//! Tiles written in place before any publication points at them.
//!
//! A tile no publication has written has no earlier version to keep, so a
//! writer writes it straight into its place: header, commit bitmap and slots,
//! not through the ring. Its header says who wrote it: the generation that
//! first wrote it and the writer session (a random number per writer open).
//! A reader treats a tile whose generation is newer than its snapshot as not
//! there, so the tile appears with the publication that wrote it.
//!
//! A crash before that publication commits leaves such tiles behind, carrying
//! a generation the next writer opens again. So before a writer first writes
//! a tile in place in a generation, it records `(generation, session)` here
//! and syncs. A writer that opens and finds a recorded generation newer than
//! the last publication adds an entry naming itself as that generation's
//! session; tiles of that generation written by any other session are then
//! not there, for readers and writers alike, and a write treats them as
//! never written. When the list is full the writer clears every such tile and
//! starts the list over.
//!
//! The area is written in place and synced, outside the ring: it must be
//! durable before the tiles it vouches for, whatever publication follows.

use crate::{Error, Result};

/// Sessions the area can name for regenerated generations.
pub(crate) const FRESH_ENTRIES: usize = 16;
/// Bytes of the area in the metadata record: the started generation and
/// session (16), the entry count (4) and four zero bytes, the entries (16
/// each), and the CRC32 of everything before it with four zero bytes.
pub(crate) const FRESH_AREA_LEN: u64 = 24 + 16 * FRESH_ENTRIES as u64 + 8;
const CRC_AT: usize = 24 + 16 * FRESH_ENTRIES;

/// The fresh-tile area of a matrix's metadata record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FreshArea {
    /// The generation and session that last began writing tiles in place.
    pub started: (u64, u64),
    count: usize,
    /// `(generation, session)`: the only session whose tiles of that
    /// generation are there.
    entries: [(u64, u64); FRESH_ENTRIES],
}

impl FreshArea {
    pub(crate) fn encode(&self, out: &mut [u8]) {
        out.fill(0);
        out[0..8].copy_from_slice(&self.started.0.to_le_bytes());
        out[8..16].copy_from_slice(&self.started.1.to_le_bytes());
        #[allow(
            clippy::cast_possible_truncation,
            reason = "at most FRESH_ENTRIES entries"
        )]
        out[16..20].copy_from_slice(&(self.count as u32).to_le_bytes());
        for (i, (generation, session)) in self.entries[..self.count].iter().enumerate() {
            let at = 24 + 16 * i;
            out[at..at + 8].copy_from_slice(&generation.to_le_bytes());
            out[at + 8..at + 16].copy_from_slice(&session.to_le_bytes());
        }
        let crc = crc32fast::hash(&out[..CRC_AT]);
        out[CRC_AT..CRC_AT + 4].copy_from_slice(&crc.to_le_bytes());
    }

    /// The area as stored. All zero (never written) is an empty area.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < crate::width::small(FRESH_AREA_LEN) {
            return Err(Error::InvalidMatrixLayout);
        }
        if bytes.iter().all(|byte| *byte == 0) {
            return Ok(Self::default());
        }
        let stored = u32::from_le_bytes(bytes[CRC_AT..CRC_AT + 4].try_into().expect("four"));
        let read = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight"));
        let count = u32::from_le_bytes(bytes[16..20].try_into().expect("four")) as usize;
        if crc32fast::hash(&bytes[..CRC_AT]) != stored || count > FRESH_ENTRIES {
            return Err(Error::InvalidMatrixLayout);
        }
        let mut area = Self {
            started: (read(0), read(8)),
            count,
            entries: [(0, 0); FRESH_ENTRIES],
        };
        for (i, entry) in area.entries[..count].iter_mut().enumerate() {
            *entry = (read(24 + 16 * i), read(32 + 16 * i));
        }
        Ok(area)
    }

    /// Whether a tile first written by `session` in `generation` holds what
    /// that generation published (rather than what a crashed session left).
    pub(crate) fn admits(&self, generation: u64, session: u64) -> bool {
        self.entries[..self.count]
            .iter()
            .find(|(regenerated, _)| *regenerated == generation)
            .is_none_or(|(_, kept)| *kept == session)
    }

    /// Names `session` as the one whose tiles of `generation` are there.
    /// `false` when the list is full.
    pub(crate) fn regenerate(&mut self, generation: u64, session: u64) -> bool {
        if let Some(entry) = self.entries[..self.count]
            .iter_mut()
            .find(|(regenerated, _)| *regenerated == generation)
        {
            entry.1 = session;
            return true;
        }
        if self.count == FRESH_ENTRIES {
            return false;
        }
        self.entries[self.count] = (generation, session);
        self.count += 1;
        true
    }

    /// Forgets every entry, once no tile they rule out is left.
    pub(crate) fn clear_entries(&mut self) {
        self.count = 0;
        self.entries = [(0, 0); FRESH_ENTRIES];
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &[(u64, u64)] {
        &self.entries[..self.count]
    }
}

/// Who first wrote a tile, from its header: `(generation, session)`, or
/// `None` when the tile was never written.
pub(crate) fn created(header: &[u8]) -> Option<(u64, u64)> {
    use super::geometry::{TILE_CREATED_AT, TILE_MAGIC, TILE_SESSION_AT};
    if &header[..TILE_MAGIC.len()] != TILE_MAGIC {
        return None;
    }
    let read = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().expect("eight"));
    Some((read(TILE_CREATED_AT), read(TILE_SESSION_AT)))
}

/// Whether a reader of snapshot `snapshot` sees the tile whose header is
/// `header`.
pub(crate) fn visible_at(area: &FreshArea, snapshot: u64, header: &[u8]) -> bool {
    created(header).is_some_and(|(generation, session)| {
        generation <= snapshot && area.admits(generation, session)
    })
}

/// A writer session: a number no other writer open is expected to draw.
pub(crate) fn new_session() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        hasher.write_u128(now.as_nanos());
    }
    hasher.write_u32(std::process::id());
    // Never zero, which a tile header of a never-written tile holds.
    hasher.finish() | 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_area_round_trips_and_an_empty_one_reads_as_empty() {
        let mut bytes = [0u8; crate::width::small(FRESH_AREA_LEN)];
        assert_eq!(FreshArea::decode(&bytes).unwrap(), FreshArea::default());
        let mut area = FreshArea {
            started: (7, 99),
            ..FreshArea::default()
        };
        assert!(area.regenerate(7, 5));
        assert!(
            area.regenerate(7, 6),
            "a generation regenerated again is updated"
        );
        assert!(area.regenerate(9, 1));
        area.encode(&mut bytes);
        let back = FreshArea::decode(&bytes).unwrap();
        assert_eq!(back, area);
        assert!(back.admits(7, 6));
        assert!(!back.admits(7, 5));
        assert!(!back.admits(7, 99));
        assert!(back.admits(8, 12345), "a generation never regenerated");
        bytes[3] ^= 1;
        assert!(matches!(
            FreshArea::decode(&bytes),
            Err(Error::InvalidMatrixLayout)
        ));
    }

    #[test]
    fn a_full_list_refuses_a_new_generation_until_cleared() {
        let mut area = FreshArea::default();
        for generation in 0..FRESH_ENTRIES as u64 {
            assert!(area.regenerate(generation, 1));
        }
        assert!(!area.regenerate(100, 1));
        assert!(area.regenerate(3, 2), "an existing entry still updates");
        area.clear_entries();
        assert!(area.regenerate(100, 1));
        assert_eq!(area.entries(), &[(100, 1)]);
    }
}

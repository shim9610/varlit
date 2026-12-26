// A walk over every log region of a file where some blocks have a region of
// their own (`docs/design/log-as-matrix.md`, "What step 7 adds").
//
// Included into `file.rs` after `record_maps.rs`, whose walks use it.

use crate::matrix_tiles::log_region::{MAX_REGIONS, position_of, region_of, region_offset};

/// The cursors of a walk over every log region of a file with own regions:
/// one per region, each with the record it gives next framed ahead. The walk
/// gives the record with the lowest sequence next, which is the order the
/// records were written in, across regions; within a region that is its own
/// order, since a region only grows at its end.
///
/// Built once per walk; what it holds is fixed: a cursor and a framed
/// record per region, inline, and a read-ahead window per own region (the
/// shared region reads through the walk's own window).
pub(crate) struct RegionMerge {
    /// How many regions the file has, the shared one included.
    regions: usize,
    /// Each region's next record not yet given, as a record offset.
    next: [u64; MAX_REGIONS],
    /// Each region's end as the walk's snapshot shows it, as a record offset.
    end: [u64; MAX_REGIONS],
    /// The record at `next`, framed, and the offset just past it.
    head: [Option<(RecordIndexEntry, u64)>; MAX_REGIONS],
    /// The sequence of the record given last: the next must be above it.
    last_sequence: Option<u64>,
    /// The one region the walk reads, when it reads one block's own region
    /// alone: every other region stands at its end.
    only: Option<usize>,
    /// Read-ahead windows of the own regions: region `i` reads through
    /// `windows[i - 1]`.
    windows: Box<[ReadAhead]>,
}

impl RegionMerge {
    /// The merge of every region `snapshot` views, from their starts;
    /// `None` for a snapshot without own regions, which a walk reads as
    /// one stream.
    pub(crate) fn new(snapshot: &SnapshotFile) -> Result<Option<Box<Self>>> {
        if !snapshot.has_own_regions() {
            return Ok(None);
        }
        let regions = usize::from(snapshot.regions()).min(MAX_REGIONS);
        let mut windows = Vec::new();
        windows
            .try_reserve_exact(regions - 1)
            .map_err(|_| Error::AllocationFailed {
                resource: "log region walk",
                requested: ((regions - 1) * READ_AHEAD) as u64,
            })?;
        for _ in 1..regions {
            windows.push(ReadAhead::new()?);
        }
        let mut merge = Self {
            regions,
            next: [0; MAX_REGIONS],
            end: [0; MAX_REGIONS],
            head: std::array::from_fn(|_| None),
            last_sequence: None,
            only: None,
            windows: windows.into_boxed_slice(),
        };
        for (region, end) in (0u8..).zip(merge.end.iter_mut()).take(regions) {
            *end = region_offset(region, snapshot.region_end(region));
        }
        merge.rewind();
        crate::fallible::try_box(merge).map(Some)
    }

    /// Back to the start of every region.
    pub(crate) fn rewind(&mut self) {
        for (region, next) in (0u8..).zip(self.next.iter_mut()).take(self.regions) {
            *next = region_offset(region, 0);
        }
        self.head = std::array::from_fn(|_| None);
        self.last_sequence = None;
        self.skip_others();
    }

    /// Reads region `region` alone from here on: the records of the block
    /// that owns it, in its own order, and no other region's.
    pub(crate) fn only(&mut self, region: u8) {
        self.only = Some(usize::from(region));
        self.skip_others();
    }

    /// Puts every region but the one the walk reads alone at its end.
    fn skip_others(&mut self) {
        if let Some(only) = self.only {
            for region in (0..self.regions).filter(|region| *region != only) {
                self.next[region] = self.end[region];
                self.head[region] = None;
            }
        }
    }

    /// Reads region `region` alone, from record offset `at` in it.
    /// Refused when the file has no such region or `at` is past what the
    /// walk's snapshot shows of it.
    pub(crate) fn start_alone(&mut self, region: u8, at: u64) -> Result<()> {
        let index = usize::from(region);
        if index >= self.regions || region_of(at) != region || at > self.end[index] {
            return Err(Error::InvalidFollowCursor(
                "record range start is outside this handle's log regions",
            ));
        }
        self.only = Some(index);
        self.rewind();
        self.next[index] = at;
        Ok(())
    }

    /// Continues from `cursor`, a cursor a walk of the same file handed
    /// out: each region from the position it names. Refused when a
    /// position is past what the walk's snapshot shows.
    pub(crate) fn resume_from(&mut self, cursor: PageCursor) -> Result<()> {
        self.rewind();
        for region in 0..self.regions {
            let position = if region == 0 {
                cursor.offset
            } else {
                cursor.own[region - 1]
            };
            let at = region_offset(u8::try_from(region).unwrap_or(u8::MAX), position);
            if position_of(at) != position || at > self.end[region] {
                return Err(Error::InvalidFollowCursor(
                    "page cursor is outside this handle's log regions",
                ));
            }
            self.next[region] = at;
        }
        self.skip_others();
        Ok(())
    }

    /// Where the walk stands: the next record of the shared region, and the
    /// position of the next record of each own region.
    pub(crate) fn cursor(&self) -> PageCursor {
        let mut own = [0u64; MAX_REGIONS - 1];
        for (slot, next) in own
            .iter_mut()
            .zip(self.next.iter().skip(1))
            .take(self.regions - 1)
        {
            *slot = position_of(*next);
        }
        PageCursor {
            offset: self.next[0],
            own,
        }
    }

    /// The next record of the shared region not yet given.
    pub(crate) const fn shared_next(&self) -> u64 {
        self.next[0]
    }

    /// Whether every region has given all its records.
    pub(crate) fn is_complete(&self) -> bool {
        self.next
            .iter()
            .zip(self.end.iter())
            .take(self.regions)
            .all(|(next, end)| next >= end)
    }

    /// The whole of `entry`'s record when the window of its region still
    /// holds it from framing.
    pub(crate) fn buffered<'w>(
        &'w self,
        shared: &'w ReadAhead,
        entry: &RecordIndexEntry,
    ) -> Option<&'w [u8]> {
        let window = match region_of(entry.record_offset) {
            0 => shared,
            own => self.windows.get(usize::from(own) - 1)?,
        };
        window.buffered(entry.record_offset, entry.whole_record_len()?)
    }

    /// Gives the next record in sequence order, framing ahead in each region
    /// as needed; `None` once every region is walked. `shared` is the window
    /// the shared region reads through. A non-resident record is framed and
    /// skipped when `resident_only`, as a walk of one stream skips it.
    /// `charge` is told the bytes each record covers.
    pub(crate) fn take(
        &mut self,
        snapshot: &SnapshotFile,
        spec: FormatSpec,
        shared: &mut ReadAhead,
        resident_only: bool,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Option<RecordIndexEntry>> {
        loop {
            for region in 0..self.regions {
                if self.head[region].is_some() || self.next[region] >= self.end[region] {
                    continue;
                }
                note_record_framed();
                let window = match region {
                    0 => &mut *shared,
                    own => &mut self.windows[own - 1],
                };
                let entry = window.frame(snapshot, spec, self.next[region])?;
                let record_end = entry.checked_physical_end().map_err(|_| {
                    Error::ResourceArithmeticOverflow {
                        resource: "record extent",
                    }
                })?;
                // A region ends at a record boundary: a record that claims to
                // run past it is damage, as in a walk of one stream.
                if record_end > self.end[region] {
                    return Err(Error::CorruptTail {
                        offset: self.next[region],
                    });
                }
                // An own region holds its block's records and nothing else.
                if region != 0 && usize::from(spec.log_region_of(entry.block_id)) != region {
                    return Err(Error::InvalidCanonicalEncoding(
                        "an own log region holds a record of another block",
                    ));
                }
                self.head[region] = Some((entry, record_end));
            }
            let Some(region) = (0..self.regions)
                .filter_map(|region| {
                    self.head[region]
                        .as_ref()
                        .map(|(entry, _)| (entry.sequence, region))
                })
                .min()
                .map(|(_, region)| region)
            else {
                return Ok(None);
            };
            let Some((entry, record_end)) = self.head[region].take() else {
                return Ok(None);
            };
            if self
                .last_sequence
                .is_some_and(|last| entry.sequence <= last)
            {
                return Err(Error::InvalidCanonicalEncoding(
                    "two log regions hold records of one sequence",
                ));
            }
            self.last_sequence = Some(entry.sequence);
            charge(record_end - self.next[region])?;
            self.next[region] = record_end;
            if resident_only && !record_is_resident(spec, entry.block_id) {
                continue;
            }
            return Ok(Some(entry));
        }
    }
}

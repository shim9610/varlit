// Proving where a uniform prefix of the directory ends.

// Included by `native_directory.rs`, whose module it shares.

// A candidate only: sequence gaps can make this wrong. Authorization always
// compares the actual private row offset, then falls back to boundary framing.
fn sequence_candidate_row(sequence: u64, first_sequence: u64) -> Option<usize> {
    usize::try_from(sequence.checked_sub(first_sequence)?).ok()
}

fn invalid_boundary() -> Error {
    Error::InvalidCanonicalEncoding("offset is not a native record boundary")
}

#[derive(Debug)]
pub(crate) struct BoundaryProof {
    rows: SpillRows<8>,
    next: u64,
    first: u64,
    last: u64,
    buffer_rows: usize,
    verified_rows: usize,
    prefix_rows: usize,
    prefix_last: u64,
}
impl BoundaryProof {
    pub(super) fn new(from: u64, budget: usize) -> Self {
        Self {
            rows: if budget == 0 {
                SpillRows::unbuffered()
            } else {
                SpillRows::new(budget / 2)
            },
            next: from,
            first: from,
            last: from,
            buffer_rows: budget / 2 / 8,
            verified_rows: 0,
            prefix_rows: 0,
            prefix_last: from,
        }
    }
    fn publish_reserved(&mut self, offset: u64, end: u64) {
        debug_assert_eq!(self.rows.len(), self.verified_rows + 1);
        self.last = offset;
        self.verified_rows += 1;
        if self.next == offset {
            self.next = end;
            self.prefix_rows = self.verified_rows;
            self.prefix_last = offset;
        }
    }
    pub(super) fn start(&self) -> u64 {
        self.first
    }
    pub(super) fn note(&mut self, offset: u64, end: u64) -> Result<()> {
        self.rows.push(offset.to_le_bytes())?;
        self.last = offset;
        self.next = end;
        self.verified_rows += 1;
        self.prefix_rows = self.verified_rows;
        self.prefix_last = offset;
        Ok(())
    }
    pub(super) fn truncate_to(&mut self, end: u64) -> Result<()> {
        let (mut low, mut high) = (0, self.verified_rows);
        while low < high {
            let middle = low + (high - low) / 2;
            let at = u64::from_le_bytes(self.rows.get_direct(middle)?.ok_or(Error::UnexpectedEof)?);
            if at < end {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        self.rows.truncate(low);
        self.verified_rows = low;
        self.next = end;
        self.prefix_rows = low;
        self.last = if low == 0 {
            self.first
        } else {
            u64::from_le_bytes(self.rows.get_direct(low - 1)?.ok_or(Error::UnexpectedEof)?)
        };
        self.prefix_last = self.last;
        Ok(())
    }

    fn contains(&self, offset: u64) -> Result<bool> {
        if offset < self.first || offset > self.last || self.verified_rows == 0 {
            return Ok(false);
        }
        if offset == self.first || offset == self.last {
            return Ok(true);
        }
        if let Some(row) = self
            .rows
            .cached_floor(offset, |row| u64::from_le_bytes(row.try_into().unwrap()))
        {
            return Ok(u64::from_le_bytes(row) == offset);
        }
        // A verified interpolation candidate usually lands in the right page
        // for fixed/locally similar records. It is only a hint: irregular
        // layouts fall back to logarithmic, single-row probes, never a walk.
        let guess = ((offset - self.first) as u128 * (self.rows.len() - 1) as u128
            / (self.last - self.first) as u128) as usize;
        if let Some(row) = self.rows.get_direct(guess)?
            && u64::from_le_bytes(row) == offset
        {
            return Ok(true);
        }
        if let Some(row) = self
            .rows
            .cached_floor(offset, |row| u64::from_le_bytes(row.try_into().unwrap()))
        {
            return Ok(u64::from_le_bytes(row) == offset);
        }
        self.rows.get(guess)?;
        if let Some(row) = self
            .rows
            .cached_floor(offset, |row| u64::from_le_bytes(row.try_into().unwrap()))
        {
            return Ok(u64::from_le_bytes(row) == offset);
        }
        let (mut low, mut high) = (0, self.rows.len());
        while low < high {
            let middle = low + (high - low) / 2;
            let at = u64::from_le_bytes(self.rows.get_direct(middle)?.ok_or(Error::UnexpectedEof)?);
            match at.cmp(&offset) {
                std::cmp::Ordering::Equal => return Ok(true),
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        Ok(false)
    }
}

// A small stack window amortizes positional reads for adjacent native frames.
// Only this slow scan owns it, never the steady-state mutation or read path.
struct FrameWindow<'a> {
    snapshot: &'a SnapshotFile,
    bytes: [u8; 4096],
    start: u64,
    len: usize,
    frame_start: u64,
}
impl<'a> FrameWindow<'a> {
    fn new(snapshot: &'a SnapshotFile) -> Self {
        Self {
            snapshot,
            bytes: [0; 4096],
            start: 0,
            len: 0,
            frame_start: 0,
        }
    }
    fn read(&mut self, offset: u64, into: &mut [u8]) -> Result<()> {
        let end = offset
            .checked_add(into.len() as u64)
            .ok_or(Error::LengthOverflow { value: offset })?;
        if offset < self.start || end > self.start + self.len as u64 {
            // Read ahead only at the footer of a small frame. Large payloads
            // still cost header/footer bytes, not 4 KiB of payload per record.
            let window = if offset > self.frame_start && offset - self.frame_start <= 512 {
                self.bytes.len()
            } else {
                into.len()
            };
            self.len = crate::width::index(
                self.snapshot
                    .len()
                    .saturating_sub(offset)
                    .min(window as u64),
            )?;
            if self.len < into.len() {
                return Err(Error::UnexpectedEof);
            }
            self.snapshot
                .read_exact_at(offset, &mut self.bytes[..self.len])?;
            self.start = offset;
        }
        let at = crate::width::index(offset - self.start)?;
        into.copy_from_slice(&self.bytes[at..at + into.len()]);
        Ok(())
    }
}

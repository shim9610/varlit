//! A native file as bytes: where its records, its anchors and the blocks of
//! its header lie, and the checksums over them, encoded here as
//! `docs/spec.md` describes them and independently of the library.
//!
//! One walk over the checksums serves two ends. [`reseal`] makes every one
//! match the bytes under it, so that damage reaches the code behind the
//! check. [`forged`] says whether damage did that by itself: a fuzzer that
//! sees a comparison fail can write the value that makes it hold, and a file
//! damaged that way owes no more than a resealed one.

use std::ops::Range;

const RECORD_HEADER: usize = 32;
const RECORD_FOOTER: usize = 32;
const RECORD_CHECKSUM: usize = 24;
/// The record flag of a payload rewritten in place, which the record
/// checksum leaves out.
const FLAG_IN_PLACE: u16 = 0x4000;
/// Segments and open digests, which a commit point writes behind its marker.
const SUFFIX_IDS: [u32; 2] = [0xffff_fff7, 0xffff_fff5];

/// What the walk has to know of a file's format, taken from the undamaged
/// file.
#[derive(Clone, Debug)]
pub struct Shape {
    /// Where the append log starts.
    pub start: usize,
    /// Anchor spacing and size.
    pub anchors: Option<(usize, usize)>,
    /// Bytes of a record's footer the checksum covers, when records have one.
    pub footer: Option<usize>,
    /// Whether records store a checksum at all.
    pub checked: bool,
    /// Logical offset of every record of the undamaged file.
    pub records: Vec<usize>,
    /// Where the records of a log region start: the payloads of its chunks.
    pub chunks: Vec<Range<usize>>,
}

/// CRC-32 (IEEE) of `parts` one after another.
pub fn crc32(parts: &[&[u8]]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        std::array::from_fn(|at| {
            (0..8).fold(at as u32, |crc, _| {
                (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
            })
        })
    });
    !parts.iter().copied().flatten().fold(!0u32, |crc, byte| {
        (crc >> 8) ^ table[usize::from(crc as u8 ^ byte)]
    })
}

/// FNV-1a 32 of `parts` one after another, the checksum of the header blocks.
fn fnv(parts: &[&[u8]]) -> u32 {
    parts
        .iter()
        .copied()
        .flatten()
        .fold(2_166_136_261, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(16_777_619)
        })
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

impl Shape {
    /// Physical place of the logical byte `at`.
    pub fn physical(&self, at: usize) -> usize {
        let Some((block, hole)) = self.anchors else {
            return at;
        };
        match at.checked_sub(self.start + block) {
            None => at,
            Some(past) => {
                let data = block - hole;
                self.start + (past / data + 1) * block + hole + past % data
            }
        }
    }

    /// Where each anchor of a file of `len` bytes lies.
    pub fn anchor_ranges(&self, len: usize) -> Vec<Range<usize>> {
        let Some((block, hole)) = self.anchors else {
            return Vec::new();
        };
        (1..)
            .map(|k| self.start + k * block)
            .take_while(|at| at + hole <= len)
            .map(|at| at..at + hole)
            .collect()
    }

    /// The file without its anchors.
    pub fn logical(&self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut from = 0;
        if let Some((block, hole)) = self.anchors {
            let mut at = self.start + block;
            while at < bytes.len() {
                out.extend_from_slice(&bytes[from..at]);
                from = (at + hole).min(bytes.len());
                at += block;
            }
        }
        out.extend_from_slice(&bytes[from..]);
        out
    }

    /// The extent `(payload, end)` of the record that starts at `at`, as its
    /// header gives it.
    fn frame(&self, log: &[u8], at: usize) -> Option<(Range<usize>, usize)> {
        let len = usize::try_from(u64_at(log, at + 16)?).ok()?;
        let payload = at + RECORD_HEADER;
        let end = payload.checked_add(len)?;
        let whole = end.checked_add(self.footer.map_or(0, |_| RECORD_FOOTER))?;
        (whole <= log.len()).then_some((payload..end, whole))
    }
}

/// One stored checksum: where it is, in the log or in the file, the value
/// the bytes under it give, and whether its bytes and those are the
/// undamaged file's.
struct Sum {
    logical: bool,
    at: usize,
    value: u32,
    covered: Range<usize>,
}

/// Calls `visit` for every checksum, inner ones first. `visit` answers
/// whether to store the value, so that the outer ones cover it.
fn walk(bytes: &mut [u8], shape: &Shape, visit: &mut dyn FnMut(&Sum, u32) -> bool) {
    header_sums(bytes, shape.start, visit);
    if shape.checked {
        let mut log = shape.logical(bytes);
        let changed = log_sums(&mut log, shape, visit);
        for at in changed.into_iter().flatten() {
            let physical = shape.physical(at);
            if physical < bytes.len() {
                bytes[physical] = log[at];
            }
        }
    }
    for range in shape.anchor_ranges(bytes.len()) {
        let sum = Sum {
            logical: false,
            at: range.end - 4,
            value: crc32(&[&bytes[range.start..range.end - 4]]),
            covered: range,
        };
        apply(bytes, sum, visit);
    }
}

/// Stores `sum` when `visit` asks for it, and says whether it did.
fn apply(bytes: &mut [u8], sum: Sum, visit: &mut dyn FnMut(&Sum, u32) -> bool) -> bool {
    let Some(stored) = u32_at(bytes, sum.at) else {
        return false;
    };
    let store = visit(&sum, stored);
    if store {
        bytes[sum.at..sum.at + 4].copy_from_slice(&sum.value.to_le_bytes());
    }
    store
}

/// Where the payload of the header block `magic` lies.
pub fn header_block(bytes: &[u8], start: usize, magic: &[u8; 4]) -> Option<Range<usize>> {
    let header = &bytes[..start.min(bytes.len())];
    let at = header.windows(4).position(|window| window == magic)?;
    let len = usize::try_from(u32_at(header, at + 4)?).ok()?;
    let end = (at + 8).checked_add(len)?;
    (end <= header.len()).then_some(at + 8..end)
}

fn header_sums(bytes: &mut [u8], start: usize, visit: &mut dyn FnMut(&Sum, u32) -> bool) {
    if let Some(slots) = header_block(bytes, start, b"VHSL").filter(|slots| slots.len() >= 16) {
        let value = fnv(&[
            &bytes[slots.start..slots.start + 12],
            &bytes[slots.start + 16..slots.end],
        ]);
        let sum = Sum {
            logical: false,
            at: slots.start + 12,
            value,
            covered: slots,
        };
        apply(bytes, sum, visit);
    }
    if let Some(live) = header_block(bytes, start, b"VLIV").filter(|live| live.len() == 8) {
        let sum = Sum {
            logical: false,
            at: live.start + 4,
            value: fnv(&[&bytes[live.start..live.start + 4]]),
            covered: live,
        };
        apply(bytes, sum, visit);
    }
    if let Some(end) = header_block(bytes, start, b"VPUB").filter(|end| end.len() == 56) {
        for slot in [end.start + 8, end.start + 32] {
            // Two zero slots mean something of their own: they stay so.
            if bytes[slot..slot + 24] == [0; 24] {
                continue;
            }
            let sum = Sum {
                logical: false,
                at: slot + 20,
                value: fnv(&[&bytes[slot..slot + 20]]),
                covered: slot..slot + 24,
            };
            apply(bytes, sum, visit);
        }
    }
}

/// Told of a checksum in the log: the log, where the checksum is, its value
/// and what it covers.
type SumAt<'a> = dyn FnMut(&mut [u8], usize, u32, Range<usize>) + 'a;

/// The checksums inside the log. Returns where bytes were stored.
fn log_sums(
    log: &mut [u8],
    shape: &Shape,
    visit: &mut dyn FnMut(&Sum, u32) -> bool,
) -> Vec<Range<usize>> {
    let mut stored = Vec::new();
    let mut sum = |log: &mut [u8], at: usize, value: u32, covered: Range<usize>| {
        let sum = Sum {
            logical: true,
            at,
            value,
            covered,
        };
        if apply(log, sum, visit) {
            stored.push(at..at + 4);
        }
    };
    // The undamaged file's record starts, and whatever framing on from them
    // reaches: damage to a length or a copied record starts a new one.
    let mut starts = shape.records.clone();
    let mut at = shape.start;
    while let Some((_, end)) = shape.frame(log, at) {
        starts.push(at);
        at = end;
    }
    for chunk in &shape.chunks {
        let mut at = chunk.start;
        // The part of a chunk nothing was written to is zero.
        while u32_at(log, at).is_some_and(|id| id != 0)
            && let Some((_, end)) = shape.frame(log, at)
            // One that continues in the next chunk is not walked.
            && end <= chunk.end
        {
            starts.push(at);
            at = end;
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let mut chains = Vec::new();
    for at in starts {
        let Some((payload, end)) = shape.frame(log, at) else {
            continue;
        };
        match log.get(payload.start..payload.start + 4) {
            Some(b"VRCK") => chunk_sums(log, payload.clone(), &mut sum),
            // A linked commit marker: the link before it, then itself.
            Some(b"VCM3") if payload.len() == 32 => {
                let link = u64_at(log, payload.start + 8)
                    .and_then(|start| usize::try_from(start).ok())
                    .filter(|start| *start <= at);
                // Bit 1 says the marker carries its link's checksum.
                if let Some(link) = link
                    && log[payload.start + 4] & 2 != 0
                {
                    let value = crc32(&[&log[link..at]]);
                    sum(log, payload.start + 24, value, link..payload.end);
                }
                let value = crc32(&[&log[payload.start..payload.start + 28]]);
                sum(log, payload.start + 28, value, payload.clone());
            }
            Some(b"VCM2") if payload.len() == 28 => {
                chains.push((at, payload.clone()));
                if let Some(chain) = single_barrier_chain(log, shape, at, &payload) {
                    let half = payload.start + 20;
                    sum(log, half, chain as u32, payload.clone());
                    sum(log, half + 4, (chain >> 32) as u32, payload.clone());
                }
            }
            _ => {}
        }
        let flags = u16::from_le_bytes([log[at + 6], log[at + 7]]);
        let covered = if flags & FLAG_IN_PLACE != 0 {
            payload.start..payload.start
        } else {
            payload.clone()
        };
        let mut header = [0u8; RECORD_HEADER];
        header.copy_from_slice(&log[at..at + RECORD_HEADER]);
        header[RECORD_CHECKSUM..RECORD_CHECKSUM + 4].fill(0);
        let footer = payload.end..payload.end + shape.footer.unwrap_or(0);
        let value = crc32(&[&header, &log[covered], &log[footer.clone()]]);
        sum(log, at + RECORD_CHECKSUM, value, at..footer.end);
        debug_assert!(footer.end <= end);
    }
    stored
}

/// The checksums of a chunked record's table and of its plain chunks.
fn chunk_sums(log: &mut [u8], payload: Range<usize>, sum: &mut SumAt<'_>) {
    const CHUNK: usize = 64 * 1024;
    if payload.len() < 24 {
        return;
    }
    let at = payload.start;
    let count = u32_at(log, at + 16).unwrap_or(0) as usize;
    let Some(data) = count
        .checked_mul(16)
        .map(|table| at + 24 + table)
        .filter(|data| *data <= payload.end)
    else {
        return;
    };
    // Compressed chunks are checked by their plain bytes, which this walk
    // does not have.
    if log[at + 5] == 0 {
        for index in 0..count {
            let from = data + index * CHUNK;
            let to = (from + CHUNK).min(payload.end);
            if from >= to {
                break;
            }
            let value = crc32(&[&log[from..to]]);
            sum(log, at + 24 + index * 16 + 8, value, from..to);
        }
    }
    let value = crc32(&[&log[at..at + 20]]);
    sum(log, at + 20, value, at..at + 24);
}

/// The chain a single-barrier marker at `marker` stores: every record after
/// the commit point of the marker it names, folded in order.
fn single_barrier_chain(
    log: &[u8],
    shape: &Shape,
    marker: usize,
    payload: &Range<usize>,
) -> Option<u64> {
    let mut at = match u64_at(log, payload.start + 4)? {
        u64::MAX => shape.start,
        anchor => {
            let anchor = usize::try_from(anchor).ok().filter(|at| *at < marker)?;
            let mut end = shape.frame(log, anchor)?.1;
            while end < marker && SUFFIX_IDS.contains(&u32_at(log, end)?) {
                end = shape.frame(log, end)?.1;
            }
            end
        }
    };
    let mut chain = 0u64;
    while at < marker {
        let mut x = chain
            ^ (at as u64).rotate_left(17)
            ^ u64_at(log, at + 8)?.rotate_left(41)
            ^ u64::from(u32_at(log, at + RECORD_CHECKSUM)?);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        chain = x ^ (x >> 31);
        at = shape.frame(log, at)?.1;
    }
    Some(chain)
}

/// Makes every checksum match the bytes it covers.
pub fn reseal(bytes: &mut [u8], shape: &Shape) {
    walk(bytes, shape, &mut |sum, stored| sum.value != stored);
}

/// Whether a checksum of the damaged `bytes` holds over bytes that are not
/// the undamaged file's: whether the damage sealed itself.
pub fn forged(bytes: &[u8], pristine: &[u8], shape: &Shape) -> bool {
    let logical = (shape.logical(bytes), shape.logical(pristine));
    // Records copied whole from the undamaged file are still its records.
    let known: std::collections::HashSet<&[u8]> = shape
        .records
        .iter()
        .filter_map(|&at| {
            let end = shape.frame(&logical.1, at)?.0.end + shape.footer.unwrap_or(0);
            Some(&logical.1[at..end])
        })
        .collect();
    let mut forged = false;
    walk(&mut bytes.to_vec(), shape, &mut |sum, stored| {
        if sum.value == stored {
            let (now, then) = if sum.logical {
                (&logical.0[..], &logical.1[..])
            } else {
                (bytes, pristine)
            };
            let covered = &now[sum.covered.clone()];
            forged |= then.get(sum.covered.clone()) != Some(covered)
                && !(sum.logical && known.contains(covered))
                // The value of a part that lies inside a known record.
                && !(sum.logical && known.iter().any(|record| {
                    record.len() > covered.len()
                        && record.windows(covered.len()).any(|part| part == covered)
                }));
        }
        false
    });
    forged
}

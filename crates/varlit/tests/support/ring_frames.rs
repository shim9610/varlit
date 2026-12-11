//! Reads the write-ahead ring of a file byte by byte, as `docs/spec.md`
//! lays it out, for the tests that check what a build writes into it and
//! build the files a crash leaves. Only rings of one segment.

#![allow(dead_code)]

/// The header version of a ring whose frames are chained within each
/// generation: what this build gives every ring it creates.
pub const VERSION_CHAINED: u16 = 3;
/// The header version of the rings 0.13 creates: each frame is checked
/// alone. This build keeps it in a ring that has it.
pub const VERSION_SEPARATE: u16 = 2;

pub const FRAME_COMMIT: u32 = 1;
pub const FRAME_WRAP: u32 = 2;
pub const FRAME_INDEX: u32 = 4;
pub const FRAME_CHECKS: u32 = 8;

const HEADER_SLOT: usize = 128;
const FRAMES_AT: usize = 4096;
const FRAME_HEADER: usize = 32;

/// One header slot that checks out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: u16,
    pub seq: u64,
    pub checkpointed: u64,
    pub tail: u64,
    pub head: u64,
    pub published: u64,
}

/// A frame in the ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Where the frame starts in the file.
    pub at: usize,
    pub len: usize,
    pub flags: u32,
    pub generation: u64,
}

impl Frame {
    pub fn bytes<'a>(&self, file: &'a [u8]) -> &'a [u8] {
        &file[self.at..self.at + self.len]
    }
    /// The CRC32 the frame stores in its last four bytes.
    pub fn stored_crc(&self, file: &[u8]) -> u32 {
        let bytes = self.bytes(file);
        u32::from_le_bytes(bytes[self.len - 4..].try_into().unwrap())
    }
    /// The CRC32 of the frame's bytes alone: what a ring of version 2
    /// stores for every frame.
    pub fn crc_alone(&self, file: &[u8]) -> u32 {
        crc32(&[&self.bytes(file)[..self.len - 4]])
    }
    /// The CRC32 of `link` (four little-endian bytes) followed by the
    /// frame's bytes: what a ring of version 3 stores for a frame bound to
    /// the frame whose stored CRC32 is `link`.
    pub fn crc_after(&self, file: &[u8], link: u32) -> u32 {
        crc32(&[&link.to_le_bytes(), &self.bytes(file)[..self.len - 4]])
    }
}

/// The ring of a file: where its record's payload starts and how many
/// bytes of frames it has.
#[derive(Clone, Copy, Debug)]
pub struct Ring {
    pub base: usize,
    pub area: usize,
}

/// The CRC32 (IEEE 802.3, as the format uses everywhere) of `parts` one
/// after another.
pub fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|part| part.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn slot(bytes: &[u8]) -> Option<Header> {
    let field =
        |index: usize| u64::from_le_bytes(bytes[8 + index * 8..16 + index * 8].try_into().unwrap());
    let crc = u32::from_le_bytes(bytes[72..76].try_into().unwrap());
    (&bytes[..4] == b"VRNG" && crc32(&[&bytes[..72]]) == crc).then(|| Header {
        version: u16::from_le_bytes([bytes[4], bytes[5]]),
        seq: field(0),
        checkpointed: field(1),
        tail: field(4),
        head: field(6),
        published: field(7),
    })
}

impl Ring {
    /// Finds the one ring of `file`, declared with `ring_bytes` bytes.
    pub fn find(file: &[u8], ring_bytes: usize) -> Self {
        let mut found = (0..file.len().saturating_sub(HEADER_SLOT))
            .filter_map(|at| slot(&file[at..at + HEADER_SLOT]).map(|header| (at, header)));
        let (at, header) = found.next().expect("a ring header slot");
        // A header of sequence `seq` is in slot `seq % 2`.
        let base = at - (header.seq % 2) as usize * HEADER_SLOT;
        assert!(
            found.all(|(at, _)| at == base + HEADER_SLOT),
            "one ring of two header slots"
        );
        Self {
            base,
            area: ring_bytes - FRAMES_AT,
        }
    }

    /// The header slots that check out, slot 0 first.
    pub fn slots(&self, file: &[u8]) -> Vec<Header> {
        [self.base, self.base + HEADER_SLOT]
            .iter()
            .filter_map(|&at| slot(&file[at..at + HEADER_SLOT]))
            .collect()
    }

    /// The header in force: the slot that checks out with the higher
    /// sequence.
    pub fn header(&self, file: &[u8]) -> Header {
        self.slots(file)
            .into_iter()
            .max_by_key(|header| header.seq)
            .expect("a header slot that checks out")
    }

    /// The bytes of both header slots.
    pub fn slot_bytes<'a>(&self, file: &'a [u8]) -> &'a [u8] {
        &file[self.base..self.base + 2 * HEADER_SLOT]
    }

    /// Whether a build that knows header versions 1 and 2 (0.13.1)
    /// believes any header slot: it refuses the ring when it believes none.
    pub fn believed_by_0_13(&self, file: &[u8]) -> bool {
        self.slots(file)
            .iter()
            .any(|header| (1..=2).contains(&header.version))
    }

    /// The frames of `generation` that start at ring offset `from`, in ring
    /// order, wrap markers included, up to its commit frame or the first
    /// place that holds no frame of it.
    pub fn frames(&self, file: &[u8], from: u64, generation: u64) -> Vec<Frame> {
        let mut frames = Vec::new();
        let mut at = from as usize;
        while frames.len() < 64 {
            if self.area - at < 40 {
                at = 0;
                continue;
            }
            let start = self.base + FRAMES_AT + at;
            let header = &file[start..start + FRAME_HEADER];
            let flags = u32::from_le_bytes(header[4..8].try_into().unwrap());
            let found = u64::from_le_bytes(header[8..16].try_into().unwrap());
            let len = u32::from_le_bytes(header[16..20].try_into().unwrap()) as usize;
            if &header[..4] != b"VWFR" || found != generation || at + len > self.area {
                break;
            }
            frames.push(Frame {
                at: start,
                len,
                flags,
                generation,
            });
            if flags & FRAME_COMMIT != 0 {
                break;
            }
            at = if flags & FRAME_WRAP != 0 {
                0
            } else {
                (at + len) % self.area
            };
        }
        frames
    }
}

//! Reads the write-ahead ring of a file byte by byte, as `docs/spec.md`
//! lays it out, for the tests that check what a build writes into it and
//! build the files a crash leaves. Only rings of one segment.

#![allow(dead_code)]

/// The header version of a ring whose frames are chained within each
/// generation and checked over the XXH3-64 digest of what follows each
/// header: what this build gives every ring it creates.
pub const VERSION_DIGESTED: u16 = 4;
/// The header version of a ring whose frames are chained within each
/// generation, each checked by a CRC32 of its bytes: what builds of the
/// 0.14 line wrote before issue #121 was fixed.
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
    /// What a ring of version 4 stores for the frame: the CRC32 of `link`
    /// (four little-endian bytes, none for the first frame of a
    /// generation), the frame's 32-byte header and the XXH3-64 digest (seed
    /// 0, eight little-endian bytes) of its bytes after the header up to
    /// the check.
    pub fn check_v4(&self, file: &[u8], link: Option<u32>) -> u32 {
        let bytes = self.bytes(file);
        let digest = xxh3_64(&bytes[FRAME_HEADER..self.len - 4]).to_le_bytes();
        let link = link.map(u32::to_le_bytes);
        let link: &[u8] = link.as_ref().map_or(&[], |link| &link[..]);
        crc32(&[link, &bytes[..FRAME_HEADER], &digest])
    }
}

/// XXH3-64 with seed 0 and the default secret, written out from the
/// published algorithm (xxHash 0.8), one call over all the bytes.
pub fn xxh3_64(input: &[u8]) -> u64 {
    const SECRET: [u8; 192] = [
        0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad,
        0x1c, 0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3,
        0x67, 0x1f, 0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc,
        0xff, 0x72, 0x21, 0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6,
        0x81, 0x3a, 0x26, 0x4c, 0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65,
        0x8b, 0x1b, 0x53, 0x2e, 0xa3, 0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19,
        0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8, 0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9,
        0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f, 0x1d, 0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31,
        0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64, 0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb,
        0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb, 0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0,
        0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e, 0x2b, 0x16, 0xbe, 0x58, 0x7d,
        0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce, 0x45, 0xcb, 0x3a, 0x8f,
        0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
    ];
    const P32_1: u64 = 0x9E37_79B1;
    const P32_2: u64 = 0x85EB_CA77;
    const P32_3: u64 = 0xC2B2_AE3D;
    const P64_1: u64 = 0x9E37_79B1_85EB_CA87;
    const P64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P64_3: u64 = 0x1656_67B1_9E37_79F9;
    const P64_4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P64_5: u64 = 0x27D4_EB2F_1656_67C5;
    let r64 = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let r32 =
        |b: &[u8], at: usize| u64::from(u32::from_le_bytes(b[at..at + 4].try_into().unwrap()));
    let fold = |a: u64, b: u64| {
        let p = u128::from(a) * u128::from(b);
        (p as u64) ^ ((p >> 64) as u64)
    };
    let avalanche = |mut h: u64| {
        h ^= h >> 37;
        h = h.wrapping_mul(0x1656_6791_9E37_79F9);
        h ^ (h >> 32)
    };
    let xxh64_avalanche = |mut h: u64| {
        h ^= h >> 33;
        h = h.wrapping_mul(P64_2);
        h ^= h >> 29;
        h = h.wrapping_mul(P64_3);
        h ^ (h >> 32)
    };
    let mix16 = |at: usize, s: usize| {
        fold(
            r64(input, at) ^ r64(&SECRET, s),
            r64(input, at + 8) ^ r64(&SECRET, s + 8),
        )
    };
    let len = input.len();
    let n = len as u64;
    if len == 0 {
        return xxh64_avalanche(r64(&SECRET, 56) ^ r64(&SECRET, 64));
    }
    if len <= 3 {
        let c = (u64::from(input[0]) << 16)
            | (u64::from(input[len >> 1]) << 24)
            | u64::from(input[len - 1])
            | (n << 8);
        return xxh64_avalanche(c ^ (r32(&SECRET, 0) ^ r32(&SECRET, 4)));
    }
    if len <= 8 {
        let mut h = r32(input, len - 4).wrapping_add(r32(input, 0) << 32)
            ^ (r64(&SECRET, 8) ^ r64(&SECRET, 16));
        h ^= h.rotate_left(49) ^ h.rotate_left(24);
        h = h.wrapping_mul(0x9FB2_1C65_1E98_DF25);
        h ^= (h >> 35).wrapping_add(n);
        h = h.wrapping_mul(0x9FB2_1C65_1E98_DF25);
        return h ^ (h >> 28);
    }
    if len <= 16 {
        let lo = r64(input, 0) ^ (r64(&SECRET, 24) ^ r64(&SECRET, 32));
        let hi = r64(input, len - 8) ^ (r64(&SECRET, 40) ^ r64(&SECRET, 48));
        return avalanche(
            n.wrapping_add(lo.swap_bytes())
                .wrapping_add(hi)
                .wrapping_add(fold(lo, hi)),
        );
    }
    if len <= 128 {
        let mut acc = n.wrapping_mul(P64_1);
        for i in 0..=(len - 1) / 32 {
            acc = acc
                .wrapping_add(mix16(16 * i, 32 * i))
                .wrapping_add(mix16(len - 16 * (i + 1), 32 * i + 16));
        }
        return avalanche(acc);
    }
    if len <= 240 {
        let mut acc = n.wrapping_mul(P64_1);
        for i in 0..8 {
            acc = acc.wrapping_add(mix16(16 * i, 16 * i));
        }
        let mut end = mix16(len - 16, 136 - 17);
        for i in 8..len / 16 {
            end = end.wrapping_add(mix16(16 * i, 16 * (i - 8) + 3));
        }
        return avalanche(avalanche(acc).wrapping_add(end));
    }
    let mut acc = [P32_3, P64_1, P64_2, P64_3, P64_4, P32_2, P64_5, P32_1];
    let stripe = |acc: &mut [u64; 8], at: usize, s: usize| {
        for lane in 0..8 {
            let data = r64(input, at + 8 * lane);
            let key = data ^ r64(&SECRET, s + 8 * lane);
            acc[lane ^ 1] = acc[lane ^ 1].wrapping_add(data);
            acc[lane] = acc[lane].wrapping_add((key & 0xFFFF_FFFF).wrapping_mul(key >> 32));
        }
    };
    // Blocks of 16 stripes of 64 bytes, each followed by a scramble.
    let block = 64 * 16;
    let blocks = (len - 1) / block;
    for b in 0..blocks {
        for s in 0..16 {
            stripe(&mut acc, b * block + 64 * s, 8 * s);
        }
        for (lane, value) in acc.iter_mut().enumerate() {
            *value = (*value ^ (*value >> 47) ^ r64(&SECRET, 128 + 8 * lane)).wrapping_mul(P32_1);
        }
    }
    for s in 0..((len - 1) - blocks * block) / 64 {
        stripe(&mut acc, blocks * block + 64 * s, 8 * s);
    }
    stripe(&mut acc, len - 64, 128 - 7);
    let mut h = n.wrapping_mul(P64_1);
    for i in 0..4 {
        h = h.wrapping_add(fold(
            acc[2 * i] ^ r64(&SECRET, 11 + 16 * i),
            acc[2 * i + 1] ^ r64(&SECRET, 19 + 16 * i),
        ));
    }
    avalanche(h)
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
        self.believed_up_to(file, 2)
    }

    /// Whether a build that knows header versions 1 to `known` believes
    /// any header slot.
    pub fn believed_up_to(&self, file: &[u8], known: u16) -> bool {
        self.slots(file)
            .iter()
            .any(|header| (1..=known).contains(&header.version))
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

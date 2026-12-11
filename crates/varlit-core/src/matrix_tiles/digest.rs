//! The digest a ring frame of header version 4 checks its body by: XXH3-64
//! (seed 0, the default secret), streamed through a fixed 256-byte buffer.
//!
//! Why not CRC32: a CRC32 is affine over GF(2), so bytes that end in their
//! own CRC32 (keyed pages, checksummed matrix cells, many user formats)
//! leave a CRC32 computed over them the same whatever they hold. A frame
//! check built on such a function cannot tell the body a writer wrote from
//! a stale piece of another frame of the same layout. XXH3 mixes its input
//! with 32-by-32-bit multiplications and additions modulo 2^64, so no
//! GF(2)-linear structure in the data (a trailing CRC32, a trailing CRC32C,
//! any other) cancels out of it. It is not a cryptographic hash: it guards
//! against crashes and stale bytes, not against an adversary who chooses
//! the file's contents.
//!
//! The algorithm is the published XXH3 64-bit hash (xxHash 0.8), so the
//! digest can be checked with any implementation of it (`docs/spec.md`,
//! "Frame check"). Its long-input loop is written so that the compiler
//! vectorises it with the instructions every x86-64 processor has.

const PRIME32_1: u64 = 0x9E37_79B1;
const PRIME32_2: u64 = 0x85EB_CA77;
const PRIME32_3: u64 = 0xC2B2_AE3D;
const PRIME64_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME64_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME64_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME64_5: u64 = 0x27D4_EB2F_1656_67C5;
const PRIME_MX1: u64 = 0x1656_6791_9E37_79F9;
const PRIME_MX2: u64 = 0x9FB2_1C65_1E98_DF25;

/// The default secret of XXH3.
const SECRET: [u8; 192] = [
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad, 0x1c,
    0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67, 0x1f,
    0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc, 0xff, 0x72, 0x21,
    0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26, 0x4c,
    0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e, 0xa3,
    0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8,
    0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f, 0x1d,
    0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64,
    0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb,
    0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e,
    0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce,
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
];

/// Bytes one accumulation round takes.
const STRIPE: usize = 64;
/// Secret bytes each stripe of a block moves on by.
const RATE: usize = 8;
/// Where the secret the scramble and the last stripe use starts.
const SECRET_LIMIT: usize = SECRET.len() - STRIPE;
/// Stripes between two scrambles.
const STRIPES_PER_BLOCK: usize = SECRET_LIMIT / RATE;
/// The streaming buffer: four stripes.
const BUFFER: usize = 256;
/// The longest input hashed without the accumulators.
const MIDSIZE_MAX: u64 = 240;

const fn word_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        bytes[at],
        bytes[at + 1],
        bytes[at + 2],
        bytes[at + 3],
        bytes[at + 4],
        bytes[at + 5],
        bytes[at + 6],
        bytes[at + 7],
    ])
}

const fn half_at(bytes: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as u64
}

/// The secret words each stripe of a block is keyed with: stripe `s` takes
/// the eight words at byte `8 * s` of the secret.
const STRIPE_KEYS: [[u64; 8]; STRIPES_PER_BLOCK] = {
    let mut keys = [[0u64; 8]; STRIPES_PER_BLOCK];
    let mut stripe = 0;
    while stripe < STRIPES_PER_BLOCK {
        keys[stripe] = lane_keys(stripe * RATE);
        stripe += 1;
    }
    keys
};

/// The keys of the scramble, and of the last stripe of a long input.
const SCRAMBLE_KEYS: [u64; 8] = lane_keys(SECRET_LIMIT);
const LAST_KEYS: [u64; 8] = lane_keys(SECRET_LIMIT - 7);

const fn lane_keys(at: usize) -> [u64; 8] {
    let mut keys = [0u64; 8];
    let mut lane = 0;
    while lane < 8 {
        keys[lane] = word_at(&SECRET, at + lane * 8);
        lane += 1;
    }
    keys
}

const fn mul128_fold64(a: u64, b: u64) -> u64 {
    let product = (a as u128) * (b as u128);
    #[allow(clippy::cast_possible_truncation, reason = "the halves of a u128")]
    let folded = (product as u64) ^ ((product >> 64) as u64);
    folded
}

const fn xxh64_avalanche(mut hash: u64) -> u64 {
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(PRIME64_2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(PRIME64_3);
    hash ^ (hash >> 32)
}

const fn avalanche(mut hash: u64) -> u64 {
    hash ^= hash >> 37;
    hash = hash.wrapping_mul(PRIME_MX1);
    hash ^ (hash >> 32)
}

const fn rrmxmx(mut hash: u64, len: u64) -> u64 {
    hash ^= hash.rotate_left(49) ^ hash.rotate_left(24);
    hash = hash.wrapping_mul(PRIME_MX2);
    hash ^= (hash >> 35).wrapping_add(len);
    hash = hash.wrapping_mul(PRIME_MX2);
    hash ^ (hash >> 28)
}

const fn mix16(input: &[u8], at: usize, secret: usize) -> u64 {
    mul128_fold64(
        word_at(input, at) ^ word_at(&SECRET, secret),
        word_at(input, at + 8) ^ word_at(&SECRET, secret + 8),
    )
}

/// XXH3-64 of at most [`MIDSIZE_MAX`] bytes, seed 0.
fn short(input: &[u8]) -> u64 {
    let len = input.len();
    let len64 = len as u64;
    match len {
        0 => xxh64_avalanche(word_at(&SECRET, 56) ^ word_at(&SECRET, 64)),
        1..=3 => {
            let combined = (u64::from(input[0]) << 16)
                | (u64::from(input[len >> 1]) << 24)
                | u64::from(input[len - 1])
                | (len64 << 8);
            xxh64_avalanche(combined ^ (half_at(&SECRET, 0) ^ half_at(&SECRET, 4)))
        }
        4..=8 => {
            let joined = half_at(input, len - 4).wrapping_add(half_at(input, 0) << 32);
            rrmxmx(joined ^ (word_at(&SECRET, 8) ^ word_at(&SECRET, 16)), len64)
        }
        9..=16 => {
            let lo = word_at(input, 0) ^ (word_at(&SECRET, 24) ^ word_at(&SECRET, 32));
            let hi = word_at(input, len - 8) ^ (word_at(&SECRET, 40) ^ word_at(&SECRET, 48));
            avalanche(
                len64
                    .wrapping_add(lo.swap_bytes())
                    .wrapping_add(hi)
                    .wrapping_add(mul128_fold64(lo, hi)),
            )
        }
        17..=128 => {
            let mut acc = len64.wrapping_mul(PRIME64_1);
            for round in 0..=(len - 1) / 32 {
                acc = acc
                    .wrapping_add(mix16(input, 16 * round, 32 * round))
                    .wrapping_add(mix16(input, len - 16 * (round + 1), 32 * round + 16));
            }
            avalanche(acc)
        }
        _ => {
            let mut acc = len64.wrapping_mul(PRIME64_1);
            for round in 0..8 {
                acc = acc.wrapping_add(mix16(input, 16 * round, 16 * round));
            }
            // The minimum secret of 136 bytes, less 17.
            let mut end = mix16(input, len - 16, 136 - 17);
            acc = avalanche(acc);
            for round in 8..len / 16 {
                end = end.wrapping_add(mix16(input, 16 * round, 16 * (round - 8) + 3));
            }
            avalanche(acc.wrapping_add(end))
        }
    }
}

/// One accumulation round over a stripe of 64 bytes, keyed by `keys`.
#[inline(always)]
fn round(acc: &mut [u64; 8], stripe: &[u8], keys: &[u64; 8]) {
    let mut data = [0u64; 8];
    for (word, bytes) in data.iter_mut().zip(stripe.as_chunks::<8>().0) {
        *word = u64::from_le_bytes(*bytes);
    }
    for lane in 0..8 {
        let keyed = data[lane] ^ keys[lane];
        acc[lane] = acc[lane]
            .wrapping_add((keyed & 0xFFFF_FFFF).wrapping_mul(keyed >> 32))
            .wrapping_add(data[lane ^ 1]);
    }
}

fn scramble(acc: &mut [u64; 8]) {
    for (lane, value) in acc.iter_mut().enumerate() {
        *value = (*value ^ (*value >> 47) ^ SCRAMBLE_KEYS[lane]).wrapping_mul(PRIME32_1);
    }
}

/// Accumulates the whole stripes of `input`, the first being stripe
/// `*so_far` of its block, scrambling after the last stripe of each block.
fn accumulate_stripes(acc: &mut [u64; 8], so_far: &mut usize, mut input: &[u8]) {
    // The rest of the block the last call left open.
    if *so_far > 0 {
        let open = (STRIPES_PER_BLOCK - *so_far).min(input.len() / STRIPE);
        let (head, rest) = input.split_at(open * STRIPE);
        for (stripe, keys) in head
            .as_chunks::<STRIPE>()
            .0
            .iter()
            .zip(&STRIPE_KEYS[*so_far..])
        {
            round(acc, stripe, keys);
        }
        *so_far += open;
        if *so_far < STRIPES_PER_BLOCK {
            return;
        }
        scramble(acc);
        *so_far = 0;
        input = rest;
    }
    // Whole blocks: a fixed schedule of keys the compiler unrolls.
    let (blocks, rest) = input.as_chunks::<{ STRIPE * STRIPES_PER_BLOCK }>();
    for block in blocks {
        for (stripe, keys) in block.as_chunks::<STRIPE>().0.iter().zip(&STRIPE_KEYS) {
            round(acc, stripe, keys);
        }
        scramble(acc);
    }
    for (stripe, keys) in rest.as_chunks::<STRIPE>().0.iter().zip(&STRIPE_KEYS) {
        round(acc, stripe, keys);
    }
    *so_far = rest.len() / STRIPE;
}

const INIT_ACC: [u64; 8] = [
    PRIME32_3, PRIME64_1, PRIME64_2, PRIME64_3, PRIME64_4, PRIME32_2, PRIME64_5, PRIME32_1,
];

/// XXH3-64 (seed 0) of a stream of bytes, fed in pieces of any length.
/// Holds at most [`BUFFER`] bytes; allocates nothing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Digest64 {
    acc: [u64; 8],
    /// Stripes accumulated since the last scramble.
    so_far: usize,
    /// Bytes fed so far.
    total: u64,
    /// Bytes fed and not yet accumulated: `buf[..held]`. Once the input is
    /// longer than the buffer, the last 64 bytes of the buffer also hold
    /// the last stripe accumulated, which the final round may need.
    buf: [u8; BUFFER],
    held: usize,
}

impl Default for Digest64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Digest64 {
    /// A digest of no bytes yet.
    pub(crate) const fn new() -> Self {
        Self {
            acc: INIT_ACC,
            so_far: 0,
            total: 0,
            buf: [0; BUFFER],
            held: 0,
        }
    }

    /// Feeds `bytes`.
    pub(crate) fn update(&mut self, mut bytes: &[u8]) {
        self.total = self.total.wrapping_add(bytes.len() as u64);
        if bytes.len() <= BUFFER - self.held {
            self.buf[self.held..self.held + bytes.len()].copy_from_slice(bytes);
            self.held += bytes.len();
            return;
        }
        if self.held > 0 {
            let take = BUFFER - self.held;
            self.buf[self.held..].copy_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            let buf = self.buf;
            accumulate_stripes(&mut self.acc, &mut self.so_far, &buf);
            self.held = 0;
        }
        if bytes.len() > BUFFER {
            // Every whole stripe before the last byte: at least one byte
            // stays for the final round.
            let whole = (bytes.len() - 1) / STRIPE * STRIPE;
            accumulate_stripes(&mut self.acc, &mut self.so_far, &bytes[..whole]);
            self.buf[BUFFER - STRIPE..].copy_from_slice(&bytes[whole - STRIPE..whole]);
            bytes = &bytes[whole..];
        }
        self.buf[..bytes.len()].copy_from_slice(bytes);
        self.held = bytes.len();
    }

    /// The digest of everything fed.
    pub(crate) fn finish(&self) -> u64 {
        if self.total <= MIDSIZE_MAX {
            #[allow(clippy::cast_possible_truncation, reason = "at most 240")]
            let len = self.total as usize;
            return short(&self.buf[..len]);
        }
        let mut acc = self.acc;
        let mut last = [0u8; STRIPE];
        if self.held >= STRIPE {
            let whole = (self.held - 1) / STRIPE * STRIPE;
            let mut so_far = self.so_far;
            accumulate_stripes(&mut acc, &mut so_far, &self.buf[..whole]);
            last.copy_from_slice(&self.buf[self.held - STRIPE..self.held]);
        } else {
            let catchup = STRIPE - self.held;
            last[..catchup].copy_from_slice(&self.buf[BUFFER - catchup..]);
            last[catchup..].copy_from_slice(&self.buf[..self.held]);
        }
        round(&mut acc, &last, &LAST_KEYS);
        let mut hash = self.total.wrapping_mul(PRIME64_1);
        for pair in 0..4 {
            hash = hash.wrapping_add(mul128_fold64(
                acc[2 * pair] ^ word_at(&SECRET, 11 + 16 * pair),
                acc[2 * pair + 1] ^ word_at(&SECRET, 11 + 16 * pair + 8),
            ));
        }
        avalanche(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::Digest64;

    fn digest(bytes: &[u8]) -> u64 {
        let mut digest = Digest64::new();
        digest.update(bytes);
        digest.finish()
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + i / 3) % 256) as u8).collect()
    }

    /// The published XXH3-64 (seed 0), as the reference implementation gives
    /// it, for inputs of every length class: empty, 1 to 3, 4 to 8, 9 to 16,
    /// 17 to 128, 129 to 240, and longer, across stripe, buffer and block
    /// boundaries.
    const EXPECTED: [(usize, u64); 40] = [
        (0, 0x2d06_8005_38d3_94c2),
        (1, 0xc44b_dff4_074e_ecdb),
        (2, 0x9093_381c_8763_d62e),
        (3, 0xc348_9259_e968_ad9e),
        (4, 0x2789_fdae_ec4f_4822),
        (5, 0x4d45_9b08_5b9b_aa0e),
        (8, 0xc415_e61f_8160_03ba),
        (9, 0x0320_eca5_cf85_543e),
        (15, 0xc864_7a63_ffe7_be8d),
        (16, 0xf6e9_6501_281c_d404),
        (17, 0x2664_34fa_e01a_301b),
        (31, 0x2a01_308a_2d6d_2797),
        (32, 0xd56e_a38a_17f9_2fc7),
        (33, 0x8c45_40c8_9868_03ce),
        (63, 0x33f2_7be1_b8e6_6377),
        (64, 0xdd2e_d60e_ea69_05ee),
        (65, 0xaf4e_65ca_d409_fba7),
        (96, 0xa0b8_f0be_4ed1_7bbf),
        (97, 0x9a65_7b0f_75ec_be70),
        (127, 0xb12d_8fc1_5590_6782),
        (128, 0xb1c4_33b9_09dd_f6eb),
        (129, 0x169b_3d55_d1da_aecc),
        (200, 0xe0ae_46b3_42dd_dabc),
        (239, 0x9f1f_6a86_1aa9_f11d),
        (240, 0xabda_dace_7ba8_b767),
        (241, 0x6c7e_7a4e_2ec8_7edf),
        (255, 0x8143_7406_71ee_daed),
        (256, 0xfe26_a24e_4696_b119),
        (257, 0x4f78_241e_17f2_1369),
        (319, 0x2577_5bc4_4a56_8936),
        (320, 0x626e_0757_268e_ef75),
        (1023, 0x2116_4985_7402_d3db),
        (1024, 0x9610_5219_1578_c2b5),
        (1025, 0x86b1_0c7d_1f78_d725),
        (1087, 0xf6a5_cb9a_fc4d_7a6f),
        (2048, 0x347b_f296_6a6b_11eb),
        (4096, 0xd44f_d845_a4d0_7e94),
        (65536, 0xaf68_3ef2_34c9_14ae),
        (65548, 0x7818_1914_5a52_e6a9),
        (100_003, 0x2c7a_8077_d8ef_a792),
    ];

    #[test]
    fn it_is_xxh3_64() {
        for (len, expected) in EXPECTED {
            assert_eq!(digest(&data(len)), expected, "{len} bytes");
        }
        assert_eq!(
            digest(b"Nobody inspects the spammish repetition"),
            0x6cb0_0603_b5cc_47e9
        );
    }

    /// Fed in pieces of any length, the digest is that of the bytes whole.
    #[test]
    fn pieces_give_the_digest_of_the_whole() {
        for (len, expected) in EXPECTED {
            let bytes = data(len);
            for piece in [1usize, 3, 7, 12, 31, 63, 64, 65, 255, 256, 257, 1000, 4096] {
                let mut digest = Digest64::new();
                for chunk in bytes.chunks(piece) {
                    digest.update(chunk);
                }
                assert_eq!(
                    digest.finish(),
                    expected,
                    "{len} bytes in pieces of {piece}"
                );
            }
            // Pieces of varying lengths, as entry headers and ranges are fed.
            let mut digest = Digest64::new();
            let mut at = 0;
            let mut step = 1;
            while at < bytes.len() {
                let end = (at + step).min(bytes.len());
                digest.update(&bytes[at..end]);
                digest.update(&[]);
                at = end;
                step = step * 5 % 4099 + 1;
            }
            assert_eq!(digest.finish(), expected, "{len} bytes in varying pieces");
        }
    }

    /// Bytes that end in their own CRC32 leave a CRC32 over them the same
    /// whatever they hold; the digest still tells them apart.
    #[test]
    fn a_trailing_crc32_does_not_cancel_out() {
        for len in [16usize, 200, 3000, 65524] {
            let checked = |value: u8| {
                let mut bytes = vec![value; len];
                let crc = crc32fast::hash(&bytes[..len - 4]);
                bytes[len - 4..].copy_from_slice(&crc.to_le_bytes());
                bytes
            };
            let (a, b) = (checked(0xA1), checked(0xB2));
            let crc_of = |prefix: &[u8], bytes: &[u8]| {
                let mut crc = crc32fast::Hasher::new();
                crc.update(prefix);
                crc.update(bytes);
                crc.finalize()
            };
            assert_eq!(crc_of(b"header", &a), crc_of(b"header", &b), "{len}");
            assert_ne!(digest(&a), digest(&b), "{len}");
        }
    }
}

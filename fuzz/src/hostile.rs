//! Damage that gets past page checksums: pages found by their magic, links
//! pointed at other pages, and checksums put right afterwards. A reader of
//! such a file owes no data, only an end: an error, never a panic or a walk
//! that does not stop.

use std::io::BufRead;

const PAGE: usize = 4096;

/// What a byte does to the remainder.
const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
};

/// CRC-32 (IEEE) of `parts` one after another.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for part in parts {
        for &byte in *part {
            crc = (crc >> 8) ^ CRC[usize::from(crc as u8 ^ byte)];
        }
    }
    !crc
}

/// Where the next `V`, which every magic starts with, is at or after `from`.
/// The standard library searches for it: a loop here is instrumented, and
/// one over every byte of a file took most of a run.
fn next_magic(bytes: &[u8], from: usize) -> Option<usize> {
    let mut rest = bytes.get(from..)?;
    let read = rest.skip_until(b'V').expect("a slice reads");
    let at = from + read.checked_sub(1)?;
    (bytes[at] == b'V').then_some(at)
}

/// What kind of checksummed page starts at `at`, as where its checksum is
/// and where the checksummed bytes start, and whether the checksum covers
/// the page's file offset first.
fn page_kind(bytes: &[u8], at: usize, identity: bool) -> Option<(usize, usize, bool)> {
    let page = bytes.get(at..at + PAGE)?;
    match &page[16..20] {
        // Keyed tree pages and overflow pages: a 16-byte link, then the
        // magic. Without page identities the checksum covers the bytes past
        // the link; with them (keyed metadata version 9 or 10) it covers the
        // page's offset first, and a tree page's link too.
        b"VKLF" | b"VKIN" if identity => return Some((28, 0, true)),
        b"VKOV" if identity => return Some((32, 16, true)),
        b"VKLF" | b"VKIN" => return Some((28, 16, false)),
        b"VKOV" => return Some((32, 16, false)),
        _ => {}
    }
    // An index page of a matrix publication larger than the ring.
    (&page[..4] == b"VIDX").then_some((16, 0, false))
}

/// Whether the keyed storage in `bytes` has page identities: its metadata
/// record (`VKMT`) carries version 9 or 10.
fn keyed_identity(bytes: &[u8]) -> bool {
    let mut from = 0;
    while let Some(at) = next_magic(bytes, from) {
        if let Some(window) = bytes.get(at..at + 6)
            && &window[..4] == b"VKMT"
        {
            return matches!(u16::from_le_bytes([window[4], window[5]]), 9 | 10);
        }
        from = at + 1;
    }
    false
}

/// Where every checksummed page in `bytes` starts.
pub fn pages(bytes: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let (mut from, mut magic) = (0, 0);
    while let Some(at) = next_magic(bytes, magic) {
        magic = at + 1;
        // The magic starts an index page and is 16 bytes into a tree page.
        // The earlier start first, as pages are found front to back.
        let page = [at.checked_sub(16), Some(at)]
            .into_iter()
            .flatten()
            .find(|&page| page >= from && page_kind(bytes, page, false).is_some());
        if let Some(page) = page {
            found.push(page);
            from = page + PAGE;
            magic = magic.max(from);
        }
    }
    found
}

/// Makes the checksum of each page in `pages` match its bytes, as the
/// library seals a page at the offset where it lies.
pub fn reseal(bytes: &mut [u8], pages: &[usize]) {
    let identity = keyed_identity(bytes);
    for &at in pages {
        let Some((crc_at, from, offset)) = page_kind(bytes, at, identity) else {
            continue;
        };
        let page = &bytes[at..at + PAGE];
        let position = (at as u64).to_le_bytes();
        let position: &[u8] = if offset { &position } else { &[] };
        let crc = crc32(&[position, &page[from..crc_at], &[0; 4], &page[crc_at + 4..]]);
        bytes[at + crc_at..at + crc_at + 4].copy_from_slice(&crc.to_le_bytes());
    }
}

/// Puts pages back as an earlier state of the file left them, each where
/// it lies: lost writes, whose checksums hold. Or, for an odd choice, a
/// page of the file written over another page's offset: a misdirected
/// write. Each two bytes of `input` choose an earlier state and a page.
pub fn put_back(bytes: &mut [u8], earlier: &[Vec<u8>], input: &[u8]) {
    let pages: Vec<usize> = pages(bytes)
        .into_iter()
        .filter(|at| at % PAGE == 0)
        .collect();
    if pages.is_empty() {
        return;
    }
    for choice in input.chunks_exact(2) {
        let at = pages[usize::from(choice[1]) % pages.len()];
        if choice[0] % 2 == 1 || earlier.is_empty() {
            let from = pages[usize::from(choice[0] / 2) % pages.len()];
            let page = bytes[from..from + PAGE].to_vec();
            bytes[at..at + PAGE].copy_from_slice(&page);
            continue;
        }
        let state = &earlier[usize::from(choice[0] / 2) % earlier.len()];
        if let Some(page) = state.get(at..at + PAGE) {
            bytes[at..at + PAGE].copy_from_slice(page);
        }
    }
}

/// Points links at pages: each four bytes of `input` choose a page, a word
/// in its first kilobyte and the page whose offset is written there (the
/// page itself included, which makes a loop).
pub fn point(bytes: &mut [u8], pages: &[usize], input: &[u8]) {
    if pages.is_empty() {
        return;
    }
    for choice in input.chunks_exact(4) {
        let page = pages[usize::from(choice[0]) % pages.len()];
        let target = pages[usize::from(choice[2]) % pages.len()] as u64;
        let word = page + usize::from(choice[1]) * 4;
        // The low bits of the last byte pick a nearby value instead: one
        // word of a page, or a length, off by a little.
        let value = match choice[3] % 4 {
            0 => target,
            1 => target.wrapping_add(8 * u64::from(choice[3] >> 2)),
            2 => u64::MAX - u64::from(choice[3] >> 2),
            _ => u64::from(choice[3] >> 2),
        };
        bytes[word..word + 8].copy_from_slice(&value.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    /// Against the plain search: every offset in turn.
    #[test]
    fn the_search_finds_every_page_in_order() {
        let mut bytes = vec![0u8; 40 * 1024];
        for (at, magic) in [
            (5, b"VIDX"),
            (4101, b"VKLF"),
            (4110, b"VIDX"),
            (9000, b"VVKI"),
            (9001, b"VKIN"),
            (14_000, b"VKMT"),
            (20_000, b"VKOV"),
            (24_081, b"VIDX"),
            (39_000, b"VIDX"),
        ] {
            bytes[at..at + 4].copy_from_slice(magic);
        }
        let mut plain = Vec::new();
        let mut at = 0;
        while at + super::PAGE <= bytes.len() {
            if super::page_kind(&bytes, at, false).is_some() {
                plain.push(at);
                at += super::PAGE;
            } else {
                at += 1;
            }
        }
        assert_eq!(super::pages(&bytes), plain);
        assert!(plain.len() >= 4, "{plain:?}");
    }

    #[test]
    fn the_checksum_is_crc32() {
        assert_eq!(super::crc32(&[b"1234", b"56789"]), 0xcbf4_3926);
    }
}

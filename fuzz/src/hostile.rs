//! Damage that gets past page checksums: pages found by their magic, links
//! pointed at other pages, and checksums put right afterwards. A reader of
//! such a file owes no data, only an end: an error, never a panic or a walk
//! that does not stop.

const PAGE: usize = 4096;

/// CRC-32 (IEEE) of `parts` one after another.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
            }
        }
    }
    !crc
}

/// What kind of checksummed page starts at `at`, as where its checksum is
/// and where the checksummed bytes start.
fn page_kind(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
    let page = bytes.get(at..at + PAGE)?;
    match &page[16..20] {
        // Keyed tree pages and overflow pages: a 16-byte link, then the
        // magic; the checksum covers the bytes past the link.
        b"VKLF" | b"VKIN" => return Some((28, 16)),
        b"VKOV" => return Some((32, 16)),
        _ => {}
    }
    // An index page of a matrix publication larger than the ring.
    (&page[..4] == b"VIDX").then_some((16, 0))
}

/// Where every checksummed page in `bytes` starts.
pub fn pages(bytes: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = 0;
    while at + PAGE <= bytes.len() {
        if page_kind(bytes, at).is_some() {
            found.push(at);
            at += PAGE;
        } else {
            at += 1;
        }
    }
    found
}

/// Makes the checksum of each page in `pages` match its bytes.
pub fn reseal(bytes: &mut [u8], pages: &[usize]) {
    for &at in pages {
        let Some((crc_at, from)) = page_kind(bytes, at) else {
            continue;
        };
        let page = &bytes[at..at + PAGE];
        let crc = crc32(&[&page[from..crc_at], &[0; 4], &page[crc_at + 4..]]);
        bytes[at + crc_at..at + crc_at + 4].copy_from_slice(&crc.to_le_bytes());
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
    #[test]
    fn the_checksum_is_crc32() {
        assert_eq!(super::crc32(&[b"1234", b"56789"]), 0xcbf4_3926);
    }
}

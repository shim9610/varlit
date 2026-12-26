//! Compressed chunks and records whose zstd frame disagrees with the length
//! the container or record header gives: a frame that declares another size,
//! a declared size no frame of those blocks can hold, and a frame that
//! declares no size and decompresses to another length. Each read route
//! refuses instead of handing out bytes of the wrong length.
#![cfg(feature = "compression-zstd")]

use std::path::Path;

use varlit::{
    ChunkedBytes, CompressionLevel, Error, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format,
};

const CHUNK: usize = 257;

/// Compressible, not constant: each chunk is one compressed block.
fn data(len: usize, shift: u8) -> Vec<u8> {
    (0..len)
        .map(|index| b"abcdefg"[index % 7].wrapping_add(shift))
        .collect()
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

/// One zstd frame holding `content`, taken from a one-chunk container.
fn frame_of(content: &[u8]) -> Vec<u8> {
    let encoded = ChunkedBytes::from_zstd_chunks(content, content.len(), CompressionLevel::Fast)
        .unwrap()
        .into_encoded();
    let stored = u32::from_le_bytes(encoded[36..40].try_into().unwrap()) as usize;
    let frame = encoded[48..].to_vec();
    assert_eq!(frame.len(), stored);
    assert_eq!(frame[..4], [0x28, 0xb5, 0x2f, 0xfd], "a zstd frame");
    frame
}

/// The length of a zstd frame header and whether it is single-segment.
fn frame_header(frame: &[u8]) -> (usize, bool) {
    let descriptor = frame[4];
    assert_eq!(descriptor & 0x03, 0, "no dictionary id");
    let single = descriptor & 0x20 != 0;
    let content_bytes = match descriptor >> 6 {
        0 => usize::from(single),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    (5 + usize::from(!single) + content_bytes, single)
}

/// The same blocks behind a header that declares no content size: a window
/// descriptor (128 KiB) in place of the size field.
fn without_content_size(frame: &[u8]) -> Vec<u8> {
    let (header_len, _) = frame_header(frame);
    let mut out = frame[..4].to_vec();
    out.push(frame[4] & 0x04);
    out.push(7 << 3);
    out.extend_from_slice(&frame[header_len..]);
    out
}

/// The same blocks behind a header that declares `size` as the content size.
fn with_content_size(frame: &[u8], size: u64) -> Vec<u8> {
    let (header_len, _) = frame_header(frame);
    let mut out = frame[..4].to_vec();
    out.push((frame[4] & 0x04) | 0x20 | 0xC0);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&frame[header_len..]);
    out
}

/// A container of `CHUNK`-byte chunks over `contents`, each stored as the
/// frame given beside it.
fn container(chunks: &[(&[u8], &[u8])]) -> Vec<u8> {
    let total: usize = chunks.iter().map(|(content, _)| content.len()).sum();
    let mut encoded = b"VCHK".to_vec();
    encoded.extend_from_slice(&1u16.to_le_bytes());
    encoded.push(1);
    encoded.push(0);
    encoded.extend_from_slice(&(CHUNK as u64).to_le_bytes());
    encoded.extend_from_slice(&(total as u64).to_le_bytes());
    encoded.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    encoded.extend_from_slice(&0u32.to_le_bytes());
    for (content, frame) in chunks {
        encoded.extend_from_slice(&(content.len() as u32).to_le_bytes());
        encoded.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        encoded.extend_from_slice(&crc32(content).to_le_bytes());
        encoded.extend_from_slice(&0u32.to_le_bytes());
    }
    for (_, frame) in chunks {
        encoded.extend_from_slice(frame);
    }
    encoded
}

/// The three ways to read a container, each returning the decoded bytes.
fn routes(encoded: &[u8]) -> [(&'static str, varlit::Result<Vec<u8>>); 3] {
    let chunked = ChunkedBytes::from_encoded(encoded.to_vec()).expect("the table is well formed");
    let len = chunked.decoded_len();
    let mut written = Vec::new();
    let into = chunked
        .decode_into(&mut written, 1 << 20)
        .map(|_| written.clone());
    let mut streamed = Vec::new();
    let mut buffer = [0u8; 64];
    let stream = chunked
        .stream_range(0..len, &mut buffer, 1 << 20, |_, bytes| {
            streamed.extend_from_slice(bytes);
            Ok(())
        })
        .map(|()| streamed.clone());
    [
        ("decode_to_vec", chunked.decode_to_vec()),
        ("decode_into", into),
        ("stream_range", stream),
    ]
}

#[test]
fn a_frame_without_a_declared_size_and_the_right_content_decodes() {
    let (first, second) = (data(CHUNK, 0), data(CHUNK, 1));
    let plain = frame_of(&first);
    let unsized_frame = without_content_size(&frame_of(&second));
    let expected = [first.clone(), second.clone()].concat();
    for (route, result) in routes(&container(&[(&first, &plain), (&second, &unsized_frame)])) {
        assert_eq!(result.expect(route), expected, "{route}");
    }
    // A single chunk is decompressed straight into the output.
    for (route, result) in routes(&container(&[(&second, &unsized_frame)])) {
        assert_eq!(result.expect(route), second, "{route}");
    }
}

#[test]
fn a_frame_that_declares_another_size_is_a_length_mismatch_on_every_route() {
    let (first, second) = (data(CHUNK, 0), data(CHUNK, 1));
    let plain = frame_of(&first);
    for other in [CHUNK - 57, CHUNK + 43] {
        // The entry says CHUNK bytes; the frame stored for it declares `other`.
        let donor = frame_of(&data(other, 1));
        for encoded in [
            container(&[(&first, &plain), (&second, &donor)]),
            container(&[(&second, &donor), (&first, &plain)]),
            container(&[(&second, &donor)]),
        ] {
            for (route, result) in routes(&encoded) {
                match result {
                    Err(Error::DecompressedLengthMismatch { expected, actual }) => {
                        assert_eq!((expected, actual), (CHUNK as u64, other as u64), "{route}");
                    }
                    other => panic!("{route}: expected a length mismatch, got {other:?}"),
                }
            }
        }
    }
}

#[test]
fn a_declared_size_above_what_the_frames_blocks_can_hold_is_refused() {
    let (first, second) = (data(CHUNK, 0), data(CHUNK, 1));
    let plain = frame_of(&first);
    // One block regenerates at most 128 KiB.
    for size in [128 * 1024 + 1, 1 << 40, u64::MAX - 2] {
        let inflated = with_content_size(&frame_of(&second), size);
        for encoded in [
            container(&[(&first, &plain), (&second, &inflated)]),
            container(&[(&second, &inflated)]),
        ] {
            for (route, result) in routes(&encoded) {
                assert!(
                    matches!(result, Err(Error::InvalidChunkedBytes)),
                    "{route} with a declared size of {size}: {result:?}"
                );
            }
        }
    }
}

#[test]
fn a_frame_without_a_declared_size_that_decodes_short_is_a_length_mismatch() {
    let (first, second) = (data(CHUNK, 0), data(CHUNK, 1));
    let plain = frame_of(&first);
    let short = CHUNK - 57;
    let donor = without_content_size(&frame_of(&data(short, 1)));
    for encoded in [
        container(&[(&first, &plain), (&second, &donor)]),
        container(&[(&second, &donor)]),
    ] {
        for (route, result) in routes(&encoded) {
            match result {
                Err(Error::DecompressedLengthMismatch { expected, actual }) => {
                    assert_eq!((expected, actual), (CHUNK as u64, short as u64), "{route}");
                }
                other => panic!("{route}: expected a length mismatch, got {other:?}"),
            }
        }
    }
}

#[test]
fn a_frame_without_a_declared_size_that_decodes_long_is_refused() {
    let (first, second) = (data(CHUNK, 0), data(CHUNK, 1));
    let plain = frame_of(&first);
    let donor = without_content_size(&frame_of(&data(CHUNK + 43, 1)));
    for encoded in [
        container(&[(&first, &plain), (&second, &donor)]),
        container(&[(&second, &donor)]),
    ] {
        for (route, result) in routes(&encoded) {
            // The backend refuses to write past the chunk's length.
            assert!(
                matches!(result, Err(Error::Io(_) | Error::InvalidChunkedBytes)),
                "{route}: {result:?}"
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 600, version = 1, kind = "variable")]
struct Blob {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    payload: Vec<u8>,
}

// The record's payload is the bare zstd frame; its decompressed length is
// the hint in the record header.
varlit_format! {
    struct Compressed {
        magic: b"ZFRAMGAP";
        version: 1;
        endian: little;
        compression: variable_blocks(
            zstd,
            level = default,
            header = file_explicit,
            min_len = 32,
            only_if_smaller = true,
            max_len = 1048576,
        );
        blocks: [Blob];
    }
}

fn blob() -> Blob {
    Blob {
        id: 5,
        payload: data(4096, 3),
    }
}

/// One compressed record at the end of the file: where its header starts,
/// where its payload starts, and the decompressed length its header gives.
fn write_blob(path: &Path) -> varlit::Result<(u64, u64, u32)> {
    let mut file = VarlitFile::create(Compressed::spec(), path)?;
    let info = file.push_info(&blob())?;
    file.sync()?;
    drop(file);
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(
        info.payload_offset + info.payload_len,
        bytes.len() as u64,
        "the record ends the file"
    );
    let payload = info.payload_offset as usize;
    assert_eq!(bytes[payload..payload + 4], [0x28, 0xb5, 0x2f, 0xfd]);
    let hint_at = info.record_offset as usize + 28;
    let hint = u32::from_le_bytes(bytes[hint_at..hint_at + 4].try_into().unwrap());
    assert!(
        u64::from(hint) > info.payload_len,
        "the record is compressed"
    );
    Ok((info.record_offset, info.payload_offset, hint))
}

/// Every typed read of the one record, on a reader and on a writer.
fn read_routes(path: &Path, record_offset: u64) -> Vec<(&'static str, varlit::Result<Blob>)> {
    let mut results = Vec::new();
    let opens: [(&'static str, &'static str, varlit::Result<VarlitFile>); 2] = [
        (
            "reader decode_blocks_into",
            "reader read_block_at",
            VarlitFile::open_readonly(Compressed::spec(), path),
        ),
        (
            "writer decode_blocks_into",
            "writer read_block_at",
            VarlitFile::open(Compressed::spec(), path),
        ),
    ];
    for (all, at, file) in opens {
        let file = match file {
            Ok(file) => file,
            Err(error) => {
                results.push((all, Err(error)));
                continue;
            }
        };
        let mut blobs: Vec<Blob> = Vec::new();
        results.push((
            all,
            file.decode_blocks_into(&mut blobs)
                .map(|()| blobs.pop().expect("one record")),
        ));
        let mut out = Blob::empty();
        results.push((
            at,
            file.read_block_at::<Blob>(record_offset, &mut Vec::new(), &mut out)
                .map(|_| out),
        ));
    }
    results
}

#[test]
fn a_record_whose_length_hint_disagrees_with_its_frame_is_a_length_mismatch() -> varlit::Result<()>
{
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hint.vl");
    let (record_offset, _, hint) = write_blob(&path)?;
    for (route, result) in read_routes(&path, record_offset) {
        assert_eq!(result.expect(route), blob(), "{route}");
    }
    let whole = std::fs::read(&path).unwrap();

    for wrong in [hint - 1, hint + 1, hint * 2] {
        let mut bytes = whole.clone();
        let hint_at = record_offset as usize + 28;
        bytes[hint_at..hint_at + 4].copy_from_slice(&wrong.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        for (route, result) in read_routes(&path, record_offset) {
            match result {
                Err(Error::DecompressedLengthMismatch { expected, actual }) => {
                    assert_eq!(
                        (expected, actual),
                        (u64::from(wrong), u64::from(hint)),
                        "{route}"
                    );
                }
                other => panic!("{route}: expected a length mismatch, got {other:?}"),
            }
        }
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "no open rewrote the record"
        );
    }
    Ok(())
}

#[test]
fn a_record_frame_without_a_declared_size_is_held_to_the_length_hint() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unsized.vl");
    let (record_offset, payload_offset, hint) = write_blob(&path)?;
    let whole = std::fs::read(&path).unwrap();
    let frame = without_content_size(&whole[payload_offset as usize..]);

    // The record again, its payload replaced by the frame without a size.
    let rewrite = |hint: u32| {
        let mut bytes = whole[..payload_offset as usize].to_vec();
        let header = record_offset as usize;
        bytes[header + 16..header + 24].copy_from_slice(&(frame.len() as u64).to_le_bytes());
        bytes[header + 28..header + 32].copy_from_slice(&hint.to_le_bytes());
        bytes.extend_from_slice(&frame);
        std::fs::write(&path, &bytes).unwrap();
        bytes
    };

    rewrite(hint);
    for (route, result) in read_routes(&path, record_offset) {
        assert_eq!(result.expect(route), blob(), "{route}");
    }
    // A hint longer than the content: the frame fills only part of it.
    let longer = hint + 9;
    let bytes = rewrite(longer);
    for (route, result) in read_routes(&path, record_offset) {
        match result {
            Err(Error::DecompressedLengthMismatch { expected, actual }) => {
                assert_eq!(
                    (expected, actual),
                    (u64::from(longer), u64::from(hint)),
                    "{route}"
                );
            }
            other => panic!("{route}: expected a length mismatch, got {other:?}"),
        }
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    // A hint shorter than the content: the frame does not fit.
    let bytes = rewrite(hint - 9);
    for (route, result) in read_routes(&path, record_offset) {
        assert!(result.is_err(), "{route}: {result:?}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    Ok(())
}

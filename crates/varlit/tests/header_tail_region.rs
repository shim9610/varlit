//! The header tail region: a commit boundary that a later append cannot hide.
//!
//! The open digest already writes down the three facts an open needs, but it
//! writes them as a *record*, and a record is only usable while it is the last
//! one in the file. Anything after it — a partial write, records from a run that
//! then crashed — hides it, and the open falls back to reading every record.
//! The moment a resume is needed is the moment that is most likely.
//!
//! `index: header_tails` puts the same table at a fixed offset inside the file
//! header, where nothing appended can move it or bury it.
//!
//! A table at a fixed offset is always present and always "last", so its
//! position proves nothing about which state of the file it describes. It earns
//! that in two bounded steps: the commit marker it names must frame as one, and
//! walking forward from it must land exactly on the end of the file. Most of
//! what is pinned here aims at the second step, because it is the one a
//! signature check alone does not give you.
//!
//! What this file pins, in order: the option is inert when off; turning it on
//! changes the schema hash, because it moves every record offset in the file;
//! the DSL keyword produces the builder policy; the region's length is fixed by
//! the declaration alone; a commit warms exactly one slot; the contents may
//! drift but the framing may not; the published layout plan describes the
//! header the writer actually writes; a lazy open reads its tails from the
//! header, at a cost that does not move with the file, and a non-resident
//! block's tail is in the region too; a byte past the commit point, a table
//! naming an older marker, a `commit_offset` naming a data record, and a tail
//! naming another block's record are each refused; every field the slot decoder
//! checks beyond the checksum takes the table out of use, and so does a slot
//! that says it overflowed; a torn slot is skipped and the other one answers; a
//! writer resumed from the header appends a chain the scan agrees with,
//! continues the sequence, and keeps rewriting the region; the region write is
//! one seek per commit point; such a file can still be mapped, while a lazily
//! opened handle refuses to map rather than answering empty; an in-place fixed
//! replacement retires the table, as a republishing one does, and the next
//! commit warms it again; a file
//! with records past its last marker is truncated by the fallback rather than
//! resumed from; `crc32_with_header` works as well as `crc32`; and the
//! refusals.
//!
//! That list is maintained by hand and had drifted by nine tests before this
//! sweep, so treat a name missing from it as a stale sentence rather than as a
//! test that is not here.
//!
//! The one combination not here is `segment_on_flush`, which needs its own
//! declaration and has `header_tails_segment_combo.rs`.
//!
//! Not pinned here: a *real* torn write. `fault_point` aborts the child process
//! and the page cache survives that, so the harness can produce "the write did
//! not happen" but never "the write half happened". The tears here are hand
//! byte-patches, which is the only instrument in the tree that expresses it.

// The fixture declares `integrity: crc32`, so without the `integrity` feature
// it is refused at create with `IntegrityFeatureDisabled`.
#![cfg(feature = "integrity")]
#[path = "support/pages.rs"]
mod pages;

#[path = "support/published_end.rs"]
mod published_end;
use varlit::{FormatSpec, VarlitBlock, VarlitEmpty, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 90, version = 1, kind = "fixed")]
struct Sample {
    value: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 91, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    body: String,
}

varlit_format! {
    pub struct TailFormat {
        magic: b"VHDRTAIL";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        blocks: [Sample, Note];
    }
}

// The same declaration with the region turned on, through the DSL keyword
// rather than the builder, so the macro path is exercised too.
varlit_format! {
    pub struct TailFormatOn {
        magic: b"VHDRTAIL";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: header_tails;
        commit: transaction_marker(on_flush);
        blocks: [Sample, Note];
    }
}

/// The region's framing, restated here rather than imported.
///
/// A test that computed this from the same constants the writer uses would
/// agree with any change to them, including a wrong one. These are the numbers
/// the format is, and a change to the layout has to change them here too.
const SLOTS: usize = 2;
/// One per internal block id. Restated rather than imported, like the rest of
/// the geometry here: the writer derives it from `INTERNAL_BLOCK_IDS`, and a
/// test that shared that derivation would agree with a change to it.
const RESERVED_ENTRIES: usize = 10;
const SLOT_HEADER_LEN: usize = 2 + 2 + 4 + 4 + 8 + 8;
const ENTRY_LEN: usize = 4 + 8;
const SLOT_CRC_LEN: usize = 4;
const BLOCK_FRAMING_LEN: usize = 4 + 4;

/// /ISO-HDLC, written out here rather than taken from `crc32fast`.
///
/// The writer uses that crate, so importing it would make this assertion "the
/// two calls agree" instead of "the bytes on disk carry this checksum".
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn declared_blocks() -> usize {
    TailFormat::spec().blocks().len()
}

/// The published end block that follows the region in a transaction-marker
/// format, read off the file: zero when the file has none.
fn published_end_len(bytes: &[u8]) -> usize {
    if published_end::slots_at(bytes).is_some() {
        8 + 56
    } else {
        0
    }
}

fn expected_region_len() -> usize {
    let capacity = declared_blocks() + RESERVED_ENTRIES;
    let slot = SLOT_HEADER_LEN + capacity * ENTRY_LEN + SLOT_CRC_LEN;
    BLOCK_FRAMING_LEN + SLOTS * slot
}

fn off_spec() -> FormatSpec {
    TailFormat::spec()
}

/// The on-spec comes from its own declaration, not from
/// `off_spec().with_index_policy(..)`.
///
/// `with_index_policy` replaces the policy and leaves `schema_hash` as the
/// macro computed it, so a builder-modified spec carries the *unmodified*
/// declaration's hash — and would therefore open the other one's files. The
/// declaration is the supported way to turn this on, and it is the one that
/// makes the hash follow.
fn on_spec() -> FormatSpec {
    TailFormatOn::spec()
}

fn write_samples(spec: FormatSpec, path: &std::path::Path, count: u32) -> varlit::Result<()> {
    let mut file = spec.create(path)?;
    for value in 0..count {
        file.push(&Sample { value })?;
        if value % 25 == 24 {
            file.push(&Note {
                body: format!("note {value}"),
            })?;
            file.flush()?;
        }
    }
    file.flush()?;
    Ok(())
}

/// Locates the `VBTT` block inside a file's header extension region.
///
/// Deliberately a byte search over the whole header prefix rather than a
/// re-implementation of the header layout: the point is to find the bytes the
/// writer actually put on disk, not to agree with a model of where they should
/// be.
fn find_region(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"VBTT")
        .filter(|offset| *offset < 512)
}

/// `Crc32WithHeader` is the other integrity policy the region accepts.
///
/// `validate` names two — `Crc32` and `Crc32WithHeader` — and every fixture
/// above declares the first, so the second was accepted by a `matches!` arm no
/// file exercised. It is not a cosmetic difference: the policy adds a checksum
/// over each record's *header*, which changes record framing, and the whole
/// corroboration is framing — the marker at `commit_offset`, the walk forward
/// to the end of the file, and every tail re-framed against its block id.
mod crc32_with_header {
    use super::{Note, Sample};
    use varlit::{VarlitBlock, varlit_format};

    varlit_format! {
        pub struct HeaderCrcTailFormat {
            magic: b"VHDRTAIL";
            version: 1;
            limits {
                file_len: 8_589_934_592;
                records: 4_000_000;
                index_bytes: 536_870_912;
                scan_bytes: 8_589_934_592;
                record_payload: 67_108_864;
                logical_payload: 268_435_456;
                materialized_bytes: 1_073_741_824;
                segments: 4_000_000;
                matrix_dimension: 16_000_000;
                matrix_cells: 16_000_000;
                matrix_bitmap: 64_000_000;
                matrix_crc: 128_000_000;
                matrix_metadata: 268_435_456;
                matrix_slot_region: 8_589_934_592;
                mmap: 8_589_934_592;
            }
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            index: header_tails;
            commit: transaction_marker(on_flush);
            blocks: [Sample, Note];
        }
    }

    #[test]
    fn a_header_checksummed_format_resumes_from_the_header() -> varlit::Result<()> {
        let spec = HeaderCrcTailFormat::spec();
        assert_eq!(
            spec.integrity_policy(),
            varlit::IntegrityPolicy::Crc32WithHeader
        );

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("header-crc.varlit");
        super::write_samples(spec, &path, 200)?;

        let (lazy, source) =
            varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, &path)?;
        assert_eq!(source, varlit::LazyOpenSource::HeaderTails);

        let scanned = varlit::VarlitFile::open_readonly(spec, &path)?;
        for block in [Sample::ID, Note::ID] {
            assert_eq!(
                lazy.block_tail_offset(block),
                scanned.block_tail_offset(block),
            );
            assert!(lazy.block_tail_offset(block).is_some());
        }

        // A byte flipped in a record's header is what this policy exists to
        // catch, and the corroboration frames records — so the table must stop
        // being adopted rather than hand out an offset it could not verify.
        let mut bytes = std::fs::read(&path)?;
        let marker = scanned
            .block_tail_offset(varlit::__private::COMMIT_BLOCK_ID)
            .expect("a flushed marker") as usize;
        drop(scanned);
        bytes[marker + 4] ^= 0xFF;
        let damaged = directory.path().join("damaged.varlit");
        std::fs::write(&damaged, &bytes)?;
        assert!(
            !matches!(
                varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, &damaged),
                Ok((_, varlit::LazyOpenSource::HeaderTails)),
            ),
            "a damaged commit marker must take the table out of use",
        );
        Ok(())
    }
}

/// A file that needs truncating gets it, because the header route declines it.
///
/// Both lazy writer routes skip `truncate_uncommitted_tail_if_needed`, and the
/// skip is only safe because neither can adopt a file that has records past its
/// last commit point. The digest earns that by position — it must end exactly
/// at the file's length. The table cannot: it is at a fixed offset and is
/// always "last", so it earns it by walking forward from the marker it names
/// and requiring that walk to land exactly on the end of the file.
///
/// If it did not, this is what would go wrong: the writer would resume from the
/// table, keep the uncommitted records, and append behind them — publishing a
/// prefix the commit marker never covered. So the assertion is not merely that
/// the route falls back; it is that the fallback open *cut the tail*.
#[test]
fn a_file_with_an_uncommitted_tail_is_truncated_by_the_scan() -> varlit::Result<()> {
    // Explicit markers: `flush` writes none, so records can reach the file
    // without a commit point closing over them. This is the only way the tree
    // can produce that state without a crash harness.
    let spec = on_spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(
        varlit::TransactionMarkerMode::Explicit,
    ));
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("uncommitted-tail.varlit");

    let mut writer = spec.create(&path)?;
    for value in 0..40 {
        writer.push(&Sample { value })?;
    }
    writer.commit()?;
    drop(writer);
    let committed_len = std::fs::metadata(&path)?.len();

    // Now records with no marker behind them.
    let mut writer = varlit::VarlitWriter::open(spec, &path)?;
    for value in 40..60 {
        writer.push(&Sample { value })?;
    }
    writer.flush()?;
    drop(writer);
    let grown_len = std::fs::metadata(&path)?.len();
    assert!(
        grown_len > committed_len,
        "the fixture must actually have an uncommitted tail",
    );

    // A lazy writer open must not take the table — and the open that answers
    // instead is the one that truncates.
    let (writer, source) = varlit::VarlitFile::open_lazy_or_scan_with_report(spec, &path)?;
    assert_eq!(
        source,
        varlit::LazyOpenSource::FullScan,
        "a file with records past its last marker must not resume from the table",
    );
    drop(writer);

    assert_eq!(
        std::fs::metadata(&path)?.len(),
        committed_len,
        "the fallback open left the uncommitted tail in place",
    );

    // And with the tail gone the table describes the file again, so the next
    // open is fast: the fallback is a one-time cost, not a permanent demotion.
    let (file, source) = varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    let scanned = varlit::VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(
        file.block_tail_offset(Sample::ID),
        scanned.block_tail_offset(Sample::ID),
    );
    Ok(())
}

#[cfg(feature = "__test-fault-injection")]
#[test]
fn strict_cold_header_returns_its_source_without_scanning() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("strict-cold.varlit");
    drop(varlit::VarlitFile::create(on_spec(), &path)?);
    let before = std::fs::read(&path)?;
    for writer in [false, true] {
        let framed = varlit::VarlitFile::records_framed();
        let result = if writer {
            varlit::VarlitFile::open_lazy(on_spec(), &path)
        } else {
            varlit::VarlitFile::open_readonly_lazy(on_spec(), &path)
        };
        assert!(matches!(
            result,
            Err(varlit::Error::LazyOpenMetadataUnavailable {
                metadata: varlit::LazyOpenSource::HeaderTails,
            })
        ));
        assert_eq!(varlit::VarlitFile::records_framed(), framed);
    }
    assert_eq!(std::fs::read(&path)?, before);
    let (_, source) = varlit::VarlitFile::open_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::FullScan);
    Ok(())
}

include!("header_tail_region/declaration.rs");
include!("header_tail_region/refusals.rs");
include!("header_tail_region/resume.rs");
include!("header_tail_region/slots.rs");

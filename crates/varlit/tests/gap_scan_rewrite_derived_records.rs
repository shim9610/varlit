//! Republishing a generation whose derived records have to be rebuilt.
//!
//! Two shapes the other replacement tests do not build:
//!
//! - A file from an earlier build that still holds index checkpoints. This
//!   build writes none, but a rewrite of such a file has to carry them forward
//!   describing the offsets and sequences of the generation it publishes.
//! - A digest format with more block ids than a rewrite keeps tails for in its
//!   fixed table, so the digest is rebuilt by walking the records written.

#[path = "support/pages.rs"]
mod pages;

use std::path::{Path, PathBuf};

use varlit::__private::INDEX_BLOCK_ID;
use varlit::{
    FormatSpec, IntegrityVerification, LazyOpenSource, VarlitBlock, VarlitFile, varlit_format,
};

// ---------------------------------------------------------------------------
// An older file with index checkpoints
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 40, version = 1, kind = "fixed")]
struct GrowthBlock {
    value: u32,
}

// The format `fixtures/checkpointed-v0.13-pre.varlit` was written with: 64
// records, each flushed, holding three checkpoints.
varlit_format! {
    pub struct GrowthFormat {
        magic: b"GROWTH00";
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
        index: checkpoint_on_flush;
        blocks: [GrowthBlock];
    }
}

fn checkpointed_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/checkpointed-v0.13-pre.varlit")
}

fn verifying(spec: FormatSpec) -> FormatSpec {
    spec.with_read_limits(
        spec.read_limits()
            .with_integrity_verification(IntegrityVerification::AtOpen),
    )
}

/// One index entry, as far as two open routes have to agree on it.
type Shape = (u32, u64, u64, u64);

fn shapes(entries: &[varlit::RecordIndexEntry]) -> Vec<Shape> {
    entries
        .iter()
        .map(|entry| {
            (
                entry.block_id(),
                entry.sequence(),
                entry.record_offset(),
                entry.payload_len(),
            )
        })
        .collect()
}

/// Checks every checkpoint in the file against the index: a checkpoint names
/// its own offset and lists every record before it, in order, with the
/// sequence, offset and length each of those records has in this file.
fn assert_checkpoints_describe_the_file(
    file: &VarlitFile,
    entries: &[varlit::RecordIndexEntry],
) -> varlit::Result<usize> {
    const PREFIX: usize = 4 + 2 + 8 + 8;
    let mut checkpoints = 0;
    for (position, entry) in entries.iter().enumerate() {
        if entry.block_id() != INDEX_BLOCK_ID {
            continue;
        }
        checkpoints += 1;
        let mut payload = Vec::new();
        file.read_payload_into(entry, &mut payload)?;
        assert_eq!(&payload[..4], b"VIDX");
        let row_len = match u16::from_le_bytes(payload[4..6].try_into().unwrap()) {
            1 => 44,
            2 => 48,
            3 => 73,
            other => panic!("unknown checkpoint version {other}"),
        };
        let covered = u64::from_le_bytes(payload[6..14].try_into().unwrap());
        let count = u64::from_le_bytes(payload[14..22].try_into().unwrap());
        assert_eq!(covered, entry.record_offset(), "checkpoint covered offset");
        assert_eq!(count as usize, position, "checkpoint entry count");
        assert_eq!(payload.len(), PREFIX + position * row_len);
        for (row, expected) in payload[PREFIX..].chunks_exact(row_len).zip(entries) {
            let block_id = u32::from_le_bytes(row[0..4].try_into().unwrap());
            let sequence = u64::from_le_bytes(row[8..16].try_into().unwrap());
            let record_offset = u64::from_le_bytes(row[16..24].try_into().unwrap());
            let payload_offset = u64::from_le_bytes(row[24..32].try_into().unwrap());
            let payload_len = u64::from_le_bytes(row[32..40].try_into().unwrap());
            assert_eq!(
                (
                    block_id,
                    sequence,
                    record_offset,
                    payload_offset,
                    payload_len
                ),
                (
                    expected.block_id(),
                    expected.sequence(),
                    expected.record_offset(),
                    expected.payload_offset(),
                    expected.payload_len(),
                ),
                "checkpoint at {} row for the record at {}",
                entry.record_offset(),
                expected.record_offset(),
            );
        }
    }
    Ok(checkpoints)
}

fn growth_values(file: &VarlitFile) -> varlit::Result<Vec<u32>> {
    Ok(crate::pages::all_blocks!(file, GrowthBlock)?
        .iter()
        .map(|block| block.value)
        .collect())
}

/// Reads the checkpointed file through every open route, comparing each with
/// a verifying scan. Returns the scan's index.
fn assert_growth_file_reads(path: &Path, expected: &[u32]) -> varlit::Result<Vec<Shape>> {
    let spec = GrowthFormat::spec();
    let bytes = std::fs::read(path)?;

    let oracle = VarlitFile::open_readonly(verifying(spec), path)?;
    oracle.verify_all()?;
    assert_eq!(growth_values(&oracle)?, expected, "verifying scan");
    let entries = crate::pages::all_entries!(oracle);
    let index = shapes(&entries);
    assert_eq!(
        assert_checkpoints_describe_the_file(&oracle, &entries)?,
        3,
        "the three checkpoints are carried forward"
    );
    let mut sequences: Vec<u64> = index.iter().map(|entry| entry.1).collect();
    sequences.sort_unstable();
    sequences.dedup();
    assert_eq!(sequences.len(), index.len(), "a record sequence was reused");

    type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
    let routes: [(&str, Open); 6] = [
        ("open_readonly", |spec, path| {
            VarlitFile::open_readonly(spec, path)
        }),
        ("open_readonly_scan", |spec, path| {
            VarlitFile::open_readonly_scan(spec, path)
        }),
        ("open", |spec, path| VarlitFile::open(spec, path)),
        ("open_scan", |spec, path| VarlitFile::open_scan(spec, path)),
        ("open_recover", |spec, path| {
            VarlitFile::open_recover(spec, path)
        }),
        ("open verifying", |spec, path| {
            VarlitFile::open(verifying(spec), path)
        }),
    ];
    for (name, open) in routes {
        let file = open(spec, path)?;
        assert_eq!(growth_values(&file)?, expected, "{name}");
        assert_eq!(shapes(&crate::pages::all_entries!(file)), index, "{name}");
        drop(file);
        assert!(std::fs::read(path)? == bytes, "{name} changed the file");
    }

    // This format has no digest, so the lazy open with a fallback scans.
    let (lazy, source) = VarlitFile::open_readonly_lazy_or_scan_with_report(spec, path)?;
    assert_eq!(source, LazyOpenSource::FullScan);
    assert_eq!(growth_values(&lazy)?, expected, "lazy_or_scan");
    let mut buffer = Vec::new();
    let mut map = lazy.record_map(&mut buffer)?;
    map.fill()?;
    assert_eq!(shapes(map.entries()), index, "lazy_or_scan: walked index");
    Ok(index)
}

#[test]
fn the_checkpoint_parser_agrees_with_the_untouched_fixture() -> varlit::Result<()> {
    // Guards the helper: if it misread a checkpoint, the rewrite tests below
    // would be comparing against the wrong thing.
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("untouched.varlit");
    std::fs::copy(checkpointed_fixture(), &path)?;
    assert_growth_file_reads(&path, &(0..64).collect::<Vec<_>>())?;
    Ok(())
}

#[test]
fn a_whole_file_rewrite_rebuilds_the_checkpoints_of_an_older_file() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("rewritten.varlit");
    std::fs::copy(checkpointed_fixture(), &path)?;
    let before = assert_growth_file_reads(&path, &(0..64).collect::<Vec<_>>())?;

    // Record 3 sits in front of all three checkpoints, so each of them has a
    // row for it, and the replacement changes that row's sequence.
    let mut file = VarlitFile::open(GrowthFormat::spec(), &path)?;
    let sequence = file.replace_rewrite(3, &GrowthBlock { value: 4242 })?;
    let mut expected: Vec<u32> = (0..64).collect();
    expected[3] = 4242;
    assert_eq!(growth_values(&file)?, expected);
    drop(file);

    let after = assert_growth_file_reads(&path, &expected)?;
    assert_eq!(after.len(), before.len());
    let replaced: Vec<usize> = (0..after.len())
        .filter(|&position| after[position] != before[position])
        .collect();
    assert_eq!(replaced.len(), 1, "exactly one record changed");
    assert_eq!(after[replaced[0]].1, sequence);
    assert!(
        before.iter().all(|entry| entry.1 < sequence),
        "the replacement takes a sequence no record held"
    );

    // The rebound writer and a fresh one both keep appending.
    let mut file = VarlitFile::open(GrowthFormat::spec(), &path)?;
    file.replace_rewrite(60, &GrowthBlock { value: 6060 })?;
    file.push(&GrowthBlock { value: 64 })?;
    file.flush()?;
    drop(file);
    expected[60] = 6060;
    expected.push(64);
    assert_growth_file_reads(&path, &expected)?;

    let mut file = VarlitFile::open(GrowthFormat::spec(), &path)?;
    file.push(&GrowthBlock { value: 65 })?;
    file.flush()?;
    drop(file);
    expected.push(65);
    assert_growth_file_reads(&path, &expected)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// A digest format with many block ids
// ---------------------------------------------------------------------------

/// Declares the fixed blocks of the wide format, and the helpers that need to
/// name every one of them.
macro_rules! wide_blocks {
    ($($name:ident = $id:tt),* $(,)?) => {
        $(
            #[derive(Clone, Debug, PartialEq, VarlitBlock)]
            #[varlit(id = $id, version = 1, kind = "fixed")]
            struct $name {
                value: u32,
            }
        )*

        const WIDE_IDS: &[u32] = &[$($id),*];

        /// Appends one record of every fixed block. Returns their offsets.
        fn push_every_block(file: &mut VarlitFile, round: u32) -> varlit::Result<Vec<u64>> {
            let offsets = vec![
                $(file.push_info(&$name { value: round * 1000 + $id })?.record_offset,)*
            ];
            Ok(offsets)
        }

        /// Every fixed block's values, in file order, keyed by block id.
        macro_rules! wide_values {
            ($file:expr) => {{
                let file = &$file;
                (|| -> varlit::Result<Vec<(u32, Vec<u32>)>> {
                    Ok(vec![
                        $(
                            (
                                $id,
                                crate::pages::all_blocks!(file, $name)?
                                    .iter()
                                    .map(|block| block.value)
                                    .collect(),
                            ),
                        )*
                    ])
                })()
            }};
        }
    };
}

wide_blocks! {
    W01 = 101, W02 = 102, W03 = 103, W04 = 104, W05 = 105, W06 = 106,
    W07 = 107, W08 = 108, W09 = 109, W10 = 110, W11 = 111, W12 = 112,
    W13 = 113, W14 = 114, W15 = 115, W16 = 116, W17 = 117, W18 = 118,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 200, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    text: String,
}

varlit_format! {
    pub struct Wide {
        magic: b"VGAPWIDE";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [
            W01, W02, W03, W04, W05, W06, W07, W08, W09, W10, W11, W12, W13, W14, W15, W16,
            W17, W18, Note
        ];
    }
}

fn wide_spec() -> FormatSpec {
    Wide::spec().with_index_policy(Wide::spec().index_policy().with_open_digest_on_flush(true))
}

const WIDE_ROUNDS: u32 = 3;

/// Three commit points, each one record of every fixed block and a note.
/// Returns the offsets of the fixed records, per round.
fn build_wide(path: &Path) -> varlit::Result<Vec<Vec<u64>>> {
    let mut file = wide_spec().create(path)?;
    let mut offsets = Vec::new();
    for round in 0..WIDE_ROUNDS {
        offsets.push(push_every_block(&mut file, round)?);
        file.push(&Note {
            text: format!("note {round} {}", "n".repeat(300)),
        })?;
        file.commit()?;
    }
    Ok(offsets)
}

fn wide_notes(file: &VarlitFile) -> varlit::Result<Vec<String>> {
    Ok(crate::pages::all_blocks!(file, Note)?
        .iter()
        .map(|note| note.text.clone())
        .collect())
}

#[derive(Clone, Debug, PartialEq)]
struct WideContents {
    fixed: Vec<(u32, Vec<u32>)>,
    notes: Vec<String>,
}

/// The newest record offset of `block_id` according to a full index.
fn tail_in(index: &[Shape], block_id: u32) -> Option<u64> {
    index
        .iter()
        .rev()
        .find(|entry| entry.0 == block_id)
        .map(|entry| entry.2)
}

/// Reads the wide file through the digest and through a verifying scan and
/// compares them, block by block.
fn assert_wide_file_reads(path: &Path, expected: &WideContents) -> varlit::Result<Vec<Shape>> {
    let spec = wide_spec();
    let bytes = std::fs::read(path)?;

    let oracle = VarlitFile::open_readonly(verifying(spec), path)?;
    oracle.verify_all()?;
    assert_eq!(wide_values!(oracle)?, expected.fixed, "verifying scan");
    assert_eq!(wide_notes(&oracle)?, expected.notes, "verifying scan");
    let index = shapes(&crate::pages::all_entries!(oracle));
    let mut sequences: Vec<u64> = index.iter().map(|entry| entry.1).collect();
    sequences.sort_unstable();
    sequences.dedup();
    assert_eq!(sequences.len(), index.len(), "a record sequence was reused");

    for (name, file) in [
        ("open_readonly", VarlitFile::open_readonly(spec, path)?),
        (
            "open_readonly_scan",
            VarlitFile::open_readonly_scan(spec, path)?,
        ),
    ] {
        assert_eq!(wide_values!(file)?, expected.fixed, "{name}");
        assert_eq!(wide_notes(&file)?, expected.notes, "{name}");
        assert_eq!(shapes(&crate::pages::all_entries!(file)), index, "{name}");
    }

    // The digest is the last record of the generation, so both lazy opens
    // have to accept it rather than fall back.
    let (strict, source) = VarlitFile::open_readonly_lazy_with_report(spec, path)?;
    assert_eq!(source, LazyOpenSource::Digest);
    let (fallback, source) = VarlitFile::open_readonly_lazy_or_scan_with_report(spec, path)?;
    assert_eq!(source, LazyOpenSource::Digest);
    for (name, file) in [("lazy", &strict), ("lazy_or_scan", &fallback)] {
        for &block_id in WIDE_IDS.iter().chain([Note::ID].iter()) {
            assert_eq!(
                file.block_tail_offset(block_id),
                tail_in(&index, block_id),
                "{name}: tail of block {block_id}"
            );
            // The chain from that tail reaches every record of the block.
            let mut walked = Vec::new();
            for entry in file.block_chain(block_id)? {
                walked.push(entry?.record_offset());
            }
            walked.reverse();
            let listed: Vec<u64> = index
                .iter()
                .filter(|entry| entry.0 == block_id)
                .map(|entry| entry.2)
                .collect();
            assert_eq!(walked, listed, "{name}: chain of block {block_id}");
        }
        assert_eq!(wide_values!(file)?, expected.fixed, "{name}");
        assert_eq!(wide_notes(file)?, expected.notes, "{name}");
        let mut buffer = Vec::new();
        let mut map = file.record_map(&mut buffer)?;
        map.fill()?;
        assert_eq!(shapes(map.entries()), index, "{name}: walked index");
    }
    drop((strict, fallback));

    type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
    let writers: [(&str, Open); 4] = [
        ("open", |spec, path| VarlitFile::open(spec, path)),
        ("open_lazy", |spec, path| VarlitFile::open_lazy(spec, path)),
        ("open_recover", |spec, path| {
            VarlitFile::open_recover(spec, path)
        }),
        ("open verifying", |spec, path| {
            VarlitFile::open(verifying(spec), path)
        }),
    ];
    for (name, open) in writers {
        let file = open(spec, path)?;
        assert_eq!(wide_values!(file)?, expected.fixed, "{name}");
        assert_eq!(wide_notes(&file)?, expected.notes, "{name}");
        drop(file);
        assert!(std::fs::read(path)? == bytes, "{name} changed the file");
    }
    Ok(index)
}

fn initial_wide_contents() -> WideContents {
    WideContents {
        fixed: WIDE_IDS
            .iter()
            .map(|&id| {
                (
                    id,
                    (0..WIDE_ROUNDS).map(|round| round * 1000 + id).collect(),
                )
            })
            .collect(),
        notes: (0..WIDE_ROUNDS)
            .map(|round| format!("note {round} {}", "n".repeat(300)))
            .collect(),
    }
}

/// Appends through a lazy writer, which takes its next sequence and its tails
/// from the digest alone, then reads the file again.
fn append_lazily_and_check(path: &Path, mut expected: WideContents) -> varlit::Result<()> {
    let before = assert_wide_file_reads(path, &expected)?;
    let mut file = VarlitFile::open_lazy(wide_spec(), path)?;
    push_every_block(&mut file, 7)?;
    file.push(&Note {
        text: "appended".into(),
    })?;
    file.commit()?;
    drop(file);
    for (id, values) in &mut expected.fixed {
        values.push(7 * 1000 + *id);
    }
    expected.notes.push("appended".into());
    let after = assert_wide_file_reads(path, &expected)?;
    assert_eq!(&after[..before.len()], &before[..]);
    Ok(())
}

#[test]
fn a_replacement_rebuilds_the_digest_of_a_format_with_many_blocks() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("wide-replace.varlit");
    build_wide(&path)?;
    let mut expected = initial_wide_contents();
    let old = assert_wide_file_reads(&path, &expected)?;

    // The first note, made much shorter: every record behind it moves, so a
    // digest carried over unchanged would name offsets that hold other bytes.
    let mut file = VarlitFile::open(wide_spec(), &path)?;
    file.replace_block(
        0,
        &Note {
            text: "short".into(),
        },
    )?;
    drop(file);
    expected.notes[0] = "short".into();
    let new = assert_wide_file_reads(&path, &expected)?;
    assert_ne!(
        tail_in(&old, 118),
        tail_in(&new, 118),
        "the fixture must move offsets"
    );
    append_lazily_and_check(&path, expected)
}

#[test]
fn a_defragment_rebuilds_the_digest_of_a_format_with_many_blocks() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("wide-defragment.varlit");
    let offsets = build_wide(&path)?;
    let mut expected = initial_wide_contents();

    // Kill the newest record of the first block, so its tail falls back to an
    // older record; every record of the last block, so its tail disappears;
    // and one record in the middle of another.
    let mut file = VarlitFile::open(wide_spec(), &path)?;
    file.mark_record_dead(offsets[2][0])?;
    for round in &offsets {
        file.mark_record_dead(round[17])?;
    }
    file.mark_record_dead(offsets[1][8])?;
    file.commit()?;
    let report = file.defragment()?;
    assert_eq!(report.records_dropped, 5);
    drop(file);

    expected.fixed[0].1.pop();
    expected.fixed[17].1.clear();
    expected.fixed[8].1.remove(1);
    let index = assert_wide_file_reads(&path, &expected)?;
    assert_eq!(tail_in(&index, 118), None);
    append_lazily_and_check(&path, expected)
}

/// The writer that replaced keeps going: its next commit point writes a
/// digest from its own tails, which the rebind has to have moved to the new
/// generation for every one of the blocks.
#[test]
fn the_handle_that_replaced_keeps_appending_on_a_format_with_many_blocks() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("wide-kept.varlit");
    build_wide(&path)?;
    let mut expected = initial_wide_contents();

    let mut file = VarlitFile::open(wide_spec(), &path)?;
    file.replace_block(
        1,
        &Note {
            text: "a".repeat(900),
        },
    )?;
    push_every_block(&mut file, 5)?;
    file.commit()?;
    drop(file);
    expected.notes[1] = "a".repeat(900);
    for (id, values) in &mut expected.fixed {
        values.push(5 * 1000 + *id);
    }
    append_lazily_and_check(&path, expected)
}

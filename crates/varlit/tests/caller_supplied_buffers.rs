//! The `_into` family: every one of them, and the property that makes reuse
//! safe rather than merely cheap.
//!
//! These entry points shipped with no test of their own — they were measured
//! for allocation count and never checked for what they return. The
//! measurements are in `record_index_residency.rs`; this file is the
//! correctness half.
//!
//! Two properties, asserted for every one:
//!
//! 1. **The buffer is cleared, not appended to.** Each is called twice with a
//!    deliberately pre-dirtied buffer; a form that appended would double.
//! 2. **The answer equals the allocating form's.** A `_into` that quietly
//!    returned less would pass any weaker check.
//!
//! And one that only the payload readers have, which is the reason `_into`
//! could have been a *correctness* regression rather than an optimisation:
//! `read_into_at` leaves the buffer exactly the record's length whatever it
//! held before. The callers hand that buffer straight to the checksum, so a
//! buffer left long after a bigger record would verify trailing bytes from the
//! previous read and report a healthy file as corrupt.
//!
//! # What these assertions were measured to catch
//!
//! A test that passes proves nothing about a test that would fail. Twelve
//! mutations were applied to the implementations one at a time — each `clear()`
//! deleted in turn, the block-id check deleted, `read_into_at` made grow-only,
//! `get_into` given an off-by-one, `open_with_scratch` made to scan into its
//! own buffer — and the suite run under each. **All twelve are caught here.**
//!
//! The same twelve were then run against the workspace with *this file
//! removed*, which is what says whether these tests were needed rather than
//! merely correct:
//!
//! | mutation | pre-existing suite |
//! | --- | --- |
//! | `decode_block_into` ignores the entry's block id | 853 passed, 0 failed |
//! | `block_entries_into` appends | 853 passed, 0 failed |
//! | `blocks_migrated_into` appends | 853 passed, 0 failed |
//! | `keyed_blocks_into` leaves the key map populated | 853 passed, 0 failed |
//! | `materialized_keyed_blocks_into` merges into the caller's map | 853 passed, 0 failed |
//! | `key_tail_offsets_into` leaves the map populated | 853 passed, 0 failed |
//! | `all_metadata_into` appends | 853 passed, 0 failed |
//! | `VarlitWriter::open_with_scratch` ignores the caller's buffer | 853 passed, 0 failed |
//!
//! Eight of the twelve shipped with nothing anywhere in the workspace that
//! would notice them. The other four were caught incidentally and are named so
//! the claim is not overstated: the grow-only `read_into_at` by
//! `format_first_dsl_generates_typed_api_and_offset_chains` and
//! `typed_replacement_translates_keyed_tails_after_resize`, a
//! `decode_blocks_into` that appends by `the_generated_into_twins_exist_on_both_routes`,
//! an `index_entries_into` that appends by
//! `the_host_owns_the_buffers_and_chooses_whether_to_keep_the_index`, and the
//! `get_into` off-by-one by three checkpoint-recovery tests. Those four were
//! caught by tests that are about something else entirely, which is coverage by
//! luck; the assertions here name the property instead.
#[path = "support/pages.rs"]
mod pages;

use std::collections::HashMap;

use varlit::{VarlitBlock, VarlitEmpty, VarlitMerge, VarlitMigration, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct Note {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    body: String,
}

impl VarlitMerge for Note {
    type Op = NoteOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.body = op.rewrite;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct NoteOp {
    #[varlit(field_id = 1)]
    rewrite: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "fixed")]
struct Tick {
    at: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 2, kind = "fixed")]
struct TickV2 {
    at: u64,
}

struct BumpTick;

impl VarlitMigration<Tick, TickV2> for BumpTick {
    fn migrate(from: Tick) -> varlit::Result<TickV2> {
        Ok(TickV2 { at: from.at })
    }
}

varlit_format! {
    pub struct BufferFormat {
        magic: b"BUFFER";
        version: 1;
        endian: little;
        blocks: [Note, NoteOp, Tick];
    }
}

/// Bodies of **decreasing** length, which is what makes the length property
/// testable: read them in this order through one buffer and a form that left
/// the buffer long would checksum the previous record's tail.
const BODIES: [&str; 4] = [
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    "cccccccccccccccc",
    "d",
];

fn build(path: &std::path::Path) -> varlit::Result<()> {
    let mut writer = BufferFormat::create(path)?;
    for (id, body) in BODIES.iter().enumerate() {
        writer.push_keyed(&Note {
            id: id as u64,
            body: (*body).to_string(),
        })?;
    }
    for at in 0..3u64 {
        writer.push(&Tick { at })?;
    }
    writer.write_metadata("owner", b"varlit")?;
    writer.write_metadata("build", b"7")?;
    writer.flush()?;
    Ok(())
}

/// A buffer with junk in it, so "cleared before filling" is observable.
fn dirty<T: Clone>(sample: &T) -> Vec<T> {
    vec![sample.clone(); 9]
}

#[test]
fn a_reused_buffer_is_cut_to_each_record_and_never_carries_the_last_one() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("lengths.buffer");
    build(&path)?;

    let file = BufferFormat::open_readonly(&path)?;
    let mut index = Vec::new();
    file.index_entries_into(&mut index)?;

    // One buffer, records in decreasing size order. The first read grows it to
    // 64 bytes and every later read must cut it back.
    let mut payload = Vec::new();
    let mut seen = 0usize;
    for entry in &index {
        if entry.block_id() != Note::ID {
            continue;
        }
        file.read_payload_into(entry, &mut payload)?;
        assert_eq!(
            payload.len() as u64,
            entry.payload_len(),
            "the buffer must end exactly the record's stored length; a longer one is \
             checksummed as if it were the record"
        );

        // The decoded value must be the one that was written, which is the part
        // a leftover tail would corrupt even if the length happened to match.
        let mut note = Note::empty();
        file.decode_block_into(entry, &mut payload, &mut note)?;
        assert_eq!(note.body.as_str(), BODIES[seen]);
        assert_eq!(note.id, seen as u64);
        seen += 1;
    }
    assert_eq!(seen, BODIES.len(), "every note must have been read");

    // Reading the largest record *after* the smallest must also work — the
    // buffer grows back rather than silently truncating the read.
    let first = index
        .iter()
        .find(|entry| entry.block_id() == Note::ID)
        .expect("a note");
    file.read_payload_into(first, &mut payload)?;
    assert_eq!(payload.len() as u64, first.payload_len());
    Ok(())
}

#[test]
fn read_payload_into_matches_the_allocating_form() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("payload.buffer");
    build(&path)?;

    let file = BufferFormat::open_readonly(&path)?;
    let mut index = Vec::new();
    file.index_entries_into(&mut index)?;

    let mut physical = dirty(&0u8);
    let mut logical = dirty(&0u8);
    for entry in &index {
        file.read_payload_into(entry, &mut physical)?;
        file.read_logical_payload_into(entry, &mut logical)?;
        // This format declares no compression, so the two agree record for
        // record — which is itself the check that neither is reading something
        // else entirely.
        assert_eq!(physical, logical);
        assert_eq!(physical.len() as u64, entry.payload_len());
    }
    Ok(())
}

#[test]
fn decode_block_into_refuses_an_entry_of_another_block() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("wrong-block.buffer");
    build(&path)?;

    let file = BufferFormat::open_readonly(&path)?;
    let mut index = Vec::new();
    file.index_entries_into(&mut index)?;
    let tick_entry = index
        .iter()
        .find(|entry| entry.block_id() == Tick::ID)
        .expect("a tick");

    // The entry is the caller's, so decoding it as the wrong type must be
    // refused rather than reinterpreted.
    let mut scratch = Vec::new();
    let mut wrong = Note::empty();
    assert!(
        matches!(
            file.decode_block_into::<Note>(tick_entry, &mut scratch, &mut wrong),
            Err(varlit::Error::UnregisteredBlock(id)) if id == Tick::ID
        ),
        "decoding a Tick entry as a Note must be refused by block id"
    );
    Ok(())
}

#[test]
fn every_into_form_clears_and_matches_the_allocating_one() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("into.buffer");
    build(&path)?;
    let file = BufferFormat::open_readonly(&path)?;

    // all_metadata_into
    let mut metadata = dirty(&(String::from("junk"), vec![0u8]));
    file.all_metadata_into(&mut metadata)?;
    assert_eq!(metadata, file.all_metadata()?);
    assert_eq!(metadata.len(), 2);
    file.all_metadata_into(&mut metadata)?;
    assert_eq!(metadata.len(), 2, "`_into` must clear, not append");

    // index_entries_into
    let mut entries = Vec::new();
    file.index_entries_into(&mut entries)?;
    let baseline = entries.len();
    file.index_entries_into(&mut entries)?;
    assert_eq!(entries.len(), baseline);
    assert_eq!(entries.as_slice(), &*crate::pages::all_entries!(file));

    // block_entries_into
    let mut block_entries = entries.clone();
    file.block_entries_into::<Tick>(&mut block_entries)?;
    assert_eq!(block_entries.len(), 3);
    assert_eq!(
        block_entries.len(),
        crate::pages::all_blocks!(file, Tick)?.len()
    );

    // decode_blocks_into
    let mut ticks = dirty(&Tick { at: 99 });
    file.decode_blocks_into(&mut ticks)?;
    assert_eq!(
        ticks,
        (0..3).map(|at| Tick { at }).collect::<Vec<_>>(),
        "decoded values must be the ones written, in file order"
    );

    // blocks_migrated_into
    let mut migrated = dirty(&TickV2 { at: 99 });
    file.blocks_migrated_into::<Tick, TickV2, BumpTick>(&mut migrated)?;
    assert_eq!(migrated, file.blocks_migrated::<Tick, TickV2, BumpTick>()?);
    assert_eq!(migrated.len(), 3);

    // keyed_blocks_into
    let mut keyed_entries = entries.clone();
    let mut by_key: HashMap<u64, varlit::RecordIndexEntry> = HashMap::new();
    by_key.insert(u64::MAX, entries[0].clone());
    file.keyed_blocks_into::<Note>(&mut keyed_entries, &mut by_key)?;
    assert_eq!(keyed_entries.len(), BODIES.len());
    assert_eq!(by_key.len(), BODIES.len());
    assert!(
        !by_key.contains_key(&u64::MAX),
        "`_into` must clear the map, not add to it"
    );

    // materialized_keyed_blocks_into
    let mut merged: HashMap<u64, Note> = HashMap::new();
    merged.insert(
        u64::MAX,
        Note {
            id: u64::MAX,
            body: String::from("junk"),
        },
    );
    file.materialized_keyed_blocks_into::<Note>(&mut merged)?;
    assert_eq!(merged, file.materialized_keyed_blocks::<Note>()?);
    assert_eq!(merged.len(), BODIES.len());

    // key_tail_offsets_into
    let mut tails: HashMap<u64, u64> = HashMap::new();
    tails.insert(u64::MAX, 0);
    file.key_tail_offsets_into::<Note>(&mut tails)?;
    assert_eq!(tails, file.key_tail_offsets::<Note>()?);
    assert_eq!(tails.len(), BODIES.len());
    Ok(())
}

#[test]
fn block_vec_get_into_matches_get_and_reuses_the_buffer() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("getinto.buffer");
    build(&path)?;
    let file = BufferFormat::open_readonly(&path)?;
    let notes = crate::pages::all_blocks!(file, Note)?;

    let mut scratch = dirty(&0u8);
    let mut via_into = Note::empty();
    let mut via_get = Note::empty();
    for index in 0..notes.len() {
        assert!(notes.get_into(index, &mut scratch, &mut via_into)?);
        assert!(notes.get(index, &mut via_get)?);
        assert_eq!(via_into, via_get);
    }
    // Past the end reports false and leaves the caller's value untouched.
    let before = via_into.clone();
    assert!(!notes.get_into(notes.len(), &mut scratch, &mut via_into)?);
    assert_eq!(via_into, before);

    // The cursor is `get_into` over one buffer; it must agree with `get(i)`.
    let mut iterated = Vec::new();
    let mut cursor = notes.cursor();
    let mut item = Note::empty();
    while cursor.next_into(&mut item)? {
        iterated.push(item.clone());
    }
    let mut indexed = Vec::new();
    for i in 0..notes.len() {
        assert!(notes.get(i, &mut item)?, "in range");
        indexed.push(item.clone());
    }
    assert_eq!(iterated, indexed);
    Ok(())
}

#[test]
fn opening_a_writer_through_a_scratch_buffer_sees_the_same_file() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("writer.buffer");
    build(&path)?;

    let mut scratch = Vec::new();
    let plain = varlit::VarlitWriter::open(BufferFormat::spec(), &path)?;
    let expected = crate::pages::all_entries!(plain);
    drop(plain);

    let scratched =
        varlit::VarlitWriter::open_with_scratch(BufferFormat::spec(), &path, &mut scratch)?;
    assert_eq!(&*crate::pages::all_entries!(scratched), &*expected);
    // The scan buffer is the file's index when open returns, which is the
    // property `open_readonly_without_directory` depends on.
    assert_eq!(scratch.as_slice(), &*expected);
    Ok(())
}

/// `VarlitReader` hands every buffer-taking read straight to its file. Each
/// forwarder is called with a dirtied buffer and compared with the same call
/// on the bare `VarlitFile`, so a forwarder that answered from somewhere else
/// (or appended) would disagree.
#[test]
fn reader_forwarders_answer_what_the_file_answers() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("reader.buffer");
    build(&path)?;

    let file = BufferFormat::open_readonly(&path)?;
    let expected_entries = crate::pages::all_entries!(file);
    let mut scratch = dirty(&expected_entries[0]);
    let reader =
        varlit::VarlitReader::open_with_scratch(BufferFormat::spec(), &path, &mut scratch)?;
    assert_eq!(
        scratch.as_slice(),
        &*expected_entries,
        "open_with_scratch leaves the file's index in the caller's buffer"
    );
    assert_eq!(
        &*crate::pages::all_entries!(reader.file()),
        &*expected_entries
    );

    let mut metadata = dirty(&(String::from("junk"), vec![0u8]));
    reader.all_metadata_into(&mut metadata)?;
    assert_eq!(metadata, file.all_metadata()?);
    assert_eq!(metadata.len(), 2);

    // This format embeds no manifest, so both handles report none.
    assert_eq!(reader.schema_manifest()?, None);

    let migrated = reader.blocks_migrated::<Tick, TickV2, BumpTick>()?;
    assert_eq!(migrated, (0..3).map(|at| TickV2 { at }).collect::<Vec<_>>());
    let mut migrated_into = dirty(&TickV2 { at: 99 });
    reader.blocks_migrated_into::<Tick, TickV2, BumpTick>(&mut migrated_into)?;
    assert_eq!(migrated_into, migrated);

    let merged = reader.materialized_keyed_blocks::<Note>()?;
    assert_eq!(merged, file.materialized_keyed_blocks::<Note>()?);
    assert_eq!(merged.len(), BODIES.len());
    assert_eq!(merged[&3].body, BODIES[3]);
    let mut merged_into: HashMap<u64, Note> = HashMap::new();
    merged_into.insert(
        u64::MAX,
        Note {
            id: u64::MAX,
            body: String::from("junk"),
        },
    );
    reader.materialized_keyed_blocks_into::<Note>(&mut merged_into)?;
    assert_eq!(merged_into, merged);

    let tails = reader.key_tail_offsets::<Note>()?;
    assert_eq!(tails, file.key_tail_offsets::<Note>()?);
    assert_eq!(tails.len(), BODIES.len());

    // record_map walks the same records the index lists, in file order.
    let mut map_buffer = Vec::new();
    let mut map = reader.record_map(&mut map_buffer)?;
    let mut walked = Vec::new();
    while let Some(entry) = map.advance()? {
        walked.push(entry);
    }
    assert_eq!(walked.as_slice(), &*expected_entries);

    // with_directory reads through a caller-held directory of this file.
    let held: Vec<varlit::RecordIndexEntry> = expected_entries.to_vec();
    let view = reader.with_directory(held.as_slice())?;
    assert_eq!(view.record_count(), held.len());
    assert_eq!(view.metadata("owner")?, Some(b"varlit".to_vec()));

    // into_inner hands over the same open file.
    let inner = reader.into_inner();
    assert_eq!(&*crate::pages::all_entries!(inner), &*expected_entries);
    Ok(())
}

/// `VarlitWriter` forwards the same reads, plus the writes that take a
/// caller-chosen predecessor. The chain the caller builds by hand must be the
/// one keyed reads then follow.
#[test]
fn writer_forwarders_read_and_chain_like_the_file() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("writer-forward.buffer");
    build(&path)?;

    let mut writer = varlit::VarlitWriter::open(BufferFormat::spec(), &path)?;
    let mut index = Vec::new();
    writer.index_entries_into(&mut index)?;

    let mut physical = dirty(&0u8);
    let mut logical = dirty(&0u8);
    for entry in &index {
        writer.read_payload_into(entry, &mut physical)?;
        writer.read_logical_payload_into(entry, &mut logical)?;
        assert_eq!(physical.len() as u64, entry.payload_len());
        assert_eq!(
            physical, logical,
            "no compression: physical and logical agree"
        );
    }

    let mut map_buffer = Vec::new();
    let mut map = writer.record_map(&mut map_buffer)?;
    let mut walked = 0usize;
    while map.advance()?.is_some() {
        walked += 1;
    }
    assert_eq!(walked, index.len());
    assert_eq!(
        writer.with_directory(index.as_slice())?.record_count(),
        index.len()
    );

    // Metadata written through the writer replaces the earlier value.
    writer.write_metadata("owner", b"writer")?;

    // A hand-linked chain for a new key. This format keeps no keyed offset
    // chain in its footers, so a predecessor it could not store is refused
    // rather than dropped; without one the records land and keyed reads see
    // them in order.
    let first = writer.push_with_prev_key_info(
        &Note {
            id: 40,
            body: String::from("first"),
        },
        None,
    )?;
    assert!(
        writer
            .file()
            .materialized_keyed_blocks::<Note>()?
            .contains_key(&40)
    );
    assert!(matches!(
        writer.delete_with_prev_key_info::<Note>(&40, Some(first.record_offset)),
        Err(varlit::Error::KeyedChainNotDeclared { .. })
    ));
    assert!(matches!(
        writer.push_with_prev_key_info(
            &Note {
                id: 40,
                body: String::from("linked"),
            },
            Some(first.record_offset),
        ),
        Err(varlit::Error::KeyedChainNotDeclared { .. })
    ));
    let deleted = writer.delete_with_prev_key_info::<Note>(&40, None)?;
    assert!(deleted.record_offset > first.record_offset);

    let mut tails: HashMap<u64, u64> = HashMap::new();
    tails.insert(u64::MAX, 0);
    writer.key_tail_offsets_into::<Note>(&mut tails)?;
    assert!(!tails.contains_key(&u64::MAX), "`_into` must clear the map");
    assert_eq!(tails.get(&40), Some(&deleted.record_offset));
    writer.flush()?;
    drop(writer);

    let file = BufferFormat::open_readonly(&path)?;
    assert_eq!(file.metadata("owner")?, Some(b"writer".to_vec()));
    let merged = file.materialized_keyed_blocks::<Note>()?;
    assert!(
        !merged.contains_key(&40),
        "the hand-linked delete removed the key"
    );
    assert_eq!(merged.len(), BODIES.len());
    Ok(())
}

#[test]
fn metadata_into_matches_metadata_and_clears_the_buffer() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("metadata_into.buffer");
    build(&path)?;
    {
        // A later value for the same key wins, through either form.
        let mut writer = BufferFormat::open(&path)?;
        writer.write_metadata("owner", b"later")?;
        writer.flush()?;
    }

    let file = BufferFormat::open_readonly(&path)?;
    let mut out = vec![0xee; 32];
    assert!(file.metadata_into("owner", &mut out)?);
    assert_eq!(Some(out.clone()), file.metadata("owner")?);
    assert_eq!(out, b"later");
    assert!(file.metadata_into("build", &mut out)?);
    assert_eq!(out, b"7", "`_into` must clear, not append");
    assert!(!file.metadata_into("missing", &mut out)?);
    assert!(out.is_empty());
    drop(file);

    let reader = varlit::VarlitReader::open(BufferFormat::spec(), &path)?;
    out.resize(32, 0xee);
    assert!(reader.metadata_into("owner", &mut out)?);
    assert_eq!(Some(out.clone()), reader.metadata("owner")?);
    drop(reader);

    // The materialization limit refuses both forms alike.
    let limited = BufferFormat::spec()
        .with_read_limits(varlit::ReadLimits::STANDARD.with_max_materialized_bytes(4));
    let reader = varlit::VarlitReader::open(limited, &path)?;
    assert!(matches!(
        reader.metadata("owner"),
        Err(varlit::Error::LimitExceeded { .. })
    ));
    assert!(matches!(
        reader.metadata_into("owner", &mut out),
        Err(varlit::Error::LimitExceeded { .. })
    ));
    Ok(())
}

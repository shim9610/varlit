//! A header-slots region that carries more than one block.
//!
//! Writing, rewriting or removing one block rebuilds the whole region, so
//! every other block's entry is copied forward. These pin that the copy keeps
//! the other block intact and that the fit check counts it.

use varlit::{Error, VarlitBlock, VarlitEmpty, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct Watermark {
    #[varlit(field_id = 1)]
    label: String,
    #[varlit(field_id = 2)]
    at: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable")]
struct Owner {
    #[varlit(field_id = 1)]
    name: String,
    #[varlit(field_id = 2)]
    tags: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "variable")]
struct Note {
    #[varlit(field_id = 1)]
    text: String,
}

varlit_format! {
    pub struct Shared {
        magic: b"GCHSLOT1";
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
        header_slots {
            capacity: 256;
            integrity: rolling;
            blocks: [Watermark, Owner, Note];
        }
        blocks: [Sample, Watermark, Owner, Note];
    }
}

fn watermark(label: &str, at: u64) -> Watermark {
    Watermark {
        label: label.to_string(),
        at,
    }
}

fn owner(name: &str, tags: &[u32]) -> Owner {
    Owner {
        name: name.to_string(),
        tags: tags.to_vec(),
    }
}

fn note(text: &str) -> Note {
    Note {
        text: text.to_string(),
    }
}

fn filled<T: VarlitEmpty>(
    read: impl FnOnce(&mut T) -> varlit::Result<bool>,
) -> varlit::Result<Option<T>> {
    let mut out = T::empty();
    Ok(read(&mut out)?.then_some(out))
}

/// The three header blocks as the given handle reads them.
fn stored(file: &varlit::VarlitFile) -> (Option<Watermark>, Option<Owner>, Option<Note>) {
    (
        filled(|out| file.read_header_block::<Watermark>(out)).expect("read watermark"),
        filled(|out| file.read_header_block::<Owner>(out)).expect("read owner"),
        filled(|out| file.read_header_block::<Note>(out)).expect("read note"),
    )
}

#[test]
fn a_second_header_block_survives_writes_of_the_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("f.varlit");
    {
        let mut file = Shared::create(&path).expect("create");
        file.write_header_block(&watermark("first", 1))
            .expect("write watermark");
        file.write_header_block(&owner("ada", &[1, 2, 3]))
            .expect("write owner");
        assert_eq!(
            stored(&file),
            (
                Some(watermark("first", 1)),
                Some(owner("ada", &[1, 2, 3])),
                None
            ),
        );
    }
    let reopened = Shared::open(&path).expect("open");
    assert_eq!(
        stored(&reopened),
        (
            Some(watermark("first", 1)),
            Some(owner("ada", &[1, 2, 3])),
            None
        ),
        "both blocks reached the disk",
    );
}

#[test]
fn rewriting_one_block_longer_or_shorter_keeps_the_others() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("f.varlit");
    let mut file = Shared::create(&path).expect("create");
    file.write_header_block(&watermark("first", 1))
        .expect("write watermark");
    file.write_header_block(&owner("ada", &[7; 8]))
        .expect("write owner");
    file.write_header_block(&note("middle"))
        .expect("write note");
    let used_three = file.header_slots_used().expect("used");

    // Longer: the entry that was first in the region moves to its end.
    let long = watermark("a considerably longer label than before", u64::MAX);
    file.write_header_block(&long).expect("rewrite longer");
    assert_eq!(
        stored(&file),
        (
            Some(long.clone()),
            Some(owner("ada", &[7; 8])),
            Some(note("middle"))
        ),
    );
    assert!(file.header_slots_used().expect("used") > used_three);

    // Shorter than the original.
    file.write_header_block(&watermark("", 0))
        .expect("rewrite shorter");
    file.write_header_block(&owner("grace hopper", &[]))
        .expect("rewrite the second block");
    let expected = (
        Some(watermark("", 0)),
        Some(owner("grace hopper", &[])),
        Some(note("middle")),
    );
    assert_eq!(stored(&file), expected);
    assert_eq!(
        file.header_slots_used().expect("used") + file.header_slots_free_bytes().expect("free"),
        256,
    );
    drop(file);

    let reopened = Shared::open(&path).expect("open");
    assert_eq!(stored(&reopened), expected, "the rebuilt region verifies");
}

#[test]
fn removing_one_block_keeps_the_others_and_frees_only_its_bytes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("f.varlit");
    let mut file = Shared::create(&path).expect("create");

    file.write_header_block(&owner("ada", &[1, 2]))
        .expect("write owner");
    let owner_only = file.header_slots_used().expect("used");
    file.write_header_block(&watermark("first", 9))
        .expect("write watermark");
    file.write_header_block(&note("kept")).expect("write note");
    let all = file.header_slots_used().expect("used");

    file.remove_header_block::<Watermark>().expect("remove");
    assert_eq!(
        stored(&file),
        (None, Some(owner("ada", &[1, 2])), Some(note("kept")))
    );
    let without_watermark = file.header_slots_used().expect("used");
    assert!(without_watermark < all && without_watermark > owner_only);

    file.remove_header_block::<Note>().expect("remove note");
    assert_eq!(file.header_slots_used().expect("used"), owner_only);
    drop(file);

    let reopened = Shared::open(&path).expect("open");
    assert_eq!(stored(&reopened), (None, Some(owner("ada", &[1, 2])), None));
}

#[test]
fn the_fit_check_counts_the_other_blocks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("f.varlit");
    let mut file = Shared::create(&path).expect("create");

    // On its own this note fits the 256-byte region.
    let big = note(&"n".repeat(180));
    file.write_header_block(&big).expect("fits alone");
    file.remove_header_block::<Note>().expect("remove");

    file.write_header_block(&owner("ada", &[5; 16]))
        .expect("write owner");
    file.write_header_block(&watermark("first", 3))
        .expect("write watermark");
    let used = file.header_slots_used().expect("used");
    drop(file);

    let mut writer = Shared::open_writer(&path).expect("open for write");
    let before = std::fs::read(&path).expect("read file");
    let file = writer.file_mut();
    let err = file
        .write_header_block(&big)
        .expect_err("does not fit next to the others");
    match err {
        Error::LimitExceeded { actual, limit, .. } => {
            assert_eq!(limit, 256);
            assert!(actual > 256, "the total counts the stored blocks: {actual}");
        }
        other => panic!("expected LimitExceeded, got {other:?}"),
    }
    assert_eq!(file.header_slots_used().expect("used"), used);
    assert_eq!(
        stored(file),
        (
            Some(watermark("first", 3)),
            Some(owner("ada", &[5; 16])),
            None
        ),
    );
    assert!(
        std::fs::read(&path).expect("read file") == before,
        "a refused write changes no byte",
    );
    drop(writer);

    // Rewriting a stored block is measured without its own old entry: a
    // value that exactly fills the room left by the other block is accepted.
    let mut writer = Shared::open_writer(&path).expect("open for write");
    let file = writer.file_mut();
    file.remove_header_block::<Watermark>().expect("remove");
    let free = file.header_slots_free_bytes().expect("free");
    file.write_header_block(&note("x")).expect("small note");
    let small = file.header_slots_free_bytes().expect("free");
    let overhead = free - small - 1;
    let exact = note(&"e".repeat(free - overhead));
    file.write_header_block(&exact).expect("fills the region");
    assert_eq!(file.header_slots_free_bytes().expect("free"), 0);
    let one_more = note(&"e".repeat(free - overhead + 1));
    assert!(matches!(
        file.write_header_block(&one_more),
        Err(Error::LimitExceeded { .. })
    ));
    assert_eq!(
        stored(file),
        (None, Some(owner("ada", &[5; 16])), Some(exact.clone()))
    );
    drop(writer);
    let reopened = Shared::open(&path).expect("open");
    assert_eq!(
        stored(&reopened),
        (None, Some(owner("ada", &[5; 16])), Some(exact))
    );
}

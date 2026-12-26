//! The structure of the `header_slots` region is checked, not trusted.
//!
//! The region is a small table the file header reserves: a prefix (version,
//! flags, capacity, bytes used, checksum) and then one framed entry per
//! block. Its checksum can be switched off (`integrity: none`) or recomputed
//! by whoever edits the file, so the fields in front of every slice of the
//! region have to be checked by themselves. Each case here changes one field
//! of a real region and requires a refusal by name, from the reader and from
//! the writer, with the file left as it was.
//!
//! The second half writes and reads regions holding two and sixty-six blocks,
//! where finding an entry's block among the declared ones is a search rather
//! than a comparison.

use std::path::Path;

use varlit::{Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format};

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
}

/// Registered in the format and not in the region.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "variable")]
struct Outsider {
    #[varlit(field_id = 1)]
    value: u64,
}

varlit_format! {
    pub struct Unchecked {
        magic: b"GHSLNONE";
        version: 1;
        endian: little;
        schema_hash: computed;
        header_slots {
            capacity: 256;
            integrity: none;
            blocks: [Watermark, Owner];
        }
        blocks: [Sample, Watermark, Owner, Outsider];
    }
}

varlit_format! {
    pub struct Rolling {
        magic: b"GHSLROLL";
        version: 1;
        endian: little;
        schema_hash: computed;
        header_slots {
            capacity: 256;
            integrity: rolling;
            blocks: [Watermark, Owner];
        }
        blocks: [Sample, Watermark, Owner, Outsider];
    }
}

fn watermark() -> Watermark {
    Watermark {
        label: "first".into(),
        at: 42,
    }
}

fn owner() -> Owner {
    Owner {
        name: "someone".into(),
    }
}

fn read<T: VarlitBlock + VarlitEmpty>(file: &VarlitFile) -> varlit::Result<Option<T>> {
    let mut out = T::empty();
    Ok(file.read_header_block::<T>(&mut out)?.then_some(out))
}

/// Where the region's payload starts in the file: past its magic and length.
fn payload_start(bytes: &[u8]) -> usize {
    bytes
        .windows(4)
        .position(|window| window == b"VHSL")
        .expect("the region is in the file")
        + 8
}

// Offsets inside the payload.
const VERSION: usize = 0;
const FLAGS: usize = 2;
const CAPACITY: usize = 4;
const USED: usize = 8;
const CHECKSUM: usize = 12;
const ENTRIES: usize = 16;
// Offsets inside an entry.
const ENTRY_ID: usize = 0;
const ENTRY_RESERVED: usize = 6;
const ENTRY_LEN: usize = 8;
const ENTRY_HEADER: usize = 12;

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// The region's checksum over its prefix and every entry byte, as a file
/// editor that wanted the region to verify would recompute it.
fn recompute_checksum(bytes: &mut [u8]) {
    let payload = payload_start(bytes);
    let capacity = u32_at(bytes, payload + CAPACITY) as usize;
    let entries = payload + ENTRIES;
    // Bounded by the file, since a case may have changed the capacity field.
    let end = entries.saturating_add(capacity).min(bytes.len());
    let checksum = bytes[payload..payload + CHECKSUM]
        .iter()
        .chain(&bytes[entries..end])
        .fold(2_166_136_261u32, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(16_777_619)
        });
    bytes[payload + CHECKSUM..payload + CHECKSUM + 4].copy_from_slice(&checksum.to_le_bytes());
}

/// A file whose region holds a watermark and an owner, in that order.
fn write_region(spec: FormatSpec, path: &Path) -> varlit::Result<()> {
    let mut file = spec.create(path)?;
    file.push(&Sample { value: 7 })?;
    file.write_header_block(&watermark())?;
    file.write_header_block(&owner())?;
    file.flush()?;
    drop(file);
    let file = spec.open_readonly(path)?;
    assert_eq!(read::<Watermark>(&file)?, Some(watermark()));
    assert_eq!(read::<Owner>(&file)?, Some(owner()));
    Ok(())
}

/// What a reader and a writer make of the file: the error either the open or
/// each use of the region returns. Panics if a use that has to walk the
/// entries accepts the region, or if the region's bytes change.
///
/// `prefix_only` is for the two calls that answer from the prefix alone:
/// they refuse a malformed prefix and have nothing to say about an entry.
fn refusals(spec: FormatSpec, path: &Path, case: &str, prefix_only: bool) -> Vec<(String, Error)> {
    let tampered = std::fs::read(path).unwrap();
    let region = payload_start(&tampered) - 8..payload_start(&tampered) + ENTRIES + 256;
    let mut errors = Vec::new();

    match spec.open_readonly(path) {
        Err(error) => errors.push(("open_readonly".to_string(), error)),
        Ok(file) => {
            for (name, result) in [
                ("read first block", read::<Watermark>(&file).map(drop)),
                ("read second block", read::<Owner>(&file).map(drop)),
            ] {
                match result {
                    Err(error) => errors.push((format!("reader: {name}"), error)),
                    Ok(()) => panic!("{case}: reader: {name} accepted the region"),
                }
            }
            for (name, result) in [
                ("used", file.header_slots_used().map(drop)),
                ("free bytes", file.header_slots_free_bytes().map(drop)),
            ] {
                match result {
                    Err(error) => errors.push((format!("reader: {name}"), error)),
                    Ok(()) if prefix_only => panic!("{case}: reader: {name} accepted the prefix"),
                    Ok(()) => {}
                }
            }
        }
    }
    assert!(
        std::fs::read(path).unwrap() == tampered,
        "{case}: a read-only handle changed the file"
    );

    match spec.open(path) {
        Err(error) => errors.push(("open".to_string(), error)),
        Ok(mut file) => {
            // Opening a writer may update other parts of the header, so the
            // comparison starts from what the open left.
            let opened = std::fs::read(path).unwrap();
            match read::<Watermark>(&file) {
                Err(error) => errors.push(("writer: read".to_string(), error)),
                Ok(_) => panic!("{case}: writer: read accepted the region"),
            }
            match file.write_header_block(&Watermark {
                label: "replacement".into(),
                at: 43,
            }) {
                Err(error) => errors.push(("writer: write".to_string(), error)),
                Ok(()) => panic!("{case}: writer: write accepted the region"),
            }
            match file.remove_header_block::<Owner>() {
                Err(error) => errors.push(("writer: remove".to_string(), error)),
                Ok(()) => panic!("{case}: writer: remove accepted the region"),
            }
            assert!(
                std::fs::read(path).unwrap() == opened,
                "{case}: a refused write changed the file"
            );
        }
    }
    assert!(
        std::fs::read(path).unwrap()[region.clone()] == tampered[region],
        "{case}: the region changed"
    );
    errors
}

/// One change to a valid region and the refusal it must draw.
struct Case {
    name: &'static str,
    /// Whether the change is to the prefix rather than to an entry.
    prefix: bool,
    change: fn(&mut [u8], usize),
    expected: fn(&Error) -> bool,
}

fn malformed(error: &Error) -> bool {
    matches!(error, Error::InvalidCompressionHeader)
}

fn undeclared(error: &Error) -> bool {
    matches!(
        error,
        Error::InvalidCanonicalEncoding("undeclared header slot block")
    )
}

fn duplicate(error: &Error) -> bool {
    matches!(
        error,
        Error::InvalidCanonicalEncoding("duplicate header slot block")
    )
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

/// Where the second entry starts, relative to the payload.
fn second_entry(bytes: &[u8], payload: usize) -> usize {
    let first = payload + ENTRIES;
    ENTRIES + ENTRY_HEADER + u32_at(bytes, first + ENTRY_LEN) as usize
}

const CASES: &[Case] = &[
    Case {
        name: "a version this build does not know",
        prefix: true,
        change: |bytes, payload| put_u16(bytes, payload + VERSION, 2),
        expected: malformed,
    },
    Case {
        name: "a flag this build does not know",
        prefix: true,
        change: |bytes, payload| put_u16(bytes, payload + FLAGS, 0x8000),
        expected: malformed,
    },
    Case {
        name: "a capacity smaller than the declaration",
        prefix: true,
        change: |bytes, payload| put_u32(bytes, payload + CAPACITY, 255),
        expected: malformed,
    },
    Case {
        name: "a capacity larger than the declaration",
        prefix: true,
        change: |bytes, payload| put_u32(bytes, payload + CAPACITY, u32::MAX),
        expected: malformed,
    },
    Case {
        name: "more bytes used than the capacity",
        prefix: true,
        change: |bytes, payload| put_u32(bytes, payload + USED, 257),
        expected: malformed,
    },
    Case {
        name: "bytes used far past the file",
        prefix: true,
        change: |bytes, payload| put_u32(bytes, payload + USED, u32::MAX),
        expected: malformed,
    },
    Case {
        name: "bytes used ending inside an entry header",
        prefix: false,
        change: |bytes, payload| put_u32(bytes, payload + USED, 5),
        expected: malformed,
    },
    Case {
        name: "bytes used ending inside the second entry header",
        prefix: false,
        change: |bytes, payload| {
            let second = second_entry(bytes, payload);
            put_u32(bytes, payload + USED, (second - ENTRIES + 3) as u32)
        },
        expected: malformed,
    },
    Case {
        name: "bytes used ending inside an entry payload",
        prefix: false,
        change: |bytes, payload| {
            let used = u32_at(bytes, payload + USED);
            put_u32(bytes, payload + USED, used - 1)
        },
        expected: malformed,
    },
    Case {
        name: "a reserved word that is not zero",
        prefix: false,
        change: |bytes, payload| put_u16(bytes, payload + ENTRIES + ENTRY_RESERVED, 1),
        expected: malformed,
    },
    Case {
        name: "an entry one byte longer than the bytes used",
        prefix: false,
        change: |bytes, payload| {
            let second = payload + second_entry(bytes, payload);
            let len = u32_at(bytes, second + ENTRY_LEN);
            put_u32(bytes, second + ENTRY_LEN, len + 1)
        },
        expected: malformed,
    },
    Case {
        name: "an entry length of all ones",
        prefix: false,
        change: |bytes, payload| put_u32(bytes, payload + ENTRIES + ENTRY_LEN, u32::MAX),
        expected: malformed,
    },
    Case {
        name: "an entry of a block the region does not declare",
        prefix: false,
        change: |bytes, payload| put_u32(bytes, payload + ENTRIES + ENTRY_ID, Outsider::ID),
        expected: undeclared,
    },
    Case {
        name: "an entry of a block the format does not have",
        prefix: false,
        change: |bytes, payload| put_u32(bytes, payload + ENTRIES + ENTRY_ID, 0x7fff_0000),
        expected: undeclared,
    },
    Case {
        name: "the second declared block listed twice",
        prefix: false,
        change: |bytes, payload| {
            // Both entries now say they are the owner.
            put_u32(bytes, payload + ENTRIES + ENTRY_ID, Owner::ID)
        },
        expected: duplicate,
    },
    Case {
        name: "the first declared block listed twice",
        prefix: false,
        change: |bytes, payload| {
            let second = payload + second_entry(bytes, payload);
            put_u32(bytes, second + ENTRY_ID, Watermark::ID)
        },
        expected: duplicate,
    },
];

fn run_cases(spec: FormatSpec, fix_checksum: bool) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    for (number, case) in CASES.iter().enumerate() {
        let path = directory.path().join(format!("case-{number}.varlit"));
        write_region(spec, &path)?;
        let mut bytes = std::fs::read(&path)?;
        let payload = payload_start(&bytes);
        assert_eq!(u32_at(&bytes, payload + CAPACITY), 256);
        (case.change)(&mut bytes, payload);
        if fix_checksum {
            recompute_checksum(&mut bytes);
        }
        std::fs::write(&path, &bytes)?;

        let errors = refusals(spec, &path, case.name, case.prefix);
        assert!(!errors.is_empty(), "{}", case.name);
        for (step, error) in &errors {
            assert!(
                (case.expected)(error),
                "{}: {step} returned {error:?}",
                case.name
            );
        }
    }
    Ok(())
}

#[test]
fn a_malformed_region_is_refused_when_its_checksum_is_not_consulted() -> varlit::Result<()> {
    run_cases(Unchecked::spec(), false)
}

#[test]
fn a_malformed_region_is_refused_when_its_checksum_was_recomputed() -> varlit::Result<()> {
    run_cases(Rolling::spec(), true)
}

#[test]
fn entries_stored_in_the_other_order_are_both_found() -> varlit::Result<()> {
    for spec in [Unchecked::spec(), Rolling::spec()] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("reordered.varlit");
        write_region(spec, &path)?;
        let mut bytes = std::fs::read(&path)?;
        let payload = payload_start(&bytes);
        let used = u32_at(&bytes, payload + USED) as usize;
        let second = second_entry(&bytes, payload);
        let entries = payload + ENTRIES;
        let first_entry = bytes[entries..payload + second].to_vec();
        let second_entry = bytes[payload + second..entries + used].to_vec();
        bytes[entries..entries + second_entry.len()].copy_from_slice(&second_entry);
        bytes[entries + second_entry.len()..entries + used].copy_from_slice(&first_entry);
        recompute_checksum(&mut bytes);
        std::fs::write(&path, &bytes)?;

        let file = spec.open_readonly(&path)?;
        assert_eq!(read::<Watermark>(&file)?, Some(watermark()));
        assert_eq!(read::<Owner>(&file)?, Some(owner()));
        drop(file);

        // A writer replaces one of them and keeps the other.
        let mut file = spec.open(&path)?;
        file.write_header_block(&Owner {
            name: "someone else".into(),
        })?;
        drop(file);
        let file = spec.open_readonly(&path)?;
        assert_eq!(read::<Watermark>(&file)?, Some(watermark()));
        assert_eq!(
            read::<Owner>(&file)?,
            Some(Owner {
                name: "someone else".into()
            })
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A region with more blocks than one membership word holds
// ---------------------------------------------------------------------------

macro_rules! many_header_blocks {
    ($($name:ident = $id:tt),* $(,)?) => {
        $(
            #[derive(Clone, Debug, PartialEq, VarlitBlock)]
            #[varlit(id = $id, version = 1, kind = "variable")]
            struct $name {
                #[varlit(field_id = 1)]
                value: u32,
            }
        )*

        const MANY_IDS: &[u32] = &[$($id),*];

        /// Writes every block, newest value `base + id`.
        fn write_many(file: &mut VarlitFile, base: u32) -> varlit::Result<()> {
            $( file.write_header_block(&$name { value: base + $id })?; )*
            Ok(())
        }

        /// Every block's value, in declaration order; `None` where absent.
        fn read_many(file: &VarlitFile) -> varlit::Result<Vec<Option<u32>>> {
            Ok(vec![
                $( read::<$name>(file)?.map(|block| block.value), )*
            ])
        }
    };
}

many_header_blocks! {
    H00 = 100,
    H01 = 101,
    H02 = 102,
    H03 = 103,
    H04 = 104,
    H05 = 105,
    H06 = 106,
    H07 = 107,
    H08 = 108,
    H09 = 109,
    H10 = 110,
    H11 = 111,
    H12 = 112,
    H13 = 113,
    H14 = 114,
    H15 = 115,
    H16 = 116,
    H17 = 117,
    H18 = 118,
    H19 = 119,
    H20 = 120,
    H21 = 121,
    H22 = 122,
    H23 = 123,
    H24 = 124,
    H25 = 125,
    H26 = 126,
    H27 = 127,
    H28 = 128,
    H29 = 129,
    H30 = 130,
    H31 = 131,
    H32 = 132,
    H33 = 133,
    H34 = 134,
    H35 = 135,
    H36 = 136,
    H37 = 137,
    H38 = 138,
    H39 = 139,
    H40 = 140,
    H41 = 141,
    H42 = 142,
    H43 = 143,
    H44 = 144,
    H45 = 145,
    H46 = 146,
    H47 = 147,
    H48 = 148,
    H49 = 149,
    H50 = 150,
    H51 = 151,
    H52 = 152,
    H53 = 153,
    H54 = 154,
    H55 = 155,
    H56 = 156,
    H57 = 157,
    H58 = 158,
    H59 = 159,
    H60 = 160,
    H61 = 161,
    H62 = 162,
    H63 = 163,
    H64 = 164,
    H65 = 165,
}

varlit_format! {
    pub struct Many {
        magic: b"GHSLMANY";
        version: 1;
        endian: little;
        schema_hash: computed;
        header_slots {
            capacity: 4096;
            integrity: rolling;
            blocks: [
                H00, H01, H02, H03, H04, H05, H06, H07, H08, H09, H10, H11, H12, H13,
                H14, H15, H16, H17, H18, H19, H20, H21, H22, H23, H24, H25, H26, H27,
                H28, H29, H30, H31, H32, H33, H34, H35, H36, H37, H38, H39, H40, H41,
                H42, H43, H44, H45, H46, H47, H48, H49, H50, H51, H52, H53, H54, H55,
                H56, H57, H58, H59, H60, H61, H62, H63, H64, H65
            ];
        }
        blocks: [
            Sample,
            H00, H01, H02, H03, H04, H05, H06, H07, H08, H09, H10, H11, H12, H13,
            H14, H15, H16, H17, H18, H19, H20, H21, H22, H23, H24, H25, H26, H27,
            H28, H29, H30, H31, H32, H33, H34, H35, H36, H37, H38, H39, H40, H41,
            H42, H43, H44, H45, H46, H47, H48, H49, H50, H51, H52, H53, H54, H55,
            H56, H57, H58, H59, H60, H61, H62, H63, H64, H65
        ];
    }
}

fn expected_many(base: u32) -> Vec<Option<u32>> {
    MANY_IDS.iter().map(|id| Some(base + id)).collect()
}

#[test]
fn sixty_six_header_blocks_are_written_read_and_rewritten() -> varlit::Result<()> {
    assert_eq!(MANY_IDS.len(), 66);
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("many.varlit");
    let mut file = Many::spec().create(&path)?;
    file.push(&Sample { value: 1 })?;
    assert_eq!(read_many(&file)?, vec![None; 66]);
    write_many(&mut file, 0)?;
    assert_eq!(read_many(&file)?, expected_many(0));
    file.flush()?;
    drop(file);

    let file = Many::spec().open_readonly(&path)?;
    assert_eq!(read_many(&file)?, expected_many(0));
    let used = file.header_slots_used()?;
    drop(file);

    // Rewriting one block past the sixty-fourth and one before it changes
    // those two and leaves the rest, without using more of the region.
    let mut file = Many::spec().open(&path)?;
    file.write_header_block(&H65 { value: 9065 })?;
    file.write_header_block(&H03 { value: 9003 })?;
    assert_eq!(file.header_slots_used()?, used);
    drop(file);
    let mut expected = expected_many(0);
    expected[65] = Some(9065);
    expected[3] = Some(9003);
    let file = Many::spec().open_readonly(&path)?;
    assert_eq!(read_many(&file)?, expected);
    Ok(())
}

#[test]
fn a_block_past_the_sixty_fourth_listed_twice_is_refused() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    for (name, twice, overwritten) in [
        ("the last block", H65::ID, H64::ID),
        ("the sixty-fifth block", H64::ID, H65::ID),
        ("a block in the first word", H10::ID, H65::ID),
    ] {
        let path = directory.path().join(format!("many-twice-{twice}.varlit"));
        let mut file = Many::spec().create(&path)?;
        write_many(&mut file, 0)?;
        file.flush()?;
        drop(file);

        // Relabel the entry of `overwritten` as a second entry of `twice`.
        // Every entry here has the same shape, so only the id changes.
        let mut bytes = std::fs::read(&path)?;
        let payload = payload_start(&bytes);
        let used = u32_at(&bytes, payload + USED) as usize;
        let mut at = payload + ENTRIES;
        let mut relabelled = false;
        while at < payload + ENTRIES + used {
            if u32_at(&bytes, at + ENTRY_ID) == overwritten {
                put_u32(&mut bytes, at + ENTRY_ID, twice);
                relabelled = true;
            }
            at += ENTRY_HEADER + u32_at(&bytes, at + ENTRY_LEN) as usize;
        }
        assert!(relabelled, "{name}");
        recompute_checksum(&mut bytes);
        std::fs::write(&path, &bytes)?;

        let file = Many::spec().open_readonly(&path)?;
        for result in [
            read::<H00>(&file).map(drop),
            read::<H10>(&file).map(drop),
            read::<H64>(&file).map(drop),
            read::<H65>(&file).map(drop),
        ] {
            assert!(
                matches!(&result, Err(error) if duplicate(error)),
                "{name}: {result:?}"
            );
        }
        drop(file);
        let mut file = Many::spec().open(&path)?;
        let before = std::fs::read(&path)?;
        let result = file.write_header_block(&H00 { value: 1 });
        assert!(
            matches!(&result, Err(error) if duplicate(error)),
            "{name}: {result:?}"
        );
        drop(file);
        assert!(std::fs::read(&path)? == before, "{name}: the file changed");
    }
    Ok(())
}

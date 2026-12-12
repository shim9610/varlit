//! A keyed-storage file written by varlit 0.13.1 is read and continued by
//! this build.
//!
//! `fixtures/v0.13.1/keyed.varlit` was written by the published 0.13.1 crate
//! from the declaration in `support/compat_0_13_1.rs` (the generator is in
//! `fixtures/v0.13.1/README.md`). This build must compute the schema hash
//! 0.13.1 computed, find every keyed record in keyed storage under the
//! checks an open makes of the stored state, and write to the same file.

#![cfg(feature = "integrity")]

#[path = "support/compat_0_13_1.rs"]
mod formats;
#[path = "support/pages.rs"]
mod pages;

use std::path::{Path, PathBuf};

use formats::{ACCOUNTS, Account, Compat, Rate, VISITS, Visit, account, rate, removed};
use varlit::VarlitEmpty;

/// The schema hash 0.13.1 computed for the declaration (the generator
/// prints it).
const HASH_0_13_1: u64 = 0x5dec_76e5_7709_44d4;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0.13.1")
        .join(format!("{}.varlit", formats::NAME))
}

fn visits() -> Vec<Visit> {
    let mut visits = Vec::new();
    for round in 0..2 {
        for id in (0..ACCOUNTS).filter(|id| id % 50 == 49) {
            visits.push(Visit {
                at: round * 1000 + id,
            });
        }
    }
    visits.extend((0..VISITS).map(|at| Visit { at }));
    visits
}

#[test]
fn the_declaration_hashes_as_0_13_1_hashed_it() {
    assert_eq!(Compat::spec().schema_hash(), HASH_0_13_1);
    assert_eq!(Compat::spec().computed_schema_hash(), HASH_0_13_1);
}

#[test]
fn a_keyed_storage_file_is_read_and_continued() -> varlit::Result<()> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("compat.varlit");
    std::fs::copy(fixture(), &path).expect("copy the fixture");
    let live = (0..ACCOUNTS).filter(|id| !removed(*id)).count() as u64;

    {
        let reader = Compat::open_reader(&path)?;
        let mut out = Account::empty();
        for id in 0..ACCOUNTS {
            let found = reader.get_account(&id, &mut out)?;
            assert_eq!(found, !removed(id), "account {id}");
            if found {
                assert_eq!(out, account(id, 1));
            }
        }
        let mut cell = Rate::empty();
        let mut seen = 0u64;
        let visited = reader.range_rate(.., &mut cell, &mut |rate_read| {
            assert_eq!(*rate_read, rate(rate_read.from, rate_read.to));
            seen += 1;
            Ok(true)
        })?;
        assert_eq!((visited, seen), (144, 144));
        assert_eq!(reader.keyed_storage_stats()?.keys, live + 144);
        assert_eq!(
            crate::pages::all_blocks!(reader.inner(), Visit)?.0,
            visits()
        );
    }

    // This build's writer continues the 0.13.1 file.
    {
        let mut writer = Compat::open_writer(&path)?;
        writer.put_account(&account(0, 2))?;
        writer.put_account(&account(ACCOUNTS, 2))?;
        assert!(writer.remove_account(&1)?);
        writer.put_rate(&Rate {
            from: 0,
            to: 0,
            value: 7,
        })?;
        writer.push_visit(&Visit { at: u64::MAX })?;
        writer.sync()?;
    }
    let reader = Compat::open_reader(&path)?;
    let mut out = Account::empty();
    assert!(reader.get_account(&0, &mut out)?);
    assert_eq!(out, account(0, 2));
    assert!(reader.get_account(&ACCOUNTS, &mut out)?);
    assert_eq!(out, account(ACCOUNTS, 2));
    assert!(!reader.get_account(&1, &mut out)?);
    assert!(reader.get_account(&2, &mut out)?);
    assert_eq!(out, account(2, 1));
    let mut cell = Rate::empty();
    assert!(reader.get_rate(&(0, 0), &mut cell)?);
    assert_eq!(cell.value, 7);
    assert_eq!(reader.keyed_storage_stats()?.keys, live + 144);
    let mut all = visits();
    all.push(Visit { at: u64::MAX });
    assert_eq!(crate::pages::all_blocks!(reader.inner(), Visit)?.0, all);
    Ok(())
}

/// Where the ring record's payload starts: at the first of its two header
/// slots.
fn ring_base(bytes: &[u8]) -> usize {
    let slots: Vec<usize> = (0..bytes.len() - 4)
        .filter(|&at| &bytes[at..at + 4] == b"VRNG")
        .collect();
    assert_eq!(slots.len(), 2, "one ring of two header slots");
    assert_eq!(slots[1] - slots[0], 128);
    slots[0]
}

fn accounts_of(path: &Path) -> varlit::Result<Vec<Option<Account>>> {
    let reader = Compat::open_reader(path)?;
    let mut out = Account::empty();
    (0..ACCOUNTS)
        .map(|id| Ok(reader.get_account(&id, &mut out)?.then(|| out.clone())))
        .collect()
}

/// A crash after a publication's barrier that loses only the ring header
/// leaves the publication in the ring's frames. A writer that opens the file
/// adopts it before its first read, and a reader opened after that writer
/// shows it, in a 0.13.1 file and in one this build creates. A writer that
/// showed the publication before until its first write would hand back
/// values the ring had already replaced, and a value read and written back
/// would undo the adopted publication's change to it.
#[test]
fn a_writer_reads_the_publication_its_open_adopts() -> varlit::Result<()> {
    for created in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("adopted.varlit");
        if created {
            formats::write(&path)?;
        } else {
            std::fs::copy(fixture(), &path).expect("copy the fixture");
        }
        let before = std::fs::read(&path)?;
        let mut writer = Compat::open_writer(&path)?;
        for id in 0..ACCOUNTS {
            writer.put_account(&account(id, 3))?;
        }
        writer.sync()?;
        drop(writer);
        let mut crashed = std::fs::read(&path)?;
        let base = ring_base(&crashed);
        assert_eq!(base, ring_base(&before), "created {created}");
        crashed[base..base + 256].copy_from_slice(&before[base..base + 256]);
        std::fs::write(&path, &crashed)?;
        // A reader alone shows what the ring header names.
        assert_eq!(
            accounts_of(&path)?[5],
            Some(account(5, 1)),
            "created {created}"
        );

        let writer = Compat::open_writer(&path)?;
        let mut out = Account::empty();
        for id in (0..ACCOUNTS).filter(|id| id % 7 == 5) {
            assert!(writer.get_account(&id, &mut out)?, "created {created}");
            assert_eq!(out, account(id, 3), "created {created}, account {id}");
        }
        let expected: Vec<Option<Account>> = (0..ACCOUNTS).map(|id| Some(account(id, 3))).collect();
        assert_eq!(accounts_of(&path)?, expected, "created {created}");
        drop(writer);
        assert_eq!(accounts_of(&path)?, expected, "created {created}");
    }
    Ok(())
}

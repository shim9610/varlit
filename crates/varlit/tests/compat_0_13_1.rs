//! A keyed-storage file written by varlit 0.13.1 is read and continued by
//! this build.
//!
//! `fixtures/v0.13.1/keyed.varlit` was written by the published 0.13.1 crate
//! from the declaration in `support/compat_0_13_1.rs` (the generator is in
//! `fixtures/v0.13.1/README.md`). The declaration names no per-block keyed
//! placement, so this build must compute the schema hash 0.13.1 computed,
//! find every keyed record in keyed storage, and write to the same file.

#[path = "support/compat_0_13_1.rs"]
mod formats;
#[path = "support/pages.rs"]
mod pages;
#[path = "support/ring_frames.rs"]
mod ring_frames;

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

    // The declaration names no log storage, so a new file of it would keep
    // its log in a region; the 0.13.1 file opens with the append log it has.
    assert!(Compat::spec().log_region_by_default());
    {
        let reader = Compat::open_reader(&path)?;
        assert_eq!(
            reader.inner().spec().log_storage(),
            varlit::LogStorage::Linear
        );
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
    // Continued, it is still a file of the append log.
    assert_eq!(
        reader.inner().spec().log_storage(),
        varlit::LogStorage::Linear
    );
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

/// The bytes the declaration gives the ring (`ring_bytes`).
const RING_BYTES: usize = 131_072;

/// Puts every account again with the values of `round`, in one
/// publication: more pages than one frame of the ring holds.
fn put_round(writer: &mut formats::CompatWriter, round: u64) -> varlit::Result<()> {
    for id in 0..ACCOUNTS {
        writer.put_account(&account(id, round))?;
    }
    writer.sync().map(|_| ())
}

fn accounts_of(path: &Path) -> varlit::Result<Vec<Option<Account>>> {
    let reader = Compat::open_reader(path)?;
    let mut out = Account::empty();
    (0..ACCOUNTS)
        .map(|id| Ok(reader.get_account(&id, &mut out)?.then(|| out.clone())))
        .collect()
}

/// The ring of a 0.13.1 file has header version 2: every frame is checked
/// alone. This build keeps the file that way when it writes to it, so that
/// 0.13.1 still reads it: every header it writes says version 2 and every
/// frame stores the CRC32 of its own bytes, no session number and no chain.
/// A publication whose header did not reach the disk is recovered from
/// those frames, by the rule of version 2. Such a ring stays exposed to
/// frames of two writers passing for one publication (issue #111,
/// `docs/known-limitations.md`); a file this build creates from the same
/// declaration has a ring of version 4, which 0.13.1 refuses.
#[test]
fn the_ring_of_a_0_13_1_file_keeps_its_version_and_its_rule() -> varlit::Result<()> {
    use ring_frames::{FRAME_COMMIT, Ring, VERSION_DIGESTED, VERSION_SEPARATE};
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("compat.varlit");
    std::fs::copy(fixture(), &path).expect("copy the fixture");
    let before = std::fs::read(&path)?;
    let ring = Ring::find(&before, RING_BYTES);
    let old = ring.header(&before);
    assert!(
        ring.slots(&before)
            .iter()
            .all(|slot| slot.version == VERSION_SEPARATE)
    );

    let mut writer = Compat::open_writer(&path)?;
    put_round(&mut writer, 3)?;
    let after = std::fs::read(&path)?;
    drop(writer);
    for file in [&after, &std::fs::read(&path)?] {
        let slots = ring.slots(file);
        assert!(slots.iter().all(|slot| slot.version == VERSION_SEPARATE));
        assert!(ring.believed_by_0_13(file));
    }
    let new = ring.header(&after);
    assert_eq!(new.published, old.published + 1);
    // The publication's frames: several, each checked alone.
    let frames = ring.frames(&after, old.head, new.published);
    assert!(frames.len() >= 2, "{frames:?}");
    assert!(frames.last().unwrap().flags & FRAME_COMMIT != 0);
    for frame in &frames {
        assert_eq!(
            frame.stored_crc(&after),
            frame.crc_alone(&after),
            "{frame:?}"
        );
    }
    let expected: Vec<Option<Account>> = (0..ACCOUNTS).map(|id| Some(account(id, 3))).collect();
    assert_eq!(accounts_of(&path)?, expected);

    // The file a crash after the publication's barrier leaves: its frames
    // are whole and the header that names it did not arrive. A reader shows
    // the publication before; the writer that opens the file recovers the
    // publication from its frames, by the rule of version 2.
    let mut crashed = after.clone();
    let slots = ring.base..ring.base + 256;
    crashed[slots.clone()].copy_from_slice(&before[slots]);
    let unconfirmed = dir.path().join("unconfirmed.varlit");
    std::fs::write(&unconfirmed, &crashed)?;
    let shown = accounts_of(&unconfirmed)?;
    for id in (0..ACCOUNTS).filter(|id| !removed(*id)) {
        assert_eq!(shown[id as usize], Some(account(id, 1)), "account {id}");
    }
    let mut writer = Compat::open_writer(&unconfirmed)?;
    writer.put_account(&account(0, 4))?;
    writer.sync()?;
    drop(writer);
    let found = accounts_of(&unconfirmed)?;
    assert_eq!(found[0], Some(account(0, 4)));
    for id in 1..ACCOUNTS {
        assert_eq!(found[id as usize], Some(account(id, 3)), "account {id}");
    }
    let recovered = std::fs::read(&unconfirmed)?;
    assert!(
        ring.slots(&recovered)
            .iter()
            .all(|slot| slot.version == VERSION_SEPARATE)
    );

    // The same declaration and the same writes in a file this build
    // creates: a ring of version 4, whose frames are chained and checked
    // over the digest of their bodies.
    let created = dir.path().join("created.varlit");
    formats::write(&created)?;
    let before = std::fs::read(&created)?;
    let ring = Ring::find(&before, RING_BYTES);
    let old = ring.header(&before);
    let mut writer = Compat::open_writer(&created)?;
    put_round(&mut writer, 3)?;
    let after = std::fs::read(&created)?;
    drop(writer);
    for file in [&before, &after] {
        let slots = ring.slots(file);
        assert!(slots.iter().all(|slot| slot.version == VERSION_DIGESTED));
        assert!(!ring.believed_by_0_13(file));
    }
    let frames = ring.frames(&after, old.head, old.published + 1);
    assert!(frames.len() >= 2, "{frames:?}");
    assert_eq!(
        frames[0].stored_crc(&after),
        frames[0].check_v4(&after, None)
    );
    for pair in frames.windows(2) {
        let link = pair[0].stored_crc(&after);
        assert_eq!(
            pair[1].stored_crc(&after),
            pair[1].check_v4(&after, Some(link))
        );
    }
    Ok(())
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
    use ring_frames::Ring;
    for created in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("adopted.varlit");
        if created {
            formats::write(&path)?;
        } else {
            std::fs::copy(fixture(), &path).expect("copy the fixture");
        }
        let before = std::fs::read(&path)?;
        let ring = Ring::find(&before, RING_BYTES);
        let mut writer = Compat::open_writer(&path)?;
        put_round(&mut writer, 3)?;
        drop(writer);
        let mut crashed = std::fs::read(&path)?;
        let slots = ring.base..ring.base + 256;
        crashed[slots.clone()].copy_from_slice(&before[slots]);
        std::fs::write(&path, &crashed)?;
        // A reader alone shows what the ring header names.
        let shown = accounts_of(&path)?;
        assert_eq!(shown[5], Some(account(5, 1)), "created {created}");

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

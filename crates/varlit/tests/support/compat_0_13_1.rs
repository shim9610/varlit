//! The keyed-storage format and records shared by the 0.13.1 fixture
//! generator and the test that reads its file with the current build.
//!
//! This file compiles against varlit 0.13.1 and against the current crate:
//! the generator (see `tests/fixtures/v0.13.1/README.md`) includes it to
//! write the file, and `tests/compat_0_13_1.rs` includes it to read it. A
//! change here that 0.13.1 cannot compile breaks regenerating the fixture,
//! and a change to the declaration or to the records needs it regenerated.

#![allow(dead_code)]

/// Accounts put, and how many of them are removed again.
pub const ACCOUNTS: u64 = 120;
pub const REMOVED_EVERY: u64 = 7;
pub const VISITS: u64 = 40;

::varlit::varlit_format! {
    pub format Compat {
        magic: b"CMPKEYED";
        version: 1;
        schema_hash: computed;
        integrity: crc32;
        keyed_storage: in_place(free_space = 3%);
        ring_bytes: 131_072;
        blocks {
            variable Account(id = 1, key = [id]) {
                id: u64,
                owner: String,
                history: Vec<u32>,
            }
            fixed Rate(id = 2, key = [from, to]) {
                from: u16,
                to: u16,
                value: u64,
            }
            fixed Visit(id = 3) {
                at: u64,
            }
        }
    }
}

pub const NAME: &str = "keyed";

pub fn account(id: u64, round: u64) -> Account {
    Account {
        id,
        owner: format!("owner-{id}-{round}"),
        history: (0..(id * 13 + round * 5) % 90)
            .map(|n| (id * 31 + n + round) as u32)
            .collect(),
    }
}

pub fn rate(from: u16, to: u16) -> Rate {
    Rate {
        from,
        to,
        value: u64::from(from) * 1000 + u64::from(to),
    }
}

pub fn removed(id: u64) -> bool {
    id % REMOVED_EVERY == 3
}

/// Writes the fixture: every account put twice (the second value replaces
/// the first), some removed, a grid of rates, and unkeyed visits appended
/// to the log between them, published in several rounds.
pub fn write(path: &std::path::Path) -> ::varlit::Result<()> {
    let mut writer = Compat::create_writer(path)?;
    for round in 0..2 {
        for id in 0..ACCOUNTS {
            writer.put_account(&account(id, round))?;
            if id % 50 == 49 {
                writer.push_visit(&Visit {
                    at: round * 1000 + id,
                })?;
                writer.sync()?;
            }
        }
    }
    for id in (0..ACCOUNTS).filter(|id| removed(*id)) {
        writer.remove_account(&id)?;
    }
    for from in 0..12u16 {
        for to in 0..12u16 {
            writer.put_rate(&rate(from, to))?;
        }
    }
    for at in 0..VISITS {
        writer.push_visit(&Visit { at })?;
    }
    writer.sync()?;
    Ok(())
}

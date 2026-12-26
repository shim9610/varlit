//! What a writer finds in the lock marker beside its file: a marker of a
//! writer that died, one cut short while it was written, or anything else.
//!
//! The first byte picks the policy, the second the kind of marker, the third
//! its process and age; the rest is where it is cut or its content. Under
//! any policy a refusal leaves the marker and the file as they were, and a
//! marker is taken over only when it says what the policy asks for, or is
//! part of a marker as its writer writes it.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use varlit::{Error, VarlitFile, WriterLockBreakPolicy, clear_stale_writer_lock};

use crate::{FuzzNativeFormat, FuzzPoint};

const MAGIC: &str = "varve-lock-v1";
const LABELS: [&str; 4] = [MAGIC, "pid=", "created_unix_ms=", "target="];
/// A process id no system gives out.
const ABSENT: u32 = i32::MAX as u32;
const HOUR: Duration = Duration::from_secs(3600);

/// A valid file with one record.
fn pristine() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let path = dir.path().join("pristine.varlit");
        let mut file = VarlitFile::create(FuzzNativeFormat::spec(), &path).expect("create");
        file.push(&FuzzPoint { x: 1, y: 2 }).expect("push");
        file.flush().expect("commit");
        file.close().expect("close");
        std::fs::read(&path).expect("read")
    })
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as u64)
}

/// Whether `line` is the marker's line `at`, whole.
fn whole(at: usize, line: &[u8]) -> bool {
    let Some(value) = line.strip_prefix(LABELS[at].as_bytes()) else {
        return false;
    };
    match at {
        0 => value.is_empty(),
        1 | 2 => {
            let value = value.strip_prefix(b"+").unwrap_or(value);
            !value.is_empty() && value.iter().all(u8::is_ascii_digit)
        }
        _ => !value.is_empty(),
    }
}

/// Whether `bytes` are a marker the crash of its writer cut short: its first
/// bytes, then zeros, or zeros and then its last bytes.
fn part_of_a_marker(bytes: &[u8]) -> bool {
    let trailing = bytes.iter().rev().take_while(|byte| **byte == 0).count();
    let head = &bytes[..bytes.len() - trailing];
    let pieces: Vec<&[u8]> = head.split(|byte| *byte == b'\n').collect();
    if let Some((last, lines)) = pieces.split_last()
        && lines.len() < 4
        && !head.contains(&0)
        && lines.iter().enumerate().all(|(at, line)| whole(at, line))
    {
        let label = LABELS[lines.len()].as_bytes();
        let digit = |byte: &u8| byte.is_ascii_digit() || *byte == b'+';
        if label.starts_with(last)
            || last
                .strip_prefix(label)
                .is_some_and(|value| lines.len() == 3 || value.iter().all(digit))
        {
            return true;
        }
    }
    let leading = bytes.iter().take_while(|byte| **byte == 0).count();
    let tail = &bytes[leading..];
    let Some((b'\n', tail)) = tail.split_last() else {
        return false;
    };
    let lines: Vec<&[u8]> = tail.split(|byte| *byte == b'\n').collect();
    // The line the zeros cut into is any, those after it whole.
    leading > 0
        && !tail.contains(&0)
        && lines.len() <= 4
        && lines[1..]
            .iter()
            .enumerate()
            .all(|(at, line)| whole(5 - lines.len() + at, line))
}

fn marker_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

/// The seeds of the corpus: a marker of each kind under each policy.
pub fn seeds() -> Vec<(String, Vec<u8>)> {
    let mut seeds = Vec::new();
    for policy in [0, 1, 6, 7] {
        for kind in 0..6 {
            for clear in [0, 128] {
                seeds.push((
                    format!("policy-{policy}-kind-{kind}-clear-{clear}"),
                    vec![policy, kind | clear, 13, 30 + policy, b'x'],
                ));
            }
        }
    }
    seeds
}

/// What became of the marker, for the tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Held,
    Refused,
    Malformed,
    TakenOver,
}

pub fn run(data: &[u8]) -> Option<Outcome> {
    let (&[policy, kind, fields], rest) = data.split_first_chunk::<3>()?;
    let dir = tempfile::tempdir().ok()?;
    let path = dir.path().join("locked.varlit");
    let spec = FuzzNativeFormat::spec();
    std::fs::write(&path, pristine()).ok()?;

    let own = std::process::id();
    let pid = match fields & 3 {
        0 => own,
        1 => ABSENT,
        2 => 0,
        _ => u32::from(rest.first().copied().unwrap_or(1)) << 8 | 1,
    };
    let created = match fields >> 2 & 3 {
        0 => 0,
        1 => now_ms(),
        2 => u64::MAX,
        _ => now_ms().saturating_sub(2 * 3_600_000),
    };
    let sign = if fields & 16 == 0 { "" } else { "+" };
    let body = format!(
        "{MAGIC}\npid={sign}{pid}\ncreated_unix_ms={created}\ntarget={}\n",
        path.display()
    )
    .into_bytes();
    let first = rest.first().copied().unwrap_or(0);
    let cut = usize::from(first) % (body.len() + 1);
    let written = (kind & 127) % 6;
    let marker = match written {
        // Whole.
        0 => body.clone(),
        // Its first bytes, with zeros to its length or a few.
        1 | 2 => {
            let mut marker = body[..cut].to_vec();
            let to = if written == 1 { cut } else { body.len() };
            marker.resize(to, 0);
            marker
        }
        // Zeros where its first bytes would be.
        3 => {
            let mut marker = body.clone();
            marker[..cut].fill(0);
            marker
        }
        // Bytes of the input over it.
        4 => {
            let mut marker = body.clone();
            for change in rest.chunks_exact(2) {
                let at = usize::from(change[0]) % marker.len();
                marker[at] = change[1];
            }
            marker
        }
        // Any content at all, some of it longer than a marker may be.
        _ => rest.repeat(if fields & 32 == 0 { 1 } else { 4096 }),
    };
    let lock = marker_path(&path);
    std::fs::write(&lock, &marker).ok()?;

    let policy_age = match policy >> 2 & 3 {
        0 => Duration::ZERO,
        1 | 2 => HOUR,
        _ => Duration::MAX,
    };
    let (policy, needs_absent, needs_age) = match policy & 3 {
        0 => (WriterLockBreakPolicy::Refuse, false, None),
        1 => (WriterLockBreakPolicy::BreakIfProcessAbsent, true, None),
        2 => (
            WriterLockBreakPolicy::BreakIfOlderThan(policy_age),
            false,
            Some(policy_age),
        ),
        _ => (
            WriterLockBreakPolicy::BreakIfProcessAbsentAndOlderThan(policy_age),
            true,
            Some(policy_age),
        ),
    };

    let inspected = VarlitFile::inspect_writer_lock(&path);
    let info = match &inspected {
        Ok(None) => {
            assert!(
                marker.is_empty(),
                "a marker with content is reported absent"
            );
            None
        }
        Ok(Some(info)) => {
            assert!(marker.starts_with(MAGIC.as_bytes()));
            Some(info)
        }
        Err(Error::WriterLockMalformed(_)) => None,
        Err(error) => panic!("inspecting a marker failed otherwise: {error}"),
    };
    if written == 0 {
        let info = info.expect("a whole marker is read");
        assert_eq!((info.process_id, info.created_unix_ms), (pid, created));
        assert_eq!((&info.path, &info.target_path), (&lock, &path));
    }

    // A reader takes no lock and looks at no marker.
    VarlitFile::open_readonly(spec, &path).expect("a reader opens beside any marker");
    let clear = kind & 128 != 0;
    let opened = if clear {
        clear_stale_writer_lock(&path, policy).map(|()| None)
    } else {
        VarlitFile::open_with_lock_policy(spec, &path, policy).map(Some)
    };
    match opened {
        Err(error) => {
            assert!(
                !marker.is_empty(),
                "an empty marker refused a writer: {error}"
            );
            assert!(
                std::fs::read(&lock).is_ok_and(|now| now == marker),
                "a refusal changed the marker: {error}"
            );
            assert!(std::fs::read(&path).is_ok_and(|now| now == pristine()));
            match error {
                Error::WriterLockHeld(_) => {
                    assert_eq!(policy, WriterLockBreakPolicy::Refuse);
                    Some(Outcome::Held)
                }
                Error::WriterLockBreakRefused(_) => {
                    let info = info.expect("only a marker that is read is refused by its content");
                    let older = needs_age.is_none_or(|age| {
                        u128::from(now_ms().saturating_sub(info.created_unix_ms)) >= age.as_millis()
                    });
                    assert!(
                        needs_absent && info.process_id != ABSENT || !older,
                        "a marker the policy covers was refused"
                    );
                    Some(Outcome::Refused)
                }
                Error::WriterLockMalformed(_) => {
                    assert!(inspected.is_err());
                    assert!(
                        !(1..=3).contains(&written),
                        "a marker cut short is not taken over"
                    );
                    Some(Outcome::Malformed)
                }
                error => panic!("a marker refused a writer otherwise: {error}"),
            }
        }
        Ok(file) => {
            if !marker.is_empty() {
                assert_ne!(policy, WriterLockBreakPolicy::Refuse);
                match info {
                    Some(info) => {
                        assert!(!needs_absent || info.process_id != own, "a live writer's");
                        let age = now_ms().saturating_sub(info.created_unix_ms);
                        assert!(needs_age.is_none_or(|least| u128::from(age) >= least.as_millis()));
                    }
                    None => assert!(
                        part_of_a_marker(&marker),
                        "a marker no varlit writer left was removed"
                    ),
                }
            }
            if let Some(mut file) = file {
                let held = VarlitFile::inspect_writer_lock(&path);
                assert!(matches!(held, Ok(Some(info)) if info.process_id == own));
                assert!(VarlitFile::open(spec, &path).is_err(), "two writers");
                file.push(&FuzzPoint { x: 3, y: 4 }).expect("push");
                file.flush().expect("commit");
                file.close().expect("close");
            }
            assert!(
                matches!(VarlitFile::inspect_writer_lock(&path), Ok(None)),
                "a released marker names a writer"
            );
            let file = VarlitFile::open(spec, &path).expect("the file opens after a release");
            let mut points = Vec::<FuzzPoint>::new();
            file.decode_blocks_into(&mut points).expect("a read");
            assert_eq!(points.len(), if clear { 1 } else { 2 });
            Some(Outcome::TakenOver)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_policy_and_kind_of_marker_gives_its_outcome() {
        for clear in [0, 128] {
            // A whole marker of this process, two hours old.
            assert_eq!(run(&[0, clear, 12]), Some(Outcome::Held));
            assert_eq!(run(&[1, clear, 12]), Some(Outcome::Refused));
            assert_eq!(run(&[2 | 4, clear, 12]), Some(Outcome::TakenOver));
            assert_eq!(run(&[2 | 4, clear, 4]), Some(Outcome::Refused));
            assert_eq!(run(&[3 | 4, clear, 13]), Some(Outcome::TakenOver));
            // Cut short at every byte, three ways.
            for kind in 1..=3 {
                for cut in 0..=90 {
                    run(&[1, kind | clear, 0, cut]);
                }
            }
            assert_eq!(run(&[1, 1 | clear, 0, 20]), Some(Outcome::TakenOver));
            // Not a marker, and one too long to be.
            assert_eq!(run(&[1, 5 | clear, 0, b'x']), Some(Outcome::Malformed));
            assert_eq!(
                run(&[
                    1,
                    5 | clear,
                    32,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0
                ]),
                Some(Outcome::Malformed)
            );
        }
    }
}

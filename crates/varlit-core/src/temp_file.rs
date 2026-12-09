//! Private temporary files, created with the standard library alone.
//!
//! Two shapes are needed. Scratch (`SpillFile`) wants an anonymous file: no
//! name stays in the directory while it is used, and the storage is returned
//! when the handle closes, however the process ends. The adapter toolkit
//! wants a named file another program can open by path, removed when its
//! last owner drops the [`TempPath`] guard.
//!
//! Names are a fixed prefix, a fixed-length hexadecimal tag and an optional
//! extension, built in a stack buffer. Files are always created with
//! `create_new` (`O_CREAT | O_EXCL` / `CREATE_NEW`), so an existing entry of
//! any kind, a symlink included, is never opened or followed: the attempt
//! fails with `AlreadyExists` and the next tag is tried, up to
//! [`MAX_ATTEMPTS`] times.
use std::{
    fs::{self, File, OpenOptions},
    hash::{BuildHasher, RandomState},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Tags tried before creation gives up with `AlreadyExists`.
const MAX_ATTEMPTS: u32 = 1024;
/// Hexadecimal digits in a tag: one 64-bit value.
const TAG_LEN: usize = 16;
/// Longest name assembled: prefix, tag, `.` and an extension of at most 32
/// bytes (the adapter's limit) fit with room to spare.
const NAME_CAPACITY: usize = 96;
/// Name prefix of an anonymous file that briefly has a name (the fallback
/// where the directory cannot hold an unnamed file).
const ANONYMOUS_PREFIX: &str = ".varlit-tmp-";
/// Name prefix of the adapter toolkit's input files.
pub(crate) const ADAPTER_INPUT_PREFIX: &str = "varlit-adapter-input-";

#[cfg(windows)]
const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;
#[cfg(windows)]
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

type Tag = [u8; TAG_LEN];

/// A fresh tag. Uniqueness, not secrecy, is the goal: the process id, a
/// per-process counter and the wall clock are hashed under the randomly keyed
/// `RandomState`, so two processes, two calls and two runs differ, and
/// `create_new` catches the rare collision that remains.
fn fresh_tag() -> Tag {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let value = RandomState::new().hash_one((std::process::id(), counter, nanos));
    hex_tag(value)
}

fn hex_tag(value: u64) -> Tag {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut tag = [0u8; TAG_LEN];
    let (pairs, _) = tag.as_chunks_mut::<2>();
    for (pair, byte) in pairs.iter_mut().zip(value.to_be_bytes()) {
        *pair = [
            DIGITS[usize::from(byte >> 4)],
            DIGITS[usize::from(byte & 0x0f)],
        ];
    }
    tag
}

/// Writes `prefix`, `tag` and, when given, `.extension` into `buffer` and
/// returns the name. Every part is ASCII, so the name is valid UTF-8.
fn assemble_name<'a>(
    buffer: &'a mut [u8; NAME_CAPACITY],
    prefix: &str,
    tag: &Tag,
    extension: Option<&str>,
) -> io::Result<&'a str> {
    let mut length = 0;
    let mut push = |part: &[u8]| -> io::Result<()> {
        let end = length + part.len();
        let slot = buffer.get_mut(length..end).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "temporary file name too long")
        })?;
        slot.copy_from_slice(part);
        length = end;
        Ok(())
    };
    push(prefix.as_bytes())?;
    push(tag)?;
    if let Some(extension) = extension {
        push(b".")?;
        push(extension.as_bytes())?;
    }
    std::str::from_utf8(&buffer[..length]).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "temporary file name is not UTF-8",
        )
    })
}

/// Creates a new file in `directory` under a fresh name, retrying on
/// `AlreadyExists` with the next tag from `tags`. Returns the open file and
/// its absolute path. `directory` is made absolute first, so the path stays
/// valid if the working directory changes before it is removed.
fn create_unique(
    directory: &Path,
    prefix: &str,
    extension: Option<&str>,
    options: &OpenOptions,
    mut tags: impl FnMut() -> Tag,
) -> io::Result<(File, PathBuf)> {
    // The one path buffer: the directory, with each candidate name pushed
    // onto it and popped off again after a collision.
    let mut path = std::path::absolute(directory)?;
    let mut name = [0u8; NAME_CAPACITY];
    for _ in 0..MAX_ATTEMPTS {
        let tag = tags();
        path.push(assemble_name(&mut name, prefix, &tag, extension)?);
        match options.open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                path.pop();
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a uniquely named temporary file",
    ))
}

/// Options for a new, private, read-write file.
fn private_new_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.attributes(FILE_ATTRIBUTE_TEMPORARY);
    }
    options
}

/// An anonymous read-write file in the system temporary directory.
pub(crate) fn anonymous() -> io::Result<File> {
    anonymous_in(&std::env::temp_dir())
}

/// An anonymous read-write file in `directory`: once this returns, no name
/// for it remains (Unix) or it is removed when the handle closes (Windows).
pub(crate) fn anonymous_in(directory: &Path) -> io::Result<File> {
    #[cfg(target_os = "linux")]
    {
        match unnamed_linux(directory) {
            Ok(file) => return Ok(file),
            // The file system cannot hold an unnamed file (EOPNOTSUPP), or
            // the kernel predates O_TMPFILE and saw only O_DIRECTORY
            // (EISDIR), or reports the directory flag that way (ENOENT):
            // fall back to create-then-unlink, which reports its own errors.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EOPNOTSUPP | libc::EISDIR | libc::ENOENT)
                ) => {}
            Err(error) => return Err(error),
        }
    }
    anonymous_fallback(directory, fresh_tag)
}

/// `O_TMPFILE | O_EXCL`: the file never has a name, and `O_EXCL` stops it
/// from being given one later through `/proc/self/fd`.
#[cfg(target_os = "linux")]
fn unnamed_linux(directory: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_EXCL)
        .open(directory)
}

/// Creates a private file under a fresh name and removes the name at once,
/// so only the open handle keeps the storage alive.
#[cfg(not(windows))]
fn anonymous_fallback(directory: &Path, tags: impl FnMut() -> Tag) -> io::Result<File> {
    let (file, path) = create_unique(directory, ANONYMOUS_PREFIX, None, &private_new_file(), tags)?;
    fs::remove_file(&path)?;
    Ok(file)
}

/// `FILE_FLAG_DELETE_ON_CLOSE` with no sharing: no other handle can open the
/// file, and Windows deletes it when this handle closes, however the process
/// ends.
#[cfg(windows)]
fn anonymous_fallback(directory: &Path, tags: impl FnMut() -> Tag) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = private_new_file();
    options
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    create_unique(directory, ANONYMOUS_PREFIX, None, &options, tags).map(|(file, _)| file)
}

/// The path of a named temporary file; dropping it removes the file.
#[derive(Debug)]
pub(crate) struct TempPath {
    path: PathBuf,
}

impl TempPath {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        // Nothing useful can be done about a failure in a destructor; the
        // file is in the temporary directory, which the system cleans.
        let _ = fs::remove_file(&self.path);
    }
}

/// A new private file `<prefix><tag>.<extension>` in the system temporary
/// directory. The guard exists before the caller writes anything, so a
/// failed or abandoned write still removes the file.
pub(crate) fn named(prefix: &str, extension: &str) -> io::Result<(File, TempPath)> {
    named_in(&std::env::temp_dir(), prefix, extension, fresh_tag)
}

fn named_in(
    directory: &Path,
    prefix: &str,
    extension: &str,
    tags: impl FnMut() -> Tag,
) -> io::Result<(File, TempPath)> {
    let (file, path) = create_unique(
        directory,
        prefix,
        Some(extension),
        &private_new_file(),
        tags,
    )?;
    Ok((file, TempPath { path }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::io::{Read, Seek, SeekFrom, Write};

    fn entries(directory: &Path) -> usize {
        fs::read_dir(directory).unwrap().count()
    }

    fn round_trip(file: &mut File) {
        file.write_all(b"scratch bytes").unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut read = String::new();
        file.read_to_string(&mut read).unwrap();
        assert_eq!(read, "scratch bytes");
    }

    /// A tag source that yields `first` `repeat` times, then fresh tags.
    fn colliding(first: Tag, repeat: usize) -> impl FnMut() -> Tag {
        let mut given = 0;
        move || {
            given += 1;
            if given <= repeat { first } else { fresh_tag() }
        }
    }

    #[test]
    fn tags_are_fixed_length_lowercase_hex() {
        assert_eq!(&hex_tag(0x0123_4567_89ab_cdef), b"0123456789abcdef");
        assert_eq!(&hex_tag(u64::MAX), b"ffffffffffffffff");
        let tag = fresh_tag();
        assert!(
            tag.iter()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
    }

    #[test]
    fn names_are_assembled_on_the_stack_and_bounded() {
        let mut buffer = [0u8; NAME_CAPACITY];
        let tag = hex_tag(1);
        let name = assemble_name(&mut buffer, ADAPTER_INPUT_PREFIX, &tag, Some("bin")).unwrap();
        assert_eq!(name, "varlit-adapter-input-0000000000000001.bin");
        let long = "a".repeat(NAME_CAPACITY);
        let error =
            assemble_name(&mut buffer, ADAPTER_INPUT_PREFIX, &tag, Some(&long)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn anonymous_file_leaves_the_directory_empty() {
        let directory = tempfile::tempdir().unwrap();
        let mut file = anonymous_in(directory.path()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(entries(directory.path()), 0);
            assert_eq!(file.metadata().unwrap().nlink(), 0);
        }
        round_trip(&mut file);
        drop(file);
        assert_eq!(entries(directory.path()), 0);
    }

    #[test]
    fn anonymous_file_in_the_default_directory_works() {
        let mut file = anonymous().unwrap();
        round_trip(&mut file);
    }

    #[test]
    fn anonymous_fallback_leaves_the_directory_empty() {
        let directory = tempfile::tempdir().unwrap();
        let mut file = anonymous_fallback(directory.path(), fresh_tag).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(entries(directory.path()), 0);
            assert_eq!(file.metadata().unwrap().nlink(), 0);
        }
        round_trip(&mut file);
        drop(file);
        assert_eq!(entries(directory.path()), 0);
    }

    #[test]
    fn missing_directory_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing");
        assert_eq!(
            anonymous_in(&missing).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        for file in [
            anonymous_in(directory.path()).unwrap(),
            anonymous_fallback(directory.path(), fresh_tag).unwrap(),
        ] {
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        let (file, guard) = named_in(directory.path(), "x-", "bin", fresh_tag).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(guard.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[cfg(windows)]
    #[test]
    fn anonymous_file_is_unshared_and_deleted_on_close() {
        let directory = tempfile::tempdir().unwrap();
        let mut file = anonymous_in(directory.path()).unwrap();
        round_trip(&mut file);
        let listed: Vec<_> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(listed.len(), 1);
        // ERROR_SHARING_VIOLATION: the handle was opened with no sharing.
        let error = File::open(&listed[0]).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(32));
        drop(file);
        assert_eq!(entries(directory.path()), 0);
    }

    #[test]
    fn collisions_skip_existing_entries_and_leave_them_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let taken = hex_tag(7);
        let mut name = [0u8; NAME_CAPACITY];
        let existing = directory
            .path()
            .join(assemble_name(&mut name, "x-", &taken, Some("bin")).unwrap());
        fs::write(&existing, b"victim").unwrap();

        let (mut file, guard) =
            named_in(directory.path(), "x-", "bin", colliding(taken, 3)).unwrap();
        assert_ne!(guard.path(), existing);
        file.write_all(b"new").unwrap();
        assert_eq!(fs::read(&existing).unwrap(), b"victim");
        drop(file);
        drop(guard);
        assert_eq!(fs::read(&existing).unwrap(), b"victim");
        assert_eq!(entries(directory.path()), 1);
    }

    #[cfg(unix)]
    #[test]
    fn collisions_never_follow_a_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let victim = directory.path().join("victim");
        fs::write(&victim, b"victim").unwrap();
        let taken = hex_tag(9);
        let mut name = [0u8; NAME_CAPACITY];
        let link = directory
            .path()
            .join(assemble_name(&mut name, ANONYMOUS_PREFIX, &taken, None).unwrap());
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        // A dangling link is skipped too.
        let dangling_tag = hex_tag(10);
        let dangling = directory
            .path()
            .join(assemble_name(&mut name, ANONYMOUS_PREFIX, &dangling_tag, None).unwrap());
        std::os::unix::fs::symlink(directory.path().join("nowhere"), &dangling).unwrap();

        let mut tags = [taken, dangling_tag]
            .into_iter()
            .chain(std::iter::repeat_with(fresh_tag));
        let mut file = anonymous_fallback(directory.path(), || tags.next().unwrap()).unwrap();
        round_trip(&mut file);
        assert_eq!(fs::read(&victim).unwrap(), b"victim");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!directory.path().join("nowhere").exists());
        assert_eq!(entries(directory.path()), 3);
    }

    #[test]
    fn retries_are_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let taken = hex_tag(11);
        let mut name = [0u8; NAME_CAPACITY];
        fs::write(
            directory
                .path()
                .join(assemble_name(&mut name, "x-", &taken, Some("bin")).unwrap()),
            b"",
        )
        .unwrap();
        let mut calls = 0u32;
        let error = named_in(directory.path(), "x-", "bin", || {
            calls += 1;
            taken
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(calls, MAX_ATTEMPTS);
        assert_eq!(entries(directory.path()), 1);
    }

    #[test]
    fn concurrent_creations_get_distinct_names() {
        let directory = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        (0..64)
                            .map(|_| named_in(directory.path(), "x-", "bin", fresh_tag).unwrap())
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            let held: Vec<_> = workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap())
                .collect();
            held.iter()
                .map(|(_, guard)| guard.path().to_path_buf())
                .collect()
        });
        let distinct: HashSet<_> = paths.iter().collect();
        assert_eq!(distinct.len(), 8 * 64);
        // Every guard has been dropped with its thread's results.
        assert_eq!(entries(directory.path()), 0);
    }

    #[test]
    fn relative_directories_are_made_absolute() {
        let (file, guard) =
            named_in(Path::new("."), "varlit-temp-file-test-", "bin", fresh_tag).unwrap();
        assert!(guard.path().is_absolute());
        assert!(guard.path().exists());
        drop(file);
        drop(guard);
    }

    #[test]
    fn named_file_is_removed_on_drop() {
        let directory = tempfile::tempdir().unwrap();
        let (mut file, guard) =
            named_in(directory.path(), ADAPTER_INPUT_PREFIX, "bin", fresh_tag).unwrap();
        let path = guard.path().to_path_buf();
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(ADAPTER_INPUT_PREFIX));
        assert!(name.ends_with(".bin"));
        assert_eq!(
            name.len(),
            ADAPTER_INPUT_PREFIX.len() + TAG_LEN + ".bin".len()
        );
        file.write_all(b"payload").unwrap();
        drop(file);
        assert_eq!(fs::read(&path).unwrap(), b"payload");
        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn named_file_is_removed_after_a_failed_write() {
        let directory = tempfile::tempdir().unwrap();
        let fill = || -> io::Result<TempPath> {
            let (mut file, guard) = named_in(directory.path(), "x-", "bin", fresh_tag)?;
            file.write_all(b"partial")?;
            let failure: io::Result<()> = Err(io::Error::other("injected write failure"));
            failure?;
            Ok(guard)
        };
        assert!(fill().is_err());
        assert_eq!(entries(directory.path()), 0);
    }

    #[test]
    fn named_file_is_removed_on_unwind() {
        let directory = tempfile::tempdir().unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_file, _guard) = named_in(directory.path(), "x-", "bin", fresh_tag).unwrap();
            assert_eq!(entries(directory.path()), 1);
            panic!("injected panic while the file is held");
        }));
        assert!(result.is_err());
        assert_eq!(entries(directory.path()), 0);
    }
}

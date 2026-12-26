// Windows replacement semantics: sharing violations, concurrent ReplaceFileW,
// retained handles and external truncation.

// Included by `tests.rs`, whose module it shares.

#[cfg(windows)]
#[test]
fn windows_sharing_violation_preserves_generation_and_allows_retry() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sharing.varlit");
    let spec = replace_test_spec();
    {
        let mut initial = VarlitFile::create(spec, &path)?;
        initial.push(&ReplaceTestBlock { value: 1 })?;
        initial.flush()?;
    }

    let old_reader = VarlitFile::open_readonly(spec, &path)?;
    let old_blocks = all_blocks!(old_reader, ReplaceTestBlock)?;
    let mut writer = VarlitFile::open(spec, &path)?;
    let blocker = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)?;

    assert!(matches!(
        writer.replace_fixed(0, &ReplaceTestBlock { value: 2 }),
        Err(Error::Io(_))
    ));
    assert_eq!(
        all_blocks!(writer, ReplaceTestBlock)?.get_value(0)?,
        Some(ReplaceTestBlock { value: 1 })
    );
    assert_eq!(
        old_blocks.get_value(0)?,
        Some(ReplaceTestBlock { value: 1 })
    );
    assert_no_rewrite_temps(directory.path())?;

    drop(blocker);
    writer.replace_fixed(0, &ReplaceTestBlock { value: 2 })?;
    assert_eq!(
        old_blocks.get_value(0)?,
        Some(ReplaceTestBlock { value: 1 })
    );
    assert_eq!(
        all_blocks!(VarlitFile::open_readonly(spec, &path)?, ReplaceTestBlock)?.get_value(0)?,
        Some(ReplaceTestBlock { value: 2 })
    );
    assert_no_rewrite_temps(directory.path())?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_concurrent_replacefilew_keeps_whole_generations_and_old_handle() -> Result<()> {
    use std::sync::{Arc, Barrier};

    for round in 0..64u32 {
        let directory = tempfile::tempdir()?;
        let target = directory.path().join("target.bin");
        let replacement_a = directory.path().join("a.bin");
        let replacement_b = directory.path().join("b.bin");
        let old = vec![0x11; 16 * 1024];
        let a = vec![0xA5; 16 * 1024];
        let b = vec![0x5A; 16 * 1024];
        std::fs::write(&target, &old)?;
        std::fs::write(&replacement_a, &a)?;
        std::fs::write(&replacement_b, &b)?;
        let mut old_handle = File::open(&target)?;

        let barrier = Arc::new(Barrier::new(3));
        let first_barrier = Arc::clone(&barrier);
        let first_target = target.clone();
        let first = std::thread::spawn(move || {
            first_barrier.wait();
            replace_path_atomically(&replacement_a, &first_target, crate::DeviceFlush::Full)
        });
        let second_barrier = Arc::clone(&barrier);
        let second_target = target.clone();
        let second = std::thread::spawn(move || {
            second_barrier.wait();
            replace_path_atomically(&replacement_b, &second_target, crate::DeviceFlush::Full)
        });
        barrier.wait();
        let first = first.join().expect("first ReplaceFileW thread panicked");
        let second = second.join().expect("second ReplaceFileW thread panicked");

        assert!(
            first.is_ok() || second.is_ok(),
            "round {round}: both replacements failed"
        );
        let unreconciled_indeterminate_loser = [&first, &second]
            .into_iter()
            .any(|result| matches!(result, Err(Error::ReplacePublicationIndeterminate { .. })));
        match std::fs::read(&target) {
            Ok(published) => {
                assert!(
                    published == old || published == a || published == b,
                    "round {round}: target was a partial or mixed generation (len={}, first={:?}, first_result={first:?}, second_result={second:?})",
                    published.len(),
                    published.first()
                );
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && unreconciled_indeterminate_loser =>
            {
                // Documented ReplaceFileW outcome: on 1176 with no backup
                // name, the losing replace can unlink the target name. The
                // loser must have reported the unreconciled
                // ReplacePublicationIndeterminate error  so its
                // caller preserves the temp file and poisons the writer.
            }
            Err(error) => panic!(
                "round {round}: reading target failed without an indeterminate loser \
                 (error={error:?}, first_result={first:?}, second_result={second:?})"
            ),
        }
        let mut retained = Vec::new();
        old_handle.seek(SeekFrom::Start(0))?;
        old_handle.read_to_end(&mut retained)?;
        assert_eq!(retained, old, "round {round}: old handle was rebound");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_replacefilew_rejects_retained_replacement_handle() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let directory = tempfile::tempdir()?;
    let target = directory.path().join("target.bin");
    let replacement = directory.path().join("replacement.bin");
    let old = vec![0x11; 4 * 1024];
    let new = vec![0xA5; 4 * 1024];
    std::fs::write(&target, &old)?;
    std::fs::write(&replacement, &new)?;
    let mut retained = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&replacement)?;

    assert!(matches!(
        replace_path_atomically(&replacement, &target, crate::DeviceFlush::Full),
        Err(Error::Io(_))
    ));
    assert_eq!(std::fs::read(&target)?, old);
    retained.seek(SeekFrom::Start(0))?;
    let mut retained_bytes = Vec::new();
    retained.read_to_end(&mut retained_bytes)?;
    assert_eq!(retained_bytes, new);
    drop(retained);
    replace_path_atomically(&replacement, &target, crate::DeviceFlush::Full)?;
    assert_eq!(std::fs::read(&target)?, new);
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_external_truncate_returns_error_without_rebinding_or_panicking() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("truncate.varlit");
    let spec = replace_test_spec();
    {
        let mut writer = VarlitFile::create(spec, &path)?;
        writer.push(&ReplaceTestBlock { value: 7 })?;
        writer.flush()?;
    }

    let reader = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(all_blocks!(reader, ReplaceTestBlock)?.len(), 1);
    OpenOptions::new().write(true).open(&path)?.set_len(0)?;
    // The reader's snapshot still names the record; reading it now fails
    // instead of rebinding to the truncated file or panicking.
    assert!(all_blocks!(reader, ReplaceTestBlock).is_err());
    Ok(())
}

fn assert_no_rewrite_temps(directory: &Path) -> Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let name = entry?.file_name();
        assert!(
            !name.to_string_lossy().contains(".rewrite."),
            "rewrite temp leaked after failed publication"
        );
    }
    Ok(())
}

/// The temp a rewrite is built in holds a copy of the file's records, so it
/// has the file's access control list from the moment it exists, not the one
/// its directory hands down: someone the file keeps out cannot open the temp
/// to read it, or to hold a handle that changes it once it is validated.
#[cfg(windows)]
#[test]
fn a_rewrite_temp_is_created_with_the_access_control_list_of_the_file() -> Result<()> {
    // The entries `icacls` prints for a file, without the path that leads
    // the first line or the summary that ends the output.
    fn entries(path: &Path) -> Vec<String> {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .output()
            .expect("icacls runs");
        assert!(output.status.success(), "icacls failed");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let text = text.replacen(&*path.to_string_lossy(), "", 1);
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("Successfully processed"))
            .map(str::to_owned)
            .collect()
    }

    let directory = tempfile::tempdir()?;
    let target = directory.path().join("target.varlit");
    std::fs::write(&target, [0x11_u8; 4096])?;
    // A list no new file in the directory gets: inheritance off, the
    // inherited entries kept as the file's own, and a read entry for
    // Everyone (by SID, so the name's language does not matter).
    let status = std::process::Command::new("icacls")
        .arg(&target)
        .args(["/inheritance:d", "/grant", "*S-1-1-0:(R)"])
        .stdout(std::process::Stdio::null())
        .status()
        .expect("icacls runs");
    assert!(status.success(), "icacls failed");
    let locked = entries(&target);

    // The control: a temp made without the file to copy from has the list a
    // new file gets, which is not this one.
    let (plain_path, plain) = create_rewrite_temp_file(&target, None)?;
    assert_ne!(
        entries(&plain_path),
        locked,
        "a new file already has this list"
    );
    drop(plain);
    std::fs::remove_file(&plain_path)?;

    let previous = OpenOptions::new().read(true).open(&target)?;
    let (temp_path, temp) = create_rewrite_temp_file(&target, Some(&previous))?;
    assert_eq!(entries(&temp_path), locked);
    assert_eq!(temp.raw().metadata()?.len(), 0);
    drop(temp);
    std::fs::remove_file(&temp_path)?;

    // A keyed merge or compaction builds its output in a temp that takes the
    // list from the file its writer lock holds open, whatever the name
    // refers to by then: here the name is pointed at a file with another
    // list after the handle was opened.
    let held = OpenOptions::new().read(true).open(&target)?;
    let moved = directory.path().join("moved.varlit");
    std::fs::rename(&target, &moved)?;
    std::fs::write(&target, [0x22_u8; 16])?;
    assert_ne!(entries(&target), locked, "the decoy has the locked list");
    let merged = crate::file::publication::RewriteTemp::create(&target, Some(&held))?;
    assert_eq!(entries(merged.path()), locked);
    let merged_path = merged.path().to_path_buf();
    drop(merged);
    assert!(!merged_path.exists(), "the guard removes its temp");
    // With no file held there is no list to copy, and the temp is made.
    let fresh = crate::file::publication::RewriteTemp::create(&target, None)?;
    assert_eq!(fresh.file().metadata()?.len(), 0);
    Ok(())
}

/// A writer's replacement is published by a rename through the handle that
/// holds the single-writer lock, so the published object is never unlocked,
/// and handles open on the previous generation keep reading it.
///
/// Runs on NTFS, where the handle rename is supported; a volume without it
/// publishes through `ReplaceFileW` instead and `take_locked_guard` is `None`.
#[cfg(windows)]
#[test]
fn windows_publication_renames_through_the_locked_replacement() -> Result<()> {
    use std::io::{Read, Write};

    let directory = tempfile::tempdir()?;
    let target = directory.path().join("target.varlit");
    std::fs::write(&target, [0x11_u8; 4096])?;
    // A reader of the previous generation, opened the way readers open.
    let mut reader = OpenOptions::new().read(true).open(&target)?;
    let (temp_path, temp) = create_rewrite_temp_file(&target, Some(&reader))?;
    temp.raw().write_all(&[0xA5; 4096])?;
    let mut published = seal_replacement_temp(temp, &temp_path)?;

    let durability = publish_replacement(
        &mut published,
        &temp_path,
        &target,
        &reader,
        crate::DeviceFlush::Full,
    )?;
    assert!(matches!(durability, ReplaceDurability::Durable));
    assert!(!temp_path.exists(), "the temp name went to the target");
    assert_eq!(std::fs::read(&target)?, [0xA5; 4096]);
    let mut previous = Vec::new();
    reader.read_to_end(&mut previous)?;
    assert_eq!(previous, [0x11; 4096], "the old generation stays readable");

    // Nothing left open on the published file has delete access, so a program
    // that opens it without sharing deletion (the C runtime's `fopen`) is not
    // refused while the writer holds it.
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let without_delete_sharing = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&target)?;
        drop(without_delete_sharing);
    }

    // Through the path and through a hard link made after publication, the
    // published object is locked.
    let fresh = OpenOptions::new().read(true).write(true).open(&target)?;
    published.ensure_is(&fresh)?;
    assert!(matches!(
        try_lock_native_guard(&fresh),
        Err(WriterGuardLockError::WouldBlock)
    ));
    let alias = directory.path().join("alias.varlit");
    std::fs::hard_link(&target, &alias)?;
    let through_alias = OpenOptions::new().read(true).write(true).open(&alias)?;
    assert!(matches!(
        try_lock_native_guard(&through_alias),
        Err(WriterGuardLockError::WouldBlock)
    ));

    // The lock moves to the guard the rebind adopts, and is held by it alone.
    let guard = published
        .take_locked_guard()
        .expect("NTFS renames through the pin, which stays open");
    drop(published);
    assert!(matches!(
        try_lock_native_guard(&fresh),
        Err(WriterGuardLockError::WouldBlock)
    ));
    unlock_native_guard(&guard)?;
    drop(guard);
    assert!(try_lock_native_guard(&fresh).is_ok());
    unlock_native_guard(&fresh)?;
    Ok(())
}

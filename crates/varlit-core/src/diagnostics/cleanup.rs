// Cleaning up self-test artifacts without touching objects swapped in by others.

// Included by `diagnostics.rs`, whose module it shares.

/// Outcome of an identity-checked destructive removal.
///
/// Cleanup is a destructive operation performed on behalf of a caller who
/// asked for tidiness, never for correctness, so every way it can decline is a
/// distinct, reportable value rather than a silent `return`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectRemoval {
    /// The pathname still named the expected object, and that object is gone.
    Removed,
    /// The pathname did not name the expected object; nothing was deleted.
    NotOwned,
    /// Deleting by this pathname could not be made safe on this platform and
    /// in this directory, so nothing was deleted. The payload is the reason.
    ///
    /// Only the POSIX removal path can produce this: Windows deletes through
    /// the same verified handle it checked, so it never has to decline for
    /// want of a safe pathname. The variant stays in the shared enum so the
    /// reporting code above is identical on both platforms.
    #[cfg_attr(windows, allow(dead_code))]
    Refused(&'static str),
    /// The removal was attempted on the verified object and failed.
    Failed,
}

/// Removes the artifacts this self-test run created, verifying identity
/// before every deletion.
///
/// The native target is only removed while the pathname still resolves to the
/// file object this run created; a file another process has since swapped in
/// at the same pathname is left untouched. On platforms without an
/// unlink-by-handle primitive the removal is additionally confined to a
/// directory no other unprivileged principal can insert names into, and is
/// *refused* — with a typed, reported reason — rather than performed through an
/// unverifiable pathname. The writer-lock marker is only removed after
/// re-acquiring it through the standard writer-lock protocol, so a marker
/// locked or populated by a foreign writer survives.
///
/// `created` is taken **by value** so the pin is released here rather than at
/// the end of the run: on Windows a delete disposition set while another handle
/// is open leaves the object delete-pending, and the marker cleanup below opens
/// paths beside it.
fn cleanup_run_artifacts(
    report: &mut FormatSelfTestReport,
    path: &Path,
    created: Option<crate::file::PinnedObject>,
) {
    if let Some(pinned) = created {
        match remove_path_if_same_object(path, &pinned) {
            ObjectRemoval::Removed | ObjectRemoval::NotOwned => {}
            ObjectRemoval::Refused(reason) => {
                report.steps.push(SelfTestStepReport::failed(
                    "cleanup",
                    DiagnosticDomain::Environment,
                    format!("refused to delete {} by pathname: {reason}", path.display()),
                    Some(
                        "run the self-test inside a directory only this user can write, \
                         or call .cleanup(false) and remove the artifact yourself"
                            .to_string(),
                    ),
                ));
            }
            ObjectRemoval::Failed => {
                report.steps.push(SelfTestStepReport::failed(
                    "cleanup",
                    DiagnosticDomain::Environment,
                    format!("failed to delete the self-test artifact {}", path.display()),
                    Some("remove the leftover artifact before rerunning".to_string()),
                ));
            }
        }
        // Release the pin before the marker cleanup: on Windows the object is
        // only unlinked once every handle on it closes.
        drop(pinned);
    }
    remove_unowned_lock_marker(report, path);
}

/// Deletes `path` only while the file object bound to the pathname is still
/// the one `pinned` holds open.
///
/// The handle is opened without delete or write sharing, which pins the
/// pathname for the whole check-and-delete: no other process can delete or
/// rename over the name while the handle is open, and the deletion itself is
/// issued on that same verified handle, so the identity check cannot be
/// invalidated by a concurrent pathname swap.
///
/// `pinned` is what makes the identity *bytes* meaningful rather than merely
/// making the deletion handle-scoped: see [`crate::file::PinnedObject`]. Its
/// handle is read-only and shares deletion, so it neither blocks the `DELETE`
/// open below nor blocks the disposition that follows.
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "operating-system calls for identity-checked cleanup"
)]
pub(crate) fn remove_path_if_same_object(
    path: &Path,
    pinned: &crate::file::PinnedObject,
) -> ObjectRemoval {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FileDispositionInfo,
        SetFileInformationByHandle,
    };

    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .open(path)
    else {
        return ObjectRemoval::NotOwned;
    };
    match crate::file::opened_file_identity(&file) {
        Ok(identity) if identity == pinned.identity() => {}
        _ => return ObjectRemoval::NotOwned,
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle stays open with DELETE access for the duration of
    // the call and the info pointer references a live FILE_DISPOSITION_INFO
    // of the size passed alongside it.
    let status = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FileDispositionInfo,
            (&raw const disposition).cast(),
            crate::width::small32(std::mem::size_of::<FILE_DISPOSITION_INFO>()),
        )
    };
    if status == 0 {
        ObjectRemoval::Failed
    } else {
        ObjectRemoval::Removed
    }
}

/// Deletes `path` only while the file object bound to the pathname is still the
/// one `pinned` holds open.
///
/// POSIX has no unlink-by-handle: `unlink` names a *pathname*, so an identity
/// check on an open handle followed by an unlink of the same name is two
/// resolutions of a name another principal may rebind in between. Varlit's Unix
/// writer locks are advisory and do not stop a non-cooperating pathname
/// mutator, so the previous code's acknowledgement of that interval was not a
/// defence. This version closes it with three independent measures:
///
/// 1. **Exclusive directory.** The parent directory is opened once, and every
///    later operation is issued *relative to that directory handle* rather than
///    by re-resolving the pathname, so no swap of a directory component can
///    redirect them. Removal proceeds only when that directory object is owned
///    by this effective user and grants insert/rename rights to no one else —
///    either because group and other have no write permission, or because the
///    sticky bit reserves renaming and unlinking of an existing entry to that
///    entry's owner. In any other directory the deletion is *refused*, not
///    performed unverified.
/// 2. **Re-verified identity.** Within that directory the object is opened
///    (without following a final symlink), its identity checked, then opened
///    and checked once more immediately before `unlinkat`, so an interposition
///    that beats the first check still has to beat the second.
/// 3. **A pinned reference object.** The identity compared against is read from
///    a handle the caller *still holds*. Measures 1 and 2 were written on the
///    premise that `(st_dev, st_ino)` names a file object; it does not. An
///    inode number is an allocator slot, and a filesystem hands a just-freed
///    slot to the next create — measured on Linux/overlayfs, where unlinking
///    the artifact and creating an impostor at the same name reproduced the
///    same `(dev, ino)`, so both identity checks above passed and the impostor
///    was deleted. An open descriptor pins its inode, so while
///    [`crate::file::PinnedObject`] lives no other object can bear its
///    identity, and an interposed file is forced onto a different one.
///
/// The residual boundary is a principal that can already write the exclusively
/// owned directory — the same user, or root — which is outside Varlit's threat
/// model because it can rewrite the artifact's contents anyway. Within that
/// boundary one interval stays open and cannot be closed portably: Linux has no
/// `funlinkat`, so between the final check and `unlinkat` the name is resolved
/// once more. Measure 1 is what bounds who can be in it.
#[cfg(not(windows))]
#[allow(
    unsafe_code,
    reason = "operating-system calls for identity-checked cleanup"
)]
pub(crate) fn remove_path_if_same_object(
    path: &Path,
    pinned: &crate::file::PinnedObject,
) -> ObjectRemoval {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;

    let expected_identity = pinned.identity();

    let Some(name) = path.file_name() else {
        return ObjectRemoval::Refused("the self-test pathname has no final component");
    };
    let Ok(name) = CString::new(name.as_bytes()) else {
        return ObjectRemoval::Refused("the self-test file name contains an interior NUL");
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let parent = parent.unwrap_or_else(|| Path::new("."));
    let Ok(directory) = std::fs::File::open(parent) else {
        return ObjectRemoval::Failed;
    };
    if let Err(reason) = directory_is_exclusively_owned(&directory) {
        return ObjectRemoval::Refused(reason);
    }

    let verify = || match open_at_identity(&directory, &name) {
        Some(identity) if identity == expected_identity => Some(true),
        Some(_) => Some(false),
        None => None,
    };
    match verify() {
        Some(true) => {}
        Some(false) | None => return ObjectRemoval::NotOwned,
    }
    #[cfg(test)]
    interpose_before_unlink();
    // The directory admits no foreign names, so this re-check can only fail
    // for a cooperating actor; it is kept because an identity check that is
    // not the last thing before the deletion is not an identity check.
    match verify() {
        Some(true) => {}
        Some(false) | None => return ObjectRemoval::NotOwned,
    }
    // SAFETY: `directory` is an open directory descriptor that outlives the
    // call and `name` is a NUL-terminated single path component.
    let status = unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
    if status == 0 {
        ObjectRemoval::Removed
    } else {
        ObjectRemoval::Failed
    }
}

/// Reads the identity of the entry `name` inside the already-opened directory
/// `directory`, without re-resolving any part of the pathname and without
/// following a final symlink.
#[cfg(not(windows))]
#[allow(
    unsafe_code,
    reason = "operating-system calls for identity-checked cleanup"
)]
fn open_at_identity(directory: &std::fs::File, name: &std::ffi::CStr) -> Option<Vec<u8>> {
    use std::os::unix::io::{AsRawFd, FromRawFd};

    // SAFETY: `directory` is an open directory descriptor that outlives the
    // call and `name` is a NUL-terminated single path component.
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return None;
    }
    // SAFETY: `openat` returned a fresh owned descriptor that nothing else
    // holds, so `File` takes sole ownership of it and closes it on drop.
    let file = unsafe { std::fs::File::from_raw_fd(descriptor) };
    crate::file::opened_file_identity(&file).ok()
}

/// Reports whether `directory` is a directory only this effective user can
/// bind names in.
///
/// Rename and unlink of an existing entry require write permission on the
/// directory, so a directory that grants no write permission to group or other
/// cannot have its entries replaced by another unprivileged principal. A
/// world-writable directory with the sticky bit set is equally safe for an
/// entry this run owns, because the sticky bit reserves renaming and unlinking
/// of an entry to that entry's owner — which is why the ordinary shared
/// temporary directory is not refused.
#[cfg(not(windows))]
#[allow(
    unsafe_code,
    reason = "operating-system calls for identity-checked cleanup"
)]
fn directory_is_exclusively_owned(
    directory: &std::fs::File,
) -> std::result::Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;

    let Ok(metadata) = directory.metadata() else {
        return Err("the parent directory's ownership could not be read");
    };
    if !metadata.is_dir() {
        return Err("the self-test artifact's parent is not a directory");
    }
    // SAFETY: `geteuid` reads process state, takes no arguments and cannot
    // fail.
    let effective_user = unsafe { libc::geteuid() };
    if metadata.uid() != effective_user && metadata.uid() != 0 {
        return Err("the parent directory is owned by another user");
    }
    // Numeric POSIX mode bits rather than the `libc` constants, whose integer
    // width differs between Unix targets: group write, other write, sticky.
    let mode = u64::from(metadata.mode());
    let shared_write = mode & 0o022 != 0;
    let sticky = mode & 0o1000 != 0;
    if shared_write && !sticky {
        return Err("the parent directory is writable by other users and is not sticky");
    }
    Ok(())
}

/// Test-only interposition point between the identity check and the deletion
/// Set by [`set_interposition`] in unit tests that model a hostile
/// pathname swap landing in exactly that interval.
#[cfg(all(test, not(windows)))]
fn interpose_before_unlink() {
    let hook = INTERPOSITION.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(all(test, not(windows)))]
std::thread_local! {
    // A parallel cleanup must not consume another test's interposition.
    static INTERPOSITION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, not(windows)))]
fn set_interposition(hook: Box<dyn FnOnce()>) {
    INTERPOSITION.with(|slot| *slot.borrow_mut() = Some(hook));
}

/// Removes the pathname's writer-lock marker only when this process can
/// re-acquire it through the standard writer-lock protocol.
///
/// Acquisition with the default refuse policy fails while another writer
/// holds the marker guard lock or has populated the marker with its own run
/// token, so only a quiescent, unowned marker is ever deleted. The native
/// single-writer object lock stays authoritative regardless, so losing a
/// marker to this race can never admit a second writer.
/// Removes the writer-lock marker this run may have left behind.
///
/// this used to unlink `<path>.lock` by pathname, guarded only by
/// re-acquiring the writer lock. On Unix that is the *same* shape  fixed
/// for the artifact itself: Varlit's Unix writer locks are advisory, so holding
/// one does not stop a non-cooperating principal that can bind names in the
/// parent directory from substituting a different object at the marker's name
/// before the unlink. Leaving one destructive path in this module outside the
/// hardened protocol would have made the  fix incomplete.
///
/// The marker's identity is captured from an open handle and the deletion is
/// then issued through [`remove_path_if_same_object`], which on Unix confines
/// every operation to a directory-handle-relative `unlinkat` in a directory
/// this effective user exclusively controls, and on Windows deletes through
/// the same non-delete-shared handle it verified. A refusal or a swapped
/// pathname leaves the marker in place; that is a leftover file, never the
/// deletion of somebody else's object.
///
/// The outcome is reported so a refusal is visible rather than silent
/// (invariant: no destructive step declines without a typed outcome).
fn remove_unowned_lock_marker(report: &mut FormatSelfTestReport, path: &Path) {
    let mut lock = OsString::from(path.as_os_str());
    lock.push(".lock");
    let marker = PathBuf::from(lock);
    if !marker.exists() {
        // Avoid recreating a marker that is already gone: acquisition below
        // would create one just to delete it again.
        return;
    }
    // a failure to re-acquire the marker used to `return` silently, so a
    // self-test could report `passed = true` with zero cleanup failures while a
    // live 20-byte marker survived and the *next* run was refused by it. The
    // marker is deliberately still preserved - re-acquisition failing is
    // exactly the evidence that it may not be ours to delete - but the run no
    // longer claims to have left the directory clean.
    let guard = match crate::file::WriterLock::acquire(path) {
        Ok(guard) => guard,
        Err(error) => {
            report.steps.push(SelfTestStepReport::failed(
                "cleanup",
                DiagnosticDomain::Environment,
                format!(
                    "could not re-acquire the writer-lock marker {} to remove it, so it was left \
                     in place: {error}",
                    marker.display()
                ),
                Some(
                    "another writer may hold this path; remove the leftover .lock marker \
                     yourself before rerunning"
                        .to_string(),
                ),
            ));
            return;
        }
    };
    // The marker is pinned while the writer lock is held, so the handle names
    // the marker object of *this* claim. The lock is then released before the
    // removal, because the lock itself holds the marker open and the hardened
    // removal deliberately opens without delete sharing. Releasing first is
    // safe for the property that matters: the removal re-verifies the
    // identity, so the worst case is that a marker object which is still the
    // same object is unlinked - a marker any writer recreates on demand -
    // never the deletion of a different object bound at the same name.
    //
    // A *pin* rather than bare identity bytes, for the same reason the artifact
    // uses one: the bytes are an inode number, and an inode number outlives
    // nothing. Holding the handle across the removal is what makes "still the
    // same object" a fact instead of a coincidence of allocator reuse.
    let pinned = crate::file::PinnedObject::open(&marker).ok();
    drop(guard);
    let outcome = pinned
        .as_ref()
        .map(|pinned| remove_path_if_same_object(&marker, pinned));
    // Same Windows reason as the artifact: the unlink completes on last close.
    drop(pinned);
    match outcome {
        Some(ObjectRemoval::Removed) | Some(ObjectRemoval::NotOwned) => {}
        // the identity could not be captured, so the marker was left
        // untouched. Same rule as the acquisition failure above - preserve it,
        // but do not report a clean run.
        None => {
            report.steps.push(SelfTestStepReport::failed(
                "cleanup",
                DiagnosticDomain::Environment,
                format!(
                    "could not identify the writer-lock marker {}, so it was left in place",
                    marker.display()
                ),
                Some("remove the leftover .lock marker before rerunning".to_string()),
            ));
        }
        Some(ObjectRemoval::Refused(reason)) => {
            report.steps.push(SelfTestStepReport::failed(
                "cleanup",
                DiagnosticDomain::Environment,
                format!(
                    "refused to delete the writer-lock marker {}: {reason}",
                    marker.display()
                ),
                Some(
                    "run the self-test inside a directory only this user can write,                      or remove the leftover .lock marker yourself"
                        .to_string(),
                ),
            ));
        }
        Some(ObjectRemoval::Failed) => {
            report.steps.push(SelfTestStepReport::failed(
                "cleanup",
                DiagnosticDomain::Environment,
                format!(
                    "failed to delete the writer-lock marker {}",
                    marker.display()
                ),
                Some("remove the leftover .lock marker before rerunning".to_string()),
            ));
        }
    }
}

/// A temporary directory only this user can write, whatever the umask:
/// cleanup refuses a group- or world-writable parent that is not sticky, and
/// `super::private_tempdir()` leaves the mode to the umask.
#[cfg(test)]
pub(crate) fn private_tempdir() -> std::io::Result<tempfile::TempDir> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

//! Publishing a replacement file: temp files, object identity and pins, atomic rename and directory sync.
use super::*;

#[cfg(unix)]
pub(super) fn opened_file_identity_array(file: &File) -> Result<[u8; 16]> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&metadata.dev().to_le_bytes());
    bytes[8..].copy_from_slice(&metadata.ino().to_le_bytes());
    Ok(bytes)
}
#[cfg(windows)]
#[allow(unsafe_code, reason = "Windows file calls for atomic replacement")]
pub(super) fn opened_file_identity_array(file: &File) -> Result<[u8; 16]> {
    use crate::win32::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    use std::os::windows::io::AsRawHandle;

    let mut information = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // The handle belongs to `file`, the output points to initialized writable
    // storage, and the OS call does not outlive either value.
    let ok =
        unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, information.as_mut_ptr()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // A successful call initializes every field of BY_HANDLE_FILE_INFORMATION.
    let information = unsafe { information.assume_init() };
    let file_index =
        (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow);
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&information.dwVolumeSerialNumber.to_le_bytes());
    bytes[4..12].copy_from_slice(&file_index.to_le_bytes());
    Ok(bytes)
}
/// The identity a rewrite temp is recognized by when it is opened again.
///
/// The 64-bit file index of [`opened_file_identity_array`] is not unique on
/// ReFS, whose files are numbered with 128 bits, so two files there can share
/// it. This asks for the volume's 64-bit serial number and the 128-bit file
/// identifier, which are unique on a ReFS volume as on an NTFS one. A file
/// system that does not answer that question (FAT, some network shares) is
/// identified by the narrower pair, marked so that the two forms never
/// compare equal.
#[cfg(windows)]
#[allow(unsafe_code, reason = "Windows file calls for atomic replacement")]
fn rewrite_temp_identity(file: &File) -> Result<[u8; 25]> {
    use crate::win32::{FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx};
    use std::os::windows::io::AsRawHandle;

    const FILE_ID_INFO_SIZE: u32 = 24;
    const _: () = assert!(size_of::<FILE_ID_INFO>() == FILE_ID_INFO_SIZE as usize);

    let mut bytes = [0; 25];
    let mut information = std::mem::MaybeUninit::<FILE_ID_INFO>::zeroed();
    // The handle belongs to `file`, the output points to writable storage of
    // the size passed, and the OS call does not outlive either value.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileIdInfo,
            information.as_mut_ptr().cast(),
            FILE_ID_INFO_SIZE,
        )
    };
    if ok != 0 {
        // A successful call initializes every field of FILE_ID_INFO.
        let information = unsafe { information.assume_init() };
        bytes[0] = 1;
        bytes[1..9].copy_from_slice(&information.VolumeSerialNumber.to_le_bytes());
        bytes[9..].copy_from_slice(&information.FileId.Identifier);
    } else {
        bytes[1..17].copy_from_slice(&opened_file_identity_array(file)?);
    }
    Ok(bytes)
}
/// Off Windows no rewrite temp is opened a second time; the file's device
/// and inode stand in so the shared code reads the same.
#[cfg(not(windows))]
fn rewrite_temp_identity(file: &File) -> Result<[u8; 25]> {
    let mut bytes = [0; 25];
    bytes[1..17].copy_from_slice(&opened_file_identity_array(file)?);
    Ok(bytes)
}
#[cfg(any(unix, windows))]
pub(crate) fn opened_file_identity(file: &File) -> Result<Vec<u8>> {
    let identity = opened_file_identity_array(file)?;
    let len = if cfg!(windows) { 12 } else { 16 };
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(&identity[..len]);
    Ok(bytes)
}

/// A file object held open, together with the OS identity read from that open
/// handle ( follow-up).
///
/// [`opened_file_identity`] is `(st_dev, st_ino)` on Unix and
/// `(volume serial, file index)` on Windows. Neither is a durable name for a
/// file *object*: an inode number is a slot in an allocator, and a filesystem
/// hands a just-freed slot straight back to the next create. Identity bytes
/// copied out of a handle that is then closed therefore say nothing about a
/// later object bearing the same bytes — which is exactly the comparison every
/// identity-checked deletion in this crate was making. Measured on Linux
/// (overlayfs over ext4): unlinking a file and immediately creating another at
/// the same name reproduces the *same* `(dev, ino)`, so the check said "same
/// object" about a file it had never seen.
///
/// An open descriptor pins its inode: the number cannot be handed to another
/// object while any handle on it lives. Holding the handle for as long as the
/// identity is used therefore restores the property the comparison assumes.
/// The invariant this type exists to make structural is:
///
/// > identity bytes are only ever compared while a handle on the object they
/// > were read from is still open.
///
/// The handle is opened read-only and never lent out, so a pin can neither
/// write the object it holds nor be turned into something that can.
#[derive(Debug)]
pub(crate) struct PinnedObject {
    /// Never read through; held open purely so the identity below stays a name
    /// for this object. `_` because that is the whole contract.
    pub(super) _handle: File,
    pub(super) identity: Vec<u8>,
}

impl PinnedObject {
    /// Opens `path` read-only and keeps the handle, so the identity read from
    /// it names that object for as long as the returned value lives.
    ///
    /// This is the constructor for callers whose claim is "the object I am
    /// about to delete is the one I just opened at this name" — the lock
    /// marker and the stale sidecar. It cannot prove that the object at the
    /// name is the one the caller created earlier; use [`Self::open_verified`]
    /// when there is an earlier handle to check against.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let handle = open_pin_handle(path)?;
        let identity = opened_file_identity(&handle)?;
        Ok(Self {
            _handle: handle,
            identity,
        })
    }

    /// As [`Self::open`], but refuses unless the object opened is still the one
    /// `expected` names.
    ///
    /// Sound *only* while the caller holds the object `expected` was read from
    /// open — which pins it, so equal identity bytes prove the same object
    /// rather than a recycled slot. The self-test calls this with its writer
    /// still alive, which is what closes the window between creating the
    /// artifact and pinning it.
    pub(crate) fn open_verified(path: &Path, expected: &[u8]) -> Result<Self> {
        let pinned = Self::open(path)?;
        if pinned.identity() != expected {
            return Err(path_object_mismatch());
        }
        Ok(pinned)
    }

    /// The identity of the pinned object. Valid as a name for that object only
    /// while `self` lives, which is why it borrows from `self`.
    pub(crate) fn identity(&self) -> &[u8] {
        &self.identity
    }
}

/// Refuses unless `path` still names the file object `identity` was read from.
///
/// Sound only while the caller holds that object open, which is what keeps the
/// identity bytes from being handed to another object. The path is opened the
/// way a pin is: read-only, and on Unix without following a symbolic link at
/// the final component, so a link left under the name is a mismatch whatever
/// it points at.
///
/// This narrows the window before a rename, which takes a name; it cannot
/// close it. What it guarantees together with writing through the creating
/// handle is that this process writes nothing through a name it did not just
/// verify, and does not publish a name it saw naming something else.
pub(super) fn ensure_path_names_object(path: &Path, identity: &[u8; 16]) -> Result<()> {
    let current = match open_pin_handle(path) {
        Ok(handle) => Some(opened_file_identity_array(&handle)?),
        Err(Error::Io(error)) if is_symlink_refusal(&error) => None,
        Err(error) => return Err(error),
    };
    if current.as_ref() == Some(identity) {
        Ok(())
    } else {
        Err(path_object_mismatch())
    }
}

/// The error for a pathname that no longer names the object it was expected to.
pub(super) fn path_object_mismatch() -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "the pathname stopped naming the expected file object",
    ))
}

/// Whether an open failed because `O_NOFOLLOW` met a symbolic link: `ELOOP` on
/// Linux, `EMLINK` on some BSDs.
#[cfg(unix)]
fn is_symlink_refusal(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ELOOP) | Some(libc::EMLINK))
}

/// Windows opens through a reparse point, so there is no such refusal: the
/// target's identity is compared instead.
#[cfg(windows)]
fn is_symlink_refusal(_error: &std::io::Error) -> bool {
    false
}

/// The replacement a publication renames over its target, kept so the writer
/// can tell it from anything else that turns up under the target's name.
///
/// A replacement is written and validated through one handle, then renamed
/// over the writer's path, and the writer reopens the path. The reopen is by
/// name, and between the rename and the reopen the name can come to refer to
/// another file. The identity read here, from the handle the replacement was
/// written through, is what the reopened handle is compared with.
///
/// A handle on the replacement, the pin, is held until the writer lock takes
/// it over, so the object cannot be freed and its identity given to a new file
/// in between: equal identity bytes mean the same object. The pin also holds
/// the single-writer object lock on the replacement from before it is
/// published (see [`PublishedObject::capture`]).
///
/// On Unix the pin is a duplicate of the handle the replacement was written
/// through. On Windows it is a read-only open of its own: the handle the
/// replacement was written through has delete access, which a rename through
/// it needs, and as long as any handle with delete access is open on a file,
/// Windows refuses every open of that file that does not share deletion (the
/// C runtime's `fopen`, .NET's `FileShare.ReadWrite`). The pin, which the
/// writer keeps for as long as it writes the published file, has no delete
/// access; the handle with it, the mover, is closed once the rename is done.
///
/// Windows has one exception. `ReplaceFileW` refuses a replacement that any
/// handle still has open, so where the volume cannot rename through the pin
/// (see [`publish_replacement`]) the pin is closed before that call. The
/// comparison then relies on the volume serial and file index alone; NTFS
/// puts a reuse sequence number in the file index, which is what keeps a
/// recycled record from comparing equal there.
pub(super) struct PublishedObject {
    identity: [u8; 16],
    pin: Option<File>,
    #[cfg(windows)]
    mover: Option<File>,
}

impl PublishedObject {
    /// Also takes the single-writer object lock on the replacement, before it
    /// is renamed over the target. A lock taken after the rename left the
    /// published object unlocked until the writer reopened it, and a second
    /// writer opening it through a hard link in that window acquired it while
    /// this writer was alive. The rebind adopts this lock
    /// ([`PublishedObject::take_locked_guard`]); when nothing adopts it, it goes
    /// away with the pin.
    fn capture(replacement: &File, replacement_path: &Path) -> Result<Self> {
        let identity = opened_file_identity_array(replacement)?;
        #[cfg(windows)]
        let pin = {
            let pin = crate::primary_file::open_data_file(
                OpenOptions::new().read(true),
                replacement_path,
            )?;
            if opened_file_identity_array(&pin)? != identity {
                return Err(path_object_mismatch());
            }
            pin
        };
        #[cfg(not(windows))]
        let pin = {
            let _ = replacement_path;
            replacement.try_clone()?
        };
        match try_lock_native_guard(&pin) {
            Ok(()) => {}
            // Nothing but this writer has the replacement open: it was created
            // under a fresh name. A conflict means some other process opened
            // and locked it there, and publishing it would hand that process
            // the target.
            Err(WriterGuardLockError::WouldBlock) => {
                return Err(Error::WriterLockHeld(String::from(
                    "the replacement file is locked by another writer",
                )));
            }
            Err(WriterGuardLockError::Io(error)) => return Err(error.into()),
        }
        Ok(Self {
            identity,
            pin: Some(pin),
            #[cfg(windows)]
            mover: Some(replacement.try_clone()?),
        })
    }

    /// The handle that holds the object lock [`PublishedObject::capture`] took
    /// on the replacement, for the writer lock to keep once the replacement is
    /// published. Taken rather than duplicated, so that nothing can fail
    /// between publication and the writer holding it: the writer takes it
    /// before it reopens the published file, and a reopen that fails leaves the
    /// file locked by the writer, not unlocked. `None` when the pin had to be
    /// closed before publication (Windows only, see [`publish_replacement`]):
    /// the caller then locks the handle it reopened.
    pub(super) fn take_locked_guard(&mut self) -> Option<File> {
        self.pin.take()
    }

    /// Refuses unless `reopened` is a handle on the replacement itself.
    pub(super) fn ensure_is(&self, reopened: &File) -> Result<()> {
        if opened_file_identity_array(reopened)? == self.identity {
            Ok(())
        } else {
            Err(path_object_mismatch())
        }
    }
}

/// The generation a replacement takes the place of, as the writer holds it
/// open: the source of what a published replacement must keep. It acts on the
/// open object and never on what the path names now.
pub(crate) trait PreviousGeneration {
    /// Gives `to`, a handle with `WRITE_DAC` access, this generation's
    /// discretionary access control list.
    #[cfg(windows)]
    fn copy_access_control_to(&self, to: &File) -> std::io::Result<()>;
}

#[cfg(windows)]
impl PreviousGeneration for File {
    fn copy_access_control_to(&self, to: &File) -> std::io::Result<()> {
        copy_access_control(self, to)
    }
}

/// Publishes a sealed replacement over `target`, keeping the object lock its
/// pin holds.
///
/// Unix renames by path: a rename moves a name, and the pin keeps its lock on
/// the object the name now refers to.
///
/// Windows renames through a handle on the replacement itself
/// (`FileRenameInfoEx` with `FILE_RENAME_FLAG_POSIX_SEMANTICS`), so the object
/// the pin holds locked is the one that is published, and handles still open
/// on the previous generation
/// (the writer's own, readers') keep reading it, as on Unix. `ReplaceFileW`,
/// which this used before, refuses a replacement with any handle open, so the
/// object was unlocked from before the call until the writer reopened it. A
/// volume that cannot rename this way (one without POSIX rename semantics)
/// still publishes through `ReplaceFileW`, with the pin closed first; the
/// rebind then locks the reopened handle, and the window remains there.
pub(super) fn publish_replacement(
    published: &mut PublishedObject,
    replacement: &Path,
    target: &Path,
    previous: &impl PreviousGeneration,
    flush: crate::DeviceFlush,
) -> Result<ReplaceDurability> {
    #[cfg(not(windows))]
    let _ = previous;
    #[cfg(windows)]
    {
        #[cfg(feature = "__test-fault-injection")]
        take_injected_replace_indeterminate(replacement, target)?;
        if let Some(mover) = published.mover.as_ref() {
            // The target is named by a path that is resolved once, here, so
            // a working directory changed meanwhile does not move it.
            let absolute;
            let target = if target.is_absolute() {
                target
            } else {
                absolute = std::path::absolute(target)?;
                absolute.as_path()
            };
            // The temp must still be found where it was made, as a rename by
            // path would require, or a working directory changed since then
            // would send the replacement elsewhere.
            let verified = {
                use crate::win32::{GENERIC_READ, WRITE_DAC};
                use std::os::windows::fs::OpenOptionsExt;
                crate::primary_file::open_data_file(
                    OpenOptions::new().access_mode(GENERIC_READ | WRITE_DAC),
                    replacement,
                )?
            };
            published.ensure_is(&verified)?;
            // The rename publishes the replacement as it is, so it is given
            // the previous generation's access control list first. The list
            // is read through the writer's own handle on that generation and
            // written through the handle just verified, so neither end is
            // whatever a path names at this moment. A list that cannot be
            // copied fails the replacement with nothing published.
            previous.copy_access_control_to(&verified)?;
            drop(verified);
            crate::scalable_fault_point("replace.atomic");
            #[cfg(feature = "__test-fault-injection")]
            let renamed =
                take_injected_rename_failure().and_then(|()| rename_through_handle(mover, target));
            #[cfg(not(feature = "__test-fault-injection"))]
            let renamed = rename_through_handle(mover, target);
            crate::scalable_fault_point("replace.atomic");
            if !matches!(&renamed, Err(error) if !handle_rename_unsupported(error)) {
                // Published, or about to be through `ReplaceFileW`, which
                // refuses a replacement with any handle open: either way the
                // delete access goes.
                published.mover = None;
            }
            match renamed {
                Ok(()) => {
                    return match sync_parent_directory(target, flush) {
                        Ok(()) => Ok(ReplaceDurability::Durable),
                        Err(error) => Ok(ReplaceDurability::ParentSyncPending(error)),
                    };
                }
                Err(error) if !handle_rename_unsupported(&error) => return Err(error.into()),
                Err(_) => {
                    if let Some(pin) = published.pin.take() {
                        let _ = unlock_native_guard(&pin);
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = published;
    replace_path_atomically(replacement, target, flush)
}

#[cfg(feature = "__test-fault-injection")]
std::thread_local! {
    /// Armed rename failures.
    pub(super) static INJECTED_RENAME_FAILURES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

/// Consumes one armed rename failure.
///
/// Models a rename that fails before it reaches the file system, with both
/// names unchanged: on Windows the rename through a handle reserves a buffer
/// for the target name, and a refused reservation cannot be produced on
/// demand. The error is the one that reservation returns.
#[cfg(feature = "__test-fault-injection")]
fn take_injected_rename_failure() -> std::io::Result<()> {
    let armed = INJECTED_RENAME_FAILURES.with(|count| {
        let current = count.get();
        if current != 0 {
            count.set(current - 1);
        }
        current != 0
    });
    if armed {
        return Err(std::io::Error::from(std::io::ErrorKind::OutOfMemory));
    }
    Ok(())
}

/// Whether a failed handle rename means the volume cannot rename that way at
/// all, rather than that this rename failed: `FileRenameInfoEx` and POSIX
/// rename semantics are missing on older systems and on file systems other
/// than NTFS. Nothing was renamed either way.
#[cfg(windows)]
fn handle_rename_unsupported(error: &std::io::Error) -> bool {
    use crate::win32::{ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED};
    matches!(
        error
            .raw_os_error()
            .and_then(|code| u32::try_from(code).ok()),
        Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)
    )
}

/// Renames the file `handle` is open on to `target`, replacing what `target`
/// names, with POSIX semantics: the replaced file loses its name at once and
/// stays readable through the handles open on it. The handle needs delete
/// access. A rename either happens whole or not at all.
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows file call for a rename through an open handle"
)]
fn rename_through_handle(handle: &File, target: &Path) -> std::io::Result<()> {
    use crate::win32::{
        FILE_RENAME_FLAG_POSIX_SEMANTICS, FILE_RENAME_FLAG_REPLACE_IF_EXISTS, FILE_RENAME_INFO,
        FileRenameInfoEx, HANDLE, SetFileInformationByHandle,
    };
    use core::mem::{offset_of, size_of};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;

    // A name with no root directory handle is resolved as a Win32 path; make
    // it absolute so it means what it meant when the writer opened it.
    let absolute;
    let target = if target.is_absolute() {
        target
    } else {
        absolute = std::path::absolute(target)?;
        absolute.as_path()
    };
    let too_long = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the target path is too long to rename to",
        )
    };
    let units = target.as_os_str().encode_wide().count();
    let name_bytes = units.checked_mul(2).ok_or_else(too_long)?;
    let name_offset = offset_of!(FILE_RENAME_INFO, FileName);
    // The structure, the name over its one-unit `FileName`, and a terminator.
    let total = name_offset
        .checked_add(name_bytes)
        .and_then(|len| len.checked_add(2))
        .ok_or_else(too_long)?
        .max(size_of::<FILE_RENAME_INFO>());
    let total_u32 = u32::try_from(total).map_err(|_| too_long())?;
    let name_length = u32::try_from(name_bytes).map_err(|_| too_long())?;
    // Whole `u64` words: zeroed, and aligned for the structure on every target.
    // Reserved fallibly: a path can be 64 KiB, and a rename that cannot have
    // its buffer fails like any other rename, with both names unchanged.
    let words = total.div_ceil(size_of::<u64>());
    let mut buffer = Vec::<u64>::new();
    buffer
        .try_reserve_exact(words)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
    buffer.resize(words, 0);
    let base = buffer.as_mut_ptr().cast::<u8>();
    // SAFETY: `buffer` holds at least `total` zeroed bytes and is aligned to 8,
    // at least `FILE_RENAME_INFO`'s alignment. The header is written whole at
    // offset 0, then `units` UTF-16 units at `FileName`'s offset, which is
    // 2-aligned and ends 2 bytes before `total`; the last 2 bytes stay zero as
    // the terminator. Nothing is read, and `buffer` outlives every pointer.
    unsafe {
        base.cast::<FILE_RENAME_INFO>().write(FILE_RENAME_INFO {
            Flags: FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS,
            RootDirectory: core::ptr::null_mut(),
            FileNameLength: name_length,
            FileName: [0],
        });
        let name = base.add(name_offset).cast::<u16>();
        for (index, unit) in target.as_os_str().encode_wide().enumerate() {
            name.add(index).write(unit);
        }
    }
    // SAFETY: `handle` is open for the duration of the call, and `base` points
    // to `total` initialized bytes laid out as a `FILE_RENAME_INFO` followed by
    // its name, as the call requires for `FileRenameInfoEx`.
    let renamed = unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle() as HANDLE,
            FileRenameInfoEx,
            base.cast(),
            total_u32,
        )
    };
    if renamed == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Gives `to` the discretionary access control list of `from`, so a
/// replacement published by a rename grants what the file it replaces
/// granted, as one published by `ReplaceFileW` does. Both are open handles,
/// so the list is read from and written to those objects whatever their
/// paths name by now: `from` needs `READ_CONTROL` access, which read access
/// includes, and `to` needs `WRITE_DAC`.
///
/// The list is copied as stored, inherited entries included: both files are
/// in one directory, so those are the entries `to` inherited itself. The
/// owner, the audit list and the integrity label are not copied; setting them
/// needs privileges a writer does not usually hold.
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows security calls that copy an access control list between two open handles"
)]
pub(super) fn copy_access_control(from: &File, to: &File) -> std::io::Result<()> {
    use crate::win32::{
        DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, HANDLE, SE_DACL_AUTO_INHERIT_REQ,
        SE_DACL_AUTO_INHERITED, SECURITY_DESCRIPTOR_CONTROL_OFFSET,
        SECURITY_DESCRIPTOR_WITH_ACL_MAX, SetKernelObjectSecurity,
    };
    use core::mem::{size_of, size_of_val};
    use std::os::windows::io::AsRawHandle;

    // Whole `u64` words: aligned for the descriptor, and large enough for any
    // access control list, whose size is a `u16`.
    let mut descriptor = [0u64; SECURITY_DESCRIPTOR_WITH_ACL_MAX / size_of::<u64>()];
    let capacity = u32::try_from(size_of_val(&descriptor)).unwrap_or(u32::MAX);
    let mut needed = 0u32;
    // SAFETY: `from` is open for the duration of the call, `descriptor` is
    // writable for `capacity` bytes, and `needed` is a valid output location.
    let read = unsafe {
        GetKernelObjectSecurity(
            from.as_raw_handle() as HANDLE,
            DACL_SECURITY_INFORMATION,
            descriptor.as_mut_ptr().cast(),
            capacity,
            &mut needed,
        )
    };
    if read == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // A list marked as inherited automatically keeps that mark only when the
    // descriptor that sets it asks for it. Windows stores the descriptor
    // little-endian on every target it runs on.
    let control_at = SECURITY_DESCRIPTOR_CONTROL_OFFSET;
    let mut first = descriptor[0].to_le_bytes();
    let control = u16::from_le_bytes([first[control_at], first[control_at + 1]]);
    if control & SE_DACL_AUTO_INHERITED != 0 {
        let requested = (control | SE_DACL_AUTO_INHERIT_REQ).to_le_bytes();
        first[control_at] = requested[0];
        first[control_at + 1] = requested[1];
        descriptor[0] = u64::from_le_bytes(first);
    }
    // SAFETY: `to` is open for the duration of the call, and
    // `descriptor` holds the self-relative descriptor the call above wrote,
    // which carries the access control list named by the flag.
    let written = unsafe {
        SetKernelObjectSecurity(
            to.as_raw_handle() as HANDLE,
            DACL_SECURITY_INFORMATION,
            descriptor.as_ptr().cast(),
        )
    };
    if written == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Closes a finished replacement temp ahead of its publication and returns
/// what the rebind needs to recognise it afterwards. If that cannot be read
/// the temp is removed: nothing was published.
pub(super) fn seal_replacement_temp(
    temp_file: crate::primary_file::PrimaryFile,
    temp_path: &Path,
) -> Result<PublishedObject> {
    let published = PublishedObject::capture(temp_file.raw(), temp_path);
    drop(temp_file);
    if published.is_err() {
        let _ = remove_file(temp_path);
    }
    published
}

/// Opens the handle a [`PinnedObject`] holds: read-only, and on Unix without
/// following a symlink at the final component, so a pin can never end up
/// holding a file the name merely points at.
#[cfg(unix)]
pub(super) fn open_pin_handle(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?)
}

/// Windows counterpart. Deliberately *does* follow a reparse point, because the
/// Windows removal arm resolves the same pathname the same way: pinning the
/// link while deleting the target would compare two different objects.
///
/// The default `OpenOptions` share mode is read/write/delete, which is what
/// keeps the pin compatible with the removal that follows it: the removal opens
/// the same object for `DELETE`, which an existing handle only permits if that
/// handle shares deletion, and it opens with `FILE_SHARE_READ`, which only
/// admits existing handles whose granted access is read. A writable pin would
/// fail the second test and turn every cleanup into a sharing violation.
#[cfg(windows)]
pub(super) fn open_pin_handle(path: &Path) -> Result<File> {
    Ok(OpenOptions::new().read(true).open(path)?)
}

/// RAII owner of a rewrite/publication temp file (STO4-P2).
///
/// [`create_rewrite_temp_file`] hands back a bare `(PathBuf, File)`, so every
/// fallible step between creation and the caller's first cleanup scope is a
/// path that can leak an unpublished temp. This owns the temp from creation
/// instead: any early return - including one from a `?` the author did not
/// think about - unlinks it on drop.
///
/// Cleanup is *given up*, never assumed, through [`RewriteTemp::retain`]:
/// after a successful rename the pathname is already consumed, and after
/// [`Error::ReplacePublicationIndeterminate`] the temp may be the only
/// surviving copy of the new generation and must be preserved for out-of-band
/// reconciliation. [`RewriteTemp::cleanup_now`] deletes eagerly for
/// callers whose follow-up work (lock-marker removal) is only correct once the
/// temp is gone.
pub(super) struct RewriteTemp {
    pub(super) path: PathBuf,
    /// Handed to the writer by [`RewriteTemp::take_file`]; the writer is
    /// dropped before publication, because Windows cannot replace a file
    /// through a live handle.
    pub(super) file: Option<crate::primary_file::PrimaryFile>,
    pub(super) armed: bool,
}

impl RewriteTemp {
    /// Creates the temp a new file for `target` is built in. `existing` is
    /// the file already at `target`, as the caller's writer lock holds it
    /// open. On Windows it gives the temp its access control list, as a
    /// writer's own replacement does: the output is published over that file
    /// and takes its place, so whoever its list keeps out must not be able
    /// to open the temp either. The list is read from the held object and
    /// not from the name, which could be pointed at another file meanwhile.
    /// With no file there when the lock was taken, there is no list to keep.
    pub(super) fn create(target: &Path, existing: Option<&File>) -> Result<Self> {
        #[cfg(windows)]
        let previous = existing.map(|file| file as &dyn PreviousGeneration);
        #[cfg(not(windows))]
        let previous = {
            let _ = existing;
            None
        };
        let (path, file) = create_rewrite_temp_file(target, previous)?;
        Ok(Self {
            path,
            file: Some(file),
            armed: true,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// The open handle. Panics only if called after [`RewriteTemp::take_file`],
    /// which is a caller bug rather than a runtime condition.
    pub(super) fn file(&self) -> &File {
        self.file
            .as_ref()
            .expect("rewrite temp handle used after it was taken")
            .raw()
    }

    /// Hands over the handle that created the temp, keeping the file and the
    /// cleanup obligation here. The temp is written through this handle and
    /// not through a second open of its name. Panics only if called twice,
    /// which is a caller bug rather than a runtime condition.
    pub(super) fn take_file(&mut self) -> crate::primary_file::PrimaryFile {
        self.file
            .take()
            .expect("rewrite temp handle taken more than once")
    }

    /// Closes and deletes the temp now, and gives up the obligation.
    pub(super) fn cleanup_now(&mut self) {
        self.file = None;
        if self.armed {
            self.armed = false;
            let _ = remove_file(&self.path);
        }
    }

    /// Gives up the cleanup obligation: the temp was published, or is
    /// deliberately preserved.
    pub(super) fn retain(&mut self) {
        self.armed = false;
    }
}

impl Drop for RewriteTemp {
    fn drop(&mut self) {
        self.file = None;
        if self.armed {
            let _ = remove_file(&self.path);
        }
    }
}

#[cfg(feature = "__test-fault-injection")]
std::thread_local! {
    /// Armed post-creation rewrite-temp preparation failures (STO4-P2).
    pub(super) static INJECTED_REWRITE_TEMP_PREPARATION_FAILURES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

/// Consumes one armed rewrite-temp preparation failure (STO4-P2).
///
/// Models the permission copy that sits between the temp's creation and the
/// publication scope: a real `set_permissions` error cannot be produced on
/// demand on every host, and it was exactly the step whose `?` used to leave an
/// empty temp behind. Inert without the `__test-fault-injection` feature.
#[inline]
pub(super) fn take_injected_rewrite_temp_preparation_failure() -> Result<()> {
    #[cfg(feature = "__test-fault-injection")]
    {
        let armed = INJECTED_REWRITE_TEMP_PREPARATION_FAILURES.with(|count| {
            let current = count.get();
            if current != 0 {
                count.set(current - 1);
            }
            current != 0
        });
        if armed {
            return Err(std::io::Error::other("injected rewrite temp preparation failure").into());
        }
    }
    Ok(())
}

/// A publication-window test hook: the point's name and the pathname that
/// point is about to rely on.
#[cfg(feature = "__test-fault-injection")]
pub(super) type PublicationWindowHook = fn(&'static str, &Path);

#[cfg(feature = "__test-fault-injection")]
std::thread_local! {
    /// Test hook run at the named points of a publication, on this thread.
    /// A plain function pointer, so arming it allocates nothing.
    pub(super) static PUBLICATION_WINDOW_HOOK: std::cell::Cell<Option<PublicationWindowHook>> =
        const { std::cell::Cell::new(None) };
}

/// Runs the armed publication-window hook, if any, with the point's name and
/// the pathname that point is about to rely on.
///
/// The points sit where a publication goes from one use of a pathname to the
/// next, so a test can change the directory entry exactly there instead of
/// racing the operation:
///
/// - `"rewrite_temp.created"`: a keyed merge or compaction has created its
///   rewrite temp and has not yet written to it; `path` is the temp.
/// - `"replace.published"`: a replacement was renamed over the writer's path
///   and the writer has not yet reopened it; `path` is the writer's path.
///
/// Inert without the `__test-fault-injection` feature.
#[inline]
pub(super) fn publication_window(point: &'static str, path: &Path) {
    #[cfg(feature = "__test-fault-injection")]
    if let Some(hook) = PUBLICATION_WINDOW_HOOK.with(std::cell::Cell::get) {
        hook(point, path);
    }
    #[cfg(not(feature = "__test-fault-injection"))]
    let _ = (point, path);
}

/// Creates the temp a rewrite of `path` is built in, beside it.
///
/// `previous` is the generation the temp will replace, when there is one. On
/// Windows the temp is given that generation's access control list before a
/// byte of it is written, so a principal the file's list keeps out cannot
/// open the temp either, to read the copy or to hold a handle that could
/// change it after it is validated (see [`secure_rewrite_temp`]).
pub(crate) fn create_rewrite_temp_file(
    path: &Path,
    previous: Option<&dyn PreviousGeneration>,
) -> Result<(PathBuf, crate::primary_file::PrimaryFile)> {
    #[cfg(not(windows))]
    let _ = previous;
    let base_name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| OsString::from("varlit"));
    for attempt in 0..1000u32 {
        let mut file_name = OsString::from(".");
        file_name.push(&base_name);
        file_name.push(format!(".rewrite.{}.{}.tmp", std::process::id(), attempt));
        let temp_path = path
            .parent()
            .map(|parent| parent.join(&file_name))
            .unwrap_or_else(|| PathBuf::from(&file_name));
        // The identity of the temp the list was given to, when one was.
        #[cfg(windows)]
        let secured = match previous {
            Some(previous) => match secure_rewrite_temp(&temp_path, previous)? {
                Some(identity) => Some(identity),
                None => continue,
            },
            None => None,
        };
        #[cfg(not(windows))]
        let secured: Option<[u8; 25]> = None;
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        if secured.is_none() {
            options.create_new(true);
        }
        // Windows: delete access lets the writer publish the temp by renaming
        // it through its own handle, which keeps the single-writer lock taken
        // on it (see `publish_replacement`).
        #[cfg(windows)]
        {
            use crate::win32::{DELETE, GENERIC_READ, GENERIC_WRITE};
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(GENERIC_READ | GENERIC_WRITE | DELETE);
        }
        match options.open(&temp_path) {
            Ok(file) => {
                // The name was free between the handle that received the
                // list closing and this one opening, so it must still name
                // that object: records go only into the file that has the
                // list. Another object there is not this writer's to remove.
                if let Some(identity) = secured {
                    match rewrite_temp_identity(&file) {
                        Ok(reopened) if reopened == identity => {}
                        Ok(_) => return Err(path_object_mismatch()),
                        Err(error) => {
                            // Still this call's empty temp, as far as is
                            // known, and no owner yet to clean it up.
                            drop(file);
                            let _ = remove_file(&temp_path);
                            return Err(error);
                        }
                    }
                }
                // Anchors, if any, are installed once the header is written.
                return Ok((
                    temp_path,
                    crate::primary_file::PrimaryFile::new(file, None).disposable(),
                ));
            }
            Err(error)
                if secured.is_none() && error.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                continue;
            }
            Err(error) => {
                // The empty temp this call made has no owner yet to clean it
                // up, so it goes here.
                if secured.is_some() {
                    let _ = remove_file(&temp_path);
                }
                return Err(error.into());
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique varlit rewrite temp file",
    )
    .into())
}

/// Creates `temp_path` empty, with `previous`'s access control list, closes
/// it again and returns its identity; `None` when the name is already taken.
///
/// The file is created through a handle that shares nothing, so no one else
/// can open it until that handle closes, and the list is in place by then:
/// whoever opens it afterwards is someone the replaced file's own list
/// admits. A list that cannot be copied removes the temp and fails.
#[cfg(windows)]
fn secure_rewrite_temp(
    temp_path: &Path,
    previous: &dyn PreviousGeneration,
) -> Result<Option<[u8; 25]>> {
    use crate::win32::{GENERIC_READ, WRITE_DAC};
    use std::os::windows::fs::OpenOptionsExt;

    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | WRITE_DAC)
        .share_mode(0)
        .open(temp_path);
    let file = match created {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let secured = previous
        .copy_access_control_to(&file)
        .map_err(Error::from)
        .and_then(|()| rewrite_temp_identity(&file));
    drop(file);
    match secured {
        Ok(identity) => Ok(Some(identity)),
        Err(error) => {
            let _ = remove_file(temp_path);
            Err(error)
        }
    }
}

/// Classification of a failed Windows `ReplaceFileW` call.
///
/// Derived from the documented contract
/// (<https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew>):
/// `ERROR_UNABLE_TO_REMOVE_REPLACED` (1175) leaves the replaced file intact
/// under its original name, `ERROR_UNABLE_TO_MOVE_REPLACEMENT` (1176) and
/// `ERROR_UNABLE_TO_MOVE_REPLACEMENT_2` (1177) can leave the two files'
/// names, streams and attributes partially moved (the target pathname may
/// already have changed), and every other error occurs before any mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplacePublicationFailure {
    /// `ERROR_UNABLE_TO_REMOVE_REPLACED` (1175): the replaced file is intact
    /// under its original name; nothing was mutated.
    ReplacedFileIntact,
    /// Any other documented pre-publication error: both files retain their
    /// original names.
    PrePublication,
    /// 1176/1177: the pathname state is indeterminate. The replacement temp
    /// file must be preserved and a writer bound to the target must not
    /// blindly retry the publication.
    IndeterminatePublication,
}

pub(super) const ERROR_UNABLE_TO_REMOVE_REPLACED: i32 = 1175;
pub(super) const ERROR_UNABLE_TO_MOVE_REPLACEMENT: i32 = 1176;
pub(super) const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;

/// Classifies a raw `ReplaceFileW` OS error per the Microsoft contract.
///
/// Pure and platform-independent so the classification is unit-testable on
/// every host; only the Windows publication path feeds it live errors.
pub fn classify_replace_publication_error(raw_os_error: i32) -> ReplacePublicationFailure {
    match raw_os_error {
        ERROR_UNABLE_TO_REMOVE_REPLACED => ReplacePublicationFailure::ReplacedFileIntact,
        ERROR_UNABLE_TO_MOVE_REPLACEMENT | ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 => {
            ReplacePublicationFailure::IndeterminatePublication
        }
        _ => ReplacePublicationFailure::PrePublication,
    }
}

/// Outcome of a pathname publication whose rename step succeeded.
///
/// `Err` from [`replace_path_atomically`] means the publication itself failed.
/// With one exception the target pathname still resolves to the previous
/// generation and the caller may delete its temp file; the exception is
/// [`Error::ReplacePublicationIndeterminate`], after which the pathname state
/// is unknown, the replacement temp file must be preserved for reconciliation
/// and any writer bound to the target must be poisoned instead of retrying
/// Once the rename has happened the target is already the new
/// generation, so a later durability failure must not be reported as a plain
/// error: callers must keep operating on the published generation (rebind or
/// poison the writer) and surface [`Error::PublishedButParentSyncPending`]
/// instead.
#[derive(Debug)]
pub(crate) enum ReplaceDurability {
    /// The replacement is visible at the target path and the parent-directory
    /// entry was synced.
    Durable,
    /// The replacement is visible at the target path, but the parent-directory
    /// sync failed, so the rename is not yet guaranteed to survive power loss.
    ParentSyncPending(Error),
}

#[cfg(not(windows))]
pub(crate) fn replace_path_atomically(
    replacement: &Path,
    target: &Path,
    flush: crate::DeviceFlush,
) -> Result<ReplaceDurability> {
    #[cfg(feature = "__test-fault-injection")]
    take_injected_replace_indeterminate(replacement, target)?;
    #[cfg(feature = "__test-fault-injection")]
    take_injected_rename_failure()?;
    crate::scalable_fault_point("replace.atomic");
    let replace = std::fs::rename(replacement, target);
    crate::scalable_fault_point("replace.atomic");
    replace?;
    match sync_parent_directory(target, flush) {
        Ok(()) => Ok(ReplaceDurability::Durable),
        Err(error) => Ok(ReplaceDurability::ParentSyncPending(error)),
    }
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "Windows file calls for atomic replacement")]
pub(crate) fn replace_path_atomically(
    replacement: &Path,
    target: &Path,
    flush: crate::DeviceFlush,
) -> Result<ReplaceDurability> {
    use crate::win32::ReplaceFileW;
    use std::os::windows::ffi::OsStrExt;

    #[cfg(feature = "__test-fault-injection")]
    take_injected_replace_indeterminate(replacement, target)?;
    #[cfg(feature = "__test-fault-injection")]
    take_injected_rename_failure()?;

    if !target.exists() {
        crate::scalable_fault_point("replace.atomic");
        let replace = std::fs::rename(replacement, target);
        crate::scalable_fault_point("replace.atomic");
        replace?;
        return match sync_parent_directory(target, flush) {
            Ok(()) => Ok(ReplaceDurability::Durable),
            Err(error) => Ok(ReplaceDurability::ParentSyncPending(error)),
        };
    }

    // Captured before the call so an indeterminate 1176/1177 failure can be
    // reconciled cheaply afterwards: if the target pathname then resolves to
    // this exact OS object, the replacement de facto owns the target name.
    let replacement_identity =
        crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), replacement)
            .ok()
            .and_then(|file| opened_file_identity(&file).ok());

    let replacement_wide: Vec<u16> = replacement
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let target_wide: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    crate::scalable_fault_point("replace.atomic");
    let ok = unsafe {
        ReplaceFileW(
            target_wide.as_ptr(),
            replacement_wide.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    crate::scalable_fault_point("replace.atomic");
    if ok == 0 {
        let os_error = std::io::Error::last_os_error();
        return match classify_replace_publication_error(os_error.raw_os_error().unwrap_or(0)) {
            // 1175 is a documented no-mutation outcome and every other code is
            // a documented pre-publication failure: both names are unchanged,
            // so the caller may treat this as "target untouched" and delete
            // its temp file.
            ReplacePublicationFailure::ReplacedFileIntact
            | ReplacePublicationFailure::PrePublication => Err(os_error.into()),
            ReplacePublicationFailure::IndeterminatePublication => {
                if replacement_identity
                    .as_deref()
                    .is_some_and(|identity| path_resolves_to_object(target, identity))
                {
                    // Reconciled: the replacement object now owns the target
                    // pathname, so the publication effectively happened.
                    match sync_parent_directory(target, flush) {
                        Ok(()) => Ok(ReplaceDurability::Durable),
                        Err(error) => Ok(ReplaceDurability::ParentSyncPending(error)),
                    }
                } else {
                    // Unreconciled: names may be partially moved. The caller
                    // must preserve the replacement temp file and poison any
                    // writer bound to the target.
                    Err(Error::ReplacePublicationIndeterminate {
                        path: target.display().to_string(),
                        replacement: replacement.display().to_string(),
                        source: os_error,
                    })
                }
            }
        };
    }
    match sync_parent_directory(target, flush) {
        Ok(()) => Ok(ReplaceDurability::Durable),
        Err(error) => Ok(ReplaceDurability::ParentSyncPending(error)),
    }
}

/// Returns whether `path` currently resolves to the OS file object with the
/// given identity bytes. Any open or identity failure counts as "no".
///
/// Not Windows-only any more: [`VarlitFile::is_current`] is the public half of
/// exactly this question and needs the same answer on both platforms.
pub(super) fn path_resolves_to_object(path: &Path, identity: &[u8]) -> bool {
    crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), path)
        .ok()
        .and_then(|file| opened_file_identity(&file).ok())
        .is_some_and(|current| current == identity)
}

pub(crate) fn sync_parent_directory(path: &Path, flush: crate::DeviceFlush) -> Result<()> {
    sync_parent_directory_with(path, None, flush)
}

/// Syncs the directory that holds `path`, through `opened` when the caller
/// opened that directory earlier.
///
/// A writer that creates a file opens its parent at create time and keeps the
/// handle until the first durability request, so that request opens nothing by
/// name. On Windows, opening by name converts the path to UTF-16 in a heap
/// buffer, which would make a new writer's first `sync` allocate. With `None`
/// the directory is opened here, and an open failure is reported the same way
/// as a sync failure.
pub(crate) fn sync_parent_directory_with(
    path: &Path,
    opened: Option<&File>,
    flush: crate::DeviceFlush,
) -> Result<()> {
    #[cfg(test)]
    record_parent_directory_sync();
    #[cfg(test)]
    fail_parent_sync_if_requested()?;
    let owned;
    let directory = match opened {
        Some(directory) => directory,
        None => {
            owned = open_parent_directory(path)?;
            &owned
        }
    };
    crate::scalable_fault_point("replace.parent_sync");
    #[cfg(feature = "__test-fault-injection")]
    take_injected_parent_sync_failure()?;
    let sync = crate::durability::sync_all(directory, flush);
    crate::scalable_fault_point("replace.parent_sync");
    sync?;
    Ok(())
}

/// The directory a pathname names its entry in.
///
/// `parent()` of a single-component relative path is an empty path, not
/// `None`, so the fallback below is unreachable without the filter and the
/// open lands on "" — a pathname with no directory component made every
/// `sync` report `PublishedButParentSyncPending`.
fn parent_directory_path(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(unix)]
pub(crate) fn open_parent_directory(path: &Path) -> std::io::Result<File> {
    File::open(parent_directory_path(path))
}

#[cfg(windows)]
pub(crate) fn open_parent_directory(path: &Path) -> std::io::Result<File> {
    use crate::win32::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use std::os::windows::fs::OpenOptionsExt;

    // FlushFileBuffers requires GENERIC_WRITE on the handle
    // (https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers),
    // so the directory must be opened with write access; a read-only directory
    // handle fails the flush with ERROR_ACCESS_DENIED on NTFS and the earlier
    // code silently promoted that refusal to `Durable`. Any open or flush
    // failure now propagates so the caller reports `ParentSyncPending`
    // instead of a false durability claim.
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(parent_directory_path(path))
}

#[cfg(feature = "__test-fault-injection")]
pub(super) static INJECTED_PARENT_SYNC_FAILURES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "__test-fault-injection")]
pub(super) fn take_injected_parent_sync_failure() -> Result<()> {
    use std::sync::atomic::Ordering;

    let mut current = INJECTED_PARENT_SYNC_FAILURES.load(Ordering::Acquire);
    while current != 0 {
        match INJECTED_PARENT_SYNC_FAILURES.compare_exchange(
            current,
            current - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                return Err(std::io::Error::other("injected parent-directory sync failure").into());
            }
            Err(observed) => current = observed,
        }
    }
    Ok(())
}

#[cfg(feature = "__test-fault-injection")]
pub(super) static INJECTED_REPLACE_INDETERMINATE_FAILURES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "__test-fault-injection")]
pub(super) fn take_injected_replace_indeterminate(replacement: &Path, target: &Path) -> Result<()> {
    use std::sync::atomic::Ordering;

    let mut current = INJECTED_REPLACE_INDETERMINATE_FAILURES.load(Ordering::Acquire);
    while current != 0 {
        match INJECTED_REPLACE_INDETERMINATE_FAILURES.compare_exchange(
            current,
            current - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                // The publication is not attempted, so from the caller's
                // perspective this behaves exactly like an unreconciled
                // 1176/1177: the pathname state is unknown and the temp file
                // still exists.
                return Err(Error::ReplacePublicationIndeterminate {
                    path: target.display().to_string(),
                    replacement: replacement.display().to_string(),
                    source: std::io::Error::other("injected indeterminate replacement failure"),
                });
            }
            Err(observed) => current = observed,
        }
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static PARENT_DIRECTORY_SYNC_CALLS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(test)]
pub(super) fn record_parent_directory_sync() {
    PARENT_DIRECTORY_SYNC_CALLS.set(PARENT_DIRECTORY_SYNC_CALLS.get() + 1);
}

#[cfg(test)]
pub(super) fn reset_parent_directory_sync_calls() {
    PARENT_DIRECTORY_SYNC_CALLS.set(0);
}

#[cfg(test)]
pub(super) fn parent_directory_sync_calls() -> u64 {
    PARENT_DIRECTORY_SYNC_CALLS.get()
}

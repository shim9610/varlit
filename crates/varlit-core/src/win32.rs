//! The Windows API Varlit calls, declared here instead of through a binding
//! crate.
//!
//! Every function is exported by `kernel32.dll`, or the two security
//! functions by `advapi32.dll`, and linked through the import library of that
//! name the Windows toolchains ship, so 32-bit x86 resolves the decorated
//! `stdcall` names (`_LockFileEx@24`) and 64-bit the plain ones. Names, signatures, layouts and values follow the Windows SDK
//! headers (`fileapi.h`, `minwinbase.h`, `winbase.h`, `processthreadsapi.h`,
//! `synchapi.h`, `ioapiset.h`, `winioctl.h`, `winnt.h`, `winerror.h`) and were
//! checked against `windows-sys` 0.61.2, which this module replaces.
//!
//! The types and constants compile on every target under `cfg(test)`, so the
//! layout assertions below run on 64-bit and 32-bit Linux as well; the
//! functions exist only on Windows.
#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::upper_case_acronyms,
    reason = "the Windows API's own names, so call sites read like its documentation"
)]
#![cfg_attr(
    not(windows),
    allow(
        dead_code,
        reason = "off Windows only the layout tests use these definitions"
    )
)]

use core::ffi::c_void;

pub(crate) type BOOL = i32;
pub(crate) type HANDLE = *mut c_void;

// Error codes (`winerror.h`).
pub(crate) const ERROR_LOCK_VIOLATION: u32 = 33;
pub(crate) const ERROR_INVALID_FUNCTION: u32 = 1;
pub(crate) const ERROR_NOT_SUPPORTED: u32 = 50;
pub(crate) const ERROR_INVALID_PARAMETER: u32 = 87;

// Access rights (`winnt.h`).
pub(crate) const GENERIC_READ: u32 = 0x8000_0000;
pub(crate) const GENERIC_WRITE: u32 = 0x4000_0000;
pub(crate) const DELETE: u32 = 0x0001_0000;
pub(crate) const SYNCHRONIZE: u32 = 0x0010_0000;
pub(crate) const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
pub(crate) const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x0000_1000;
pub(crate) const WRITE_DAC: u32 = 0x0004_0000;

// `SECURITY_INFORMATION` and `SECURITY_DESCRIPTOR_CONTROL` bits (`winnt.h`).
pub(crate) const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
pub(crate) const SE_DACL_AUTO_INHERIT_REQ: u16 = 0x0100;
pub(crate) const SE_DACL_AUTO_INHERITED: u16 = 0x0400;
/// The size of an access control list is a `u16` (`ACL::AclSize`), so a
/// self-relative descriptor that holds only one is smaller than this.
pub(crate) const SECURITY_DESCRIPTOR_WITH_ACL_MAX: usize = 0x1_0000 + 64;
/// Byte offset of `Control` in a self-relative `SECURITY_DESCRIPTOR`
/// (`Revision` and `Sbz1`, one byte each, precede it).
pub(crate) const SECURITY_DESCRIPTOR_CONTROL_OFFSET: usize = 2;

// Sharing modes, attributes and flags for `CreateFileW` (`winnt.h`,
// `fileapi.h`), passed through `std::os::windows::fs::OpenOptionsExt`.
pub(crate) const FILE_SHARE_READ: u32 = 0x0000_0001;
pub(crate) const FILE_SHARE_WRITE: u32 = 0x0000_0002;
pub(crate) const FILE_SHARE_DELETE: u32 = 0x0000_0004;
pub(crate) const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub(crate) const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;
pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
pub(crate) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub(crate) const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

/// `CreateFileW`'s creation disposition that opens only an existing file
/// (`fileapi.h`).
pub(crate) const OPEN_EXISTING: u32 = 3;

// `LockFileEx` flags (`minwinbase.h`).
pub(crate) const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
pub(crate) const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;

// `WaitForSingleObject` results (`winbase.h`, `winerror.h`).
pub(crate) const WAIT_OBJECT_0: u32 = 0;
pub(crate) const WAIT_TIMEOUT: u32 = 0x0000_0102;

/// `GetCompressedFileSizeW`'s failure value (`fileapi.h`).
#[cfg(test)]
pub(crate) const INVALID_FILE_SIZE: u32 = 0xFFFF_FFFF;

/// `CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 49, METHOD_BUFFERED, FILE_SPECIAL_ACCESS)`
/// (`winioctl.h`).
pub(crate) const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;

/// `FILE_INFO_BY_HANDLE_CLASS::FileDispositionInfo` (`minwinbase.h`).
pub(crate) const FileDispositionInfo: i32 = 4;
/// `FILE_INFO_BY_HANDLE_CLASS::FileRenameInfoEx` (`minwinbase.h`).
pub(crate) const FileRenameInfoEx: i32 = 22;

/// `FILE_INFO_BY_HANDLE_CLASS::FileIdInfo` (`minwinbase.h`).
pub(crate) const FileIdInfo: i32 = 18;

// `FILE_RENAME_INFO` flags for `FileRenameInfoEx` (`winbase.h`).
pub(crate) const FILE_RENAME_FLAG_REPLACE_IF_EXISTS: u32 = 0x0000_0001;
pub(crate) const FILE_RENAME_FLAG_POSIX_SEMANTICS: u32 = 0x0000_0002;

/// `FILETIME` (`minwinbase.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FILETIME {
    pub(crate) dwLowDateTime: u32,
    pub(crate) dwHighDateTime: u32,
}

/// `FILE_ID_128` (`winnt.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FILE_ID_128 {
    pub(crate) Identifier: [u8; 16],
}

/// `FILE_ID_INFO` (`winbase.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FILE_ID_INFO {
    pub(crate) VolumeSerialNumber: u64,
    pub(crate) FileId: FILE_ID_128,
}

/// `BY_HANDLE_FILE_INFORMATION` (`fileapi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BY_HANDLE_FILE_INFORMATION {
    pub(crate) dwFileAttributes: u32,
    pub(crate) ftCreationTime: FILETIME,
    pub(crate) ftLastAccessTime: FILETIME,
    pub(crate) ftLastWriteTime: FILETIME,
    pub(crate) dwVolumeSerialNumber: u32,
    pub(crate) nFileSizeHigh: u32,
    pub(crate) nFileSizeLow: u32,
    pub(crate) nNumberOfLinks: u32,
    pub(crate) nFileIndexHigh: u32,
    pub(crate) nFileIndexLow: u32,
}

/// `OVERLAPPED` (`minwinbase.h`).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OVERLAPPED {
    pub(crate) Internal: usize,
    pub(crate) InternalHigh: usize,
    pub(crate) Anonymous: OVERLAPPED_0,
    pub(crate) hEvent: HANDLE,
}

/// The offset-or-pointer union inside `OVERLAPPED`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union OVERLAPPED_0 {
    pub(crate) Anonymous: OVERLAPPED_0_0,
    pub(crate) Pointer: *mut c_void,
}

/// The 64-bit file offset inside `OVERLAPPED`, split in two halves.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OVERLAPPED_0_0 {
    pub(crate) Offset: u32,
    pub(crate) OffsetHigh: u32,
}

impl Default for OVERLAPPED {
    /// All zero, as the API requires of a synchronous call's `OVERLAPPED`.
    /// The offset arm is the wider one on every target, so it zeroes the
    /// whole union.
    fn default() -> Self {
        Self {
            Internal: 0,
            InternalHigh: 0,
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0::default(),
            },
            hEvent: core::ptr::null_mut(),
        }
    }
}

/// `FILE_DISPOSITION_INFO` (`winbase.h`); `DeleteFile` is a `BOOLEAN`, one
/// byte that is 0 or 1.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FILE_DISPOSITION_INFO {
    pub(crate) DeleteFile: u8,
}

/// `FILE_RENAME_INFO` (`winbase.h`), in its `FileRenameInfoEx` form: the
/// leading union holds `Flags`. `FileName` is variable-length: the structure
/// is the header of a larger buffer that carries `FileNameLength` bytes of
/// name from `FileName` on.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct FILE_RENAME_INFO {
    pub(crate) Flags: u32,
    pub(crate) RootDirectory: HANDLE,
    pub(crate) FileNameLength: u32,
    pub(crate) FileName: [u16; 1],
}

// Layouts as the C compiler lays the structures out for each pointer width.
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<FILETIME>() == 8 && align_of::<FILETIME>() == 4);
    assert!(size_of::<FILE_ID_128>() == 16 && align_of::<FILE_ID_128>() == 1);
    assert!(size_of::<FILE_ID_INFO>() == 24);
    assert!(offset_of!(FILE_ID_INFO, FileId) == 8);
    assert!(size_of::<BY_HANDLE_FILE_INFORMATION>() == 52);
    assert!(align_of::<BY_HANDLE_FILE_INFORMATION>() == 4);
    assert!(offset_of!(BY_HANDLE_FILE_INFORMATION, ftCreationTime) == 4);
    assert!(offset_of!(BY_HANDLE_FILE_INFORMATION, dwVolumeSerialNumber) == 28);
    assert!(offset_of!(BY_HANDLE_FILE_INFORMATION, nNumberOfLinks) == 40);
    assert!(offset_of!(BY_HANDLE_FILE_INFORMATION, nFileIndexHigh) == 44);
    assert!(offset_of!(BY_HANDLE_FILE_INFORMATION, nFileIndexLow) == 48);
    assert!(size_of::<OVERLAPPED_0_0>() == 8 && align_of::<OVERLAPPED_0_0>() == 4);
    assert!(size_of::<FILE_DISPOSITION_INFO>() == 1);
};

#[cfg(target_pointer_width = "64")]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<OVERLAPPED>() == 32 && align_of::<OVERLAPPED>() == 8);
    assert!(offset_of!(OVERLAPPED, Internal) == 0);
    assert!(offset_of!(OVERLAPPED, InternalHigh) == 8);
    assert!(offset_of!(OVERLAPPED, Anonymous) == 16);
    assert!(offset_of!(OVERLAPPED, hEvent) == 24);
    assert!(size_of::<OVERLAPPED_0>() == 8 && align_of::<OVERLAPPED_0>() == 8);
    assert!(size_of::<FILE_RENAME_INFO>() == 24 && align_of::<FILE_RENAME_INFO>() == 8);
    assert!(offset_of!(FILE_RENAME_INFO, RootDirectory) == 8);
    assert!(offset_of!(FILE_RENAME_INFO, FileNameLength) == 16);
    assert!(offset_of!(FILE_RENAME_INFO, FileName) == 20);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<OVERLAPPED>() == 20 && align_of::<OVERLAPPED>() == 4);
    assert!(offset_of!(OVERLAPPED, Internal) == 0);
    assert!(offset_of!(OVERLAPPED, InternalHigh) == 4);
    assert!(offset_of!(OVERLAPPED, Anonymous) == 8);
    assert!(offset_of!(OVERLAPPED, hEvent) == 16);
    assert!(size_of::<OVERLAPPED_0>() == 8 && align_of::<OVERLAPPED_0>() == 4);
    assert!(size_of::<FILE_RENAME_INFO>() == 16 && align_of::<FILE_RENAME_INFO>() == 4);
    assert!(offset_of!(FILE_RENAME_INFO, RootDirectory) == 4);
    assert!(offset_of!(FILE_RENAME_INFO, FileNameLength) == 8);
    assert!(offset_of!(FILE_RENAME_INFO, FileName) == 12);
};

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "declares the kernel32 functions; every call site is an unsafe block with its own SAFETY argument"
)]
#[link(name = "kernel32")]
unsafe extern "system" {
    pub(crate) fn CloseHandle(hObject: HANDLE) -> BOOL;
    pub(crate) fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        lpSecurityAttributes: *const c_void,
        dwCreationDisposition: u32,
        dwFlagsAndAttributes: u32,
        hTemplateFile: HANDLE,
    ) -> HANDLE;
    pub(crate) fn DeviceIoControl(
        hDevice: HANDLE,
        dwIoControlCode: u32,
        lpInBuffer: *const c_void,
        nInBufferSize: u32,
        lpOutBuffer: *mut c_void,
        nOutBufferSize: u32,
        lpBytesReturned: *mut u32,
        lpOverlapped: *mut OVERLAPPED,
    ) -> BOOL;
    pub(crate) fn GetFileInformationByHandle(
        hFile: HANDLE,
        lpFileInformation: *mut BY_HANDLE_FILE_INFORMATION,
    ) -> BOOL;
    pub(crate) fn GetFileInformationByHandleEx(
        hFile: HANDLE,
        FileInformationClass: i32,
        lpFileInformation: *mut c_void,
        dwBufferSize: u32,
    ) -> BOOL;
    pub(crate) fn LockFileEx(
        hFile: HANDLE,
        dwFlags: u32,
        dwReserved: u32,
        nNumberOfBytesToLockLow: u32,
        nNumberOfBytesToLockHigh: u32,
        lpOverlapped: *mut OVERLAPPED,
    ) -> BOOL;
    pub(crate) fn OpenProcess(
        dwDesiredAccess: u32,
        bInheritHandle: BOOL,
        dwProcessId: u32,
    ) -> HANDLE;
    pub(crate) fn ReplaceFileW(
        lpReplacedFileName: *const u16,
        lpReplacementFileName: *const u16,
        lpBackupFileName: *const u16,
        dwReplaceFlags: u32,
        lpExclude: *const c_void,
        lpReserved: *const c_void,
    ) -> BOOL;
    pub(crate) fn SetFileInformationByHandle(
        hFile: HANDLE,
        FileInformationClass: i32,
        lpFileInformation: *const c_void,
        dwBufferSize: u32,
    ) -> BOOL;
    pub(crate) fn UnlockFileEx(
        hFile: HANDLE,
        dwReserved: u32,
        nNumberOfBytesToUnlockLow: u32,
        nNumberOfBytesToUnlockHigh: u32,
        lpOverlapped: *mut OVERLAPPED,
    ) -> BOOL;
    pub(crate) fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: u32) -> u32;
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "declares the advapi32 functions; every call site is an unsafe block with its own SAFETY argument"
)]
#[link(name = "advapi32")]
unsafe extern "system" {
    pub(crate) fn GetKernelObjectSecurity(
        Handle: HANDLE,
        RequestedInformation: u32,
        pSecurityDescriptor: *mut c_void,
        nLength: u32,
        lpnLengthNeeded: *mut u32,
    ) -> BOOL;
    pub(crate) fn SetKernelObjectSecurity(
        Handle: HANDLE,
        SecurityInformation: u32,
        SecurityDescriptor: *const c_void,
    ) -> BOOL;
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "declares the kernel32 functions used only by the test-only allocation probe"
)]
#[link(name = "kernel32")]
#[cfg(test)]
unsafe extern "system" {
    pub(crate) fn GetCompressedFileSizeW(lpFileName: *const u16, lpFileSizeHigh: *mut u32) -> u32;
    pub(crate) fn GetLastError() -> u32;
    pub(crate) fn GetVolumeInformationW(
        lpRootPathName: *const u16,
        lpVolumeNameBuffer: *mut u16,
        nVolumeNameSize: u32,
        lpVolumeSerialNumber: *mut u32,
        lpMaximumComponentLength: *mut u32,
        lpFileSystemFlags: *mut u32,
        lpFileSystemNameBuffer: *mut u16,
        nFileSystemNameSize: u32,
    ) -> BOOL;
    pub(crate) fn GetVolumePathNameW(
        lpszFileName: *const u16,
        lpszVolumePathName: *mut u16,
        cchBufferLength: u32,
    ) -> BOOL;
    pub(crate) fn SetLastError(dwErrCode: u32);
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn overlapped_matches_the_c_layout_for_this_pointer_width() {
        let pointer = size_of::<usize>();
        assert_eq!(offset_of!(OVERLAPPED, Internal), 0);
        assert_eq!(offset_of!(OVERLAPPED, InternalHigh), pointer);
        assert_eq!(offset_of!(OVERLAPPED, Anonymous), 2 * pointer);
        assert_eq!(offset_of!(OVERLAPPED, hEvent), 2 * pointer + 8);
        assert_eq!(size_of::<OVERLAPPED>(), 3 * pointer + 8);
        assert_eq!(align_of::<OVERLAPPED>(), pointer);
        assert_eq!(offset_of!(OVERLAPPED_0_0, Offset), 0);
        assert_eq!(offset_of!(OVERLAPPED_0_0, OffsetHigh), 4);
    }

    #[test]
    fn default_overlapped_is_all_zero_with_the_offset_in_place() {
        let mut overlapped = OVERLAPPED::default();
        assert_eq!(overlapped.Internal, 0);
        assert_eq!(overlapped.InternalHigh, 0);
        assert!(overlapped.hEvent.is_null());
        overlapped.Anonymous.Anonymous = OVERLAPPED_0_0 {
            Offset: 0x0403_0201,
            OffsetHigh: 0x0807_0605,
        };
        assert_eq!(overlapped.Internal, 0);
        assert!(overlapped.hEvent.is_null());
    }

    #[test]
    fn by_handle_file_information_matches_the_c_layout() {
        assert_eq!(size_of::<FILETIME>(), 8);
        assert_eq!(size_of::<BY_HANDLE_FILE_INFORMATION>(), 52);
        assert_eq!(align_of::<BY_HANDLE_FILE_INFORMATION>(), 4);
        let offsets = [
            offset_of!(BY_HANDLE_FILE_INFORMATION, dwFileAttributes),
            offset_of!(BY_HANDLE_FILE_INFORMATION, ftCreationTime),
            offset_of!(BY_HANDLE_FILE_INFORMATION, ftLastAccessTime),
            offset_of!(BY_HANDLE_FILE_INFORMATION, ftLastWriteTime),
            offset_of!(BY_HANDLE_FILE_INFORMATION, dwVolumeSerialNumber),
            offset_of!(BY_HANDLE_FILE_INFORMATION, nFileSizeHigh),
            offset_of!(BY_HANDLE_FILE_INFORMATION, nFileSizeLow),
            offset_of!(BY_HANDLE_FILE_INFORMATION, nNumberOfLinks),
            offset_of!(BY_HANDLE_FILE_INFORMATION, nFileIndexHigh),
            offset_of!(BY_HANDLE_FILE_INFORMATION, nFileIndexLow),
        ];
        assert_eq!(offsets, [0, 4, 12, 20, 28, 32, 36, 40, 44, 48]);
        assert_eq!(size_of::<FILE_DISPOSITION_INFO>(), 1);
    }

    #[test]
    fn file_rename_info_matches_the_c_layout_for_this_pointer_width() {
        let pointer = size_of::<usize>();
        assert_eq!(offset_of!(FILE_RENAME_INFO, Flags), 0);
        assert_eq!(offset_of!(FILE_RENAME_INFO, RootDirectory), pointer);
        assert_eq!(offset_of!(FILE_RENAME_INFO, FileNameLength), 2 * pointer);
        assert_eq!(offset_of!(FILE_RENAME_INFO, FileName), 2 * pointer + 4);
        // The one-unit name ends 6 bytes past the length; the structure is
        // padded to its pointer alignment: 24 bytes on 64-bit, 16 on 32-bit.
        assert_eq!(
            size_of::<FILE_RENAME_INFO>(),
            (2 * pointer + 6).next_multiple_of(pointer)
        );
        assert_eq!(align_of::<FILE_RENAME_INFO>(), pointer);
    }

    #[test]
    fn constants_match_the_sdk_values() {
        // FSCTL_SET_SPARSE = CTL_CODE(FILE_DEVICE_FILE_SYSTEM = 9, 49,
        // METHOD_BUFFERED = 0, FILE_SPECIAL_ACCESS = 0).
        assert_eq!(FSCTL_SET_SPARSE, (9 << 16) | (49 << 2));
        assert_eq!(
            [FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_SHARE_DELETE],
            [1, 2, 4]
        );
        assert_eq!([LOCKFILE_FAIL_IMMEDIATELY, LOCKFILE_EXCLUSIVE_LOCK], [1, 2]);
        assert_eq!(
            [ERROR_LOCK_VIOLATION, ERROR_INVALID_PARAMETER, WAIT_TIMEOUT],
            [33, 87, 258]
        );
        assert_eq!([ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED], [1, 50]);
        assert_eq!(
            [GENERIC_READ, GENERIC_WRITE, OPEN_EXISTING],
            [0x8000_0000, 0x4000_0000, 3]
        );
        assert_eq!(FileRenameInfoEx, 22);
        assert_eq!(WRITE_DAC, 0x0004_0000);
        assert_eq!(DACL_SECURITY_INFORMATION, 4);
        assert_eq!(SE_DACL_AUTO_INHERIT_REQ, 0x0100);
        assert_eq!(SE_DACL_AUTO_INHERITED, 0x0400);
        assert_eq!(SECURITY_DESCRIPTOR_CONTROL_OFFSET, 2);
        assert!(SECURITY_DESCRIPTOR_WITH_ACL_MAX > usize::from(u16::MAX) + 20);
        assert_eq!(SECURITY_DESCRIPTOR_WITH_ACL_MAX % 8, 0);
        assert_eq!(
            [
                FILE_RENAME_FLAG_REPLACE_IF_EXISTS,
                FILE_RENAME_FLAG_POSIX_SEMANTICS
            ],
            [1, 2]
        );
        assert_eq!(INVALID_FILE_SIZE, u32::MAX);
        assert_eq!(FileDispositionInfo, 4);
    }
}

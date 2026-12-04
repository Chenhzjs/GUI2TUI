//! User-private storage in the current Windows desktop account.
use std::{
    ffi::{OsStr, c_void},
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, GENERIC_READ, GENERIC_WRITE,
        INVALID_HANDLE_VALUE, LocalFree,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetTokenInformation, IsValidAcl,
        IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER, TokenUser, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    },
    System::{
        IO::OVERLAPPED,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(self.0) };
        }
    }
}

struct UserSid(Vec<usize>);
impl UserSid {
    fn current() -> io::Result<Self> {
        let mut raw = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        let mut bytes = 0;
        unsafe {
            GetTokenInformation(
                token.as_raw_handle().cast(),
                TokenUser,
                ptr::null_mut(),
                0,
                &mut bytes,
            )
        };
        let error = io::Error::last_os_error();
        if bytes == 0 || error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(error);
        }
        // TOKEN_USER contains pointers and requires pointer alignment.
        let mut data = vec![0; (bytes as usize).div_ceil(size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle().cast(),
                TokenUser,
                data.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(data))
    }

    fn raw(&self) -> PSID {
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn string(&self) -> io::Result<String> {
        let mut raw = ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(self.raw(), &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _allocation = LocalAllocation(raw.cast());
        // The Windows API allocates and NUL-terminates this string.
        let count = (0..)
            .find(|index| unsafe { *raw.add(*index) == 0 })
            .unwrap();
        Ok(String::from_utf16_lossy(unsafe {
            std::slice::from_raw_parts(raw, count)
        }))
    }
}

fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide = text.encode_wide().collect::<Vec<_>>();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "interior NUL in Windows path",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn unsafe_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Windows storage requires a private current-user directory and regular, unlinked files",
    )
}

fn check_ancestors(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
        || path.components().any(|component| match component {
            Component::ParentDir => true,
            Component::Normal(name) => name.encode_wide().any(|ch| ch == b':' as u16),
            _ => false,
        })
    {
        return Err(unsafe_path());
    }
    for ancestor in path.ancestors().skip(1) {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

fn private_security(inherit: bool) -> io::Result<LocalAllocation> {
    let user = UserSid::current()?.string()?;
    let flags = if inherit { "OICI" } else { "" };
    let sddl = format!("O:{user}D:P(A;{flags};FA;;;{user})(A;{flags};FA;;;SY)");
    let sddl = wide(OsStr::new(&sddl))?;
    let mut security = ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut security,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalAllocation(security.cast()))
}

fn attributes(descriptor: &LocalAllocation) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    }
}

/// Create one private directory and verify its ownership and access rules if it
/// already exists. Children inherit access for the current user and SYSTEM.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    check_ancestors(path)?;
    let security = private_security(true)?;
    let name = wide(path.as_os_str())?;
    if unsafe { CreateDirectoryW(name.as_ptr(), &attributes(&security)) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }
    verify_private_dir(path)
}

fn check_handle(file: &File, directory: bool) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let handle = file.as_raw_handle().cast();
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let attributes = info.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && info.nNumberOfLinks != 1)
    {
        return Err(unsafe_path());
    }
    let user = UserSid::current()?;
    let mut owner = ptr::null_mut();
    let mut acl = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    let result = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let _descriptor = LocalAllocation(descriptor.cast());
    if owner.is_null()
        || acl.is_null()
        || unsafe { EqualSid(owner, user.raw()) == 0 || IsValidAcl(acl) == 0 }
    {
        return Err(unsafe_path());
    }
    for index in 0..u32::from(unsafe { (*acl).AceCount }) {
        let mut raw = ptr::null_mut();
        if unsafe { GetAce(acl, index, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // A regular ACCESS_ALLOWED_ACE has type zero. Reject other ACE forms.
        let header = unsafe { &*raw.cast::<ACE_HEADER>() };
        if header.AceType != 0 || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() {
            return Err(unsafe_path());
        }
        let sid = unsafe { ptr::addr_of_mut!((*raw.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast() };
        if unsafe { EqualSid(sid, user.raw()) == 0 && IsWellKnownSid(sid, WinLocalSystemSid) == 0 }
        {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

pub fn verify_private_dir(path: &Path) -> io::Result<()> {
    check_ancestors(path)?;
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    check_handle(&directory, true)
}

pub fn verify_private_file(path: &Path) -> io::Result<()> {
    open_private_file(path, false).map(drop)
}

pub fn open_private_file(path: &Path, write: bool) -> io::Result<File> {
    check_ancestors(path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    check_handle(&file, false)?;
    Ok(file)
}

pub fn create_private_file(path: &Path) -> io::Result<File> {
    let relative;
    let path = if path.is_absolute() {
        path
    } else {
        if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
            return Err(unsafe_path());
        }
        relative = std::env::current_dir()?.join(path);
        &relative
    };
    check_ancestors(path)?;
    let security = private_security(false)?;
    let name = wide(path.as_os_str())?;
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes(&security),
            CREATE_NEW,
            FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_handle(handle.cast()) };
    check_handle(&file, false)?;
    Ok(file)
}

pub fn open_private_log(path: &Path) -> io::Result<File> {
    verify_private_parent(path)?;
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    check_handle(&file, false)?;
    Ok(file)
}

fn verify_private_parent(path: &Path) -> io::Result<()> {
    check_ancestors(path)?;
    verify_private_dir(path.parent().ok_or_else(unsafe_path)?)
}

pub(super) fn lock_file(file: &File, exclusive: bool) -> io::Result<()> {
    let flags = LOCKFILE_FAIL_IMMEDIATELY
        | if exclusive {
            LOCKFILE_EXCLUSIVE_LOCK
        } else {
            0
        };
    let mut range = OVERLAPPED::default();
    if unsafe { LockFileEx(file.as_raw_handle().cast(), flags, 0, 1, 0, &mut range) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn replace_file(pending: &Path, destination: &Path) -> io::Result<()> {
    let pending = wide(pending.as_os_str())?;
    let destination = wide(destination.as_os_str())?;
    if unsafe {
        MoveFileExW(
            pending.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_storage_rejects_linked_files_and_keeps_leases_exclusive() {
        let parent = tempfile::tempdir().unwrap();
        let directory = parent.path().join("private");
        create_private_dir(&directory).unwrap();
        create_private_dir(&directory).unwrap();
        let path = directory.join("lease");
        let lease = create_private_file(&path).unwrap();
        let peer = open_private_file(&path, true).unwrap();
        lock_file(&lease, false).unwrap();
        assert!(lock_file(&peer, true).is_err());
        drop(lease);
        lock_file(&peer, true).unwrap();
        drop(peer);

        let linked = directory.join("linked-lease");
        fs::hard_link(&path, &linked).unwrap();
        assert!(verify_private_file(&path).is_err());
        fs::remove_file(linked).unwrap();
        verify_private_file(&path).unwrap();
    }
}

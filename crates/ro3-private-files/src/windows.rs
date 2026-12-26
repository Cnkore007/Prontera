use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, GENERIC_ALL, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_USER,
    TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, EqualSid, GetTokenInformation, TokenUser, WinBuiltinAdministratorsSid,
    WinLocalSystemSid, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
    OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID,
    TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(super) fn verify_owner(path: &Path) -> io::Result<()> {
    let wide = wide_path(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(last_error("CreateFile"));
    }
    let result = (|| {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(last_error("GetFileInformationByHandle"));
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to verify a reparse point",
            ));
        }
        let (user_buffer, user_sid) = current_user_sid()?;
        let checked = verify_handle_owner(handle, user_sid);
        drop(user_buffer);
        checked
    })();
    unsafe { CloseHandle(handle) };
    result
}

pub(super) fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    let wide = wide_path(path);
    // Open the reparse point itself, never its target, and do all checks and ACL changes through
    // this handle so a path swap cannot redirect the operation.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            READ_CONTROL | WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(last_error("CreateFile"));
    }
    let result = restrict_handle(handle, directory);
    unsafe { CloseHandle(handle) };
    result
}

fn verify_handle_owner(handle: HANDLE, user_sid: PSID) -> io::Result<()> {
    let mut owner: PSID = null_mut();
    let mut security_descriptor: PSID = null_mut();
    let code = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut security_descriptor,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let owned = !owner.is_null() && unsafe { EqualSid(owner, user_sid) } != 0;
    unsafe { LocalFree(security_descriptor.cast()) };
    if owned {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "object is not owned by the current user",
        ))
    }
}

fn restrict_handle(handle: HANDLE, directory: bool) -> io::Result<()> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(last_error("GetFileInformationByHandle"));
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to chmod a reparse point or non-regular object",
        ));
    }
    let (user_buffer, user_sid) = current_user_sid()?;
    verify_handle_owner(handle, user_sid)?;

    let mut system_buffer = well_known_sid(WinLocalSystemSid)?;
    let mut administrators_buffer = well_known_sid(WinBuiltinAdministratorsSid)?;
    let system_sid = system_buffer.as_mut_ptr().cast();
    let administrators_sid = administrators_buffer.as_mut_ptr().cast();
    let entries = [
        explicit_access(user_sid, directory, TRUSTEE_IS_USER),
        explicit_access(system_sid, directory, TRUSTEE_IS_USER),
        explicit_access(administrators_sid, directory, TRUSTEE_IS_WELL_KNOWN_GROUP),
    ];
    let mut acl = null_mut();
    let code =
        unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), null(), &mut acl) };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let result = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            user_sid,
            null_mut(),
            acl,
            null_mut(),
        )
    };
    unsafe { LocalFree(acl.cast()) };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    // Keep the allocations that own the SIDs alive until the ACL has been installed.
    drop(system_buffer);
    drop(administrators_buffer);
    drop(user_buffer);
    Ok(())
}

fn explicit_access(sid: PSID, directory: bool, trustee_type: i32) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: GENERIC_ALL,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: if directory {
            CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE
        } else {
            NO_INHERITANCE
        },
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: trustee_type,
            ptstrName: sid.cast(),
        },
    }
}

fn current_user_sid() -> io::Result<(Vec<usize>, PSID)> {
    let mut token: HANDLE = null_mut();
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if opened == 0 {
        return Err(last_error("OpenProcessToken"));
    }
    let result = (|| {
        let mut size = 0u32;
        unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut size) };
        if size == 0 {
            return Err(last_error("GetTokenInformation(size)"));
        }
        let words = (size as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buffer = vec![0usize; words];
        let filled = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        };
        if filled == 0 {
            return Err(last_error("GetTokenInformation"));
        }
        let info = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        if info.User.Sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "current user SID is null",
            ));
        }
        Ok((buffer, info.User.Sid))
    })();
    unsafe { CloseHandle(token) };
    result
}

fn well_known_sid(kind: i32) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; 256];
    let mut size = buffer.len() as u32;
    let created =
        unsafe { CreateWellKnownSid(kind, null_mut(), buffer.as_mut_ptr().cast(), &mut size) };
    if created == 0 {
        return Err(last_error("CreateWellKnownSid"));
    }
    buffer.truncate(size as usize);
    Ok(buffer)
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn last_error(operation: &str) -> io::Error {
    let code = unsafe { GetLastError() };
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{operation} failed: {code}"),
    )
}

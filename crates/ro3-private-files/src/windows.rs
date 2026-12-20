use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, GENERIC_ALL, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE,
    SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, GetTokenInformation, TokenUser, WinBuiltinAdministratorsSid,
    WinLocalSystemSid, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
    OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION, PSID, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(super) fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    let wide = wide_path(path);
    let (user_buffer, user_sid) = current_user_sid()?;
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
        SetNamedSecurityInfoW(
            wide.as_ptr(),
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
    // Keep the allocation that owns the SID alive until the ACL has been installed.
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

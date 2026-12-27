//! Windows current-user-only ACL helpers.
//!
//! The runtime root, its subdirectories, auth tokens, objects, and named pipes
//! must not be readable by other local users. Unix enforces this with
//! 0600/0700 modes; Windows builds a protected DACL containing a single
//! full-access ACE for the current user SID. Directory ACEs carry
//! `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE` so children inherit the same
//! restriction.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, FALSE,
    HANDLE, HLOCAL,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AddAccessAllowedAceEx, EqualSid, GetAce, GetLengthSid, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, GetTokenInformation, InitializeAcl, IsValidAcl, TokenUser,
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION,
    INHERITED_ACE, NO_INHERITANCE, OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR_CONTROL, SE_DACL_PRESENT,
    SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Owns an aligned copy of the current user's SID.
struct OwnedSid {
    _storage: Vec<u64>,
    sid: PSID,
}

impl OwnedSid {
    fn as_psid(&self) -> PSID {
        self.sid
    }
}

fn current_user_sid() -> io::Result<OwnedSid> {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = current_user_sid_from_token(token);
        CloseHandle(token);
        result
    }
}

fn current_user_sid_from_token(token: HANDLE) -> io::Result<OwnedSid> {
    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        let code = unsafe { GetLastError() };
        if code != ERROR_INSUFFICIENT_BUFFER {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "GetTokenInformation returned no TokenUser size",
            ));
        }
        return Err(io::Error::from_raw_os_error(code as i32));
    }

    let word = std::mem::size_of::<u64>();
    let token_words = (needed as usize + word - 1) / word;
    let mut token_buffer: Vec<u64> = vec![0; token_words];
    let mut returned: u32 = 0;
    unsafe {
        if GetTokenInformation(
            token,
            TokenUser,
            token_buffer.as_mut_ptr() as *mut core::ffi::c_void,
            needed,
            &mut returned,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let token_user = &*(token_buffer.as_ptr() as *const TOKEN_USER);
        let sid = token_user.User.Sid;
        if sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "token user SID is null",
            ));
        }
        let sid_len = GetLengthSid(sid) as usize;
        if sid_len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "token user SID has zero length",
            ));
        }
        let sid_words = (sid_len + word - 1) / word;
        let mut storage: Vec<u64> = vec![0; sid_words];
        std::ptr::copy_nonoverlapping(sid as *const u8, storage.as_mut_ptr() as *mut u8, sid_len);
        let owned_sid = storage.as_mut_ptr() as PSID;
        Ok(OwnedSid {
            _storage: storage,
            sid: owned_sid,
        })
    }
}

/// Applies a protected DACL with a single full-access ACE for the current user.
///
/// Directories get inheritable ACE flags so files and directories created
/// beneath them inherit the restriction.
pub fn apply_current_user_only(path: &Path) -> io::Result<()> {
    let is_dir = std::fs::metadata(path)?.is_dir();
    let sid = current_user_sid()?;
    let sid_len = unsafe { GetLengthSid(sid.as_psid()) } as usize;
    if sid_len < std::mem::size_of::<u32>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "current user SID is too short",
        ));
    }
    let ace_size = std::mem::size_of::<ACCESS_ALLOWED_ACE>() + sid_len - std::mem::size_of::<u32>();
    let acl_size = std::mem::size_of::<ACL>() + ace_size;
    let aligned_size = (acl_size + 3) & !3;
    let words = (aligned_size + std::mem::size_of::<u64>() - 1) / std::mem::size_of::<u64>();
    let mut acl_storage: Vec<u64> = vec![0; words];
    let acl = acl_storage.as_mut_ptr() as *mut ACL;
    let ace_flags = if is_dir {
        OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
    } else {
        NO_INHERITANCE
    };

    unsafe {
        if InitializeAcl(acl, aligned_size as u32, ACL_REVISION) == 0 {
            return Err(io::Error::last_os_error());
        }
        if AddAccessAllowedAceEx(acl, ACL_REVISION, ace_flags, FILE_ALL_ACCESS, sid.as_psid()) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }

    let path_wide = wide_path(path);
    let code = unsafe {
        SetNamedSecurityInfoW(
            path_wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            acl as *const ACL,
            std::ptr::null(),
        )
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}

/// Verifies that `path` carries a protected DACL whose only ACE is a
/// full-access allow ACE for the current user.
pub fn is_current_user_only(path: &Path) -> io::Result<bool> {
    let path_wide = wide_path(path);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut security_descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let code = unsafe {
        GetNamedSecurityInfoW(
            path_wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut security_descriptor,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }

    let result = inspect_current_user_only_dacl(security_descriptor);
    unsafe {
        let _ = LocalFree(security_descriptor as HLOCAL);
    }
    result
}

fn inspect_current_user_only_dacl(security_descriptor: PSECURITY_DESCRIPTOR) -> io::Result<bool> {
    if security_descriptor.is_null() {
        return Ok(false);
    }
    let mut control: SECURITY_DESCRIPTOR_CONTROL = 0;
    let mut revision: u32 = 0;
    unsafe {
        if GetSecurityDescriptorControl(security_descriptor, &mut control, &mut revision) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if control & SE_DACL_PROTECTED == 0 || control & SE_DACL_PRESENT == 0 {
        return Ok(false);
    }

    let mut present: BOOL = 0;
    let mut defaulted: BOOL = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    unsafe {
        if GetSecurityDescriptorDacl(security_descriptor, &mut present, &mut dacl, &mut defaulted)
            == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    if present == 0 || defaulted != 0 || dacl.is_null() {
        return Ok(false);
    }
    if unsafe { IsValidAcl(dacl) } == 0 {
        return Ok(false);
    }
    let ace_count = unsafe { (*dacl).AceCount };
    if ace_count != 1 {
        return Ok(false);
    }

    let current = current_user_sid()?;
    let mut ace_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    unsafe {
        if GetAce(dacl as *const ACL, 0, &mut ace_ptr) == 0 {
            return Err(io::Error::last_os_error());
        }
        if ace_ptr.is_null() {
            return Ok(false);
        }
        let ace = &*(ace_ptr as *const ACCESS_ALLOWED_ACE);
        if u32::from(ace.Header.AceType) != ACCESS_ALLOWED_ACE_TYPE {
            return Ok(false);
        }
        if u32::from(ace.Header.AceFlags) & INHERITED_ACE != 0 {
            return Ok(false);
        }
        if ace.Mask & FILE_ALL_ACCESS != FILE_ALL_ACCESS {
            return Ok(false);
        }
        let ace_sid = (&ace.SidStart as *const u32) as PSID;
        if EqualSid(ace_sid, current.as_psid()) == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Owned current-user-only security descriptor plus SECURITY_ATTRIBUTES for
/// creating objects such as named pipes that must be reachable only by the
/// current user.
pub struct CurrentUserSecurityAttributes {
    descriptor: PSECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

impl CurrentUserSecurityAttributes {
    pub fn new() -> io::Result<Self> {
        let sid = current_user_sid()?;
        let mut sid_string: *mut u16 = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(sid.as_psid(), &mut sid_string) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if sid_string.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ConvertSidToStringSidW returned a null string",
            ));
        }
        let mut len = 0usize;
        unsafe {
            while *sid_string.add(len) != 0 {
                len += 1;
            }
        }
        let sid_text = unsafe {
            String::from_utf16_lossy(std::slice::from_raw_parts(sid_string as *const u16, len))
        };
        unsafe {
            let _ = LocalFree(sid_string as HLOCAL);
        }

        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid_text})")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if descriptor.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "security descriptor conversion returned null",
            ));
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: FALSE,
        };
        Ok(Self {
            descriptor,
            attributes,
        })
    }

    pub fn as_ptr(&self) -> *const SECURITY_ATTRIBUTES {
        &self.attributes
    }
}

impl Drop for CurrentUserSecurityAttributes {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            unsafe {
                let _ = LocalFree(self.descriptor as HLOCAL);
            }
        }
    }
}

/// Convenience constructor used by the Windows named pipe transport.
pub fn current_user_only_security_attributes() -> io::Result<CurrentUserSecurityAttributes> {
    CurrentUserSecurityAttributes::new()
}

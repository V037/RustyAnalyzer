//! Elevation check and `SeSystemProfilePrivilege`.

use model::PmcStatus;
use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID, SetLastError, WIN32_ERROR};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::w;

struct Token(HANDLE);
impl Drop for Token {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_token(access: windows::Win32::Security::TOKEN_ACCESS_MASK) -> Option<Token> {
    let mut h = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut h).ok()? };
    Some(Token(h))
}

/// True when the current process token is elevated.
pub fn is_elevated() -> bool {
    let Some(tok) = open_token(TOKEN_QUERY) else { return false };
    let mut elev = TOKEN_ELEVATION::default();
    let mut ret = 0u32;
    let r = unsafe {
        GetTokenInformation(
            tok.0,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
    };
    r.is_ok() && elev.TokenIsElevated != 0
}

/// Enable `SeSystemProfilePrivilege` (needed for PMC sessions). `NeedsAdmin` when the
/// process is not elevated or the token does not hold the privilege.
pub fn enable_system_profile_privilege() -> Result<(), PmcStatus> {
    if !is_elevated() {
        return Err(PmcStatus::NeedsAdmin);
    }
    let tok = open_token(TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY)
        .ok_or_else(|| PmcStatus::Error("OpenProcessToken failed".into()))?;
    let mut luid = LUID::default();
    unsafe { LookupPrivilegeValueW(None, w!("SeSystemProfilePrivilege"), &mut luid) }
        .map_err(|e| PmcStatus::Error(format!("LookupPrivilegeValue(SeSystemProfilePrivilege): {e}")))?;
    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
    };
    unsafe {
        SetLastError(WIN32_ERROR(0));
        AdjustTokenPrivileges(tok.0, false, Some(&tp), 0, None, None)
            .map_err(|e| PmcStatus::Error(format!("AdjustTokenPrivileges: {e}")))?;
        // Success is reported even if the privilege was not held.
        if GetLastError() == ERROR_NOT_ALL_ASSIGNED {
            return Err(PmcStatus::NeedsAdmin);
        }
    }
    Ok(())
}

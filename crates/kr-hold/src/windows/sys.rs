// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Small things around the Windows calls, and who this process is.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, PSID, TOKEN_ELEVATION_TYPE,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevationType,
    TokenElevationTypeFull, TokenIntegrityLevel, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// A text as Windows takes it, with the NUL at the end.
pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// The last error, when a call says that it failed.
pub fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// A handle that a call returned, which closes itself.
pub(crate) fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a handle that the call just made, so nobody else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Something about the account and the rights of this process, as words that are long enough and
/// aligned.
fn token(what: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut handle = std::ptr::null_mut();
    // SAFETY: a pointer to the handle that the call fills in.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) })?;
    let handle = owned(handle)?;
    let mut length = 0;
    // SAFETY: the first call only says how long the answer is, the second fills that much.
    unsafe {
        GetTokenInformation(handle.as_raw_handle(), what, std::ptr::null_mut(), 0, &mut length);
        let mut answer = vec![0u64; (length as usize).div_ceil(8)];
        check(GetTokenInformation(
            handle.as_raw_handle(),
            what,
            answer.as_mut_ptr().cast(),
            length,
            &mut length,
        ))?;
        Ok(answer)
    }
}

/// "S-1-5-21-…".
pub(crate) fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: the call allocates the text, which is copied and freed here.
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut text))?;
        let length = (0..).take_while(|&i| *text.add(i) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(copy)
    }
}

/// The account that this process runs as.
pub fn user_sid() -> io::Result<String> {
    let answer = token(TokenUser)?;
    // SAFETY: the answer to TokenUser is a TOKEN_USER, which points into the same buffer.
    let user = unsafe { &*answer.as_ptr().cast::<TOKEN_USER>() };
    sid_text(user.User.Sid)
}

/// How far this process is trusted, as security descriptors write it.
pub fn integrity() -> io::Result<&'static str> {
    let answer = token(TokenIntegrityLevel)?;
    // SAFETY: the answer to TokenIntegrityLevel is a label whose SID is in the same buffer. The
    // level is its last part.
    let level = unsafe {
        let sid = (*answer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        *GetSidSubAuthority(sid, u32::from(count.saturating_sub(1)))
    };
    Ok(match level {
        0..0x2000 => "LW",
        0x2000..0x3000 => "ME",
        0x3000..0x4000 => "HI",
        _ => "SI",
    })
}

/// Somebody chose "Run as administrator" for this process, so it has more rights than the rest of
/// that person's programs. An administrator who has these rights anyway, over SSH for example,
/// doesn't count.
pub fn elevated_by_choice() -> bool {
    token(TokenElevationType).is_ok_and(|answer| {
        // SAFETY: the answer to TokenElevationType is that number.
        unsafe { *answer.as_ptr().cast::<TOKEN_ELEVATION_TYPE>() == TokenElevationTypeFull }
    })
}

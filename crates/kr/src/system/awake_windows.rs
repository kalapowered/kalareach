// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeping the computer awake while something runs, with a power request. Windows drops it when the
//! process ends, so a crash never leaves the computer awake for good.

use super::owned;
use kr_hold::windows::sys;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use windows_sys::Win32::System::Power::{
    GetSystemPowerStatus, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
    SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
use windows_sys::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};

/// Keeps the machine awake while this is alive.
pub struct Awake {
    /// Closing it ends the request.
    _request: OwnedHandle,
}

/// On mains power, and on battery only if the person asked for that.
pub fn keep_awake(on_battery: bool) -> Option<Awake> {
    if !on_battery && on_battery_now() {
        return None;
    }
    let mut reason = sys::wide("KalaReach: a command is running");
    let context = REASON_CONTEXT {
        Version: POWER_REQUEST_CONTEXT_VERSION,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 { SimpleReasonString: reason.as_mut_ptr() },
    };
    // SAFETY: the text lives through the call, which copies it.
    let request = owned(unsafe { PowerCreateRequest(&context) })?;
    // SAFETY: the request that was just made.
    let set = unsafe { PowerSetRequest(request.as_raw_handle(), PowerRequestSystemRequired) };
    (set != 0).then_some(Awake { _request: request })
}

fn on_battery_now() -> bool {
    // SAFETY: plain data that the call fills in.
    unsafe {
        let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
        GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 0
    }
}

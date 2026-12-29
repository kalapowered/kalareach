// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Keeping the computer awake so that a phone can reach it, with a power request. Windows drops it when the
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

impl Awake {
    pub fn holds(&mut self) -> bool {
        true
    }

    /// Only WSL asks Windows apart from holding its system open.
    pub fn windows_holds(&mut self) -> bool {
        true
    }
}

/// The caller looks with `on_battery_now` whether that is wanted: the request holds on battery too.
pub fn keep_awake(_on_battery: bool) -> Option<Awake> {
    let mut reason =
        sys::wide("KalaReach keeps this computer awake so that your phone can reach it");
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

/// A laptop that isn't plugged in.
pub fn on_battery_now() -> bool {
    // SAFETY: plain data that the call fills in.
    unsafe {
        let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
        GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 0
    }
}

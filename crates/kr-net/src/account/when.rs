// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The time of day at which a limit of our server lets a device go on, as this device's clock shows
//! it.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since 1970, rounded up, so that a time which is shown is never early.
pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_secs() + u64::from(since.subsec_nanos() > 0)
}

/// "at 14:20", or "tomorrow at 09:05". `then` is seconds since 1970, at most a day ahead.
pub fn words(then: u64) -> String {
    on_clock(then, now(), ahead_of_utc)
}

/// `ahead` says how many seconds the clock that is read is ahead of UTC at a moment.
fn on_clock(then: u64, now: u64, ahead: impl Fn(u64) -> i64) -> String {
    // The next whole minute, or a try at the time that is shown could be a little early.
    let then = then.div_ceil(60) * 60;
    let shown = then.saturating_add_signed(ahead(then));
    let today = now.saturating_add_signed(ahead(now));
    let day = match (shown / 86_400).saturating_sub(today / 86_400) {
        0 => "",
        1 => "tomorrow ",
        // A whole day from the last minute before midnight, or over the night the clocks go on.
        _ => "the day after tomorrow ",
    };
    format!("{day}at {:02}:{:02}", shown / 3_600 % 24, shown / 60 % 60)
}

/// How many seconds this device's clock is ahead of UTC at a moment.
#[cfg(unix)]
fn ahead_of_utc(at: u64) -> i64 {
    // Unnamed: `libc` deprecates `time_t` for musl, where it is about to change.
    let at = at as _;
    // SAFETY: a `tm` is plain numbers and a pointer, for which zeroes are good values.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both point to values of this function, and the call keeps neither. A call that fails
    // leaves the zeroes.
    unsafe { libc::localtime_r(&at, &mut local) };
    local.tm_gmtoff as i64
}

#[cfg(windows)]
fn ahead_of_utc(at: u64) -> i64 {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    };
    // Windows counts ten millionths of a second from 1601.
    const TICKS: u64 = 10_000_000;
    let utc = (at + 11_644_473_600) * TICKS;
    let file = FILETIME { dwLowDateTime: utc as u32, dwHighDateTime: (utc >> 32) as u32 };
    // SAFETY: all point to values of this function, which the calls fill in and don't keep. No
    // zone means the one that this device is in, with the changes of its clocks.
    let local = unsafe {
        let (mut time, mut there): (SYSTEMTIME, SYSTEMTIME) =
            (std::mem::zeroed(), std::mem::zeroed());
        let mut local: FILETIME = std::mem::zeroed();
        if FileTimeToSystemTime(&file, &mut time) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &time, &mut there) == 0
            || SystemTimeToFileTime(&there, &mut local) == 0
        {
            return 0;
        }
        u64::from(local.dwHighDateTime) << 32 | u64::from(local.dwLowDateTime)
    };
    (local / TICKS) as i64 - (utc / TICKS) as i64
}

#[cfg(test)]
mod tests {
    use super::on_clock;

    #[test]
    fn shows_the_day_and_minute_of_this_clock() {
        // Some day at 23:59:20 UTC.
        let midnight = 20_000 * 86_400;
        let now = midnight + 86_360;
        let utc = |_| 0;
        assert_eq!(on_clock(now, now, utc), "tomorrow at 00:00");
        assert_eq!(on_clock(now - 3_600, now - 7_200, utc), "at 23:00");
        assert_eq!(on_clock(now + 86_400, now, utc), "the day after tomorrow at 00:00");
        assert_eq!(on_clock(now + 30, now, |_| 5 * 3_600 + 45 * 60), "at 05:45");
        assert_eq!(on_clock(now + 30, now, |_| -(3 * 3_600 + 30 * 60)), "at 20:30");
        // The clocks go on by an hour between now and then.
        let change = move |at| if at > now { 7_200 } else { 3_600 };
        assert_eq!(on_clock(now + 3_600, now, change), "at 03:00");
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The shell that became this window had children: `kr new`, and whatever its start files left
//! running. They are this process's now, and each is collected when it ends. A dead one that stays
//! makes a Mac's Terminal ask before it closes the window, and where nothing else collects
//! orphans, as in some containers, it would stay for good.

pub fn inherited() {
    for child in children() {
        // A thread each: a job may run for as long as the window does.
        let _ = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
            // SAFETY: nothing else in this process waits for a child that it didn't start.
            unsafe { libc::waitpid(child, std::ptr::null_mut(), 0) }
        });
    }
}

#[cfg(target_os = "macos")]
fn children() -> Vec<libc::pid_t> {
    let mut children = vec![0; 64];
    let size = size_of_val(children.as_slice()) as libc::c_int;
    // SAFETY: the buffer has the size given.
    unsafe { libc::proc_listchildpids(libc::getpid(), children.as_mut_ptr().cast(), size) };
    children.retain(|&child| child > 0);
    children
}

#[cfg(not(target_os = "macos"))]
fn children() -> Vec<libc::pid_t> {
    // Linux lists them here, as every distribution builds it.
    let listed = std::fs::read_to_string("/proc/thread-self/children").unwrap_or_default();
    listed.split_ascii_whitespace().filter_map(|child| child.parse().ok()).collect()
}

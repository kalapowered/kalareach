// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What only Linux does.

use std::fs;
use std::path::PathBuf;

/// The processes of a process group.
pub fn members(group: u32) -> Vec<u32> {
    // The leader and what it started. Looking at every process on a big machine costs too much to
    // do it each time, so that is only for a group whose leader has gone.
    if group_of(group) == Some(group) {
        let mut found = vec![group];
        let mut next = 0;
        while next < found.len() && found.len() < 256 {
            let pid = found[next];
            next += 1;
            let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"));
            for child in children.unwrap_or_default().split_ascii_whitespace() {
                if let Ok(child) = child.parse()
                    && group_of(child) == Some(group)
                {
                    found.push(child);
                }
            }
        }
        return found;
    }
    let Ok(all) = fs::read_dir("/proc") else { return Vec::new() };
    all.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| group_of(*pid) == Some(group))
        .collect()
}

fn group_of(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The second field is the name in brackets and may hold spaces.
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_ascii_whitespace().nth(2)?.parse().ok()
}

pub fn exe(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

pub fn args(pid: u32) -> Vec<String> {
    let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let line = line.strip_suffix(&[0]).unwrap_or(&line);
    line.split(|byte| *byte == 0).map(|arg| String::from_utf8_lossy(arg).into_owned()).collect()
}

pub fn cwd(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

pub fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().to_owned()
}

pub fn system_version() -> String {
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        release
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(|value| value.trim_matches('"').to_owned())
    };
    match (field("NAME"), field("VERSION_ID")) {
        (Some(name), Some(version)) => {
            format!("{} {version}", name.trim_end_matches(" GNU/Linux"))
        }
        _ => field("PRETTY_NAME").unwrap_or_else(|| "Linux".to_owned()),
    }
}

pub fn machine_name() -> String {
    let pretty = fs::read_to_string("/etc/machine-info").unwrap_or_default();
    let pretty = pretty.lines().find_map(|line| line.strip_prefix("PRETTY_HOSTNAME="));
    match pretty {
        Some(name) if !name.trim_matches('"').is_empty() => name.trim_matches('"').to_owned(),
        _ => fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_owned(),
    }
}

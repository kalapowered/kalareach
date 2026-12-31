// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which shells a person has on Windows, and whether Windows lets them load our lines.

use super::{Start, without};
use crate::paths;
use crate::plugins::files::beside;
use crate::shells::Shell;
use kr_plugin_api::manifest::Check;
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath};

/// Whether the person has this shell.
pub fn uses(start: &Start) -> bool {
    is_here(&start.shell)
}

/// Whether its program is on this computer.
pub fn is_here(shell: &Shell) -> bool {
    shell.program().is_some()
}

/// Asks the shell whether it may load our lines, and lets it where nobody has decided about that.
pub fn prepare(shell: &Shell) -> Result<(), String> {
    let Some(check) = &shell.facts().check else { return Ok(()) };
    let Some(program) = shell.program() else { return Err(without(shell, "it isn't there")) };
    let said = ask(&program, &check.args, check)
        .map_err(|error| without(shell, &format!("it didn't answer ({error})")))?;
    let tell = |text: &str| text.replace("{shell}", shell.name());
    let Some(said) = check.says.get(said.trim()) else { return Err(tell(&check.otherwise)) };
    if !said.ok {
        return Err(tell(&said.tell));
    }
    if said.changed {
        crate::setup::note_check(&program);
    }
    if !said.tell.is_empty() {
        println!("{}", tell(&said.tell));
    }
    Ok(())
}

/// Takes back what that changed, once our lines are out of this shell's start file.
pub fn undo_check(program: &Path) {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    let shell = Shell::reading(&name);
    if let Some(check) = &shell.facts().check {
        let _ = ask(program, &check.undo, check);
    }
}

/// What the shell prints to this. The first start of a day can take long.
fn ask(program: &Path, args: &[String], check: &Check) -> io::Result<String> {
    let mut command = Command::new(program);
    command.args(args).creation_flags(CREATE_NO_WINDOW);
    for name in &check.without {
        command.env_remove(name);
    }
    let mut asked =
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let until = Instant::now() + Duration::from_secs(30);
    while asked.try_wait()?.is_none() {
        if Instant::now() > until {
            let _ = asked.kill();
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut said = Vec::new();
    if let Some(mut out) = asked.stdout.take() {
        out.read_to_end(&mut said)?;
    }
    Ok(String::from_utf8_lossy(&said).into_owned())
}

/// No shell here keeps to itself where its start files are.
pub fn tells(_program: &str, _args: &[String]) -> Option<String> {
    None
}

pub fn folder(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

/// A command that we stand in for is `kr` under that name: a second name of the same file, which
/// needs no rights and is made anew for each version.
pub fn shims(folder: &Path) -> io::Result<()> {
    let kr = paths::this_kr();
    let mut all = Ok(());
    // One that can't be replaced now is no reason to leave the others.
    for name in crate::plugins::stand_ins() {
        all = all.and(shim(&kr, &folder.join(format!("{name}.exe"))));
    }
    all
}

fn shim(kr: &Path, shim: &Path) -> io::Result<()> {
    let old = shim.with_extension("old");
    let _ = std::fs::remove_file(&old);
    if crate::system::same_file(kr, shim) {
        return Ok(());
    }
    let new = beside(shim);
    let _ = std::fs::remove_file(&new);
    // Another drive than this program's: a copy does it.
    std::fs::hard_link(kr, &new).or_else(|_| std::fs::copy(kr, &new).map(drop))?;
    // One that runs, and whose file has no other name, can only be put aside.
    std::fs::rename(&new, shim).or_else(|_| {
        std::fs::rename(shim, &old)?;
        std::fs::rename(&new, shim)
    })
}

/// The Documents folder, which OneDrive and others move.
pub fn documents() -> io::Result<PathBuf> {
    let mut path = std::ptr::null_mut();
    // SAFETY: a pointer that the call fills in with a string that is freed below.
    let code =
        unsafe { SHGetKnownFolderPath(&FOLDERID_Documents, 0, std::ptr::null_mut(), &mut path) };
    let found = (code >= 0 && !path.is_null()).then(|| {
        // SAFETY: the string ends with a NUL.
        let length = (0..).take_while(|&at| unsafe { *path.add(at) } != 0).count();
        // SAFETY: that many units.
        let units = unsafe { std::slice::from_raw_parts(path, length) };
        PathBuf::from(OsString::from_wide(units))
    });
    // SAFETY: what the call gave, or null.
    unsafe { CoTaskMemFree(path.cast()) };
    found.ok_or_else(|| io::Error::other("Windows doesn't say where the Documents folder is."))
}

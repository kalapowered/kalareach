// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The two PowerShells: their profiles, the files that the lines in them load, and the execution
//! policy that has to let those run. cmd has no start file that is safe to touch, so a cmd window
//! becomes a session when somebody types `kr` in it.

use super::{Shell, block};
use crate::paths;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath};

const SCRIPTS: [(&str, &str); 3] = [
    ("start.ps1", include_str!("scripts/start.ps1")),
    ("join.ps1", include_str!("scripts/join.ps1")),
    ("marks.ps1", include_str!("scripts/marks.ps1")),
];

/// Lets scripts that are on this computer run, where nobody has decided about that. Windows comes
/// without it for PowerShell 5.1, and a profile would be an error in every window. A policy that
/// somebody chose stays.
const ALLOW: &str = "\
function said($scope) { $now = Get-ExecutionPolicy -Scope $scope; if ($now -ne 'Undefined') { $now } }
$set = @('MachinePolicy', 'UserPolicy', 'CurrentUser', 'LocalMachine' | ForEach-Object { said $_ })[0]
if (-not $set) {
    Set-ExecutionPolicy RemoteSigned -Scope CurrentUser -Force -ErrorAction SilentlyContinue
    $set = said CurrentUser
}
if ($set -in 'RemoteSigned', 'Unrestricted', 'Bypass') { 'ok' }
elseif ((said MachinePolicy) -or (said UserPolicy)) { 'administrator' }
else { $set }";

pub fn shells() -> Vec<Shell> {
    Shell::ALL.into_iter().filter(|&shell| program(shell).is_some()).collect()
}

/// Adds the lines to the profile of this shell. Doing it twice changes nothing.
pub fn add(shell: Shell) -> io::Result<()> {
    write_files()?;
    let program = program(shell).ok_or(io::ErrorKind::NotFound)?;
    allow_scripts(&program)?;
    block::add(&profile(shell)?, &lines())
}

/// Takes the lines out again and leaves the rest of the profile as it was.
pub fn remove(shell: Shell) -> io::Result<()> {
    block::remove(&profile(shell)?)
}

/// Writes the files as this version of `kr` has them. A shell may be reading one right now, so
/// each is replaced whole.
pub fn write_files() -> io::Result<()> {
    let root = paths::root();
    let folder = root.join("shell");
    std::fs::create_dir_all(&folder)?;
    let word = escaped(&root);
    let bin = escaped(&paths::program_root().join("bin"));
    for (name, script) in SCRIPTS {
        // With a byte order mark, or PowerShell 5.1 takes the path for the local code page.
        let text = format!("\u{feff}{}", script.replace("@BIN@", &bin).replace("@ROOT@", &word));
        let file = folder.join(name);
        if std::fs::read(&file).is_ok_and(|old| old == text.as_bytes()) {
            continue;
        }
        let new = folder.join(format!(".{name}.{}", std::process::id()));
        std::fs::write(&new, &text)?;
        std::fs::rename(&new, &file)?;
    }
    shims(&root)
}

/// `codex` in a session is `kr` under that name: a second name of the same file, which needs no
/// rights and is made anew for each version.
fn shims(root: &Path) -> io::Result<()> {
    let folder = root.join("shims");
    std::fs::create_dir_all(&folder)?;
    let kr = paths::this_kr();
    for name in super::SHIMS {
        let shim = folder.join(format!("{name}.exe"));
        if crate::system::same_file(&kr, &shim) {
            continue;
        }
        let new = folder.join(format!(".{name}.{}", std::process::id()));
        let _ = std::fs::remove_file(&new);
        // Another drive than this program's: a copy does it.
        std::fs::hard_link(&kr, &new).or_else(|_| std::fs::copy(&kr, &new).map(drop))?;
        std::fs::rename(&new, &shim)?;
    }
    Ok(())
}

fn program(shell: Shell) -> Option<PathBuf> {
    let found = match shell {
        Shell::WindowsPowerShell => {
            let windows =
                std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from);
            windows.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
        }
        Shell::PowerShell => {
            let usual = std::env::var_os("ProgramFiles")
                .map(|folder| PathBuf::from(folder).join(r"PowerShell\7"));
            let path = std::env::var_os("PATH").unwrap_or_default();
            usual
                .into_iter()
                .chain(std::env::split_paths(&path))
                .map(|folder| folder.join("pwsh.exe"))
                .find(|file| file.is_file())?
        }
    };
    found.is_file().then_some(found)
}

fn allow_scripts(program: &Path) -> io::Result<()> {
    let said = Command::new(program)
        .args(["-NoProfile", "-NonInteractive", "-Command", ALLOW])
        // One PowerShell started by the other would look for its modules in the wrong places.
        .env_remove("PSModulePath")
        .stdin(Stdio::null())
        .output()?;
    let why = match String::from_utf8_lossy(&said.stdout).trim() {
        "ok" => return Ok(()),
        "administrator" => {
            "an administrator of this computer doesn't let PowerShell run scripts".to_owned()
        }
        policy => format!(
            "PowerShell doesn't run its scripts here (execution policy {policy}). To allow that: \
             Set-ExecutionPolicy RemoteSigned -Scope CurrentUser, then kr setup"
        ),
    };
    Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
}

/// The profile that a PowerShell in a console loads. Editors' own PowerShells load another one.
fn profile(shell: Shell) -> io::Result<PathBuf> {
    let folder = match shell {
        Shell::WindowsPowerShell => "WindowsPowerShell",
        Shell::PowerShell => "PowerShell",
    };
    Ok(documents()?.join(folder).join("Microsoft.PowerShell_profile.ps1"))
}

/// The Documents folder, which OneDrive and others move.
fn documents() -> io::Result<PathBuf> {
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

/// The one line that loads the rest. It does nothing and says nothing when `kr` is gone.
fn lines() -> Vec<u8> {
    let root = paths::root();
    // Written with `$HOME`, so that a profile that follows somebody to another computer works.
    let file = if root == paths::home().join(".kalareach") {
        r#""$HOME\.kalareach\shell\start.ps1""#.to_owned()
    } else {
        format!(r"'{}\shell\start.ps1'", escaped(&root))
    };
    format!("if (Test-Path -LiteralPath {file}) {{ . {file} }}").into_bytes()
}

/// A path for between single quotes. PowerShell takes the curly ones for quotes too.
fn escaped(path: &Path) -> String {
    let mut word = String::new();
    for c in path.to_string_lossy().chars() {
        word.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            word.push(c);
        }
    }
    word
}

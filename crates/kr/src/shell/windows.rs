// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The two PowerShells: their profiles, the files that the lines in them load, and the execution
//! policy that has to let those run. And Git Bash, whose start files are bash's own. cmd has no
//! start file that is safe to touch, so a cmd window becomes a session when somebody types `kr`
//! in it.

use super::Start;
use super::files::beside;
use crate::paths;
use crate::shells::Shell;
use kr_plugin_api::call::StartFile;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath};

/// The one that loads the others comes last: an update writes them while shells start.
const SCRIPTS: [(&str, &str); 4] = [
    ("join.ps1", include_str!("scripts/join.ps1")),
    ("marks.ps1", include_str!("scripts/marks.ps1")),
    ("window.ps1", include_str!("scripts/window.ps1")),
    ("start.ps1", include_str!("scripts/start.ps1")),
];

/// Lets scripts that are on this computer run, where nobody has decided about that. Windows comes
/// without it for PowerShell 5.1, and a profile would be an error in every window. A policy that
/// somebody chose stays.
const ALLOW: &str = "\
function said($scope) { $now = Get-ExecutionPolicy -Scope $scope; if ($now -ne 'Undefined') { $now } }
$set = @('MachinePolicy', 'UserPolicy', 'CurrentUser', 'LocalMachine' | ForEach-Object { said $_ })[0]
$new = -not $set
if ($new) {
    Set-ExecutionPolicy RemoteSigned -Scope CurrentUser -Force -ErrorAction SilentlyContinue
    $set = said CurrentUser
}
if ($set -in 'RemoteSigned', 'Unrestricted', 'Bypass') { if ($new) { 'set' } else { 'ok' } }
elseif ((said MachinePolicy) -or (said UserPolicy)) { 'administrator' }
else { $set }";

/// Not where the person has a profile by now: that would be an error in every window from then on.
const FORGET: &str = "\
if ((Get-ExecutionPolicy -Scope CurrentUser) -eq 'RemoteSigned' -and -not (Test-Path $PROFILE)) {
    Set-ExecutionPolicy Undefined -Scope CurrentUser -Force -ErrorAction SilentlyContinue
}";

/// Whether the person has this shell.
pub fn uses(start: &Start) -> bool {
    program(start.shell.kind()).is_some()
}

/// Lets a PowerShell run the scripts that the line in its profile loads.
pub fn prepare(shell: &Shell) -> io::Result<()> {
    if shell.kind() == "bash" {
        return Ok(());
    }
    let program = program(shell.kind()).ok_or(io::ErrorKind::NotFound)?;
    if allow_scripts(&program)? {
        crate::setup::note_policy(&program);
        println!("So that new windows show up on your phone, {} may now run", name(shell));
        println!("scripts that are on this computer. kr uninstall sets that back.");
    }
    Ok(())
}

fn name(shell: &Shell) -> &str {
    match shell.kind() {
        "powershell" => "Windows PowerShell",
        "pwsh" => "PowerShell",
        _ => shell.name(),
    }
}

/// None: its plugin says it.
pub fn start_files(shell: &Shell) -> io::Result<Option<Vec<StartFile>>> {
    let text = |path: PathBuf| super::start::text(&path);
    let folder = match shell.kind() {
        "powershell" => "WindowsPowerShell",
        "pwsh" => "PowerShell",
        "bash" => return bash_files(&bash_home()).map(Some),
        _ => return Ok(None),
    };
    Ok(Some(vec![StartFile {
        paths: vec![text(documents()?.join(folder).join("Microsoft.PowerShell_profile.ps1"))?],
        line: line(),
        made: None,
        unless: Vec::new(),
        after: ["\u{feff}", "#!", "using "].map(str::to_owned).to_vec(),
        ends: Some("\r\n".to_owned()),
    }]))
}

/// The `~` of Git Bash.
fn bash_home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(paths::home, PathBuf::from)
}

fn bash_files(home: &Path) -> io::Result<Vec<StartFile>> {
    let root = paths::root();
    let script = if root == paths::home().join(".kalareach") {
        // Written with `$HOME`, so that dotfiles that move between machines keep working.
        r#""$HOME/.kalareach/shell/start.bash""#.to_owned()
    } else {
        bash_word(&root.join(r"shell\start.bash"))
    };
    let line = format!("[ -r {script} ] && . {script}");
    let paths = |names: &[&str]| {
        names.iter().map(|name| super::start::text(&home.join(name))).collect::<io::Result<_>>()
    };
    let file = |names: &[&str], made: Option<&str>, unless: &[&str]| {
        Ok::<_, io::Error>(StartFile {
            paths: paths(names)?,
            line: line.clone(),
            made: made.map(str::to_owned),
            unless: unless.iter().map(|&says| says.to_owned()).collect(),
            after: Vec::new(),
            ends: None,
        })
    };
    // Git Bash opens login shells, which read the first of these that is there and not `.bashrc`.
    // Most load `.bashrc` from it, as the one that Git itself makes does.
    Ok(vec![
        file(&[".bashrc"], None, &[])?,
        file(
            &[".bash_profile", ".bash_login", ".profile"],
            Some("[ -f ~/.bashrc ] && . ~/.bashrc"),
            &[".bashrc"],
        )?,
    ])
}

/// The path as one word of a Git Bash script: `C:\Users\a` as `'/c/Users/a'`. A `PATH` there is
/// split at colons, so the drive can't keep its own.
fn bash_word(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = match text.split_once(":/") {
        Some((drive, rest)) if drive.len() == 1 => {
            format!("/{}/{rest}", drive.to_ascii_lowercase())
        }
        _ => text,
    };
    format!("'{}'", text.replace('\'', r"'\''"))
}

pub fn folder(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

/// The path as one word of a script.
pub fn word(shell: &Shell, path: &Path) -> io::Result<String> {
    if shell.kind() == "bash" {
        return Ok(bash_word(path));
    }
    let path = super::start::text(path)?;
    shell.quote(&path).ok_or_else(|| super::start::no_answer(shell))
}

/// PowerShell's, which its plugin doesn't have yet.
pub fn scripts(root: &Path) -> Vec<(PathBuf, String)> {
    let word = escaped(root);
    let bin = escaped(&paths::program_root().join("bin"));
    // With a byte order mark, or PowerShell 5.1 takes the path for the local code page.
    let filled = |script: &str| {
        let text = script.replace("@BIN@", &bin).replace("@ROOT@", &word);
        format!("\u{feff}{text}")
    };
    SCRIPTS.map(|(name, script)| (root.join("shell").join(name), filled(script))).to_vec()
}

/// `codex` in a session is `kr` under that name: a second name of the same file, which needs no
/// rights and is made anew for each version.
pub fn shims(folder: &Path) -> io::Result<()> {
    let kr = paths::this_kr();
    for name in crate::plugins::stand_ins() {
        let shim = folder.join(format!("{name}.exe"));
        if crate::system::same_file(&kr, &shim) {
            continue;
        }
        let new = beside(&shim);
        let _ = std::fs::remove_file(&new);
        // Another drive than this program's: a copy does it.
        std::fs::hard_link(&kr, &new).or_else(|_| std::fs::copy(&kr, &new).map(drop))?;
        std::fs::rename(&new, &shim)?;
    }
    Ok(())
}

fn program(shell: &str) -> Option<PathBuf> {
    let found = match shell {
        "powershell" => {
            let windows =
                std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from);
            windows.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
        }
        "pwsh" => {
            let usual = std::env::var_os("ProgramFiles")
                .map(|folder| PathBuf::from(folder).join(r"PowerShell\7"));
            let path = std::env::var_os("PATH").unwrap_or_default();
            usual
                .into_iter()
                .chain(std::env::split_paths(&path))
                .map(|folder| folder.join("pwsh.exe"))
                .find(|file| file.is_file())?
        }
        // Found through Git's own folder: the `bash.exe` in System32 starts Linux instead.
        "bash" => {
            let usual = [("ProgramFiles", "Git"), ("LOCALAPPDATA", r"Programs\Git")]
                .into_iter()
                .filter_map(|(folder, git)| {
                    Some(PathBuf::from(std::env::var_os(folder)?).join(git))
                });
            let path = std::env::var_os("PATH").unwrap_or_default();
            let on_path = std::env::split_paths(&path)
                .filter(|folder| folder.join("git.exe").is_file())
                .filter_map(|folder| folder.parent().map(Path::to_path_buf));
            usual.chain(on_path).map(|git| git.join(r"bin\bash.exe")).find(|file| file.is_file())?
        }
        _ => return None,
    };
    found.is_file().then_some(found)
}

/// What a PowerShell without a profile says to this.
fn ask(program: &Path, script: &str) -> io::Result<String> {
    let said = Command::new(program)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        // One PowerShell started by the other would look for its modules in the wrong places.
        .env_remove("PSModulePath")
        .stdin(Stdio::null())
        .output()?;
    Ok(String::from_utf8_lossy(&said.stdout).trim().to_owned())
}

/// Takes back that this PowerShell runs scripts, once our lines are out of its profile.
pub fn forget_policy(program: &Path) {
    let _ = ask(program, FORGET);
}

/// Returns whether it changed the person's execution policy.
fn allow_scripts(program: &Path) -> io::Result<bool> {
    let why = match ask(program, ALLOW)?.as_str() {
        "ok" => return Ok(false),
        "set" => return Ok(true),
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

/// The Documents folder, which OneDrive and others move.
/// The profile in it is the one that a PowerShell in a console loads. Editors' own load another.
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

/// The one line that loads the rest. It does nothing and says nothing when `kr` is gone. Every
/// PowerShell that a script starts runs it too, so it uses no cmdlet: the first loads a module.
fn line() -> String {
    let root = paths::root();
    // Written with `$HOME`, so that a profile that follows somebody to another computer works.
    let file = if root == paths::home().join(".kalareach") {
        r#""$HOME\.kalareach\shell\start.ps1""#.to_owned()
    } else {
        format!(r"'{}\shell\start.ps1'", escaped(&root))
    };
    format!("if ([IO.File]::Exists({file})) {{ . {file} }}")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_bash_lines_go_in_once_and_its_login_shell_still_loads_bashrc() {
        let home = std::env::temp_dir().join(format!("kr-bash-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let add_to_bash = |home: &Path| {
            for file in bash_files(home).unwrap() {
                super::super::start::put(&file).unwrap();
            }
        };
        add_to_bash(&home);
        add_to_bash(&home);
        let read = |name: &str| std::fs::read_to_string(home.join(name)).unwrap();
        let (rc, profile) = (read(".bashrc"), read(".bash_profile"));
        assert_eq!(rc.matches("] && . ").count(), 1, "{rc}");
        assert!(rc.contains("start.bash") && !rc.contains('\r'), "{rc:?}");
        assert!(profile.contains(". ~/.bashrc") && !profile.contains("start.bash"), "{profile}");
        // One that somebody wrote and that loads nothing else gets the line as well.
        std::fs::write(home.join(".bash_profile"), "alias a=b\n").unwrap();
        add_to_bash(&home);
        assert!(read(".bash_profile").contains("start.bash"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_folder_is_one_word_for_git_bash() {
        let word = bash_word(Path::new(r"C:\Users\Jo O'Brien\.kalareach"));
        assert_eq!(word, r"'/c/Users/Jo O'\''Brien/.kalareach'");
    }
}

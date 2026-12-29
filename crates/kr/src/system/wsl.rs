// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Linux inside Windows (WSL). Windows stops it some seconds after its last window closes, and every
//! session and `kr` with it, and nothing starts it again. So while a phone can get in, `kr` holds it
//! open from the Windows side and keeps Windows awake, and it has Windows start it at sign-in.

use data_encoding::BASE64;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

/// The name that Windows knows this system by, such as "Ubuntu". `None` outside WSL.
pub fn distro() -> Option<&'static str> {
    static DISTRO: OnceLock<Option<String>> = OnceLock::new();
    DISTRO
        .get_or_init(|| {
            let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
            if !kernel.to_ascii_lowercase().contains("microsoft") {
                return None;
            }
            // `\\wsl.localhost\Ubuntu\`. A container on that kernel has no `wslpath`.
            let root = wslpath(&["-w", "/"])?;
            let name = root.trim_end_matches('\\').rsplit('\\').next()?;
            (!name.is_empty()).then(|| name.to_owned())
        })
        .as_deref()
}

/// Whether Windows programs start from in here. `/etc/wsl.conf` can turn them off, and one that is
/// started then only fails some seconds later.
pub fn windows_programs() -> bool {
    let conf = std::fs::read_to_string("/etc/wsl.conf").unwrap_or_default();
    let mut interop = false;
    for line in conf.lines().map(str::trim) {
        if line.starts_with('[') {
            interop = line.eq_ignore_ascii_case("[interop]");
        } else if interop
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("enabled")
        {
            // As WSL reads it: `false`, `"false"` or `0`, with a comment after it or not.
            let value = value.split('#').next().unwrap_or_default().trim().trim_matches('"');
            return !(value.eq_ignore_ascii_case("false") || value == "0");
        }
    }
    true
}

/// Counts for Windows as a window of this system, for as long as the program runs: until its input
/// is closed, which also happens when we are gone.
pub fn hold_open() -> Option<Child> {
    held(windows(r"C:\Windows\System32\wsl.exe")?, &["-d", distro()?, "--exec", "cat"])
}

/// Keeps Windows from going to sleep by itself while its input is open: as long as it is plugged in,
/// or also on battery.
pub fn hold_awake(on_battery: bool) -> Option<Child> {
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$onBattery = ${on_battery}
$api = Add-Type -Name Power -Namespace KalaReach -PassThru -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint flags);'
Add-Type -AssemblyName System.Windows.Forms
$closed = [Console]::OpenStandardInput().ReadAsync([byte[]]::new(1), 0, 1)
do {{
    $plugged = [System.Windows.Forms.SystemInformation]::PowerStatus.PowerLineStatus -ne 'Offline'
    $null = $api::SetThreadExecutionState($(if ($plugged -or $onBattery) {{ 2147483649 }} else {{ 2147483648 }}))
}} until ($closed.Wait(30000))
"#
    );
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let script = BASE64.encode(&utf16);
    let powershell = windows(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")?;
    held(powershell, &["-NoProfile", "-NonInteractive", "-EncodedCommand", &script])
}

/// Has Windows start this system and `kr` in it when the person signs in, so that the phone reaches
/// it after a restart too.
pub fn start_at_sign_in(kr: &std::path::Path) {
    let Some(distro) = distro().filter(|_| windows_programs()) else { return };
    // Without a console window, which `wsl.exe` would show for a moment.
    let launcher = [r"C:\Program Files\WSL\wslg.exe", r"C:\Windows\System32\wslg.exe"]
        .into_iter()
        .find(|path| windows(path).is_some_and(|path| path.is_file()))
        .unwrap_or(r"C:\Windows\System32\wsl.exe");
    let user = kr_hold::user().map(|user| user.name.to_string_lossy().into_owned());
    let user = user.map(|user| format!(" -u {user}")).unwrap_or_default();
    // `wslg.exe` has no `--exec`.
    let kr = kr.display();
    let line = format!(r#""{launcher}" -d {distro}{user} --shell-type none -- "{kr}" status"#);
    registry(&["add", RUN, "/v", &entry(distro), "/t", "REG_SZ", "/d", &line, "/f"]);
}

/// Whether Windows will: its programs may be switched off in here, or drive `C:` not there.
pub fn starts_at_sign_in() -> bool {
    distro().is_some_and(|distro| registry(&["query", RUN, "/v", &entry(distro)]))
}

pub fn no_start_at_sign_in() {
    if let Some(distro) = distro() {
        registry(&["delete", RUN, "/v", &entry(distro), "/f"]);
    }
}

const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// One for each system, as each may have its own `kr`.
fn entry(distro: &str) -> String {
    format!("KalaReach ({distro})")
}

fn registry(args: &[&str]) -> bool {
    let Some(reg) = windows(r"C:\Windows\System32\reg.exe") else { return false };
    let mut reg = Command::new(reg);
    reg.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    reg.status().is_ok_and(|status| status.success())
}

/// Windows programs don't start in a folder of this side.
fn held(program: PathBuf, args: &[&str]) -> Option<Child> {
    if !windows_programs() {
        return None;
    }
    let folder = program.parent()?.to_owned();
    let mut command = Command::new(program);
    command.args(args).current_dir(folder);
    // Through the system itself. Without systemd a main process has what its window had, and the
    // program would end with that window.
    let own = "/run/WSL/1_interop";
    if std::path::Path::new(own).exists() {
        command.env("WSL_INTEROP", own);
    }
    command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    command.spawn().ok()
}

/// A path of Windows as this side sees it.
fn windows(path: &str) -> Option<PathBuf> {
    wslpath(&["-u", path]).map(PathBuf::from)
}

fn wslpath(args: &[&str]) -> Option<String> {
    let out = Command::new("wslpath").args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

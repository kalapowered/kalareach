// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the lines in a PowerShell profile load, in a real PowerShell in a console: the window
//! becomes a session, the session is marked for the phone, and a `kr` that is stuck leaves a normal
//! prompt. The profile itself is left alone: the test loads the file that its line would load.

#![cfg(windows)]

// Only part of what the phone tests use is needed here.
#[allow(dead_code)]
mod machine;

// Each of the two Windows tests uses part of it.
#[allow(dead_code)]
mod console;

use console::{Terminal, sessions, title};
use kr_hold::{Conn, From, proto::Msg};
use machine::{Machine, SOON};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Waits for the files that the lines load, which `kr main` writes as it starts, and puts a `kr`
/// where they look for it.
fn set_up(root: &Path) -> PathBuf {
    let start = Instant::now();
    while fs::read_dir(root.join("shims")).map_or(0, Iterator::count) == 0 {
        assert!(start.elapsed() < SOON, "no scripts");
        std::thread::sleep(Duration::from_millis(100));
    }
    fs::create_dir_all(root.join("bin")).unwrap();
    let kr = root.join(r"bin\kr.exe");
    fs::copy(env!("CARGO_BIN_EXE_kr"), &kr).unwrap();
    // Windows looks for viruses in a new program before its first start, which takes seconds. At a
    // person's computer `kr setup` was that start.
    assert!(Command::new(&kr).arg("--version").output().unwrap().status.success());
    // Each time that an unsigned `kr` starts PowerShell 7, Windows looks at all of `kr` first. For
    // one as large as a debug build that takes longer than the lines wait for a signed one.
    let join = root.join(r"shell\join.ps1");
    let text = fs::read_to_string(&join).unwrap();
    assert!(text.contains(WAITS));
    fs::write(&join, text.replace(WAITS, WAITS_HERE)).unwrap();
    root.join(r"shell\start.ps1")
}

/// How long the lines wait for an answer, in milliseconds.
const WAITS: &str = "WaitForExit(1500)";
const WAITS_HERE: &str = "WaitForExit(6000)";

/// What a phone gets of a session: its output, byte for byte.
struct Watcher {
    output: mpsc::Receiver<Vec<u8>>,
    typing: kr_hold::Sender,
    typed: u64,
    seen: String,
    matched: usize,
}

impl Watcher {
    fn of(root: &Path, session: &str) -> Watcher {
        let mut conn = Conn::connect(&root.join(r"run\s").join(session), "test", false).unwrap();
        let typing = conn.sender().unwrap();
        conn.attach(From::Now).unwrap();
        let (tell, output) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(message)) = conn.receive() {
                if let Msg::Output { bytes, .. } = message
                    && tell.send(bytes).is_err()
                {
                    break;
                }
            }
        });
        Watcher { output, typing, typed: 0, seen: String::new(), matched: 0 }
    }

    /// Types as the main process does for a phone.
    fn type_in(&mut self, bytes: &[u8]) {
        self.typed += 1;
        self.typing.input(self.typed, bytes).unwrap();
    }

    fn until(&mut self, wanted: &str) {
        let start = Instant::now();
        loop {
            if let Some(at) = self.seen[self.matched..].find(wanted) {
                self.matched += at + wanted.len();
                return;
            }
            let left = SOON.checked_sub(start.elapsed());
            let left = left.unwrap_or_else(|| panic!("no {wanted:?} in {:?}", self.seen));
            if let Ok(bytes) = self.output.recv_timeout(left) {
                self.seen.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
}

/// Waits for the next prompt. A line that is typed is redrawn with `>` in it, but not with `PS`.
fn prompt(window: &mut Terminal) {
    window.until("PS");
    window.until(">");
}

/// The key that sets the line aside, as `kr main` sends it.
const SET_ASIDE: &[u8] = b"\x1b[135;0;0;1;0;1_\x1b[135;0;0;0;0;1_";
/// And the one that throws away what was typed at this prompt.
const WIPE: &[u8] = b"\x1b[134;0;0;1;0;1_\x1b[134;0;0;0;0;1_";

fn check(shell: &Path) {
    let machine = Machine::start();
    let root = machine.home.join(".kalareach");
    let start = set_up(&root);
    let load = format!(". \"{}\"\r", start.display());

    let mut window = Terminal::open(&machine.home, shell, &["-NoLogo", "-NoProfile"]);
    prompt(&mut window);
    // One line at a time: PSReadLine keeps what is typed while it runs a line.
    window.type_in(&load);
    // The window is a session now, with a PowerShell of the same kind in it.
    prompt(&mut window);
    window.type_in("\"in=$env:KR_SESSION.\"\r");
    window.until("in=");
    window.until(".");
    let session = sessions(&machine).pop().expect("a session");
    window.until(&format!("in={session}."));

    // The session's own profile would do this. One may be strict, and then it is an error to read
    // what isn't set, such as the exit code before the first program.
    prompt(&mut window);
    window.type_in(&format!("$Error.Clear(); Set-StrictMode -Version Latest; {load}"));
    prompt(&mut window);
    window.type_in("'mar' + 'ked'\r");
    window.until("marked");
    // `Get-Job | Wait-Job` would wait for one of ours forever.
    window.type_in("\"jobs=$(@(Get-Job).Count),errors=$($Error.Count).\"\r");
    window.until("jobs=0,errors=0.");
    let mut phone = Watcher::of(&root, &session);
    phone.type_in(b"'no program yet'\r");
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    phone.type_in(b"cmd /c exit 3\r");
    phone.until(&format!("\x1b]133;C;cmdline_url=cmd%20%2Fc%20exit%203;aid={session}\x07"));
    phone.until(&format!("\x1b]133;D;3;aid={session}\x07"));
    phone.until(&format!("\x1b]133;A;aid={session}\x07"));
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    // The same as elsewhere for a program that Ctrl+C ended.
    phone.type_in(b"cmd /c exit -1073741510\r");
    phone.until(&format!("\x1b]133;D;130;aid={session}\x07"));
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    phone.type_in(b"cd C:\\Windows\r");
    phone.until("/C%3A/Windows\x07");

    // A PowerShell that is started to run something gets no marks, and so no PSReadLine, whose
    // classes an installer would find. One that stays at a prompt after that gets them.
    let inner = format!("& '{}' -NoLogo -NoProfile -ExecutionPolicy Bypass", shell.display());
    let run = format!("-c '. {}; ''mod='' + [bool](Get-Module PSReadLine)'\r", start.display());
    phone.type_in(format!("{inner} {run}").as_bytes());
    phone.until("mod=False");
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    phone.type_in(format!("{inner} -NoExit {run}").as_bytes());
    phone.until("mod=True");
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    phone.type_in(b"echo inner\r");
    phone.until(&format!("\x1b]133;C;cmdline_url=echo%20inner;aid={session}\x07"));
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    phone.type_in(b"exit\r");
    phone.until(&format!("\x1b]133;D;0;aid={session}\x07"));
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));

    // What runs beside the prompt is in front of the shell in its console, until it ends without a
    // word.
    phone.type_in(
        b"Start-Process ping '-n 6 127.0.0.1' -NoNewWindow -RedirectStandardOutput \"$env:TEMP\\ping.txt\"\r",
    );
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    let named = |name: bool| {
        let since = Instant::now();
        while title(&machine, &session).eq_ignore_ascii_case("ping") != name {
            assert!(since.elapsed() < Duration::from_secs(20), "{}", title(&machine, &session));
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    named(true);
    named(false);

    // A half-typed line makes way for a command from the phone, and comes back after it.
    phone.type_in(b"'ha' + 'lf'");
    std::thread::sleep(Duration::from_secs(1));
    phone.type_in(SET_ASIDE);
    phone.until(&format!("\x1b]133;S;aid={session}\x07"));
    phone.type_in(b"'from' + 'phone'\r");
    phone.until("fromphone");
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    std::thread::sleep(Duration::from_secs(2));
    // A Stop takes back what the phone was typing there, and leaves that line.
    phone.type_in(b" + 'more");
    std::thread::sleep(Duration::from_secs(1));
    phone.type_in(WIPE);
    phone.until(&format!("\x1b]133;W;aid={session}\x07"));
    phone.type_in(b"\r");
    phone.until(&format!("\x1b]133;D;0;aid={session}\x07"));
    assert!(phone.seen[..phone.matched].contains("half\r\n"), "{:?}", phone.seen);

    // A program that its plugin hides a variable from doesn't get it, and the next prompt has it again.
    let ready = format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07");
    phone.type_in(b"$env:PUSHARY_API_KEY = 'k' + 'ey'\r");
    phone.until(&ready);
    phone.type_in(
        b"function claude { \"gets=$env:PUSHARY_API_KEY,$([bool]$env:PUSHARY_CONFIG_FILE).\" }\r",
    );
    phone.until(&ready);
    phone.type_in(b"claude\r");
    phone.until("gets=,True.");
    phone.until(&ready);
    phone.type_in(b"\"then=$env:PUSHARY_API_KEY,$([bool]$env:PUSHARY_CONFIG_FILE).\"\r");
    phone.until("then=key,False.");
    phone.until(&ready);

    // The window ends as the shell in the session does.
    phone.type_in(b"exit 7\r");
    assert_eq!(window.ended(), 7);
    vi_keys(&machine, shell, &load);

    // A window that is opened to run something runs it, also where PowerShell 5.1 is given it without
    // a switch. (7 takes that for a file.)
    let command = format!(". {}; 'r' + 'an'", start.display());
    let before = sessions(&machine);
    let five = shell.ends_with("powershell.exe");
    for switch in [Some("-c"), None].into_iter().filter(|switch| switch.is_some() || five) {
        let mut args = vec!["-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass"];
        args.extend(switch);
        args.push(&command);
        let mut window = Terminal::open(&machine.home, shell, &args);
        window.until("ran");
        assert_eq!(window.ended(), 0);
        assert_eq!(sessions(&machine), before);
    }

    // A window in an editor stays as it is, and the lines don't say a word about it.
    for name in ["TERM_PROGRAM='VSCode'", "VSAPPIDNAME='devenv.exe'"] {
        let mut window = Terminal::open(&machine.home, shell, &["-NoLogo", "-NoProfile"]);
        prompt(&mut window);
        window.type_in(&format!("$env:{name}; $said = {} *>&1; \"said=$said.\"\r", load.trim()));
        window.until("said=.");
        window.type_in("\"in=$env:KR_SESSION.\"\r");
        window.until("in=.");
        assert_eq!(sessions(&machine), before, "{name}");
    }

    // A `kr` that waits for something leaves the prompt after a moment. `cmd` waits for a line.
    let kr = root.join(r"bin\kr.exe");
    fs::rename(&kr, root.join(r"bin\kr.old")).unwrap();
    fs::copy(console::cmd(), &kr).unwrap();
    let mut window = Terminal::open(&machine.home, shell, &["-NoLogo", "-NoProfile"]);
    prompt(&mut window);
    window.type_in(&load);
    window.until("KalaReachdidnotstart.Thisisanormalterminal.");
    window.type_in("'st' + 'ill'\r");
    window.until("still");
    fs::remove_file(&kr).unwrap();
    fs::rename(root.join(r"bin\kr.old"), &kr).unwrap();

    // Just after signing in a `kr` that answers late is waited for, with a word about it. On any
    // other day it isn't, and the session that it still starts ends.
    let lines = root.join(r"shell\join.ps1");
    let was = fs::read_to_string(&lines).unwrap();
    let ask = "New-Object Diagnostics.ProcessStartInfo $kr, \"new --shell `\"$shell`\"\"";
    let late = "New-Object Diagnostics.ProcessStartInfo 'cmd.exe', \
        \"/d /s /c `\"ping -n 4 127.0.0.1 >nul & `\"$kr`\" new --shell `\"$shell`\"`\"\"";
    let signed_in = "$desktop -and ([DateTime]::Now - $desktop.StartTime).TotalMinutes -lt 3";
    assert!(was.contains(ask) && was.contains(signed_in));
    let was = was.replace(ask, late).replace(WAITS_HERE, WAITS);
    for (now, joins) in [("$true", true), ("$false", false)] {
        fs::write(&lines, was.replace(signed_in, now)).unwrap();
        let before = sessions(&machine);
        let mut window = Terminal::open(&machine.home, shell, &["-NoLogo", "-NoProfile"]);
        prompt(&mut window);
        window.type_in(&load);
        if joins {
            window.until("StartingKalaReach...");
            prompt(&mut window);
            window.type_in("\"in=$env:KR_SESSION.\"\r");
            window.until("in=");
            window.until(".");
            let new = sessions(&machine).into_iter().find(|session| !before.contains(session));
            window.until(&format!("in={}.", new.expect("a session")));
            window.type_in("exit\r");
            window.ended();
        } else {
            window.until("KalaReachdidnotstart.Thisisanormalterminal.");
            std::thread::sleep(Duration::from_secs(6));
            assert_eq!(sessions(&machine), before, "the late session stays");
        }
    }
}

/// With vi keys, what comes from the phone is typed as text also when the last key at the desk was
/// Esc, after which letters are commands.
fn vi_keys(machine: &Machine, shell: &Path, load: &str) {
    let before = sessions(machine);
    let mut window = Terminal::open(&machine.home, shell, &["-NoLogo", "-NoProfile"]);
    prompt(&mut window);
    window.type_in(load);
    prompt(&mut window);
    window.type_in("Set-PSReadLineOption -EditMode Vi; 'v' + 'i'\r");
    window.until("vi");
    prompt(&mut window);
    window.type_in(load);
    prompt(&mut window);
    window.type_in("'mar' + 'ked'\r");
    window.until("marked");
    let session = sessions(machine).into_iter().find(|session| !before.contains(session));
    let session = session.expect("a session");
    let root = machine.home.join(".kalareach");
    let mut phone = Watcher::of(&root, &session);
    phone.type_in(b"'be' + 'fore'\r");
    phone.until(&format!("\x1b]133;D;0;aid={session}\x07"));
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    phone.type_in(b"'ha' + 'lf'");
    // By itself, as from a keyboard: inside other text it is no key on Windows.
    std::thread::sleep(Duration::from_secs(1));
    phone.type_in(b"\x1b");
    std::thread::sleep(Duration::from_secs(1));
    phone.type_in(SET_ASIDE);
    phone.until(&format!("\x1b]133;S;aid={session}\x07"));
    phone.type_in(b"'from' + 'phone'\r");
    phone.until("133;C;cmdline_url=");
    phone.until("fromphone");
    phone.until(&format!("\x1b]133;D;0;aid={session}\x07"));
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    std::thread::sleep(Duration::from_secs(2));
    phone.type_in(b"\x1b");
    std::thread::sleep(Duration::from_secs(1));
    phone.type_in(WIPE);
    phone.until(&format!("\x1b]133;W;aid={session}\x07"));
    phone.type_in(b"\r");
    phone.until("half\r\n");
    phone.until(&format!("\x1b]133;B;aid={session};aside=1;wipe=1\x07"));
    phone.type_in(SET_ASIDE);
    phone.until(&format!("\x1b]133;S;aid={session}\x07"));
    phone.type_in(b"exit 0\r");
    window.ended();
}

/// Git's own prompt runs programs while it is drawn, and on Windows those count as being in front.
/// A session whose shell is at its first prompt is at rest all the same, and goes once its window
/// has been closed, also after somebody has typed in it.
#[test]
fn a_git_bash_window_is_at_rest_from_its_first_prompt_on() {
    let bash = PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join(r"Git\bin\bash.exe");
    if !bash.is_file() {
        return;
    }
    let machine = Machine::start();
    let root = machine.home.join(".kalareach");
    set_up(&root);
    let start = root.join(r"shell\start.bash").display().to_string().replace('\\', "/");
    // The start file adds to it in the window and again in the session.
    let libs = "export LIBS=\"/opt/libs${LIBS:+:$LIBS}\"";
    let profile = format!("{libs}\n. '{start}'\nPS1='$(sleep 1)in-$KR_SESSION\\$ '\n");
    fs::write(machine.home.join(".bash_profile"), &profile).unwrap();

    let mut window = Terminal::open(&machine.home, &bash, &["--login", "-i"]);
    let start = Instant::now();
    let session = loop {
        if let Some(session) = sessions(&machine).pop() {
            break session;
        }
        assert!(start.elapsed() < SOON, "no session: {:?}", window.text());
        std::thread::sleep(Duration::from_millis(100));
    };
    window.until(&format!("in-{session}$"));
    let state = || machine.status()["sessions"][0]["session"]["state"]["is"].clone();
    let start = Instant::now();
    while state() != "idle" {
        assert!(start.elapsed() < Duration::from_secs(5), "{} at the first prompt", state());
        std::thread::sleep(Duration::from_millis(100));
    }
    window.type_in("echo ty''ped:$PWD\r");
    // As in a window without kr, and not as `C:/`.
    window.until("typed:/");
    window.until(&format!("in-{session}$"));
    window.type_in("echo li''bs:$LIBS\r");
    window.until("libs:/opt/libs:/opt/libs");
    window.until(&format!("in-{session}$"));
    drop(window);
    let start = Instant::now();
    while !sessions(&machine).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(60), "the closed window's session stays");
        std::thread::sleep(Duration::from_secs(1));
    }

    // One that can't draw stays as it is.
    fs::write(machine.home.join(".bash_profile"), format!("TERM=\n{profile}")).unwrap();
    let mut window = Terminal::open(&machine.home, &bash, &["--login", "-i"]);
    window.until("in-$");
    assert!(sessions(&machine).is_empty() && !window.text().contains("KalaReach"));
}

#[test]
fn a_powershell_window_joins_or_keeps_its_prompt() {
    let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    check(&windows.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    let seven =
        PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join(r"PowerShell\7\pwsh.exe");
    if seven.is_file() {
        check(&seven);
    }
}

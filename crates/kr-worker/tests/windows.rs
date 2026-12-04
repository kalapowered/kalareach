//! The Windows terminal, run on Windows.
//!
//! Everything here needs a real pseudo-console, a real PowerShell and a real job object, so it
//! exists only on that platform. What it covers:
//!
//! - A process started outside the job is not held by it and survives its closure, and a program
//!   the worker starts outside it for the owner is listed by the closure as an external resource
//!   and ended by nobody.
//! - Resize, draining, the text the console carries, the interrupt, the process tree, and
//!   PowerShell itself.
//! - Each worker keeps a write-ahead-logged SQLite journal of its own and is reached on a named
//!   pipe of its own, whose list is protected and its owner's.
//! - A local caller on a worker's pipe is served as the owner the pipe admits, and the worker
//!   still holds it to its own session.
//! - The folder a shell starts in: `cmd.exe` and PowerShell run in the folder that was held when the
//!   start was checked, and a start whose folder the system would read as another one is refused.
//!
//! Most of these drive the terminal directly rather than through a session, because what is under
//! test is the platform half: the console, the job and the interrupt. The session's own behaviour on
//! top of them is the same code on every platform and is covered by the suites beside this one. The
//! last two host a worker, because what they are about is the worker's own endpoint and journal.

#![cfg(windows)]

use std::io::Read;
use std::time::{Duration, Instant};

use kr_protocol::session::Dimensions;
use kr_worker::ownership::{OwnedProcesses, OwnershipBoundary, boundary_for};
use kr_worker::pty::{Pty, Room, RootShell};
use kr_worker::testing::{powershell, powershell_command};

mod common;
mod ending;

use ending::EndedOnDrop;

/// How long a test waits for a shell to say something before it calls that a failure.
///
/// PowerShell 7 is not quick to start, and a build machine under load is slower still, so this is
/// generous. It bounds a wait; it is not a measurement of anything.
const PATIENCE: Duration = Duration::from_secs(60);

/// Reads the terminal until `marker` appears, or until the patience runs out.
///
/// The terminal answers a read with nothing to read rather than waiting inside it, so this waits
/// on the read the reader started, exactly as the worker's own loop does.
fn read_until(pty: &Pty, reader: &mut Box<dyn Read + Send>, marker: &str) -> String {
    let waiter = pty.output_waiter();
    let deadline = Instant::now() + PATIENCE;
    let mut seen = Vec::new();
    let mut buffer = [0_u8; 4096];
    while Instant::now() < deadline {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                seen.extend_from_slice(&buffer[..read]);
                if String::from_utf8_lossy(&seen).contains(marker) {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                match waiter
                    .as_ref()
                    .map(|waiter| waiter.wait(Duration::from_millis(50)))
                {
                    Some(Room::Gone) => break,
                    Some(_) => {}
                    None => std::thread::sleep(Duration::from_millis(50)),
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&seen).into_owned()
}

/// Reads everything the terminal has, without looking for anything in particular.
///
/// The bytes are kept as bytes. A read ends where the console's pipe ends it, which is not where a
/// scalar ends, so decoding each read on its own would turn a scalar that straddled a boundary
/// into replacement characters and blame the terminal for the reader's own seam.
fn drain_bytes(pty: &Pty, reader: &mut Box<dyn Read + Send>, patience: Duration) -> Vec<u8> {
    let waiter = pty.output_waiter();
    let deadline = Instant::now() + patience;
    let mut seen = Vec::new();
    let mut buffer = [0_u8; 4096];
    while Instant::now() < deadline {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => seen.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(Room::Gone) = waiter
                    .as_ref()
                    .map(|waiter| waiter.wait(Duration::from_millis(50)))
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    seen
}

/// Waits for the shell to end, draining the console while it does.
///
/// A console's output pipe holds what the application has written and this host has not read. An
/// application that writes more than fits, while this host waits for it to exit before reading, is
/// an application blocked in a write and a host blocked in a wait: neither moves again. So the
/// wait reads.
fn drain_until_it_ends(
    pty: &Pty,
    reader: &mut Box<dyn Read + Send>,
    shell: &mut RootShell,
) -> (kr_worker::pty::ShellExit, String) {
    let waiter = pty.output_waiter();
    let deadline = Instant::now() + PATIENCE;
    let mut seen = Vec::new();
    let mut buffer = [0_u8; 4096];
    while Instant::now() < deadline {
        match reader.read(&mut buffer) {
            Ok(0) => {}
            Ok(read) => {
                seen.extend_from_slice(&buffer[..read]);
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => {}
        }
        if let Some(exit) = shell.try_wait().expect("the shell's status") {
            // Whatever it wrote last is still in the console, so the pipe is emptied before the
            // exit is returned.
            seen.extend_from_slice(&drain_bytes(pty, reader, Duration::from_secs(5)));
            return (exit, String::from_utf8_lossy(&seen).into_owned());
        }
        if waiter
            .as_ref()
            .map(|waiter| waiter.wait(Duration::from_millis(50)))
            .is_none()
        {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    panic!(
        "the shell was still running after {PATIENCE:?}; it had written {} bytes",
        seen.len()
    );
}

/// Reads the identifier the shell printed as `kr-child=<pid>.`
fn named_child(seen: &str) -> u32 {
    seen.split("kr-child=")
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .and_then(|digits| digits.trim().parse().ok())
        .unwrap_or_else(|| panic!("the shell named the process it started: {seen:?}"))
}

/// Opens a terminal and starts PowerShell 7 running `command` in it.
fn powershell_in_a_console(command: &str) -> (Pty, Box<dyn Read + Send>, RootShell) {
    let mut pty = Pty::open(Dimensions::new(80, 24)).expect("the console opens");
    let reader = pty.reader().expect("a reader");
    let shell = pty
        .launch(&powershell_command(command), |_| Ok(()))
        .expect("PowerShell starts inside the console");
    (pty, reader, shell)
}

/// KR-REQ-03.03, the part about PowerShell 7 as the shell inside a pseudo-console the worker owns:
/// the console opens, the program asked for by name is `pwsh.exe` and not Windows PowerShell 5.1,
/// the shell started in it reports the Core edition at major version 7, and it ends of its own
/// accord. Not shown here: which shell a session that names none starts, since this case starts
/// PowerShell 7 directly and no session is made.
///
/// KR-ACC-010, the part about PowerShell itself: PowerShell 7 starts inside the console, reports
/// its edition and version, and ends of its own accord. Not shown here: the PowerShell module of
/// the shell integration, which the shell integration's own Windows cases run, and the other parts
/// of the row.
#[test]
fn powershell_seven_is_the_shell_that_runs_inside_the_console() {
    // KR-REQ-04.01: the worker's terminal is `portable-pty`'s native backend, which on Windows is
    // a pseudo-console, and a shell runs inside it.
    // The program is asked for by name, so what answers has to be PowerShell 7 rather than the
    // Windows PowerShell 5.1 that `powershell` resolves to.
    let program = powershell();
    assert!(
        program.to_ascii_lowercase().ends_with("pwsh.exe"),
        "{program} is PowerShell 7"
    );

    let (pty, mut reader, mut shell) = powershell_in_a_console(
        "Write-Host -NoNewline \"kr-edition=$($PSVersionTable.PSEdition) \
         kr-major=$($PSVersionTable.PSVersion.Major).\"",
    );
    let seen = read_until(&pty, &mut reader, "kr-major=");
    assert!(
        seen.contains("kr-edition=Core"),
        "the shell in the console is PowerShell Core: {seen:?}"
    );
    assert!(
        seen.contains("kr-major=7"),
        "and its major version is 7: {seen:?}"
    );
    let (exit, _) = drain_until_it_ends(&pty, &mut reader, &mut shell);
    assert_eq!(exit.code, 0, "and it ended of its own accord");
}

/// KR-ACC-010, the part about resize: a shell in a real pseudo-console reads its width, the console
/// is resized, and the width the shell reads next is the new one. Not shown here: a resize through
/// a session, and the other parts of the row (the cases beside it).
#[test]
fn the_console_resizes_and_the_application_reads_the_new_geometry() {
    // The shell prints its width, waits, and prints it again. Between the two the console is
    // resized, so what the second line says is what the resize actually did to the application's
    // view rather than to this host's record of it.
    let (mut pty, mut reader, mut shell) = powershell_in_a_console(
        "Write-Host \"kr-first=$($Host.UI.RawUI.WindowSize.Width)\"; \
         Start-Sleep -Milliseconds 2500; \
         Write-Host \"kr-second=$($Host.UI.RawUI.WindowSize.Width).\"",
    );
    let first = read_until(&pty, &mut reader, "kr-first=");
    assert!(first.contains("kr-first=80"), "it started at 80: {first:?}");

    pty.resize(Dimensions::new(120, 40)).expect("the resize");
    assert_eq!(pty.dimensions(), Dimensions::new(120, 40));

    let second = read_until(&pty, &mut reader, "kr-second=");
    assert!(
        second.contains("kr-second=120"),
        "the application reads the new width: {second:?}"
    );
    drain_until_it_ends(&pty, &mut reader, &mut shell);
}

/// KR-ACC-010, the part about draining: a shell that writes two hundred lines and exits at once
/// has its first line and its last in the output drained until it ends. Not shown here: that every
/// line between them is present, reading only after the exit, and the other parts of the row.
#[test]
fn everything_the_application_wrote_is_still_there_to_read_after_it_has_gone() {
    // The shell writes a lot and exits at once. Draining after its exit has to produce every line:
    // a console whose output was lost with the process would lose a command's last screen every
    // time, which is exactly the failure a person notices.
    let (pty, mut reader, mut shell) =
        powershell_in_a_console("1..200 | ForEach-Object { Write-Host \"kr-line-$_\" }");
    // Drained while it is waited for. A console holds what has been written and not read, and a
    // host that waited for the exit first would be waiting for an application blocked in a write.
    let (exit, seen) = drain_until_it_ends(&pty, &mut reader, &mut shell);
    assert_eq!(exit.code, 0);

    assert!(
        seen.contains("kr-line-1\r\n") || seen.contains("kr-line-1\n"),
        "the first line survived the exit"
    );
    assert!(
        seen.contains("kr-line-200"),
        "and so did the last: the drain produced {} bytes",
        seen.len()
    );
}

/// One of every encoded length UTF-8 has beyond the single byte: three, two, two and four.
const SCALARS: &str = "中éλ🙂";

/// KR-ACC-010, the part about the text the console carries when it is drained: eighty lines of
/// multi-byte characters written in one run all arrive whole, with no replacement character
/// anywhere in the stream. Not shown here: where the console's reads break the stream, which the
/// pipe decides, and the other parts of the row.
#[test]
fn text_that_needs_more_than_one_byte_a_character_survives_the_console() {
    // A console read ends where the pipe ends it, which is nowhere near where a scalar ends, and
    // the run written here is long enough to be read in several pieces. What a person would see if
    // any part of that path decoded a piece on its own is a line of replacement characters, so the
    // check is the whole stream: all eighty lines the shell wrote are present with their scalars
    // intact and nothing anywhere decoded as a replacement. Where a boundary falls is the pipe's
    // choice rather than this test's, which is why the run is long rather than placed.
    let repeated = SCALARS.repeat(8);
    let (pty, mut reader, mut shell) = powershell_in_a_console(&format!(
        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); \
         1..80 | ForEach-Object {{ Write-Host \"kr-utf8-$_={repeated}\" }}"
    ));
    let (exit, seen) = drain_until_it_ends(&pty, &mut reader, &mut shell);
    assert_eq!(exit.code, 0);

    assert!(
        !seen.contains(char::REPLACEMENT_CHARACTER),
        "the console's output is valid UTF-8 throughout: {} bytes",
        seen.len()
    );
    for line in 1..=80 {
        assert!(
            seen.contains(&format!("kr-utf8-{line}={repeated}")),
            "line {line} arrived whole: the drain produced {} bytes",
            seen.len()
        );
    }
}

/// KR-ACC-010, the part about interrupts: the worker's interrupt reaches an application in the
/// console as the control event it asked to be told about, and the shell then ends. Not shown here:
/// the exit code the interrupted shell reports, which the case leaves unchecked, and the other
/// parts of the row.
#[test]
fn an_interrupt_reaches_the_application_in_the_console() {
    // A console has no foreground process group and no signal. What it has is the byte the console
    // turns into a control event, and this checks that the worker's interrupt reaches an
    // application that is asked to report it.
    let (pty, mut reader, mut shell) = powershell_in_a_console(
        "[Console]::TreatControlCAsInput = $false; \
         $null = [Console]::CancelKeyPress.GetType(); \
         Register-ObjectEvent -InputObject ([Console]) -EventName CancelKeyPress \
             -Action { Write-Host -NoNewline 'kr-interrupted.'; $global:kr = $true } | Out-Null; \
         Write-Host -NoNewline 'kr-waiting.'; \
         $deadline = (Get-Date).AddSeconds(30); \
         while (-not $global:kr -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 50 }; \
         if ($global:kr) { exit 0 } else { exit 9 }",
    );
    let waiting = read_until(&pty, &mut reader, "kr-waiting.");
    assert!(
        waiting.contains("kr-waiting."),
        "the application is waiting for the interrupt: {waiting:?}"
    );

    pty.interrupt_foreground()
        .expect("the console takes the interrupt");

    let seen = read_until(&pty, &mut reader, "kr-interrupted.");
    assert!(
        seen.contains("kr-interrupted."),
        "the application was told about the interrupt: {seen:?}"
    );

    // And it ends. What code it ends with is not this test's to assert: the interrupt cancels the
    // shell's own pipeline before the script's last line runs, which is what an interrupt is for
    // and which leaves the shell reporting that it was interrupted rather than that it finished.
    drain_until_it_ends(&pty, &mut reader, &mut shell);
}

/// KR-REQ-07.62, the limits of the per-session job: read back from the job, kill-on-close is set
/// and breakaway is not permitted, and the ownership boundary the shell is recorded under is that
/// job and a complete boundary. Not shown here: that closing the last handle ends what the job
/// holds, which the case further down runs.
#[test]
fn the_session_job_kills_on_close_and_refuses_breakaway() {
    let (_pty, _reader, mut shell) = powershell_in_a_console("Start-Sleep -Seconds 120");
    let root = u32::try_from(shell.identity().pid.get()).expect("an identifier");
    let job = kr_worker::windows::job::holding(root).expect("the session's job");

    assert!(
        job.kills_on_close().expect("the limits"),
        "closing the last handle ends what the job holds"
    );
    assert!(
        !job.breakaway_permitted().expect("the limits"),
        "a child cannot leave the job by asking"
    );

    // And the boundary the ownership record rests on says so, read back from the job rather than
    // from what this host asked for.
    let boundary = boundary_for(shell.foreground_group(), shell.identity());
    assert_eq!(
        boundary,
        OwnershipBoundary::JobObject { root },
        "the session's boundary is its job"
    );
    assert!(boundary.is_complete_boundary());

    shell.force_stop().expect("the shell is ended");
    shell.wait().expect("the shell ends");
}

/// The identifiers of the processes attached to the console the caller runs in, as a PowerShell
/// function: sorted and comma-separated, as `Get-KrConsole`.
const CONSOLE_LIST: &str = "\
    Add-Type -Namespace Kr -Name Console -MemberDefinition \
        '[DllImport(\"kernel32.dll\")] public static extern uint GetConsoleProcessList(uint[] list, uint count);'; \
    function Get-KrConsole { \
        $list = New-Object 'uint32[]' 64; \
        $count = [Kr.Console]::GetConsoleProcessList($list, 64); \
        (($list | Select-Object -First $count | Sort-Object) -join ',') \
    }; ";

/// Reads the comma-separated identifiers that follow `label` in `seen`, up to the next full stop.
fn listed_after(seen: &str, label: &str) -> Vec<u32> {
    let rest = seen
        .split(label)
        .nth(1)
        .unwrap_or_else(|| panic!("the shell printed {label}: {seen:?}"));
    rest.split('.')
        .next()
        .unwrap_or_default()
        .split(',')
        .map(|digits| {
            digits
                .trim()
                .parse()
                .unwrap_or_else(|_| panic!("an identifier after {label}: {seen:?}"))
        })
        .collect()
}

/// KR-REQ-07.46: a new shell owns its terminal before it starts a child. The shell is made
/// suspended inside the console and the session's job, so before it starts anything its console
/// has no process in it but itself and the job holds it alone; the first program it then starts
/// is attached to that same console and held by that same job.
#[test]
fn a_new_shell_owns_its_terminal_before_it_starts_a_child() {
    // The shell does not start its child until the test has read the job, so the reading is of a
    // job that holds the shell alone and not of one the child has joined.
    let gate = std::env::temp_dir().join(format!("kr-owned-{}.gate", std::process::id()));
    let _ = std::fs::remove_file(&gate);
    let (pty, mut reader, mut shell) = powershell_in_a_console(&format!(
        "{CONSOLE_LIST}\
         Write-Host -NoNewline \"kr-first=$(Get-KrConsole).kr-first-end\"; \
         while (-not (Test-Path -LiteralPath '{gate}')) {{ Start-Sleep -Milliseconds 50 }}; \
         $child = Start-Process -PassThru -NoNewWindow -FilePath \"$env:SystemRoot/System32/PING.EXE\" \
             -ArgumentList '-n','120','127.0.0.1'; \
         $deadline = (Get-Date).AddSeconds(30); \
         while (((Get-KrConsole) -split ',') -notcontains \"$($child.Id)\" -and (Get-Date) -lt $deadline) \
             {{ Start-Sleep -Milliseconds 50 }}; \
         Write-Host -NoNewline \"kr-second=$(Get-KrConsole).kr-child=$($child.Id).kr-second-end\"; \
         Start-Sleep -Seconds 120",
        gate = gate.display()
    ));
    let root = u32::try_from(shell.identity().pid.get()).expect("an identifier");
    let job = kr_worker::windows::job::holding(root).expect("the session's job");

    // Before the shell has started anything: its console holds the shell alone, and so does the
    // job, so nothing ran in this terminal or outside this boundary first.
    let first = read_until(&pty, &mut reader, "kr-first-end");
    assert_eq!(
        listed_after(&first, "kr-first="),
        vec![root],
        "the console holds the root shell and nothing else before it starts a child: {first:?}"
    );
    assert_eq!(
        job.process_ids().expect("the job's process list"),
        vec![root],
        "and so does the session's job"
    );
    std::fs::write(&gate, b"go").expect("the shell is let go on");

    // After it has started one: the same console holds both, and so does the same job.
    let second = read_until(&pty, &mut reader, "kr-second-end");
    let child = named_child(&second);
    let attached = listed_after(&second, "kr-second=");
    assert!(
        attached.contains(&root) && attached.contains(&child),
        "the first child is attached to the root shell's console: {attached:?}"
    );
    let held = job.process_ids().expect("the job's process list");
    assert!(
        held.contains(&root) && held.contains(&child),
        "and held by the session's job: {held:?}"
    );

    // Ending the job ends the shell and the program it started with it.
    kr_worker::ownership::force_stop(&OwnedProcesses::establish(
        boundary_for(shell.foreground_group(), shell.identity()),
        shell.identity().clone(),
    ));
    shell.wait().expect("the shell ends");
    let _ = std::fs::remove_file(&gate);
}

/// KR-REQ-07.56: a process that detaches itself from its parent as far as Windows allows is still
/// held by the session's job, so it cannot outlive the session by leaving its parent chain.
///
/// KR-REQ-07.62, the part about what the per-session job holds: the root shell and a process the
/// shell started and hid are both in the job, the session records that tree, and closing the
/// boundary empties the job. Not shown here: the job's kill-on-close and breakaway limits, which
/// the cases beside it read back and run.
///
/// KR-ACC-010, the part about the process tree: the root shell and a hidden process it started are
/// both in the session's job, the session records that tree by identity, and closing the boundary
/// empties the job. Not shown here: the other parts of the row.
#[test]
fn the_job_holds_the_shell_and_every_process_it_starts() {
    // The shell starts a grandchild that detaches itself from its parent as far as this platform
    // allows, then reports both identifiers. Neither may be outside the job: that is what makes
    // the boundary a boundary rather than a parent chain.
    let (pty, mut reader, mut shell) = powershell_in_a_console(
        "$child = Start-Process -PassThru -WindowStyle Hidden -FilePath \
             $PSHOME/pwsh.exe -ArgumentList '-NoLogo','-NoProfile','-Command','Start-Sleep -Seconds 120'; \
         Write-Host -NoNewline \"kr-child=$($child.Id).\"; \
         Start-Sleep -Seconds 60",
    );
    let seen = read_until(&pty, &mut reader, "kr-child=");
    let child = named_child(&seen);

    let root = u32::try_from(shell.identity().pid.get()).expect("an identifier");
    let job = kr_worker::windows::job::holding(root).expect("the session's job");
    let held = job.process_ids().expect("the job's process list");
    assert!(held.contains(&root), "the job holds the root shell");
    assert!(
        held.contains(&child),
        "and the process the shell started: the job holds {held:?}"
    );

    // What the session records is that tree, by identity rather than by identifier alone.
    let mut owned = OwnedProcesses::establish(
        boundary_for(shell.foreground_group(), shell.identity()),
        shell.identity().clone(),
    );
    owned.observe();
    let surviving: Vec<u64> = owned
        .surviving()
        .into_iter()
        .map(|identity| identity.pid.get())
        .collect();
    assert!(surviving.contains(&u64::from(child)), "{surviving:?}");

    // And closing the boundary ends the whole tree, not only the shell.
    kr_worker::ownership::force_stop(&owned);
    shell.wait().expect("the shell ends");
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if job.process_ids().is_ok_and(|held| held.is_empty()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "the job still holds {:?} after it was terminated",
        job.process_ids()
    );
}

/// KR-REQ-07.66: a process is recorded as the session's only through the job, asked about the
/// process on one open handle that also gives its creation time. A process outside the job is a
/// stranger however it came to be listed, and is not recorded.
#[test]
fn the_job_names_its_members_by_the_handle_it_asked_and_refuses_a_stranger() {
    use kr_worker::windows::job::MemberReading;

    let (_pty, _reader, mut shell) = powershell_in_a_console("Start-Sleep -Seconds 120");
    let root = u32::try_from(shell.identity().pid.get()).expect("an identifier");
    let job = kr_worker::windows::job::holding(root).expect("the session's job");

    // The control: the root shell is in the job, and the identity read through the handle is the
    // identity the shell was started under.
    assert_eq!(
        job.member(root),
        MemberReading::Held(shell.identity().clone()),
        "the job holds the root shell, under its own identity"
    );

    // A process this test starts outside the job: it holds an identifier, and the job does not
    // hold it.
    let mut outside = std::process::Command::new(system_program("PING.EXE"))
        .args(["-n", "120", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("starts a process outside the job");
    let stranger = outside.id();
    // Declared after the handle that keeps the process's number, so it runs first.
    let _ends = EndedOnDrop::of(stranger).expect("the system describes the stranger");
    assert_eq!(
        job.member(stranger),
        MemberReading::NotHeld,
        "a process outside the job is not recorded as the session's"
    );
    // And an identifier no process holds is not a member either.
    outside.kill().expect("ends the stranger");
    outside.wait().expect("collects the stranger");
    assert_eq!(job.member(stranger), MemberReading::NotHeld);

    shell.force_stop().expect("the shell is ended");
    shell.wait().expect("the shell ends");
}

/// KR-REQ-07.62, the part about kill-on-close as behaviour: with the console dropped, which drops
/// the only handle to the session's job, a process the shell started ends and nothing holds the
/// job any more.
#[test]
fn closing_the_last_handle_ends_what_the_job_holds() {
    // Kill-on-close is the promise that a worker which crashes, is killed, or exits without
    // closing its session still takes the session's processes with it. Reading the limit back
    // says it was asked for; this is the behaviour. The console is dropped, which drops the only
    // handle to the job, and the tree the job held has to go.
    let (pty, mut reader, shell) = powershell_in_a_console(
        "$child = Start-Process -PassThru -WindowStyle Hidden -FilePath \
             $PSHOME/pwsh.exe -ArgumentList '-NoLogo','-NoProfile','-Command','Start-Sleep -Seconds 300'; \
         Write-Host -NoNewline \"kr-child=$($child.Id).\"; \
         Start-Sleep -Seconds 300",
    );
    let seen = read_until(&pty, &mut reader, "kr-child=");
    let child = named_child(&seen);
    let root = u32::try_from(shell.identity().pid.get()).expect("an identifier");
    let child_identity =
        kr_ipc::identity::process_start_identity(child).expect("the operating system describes it");

    // Everything that holds the job: the terminal that created it, the shell's own handles, and
    // this test's reference for the check above. Nothing keeps a handle back.
    drop(reader);
    drop(pty);
    drop(shell);

    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if matches!(
            kr_ipc::identity::process_state(&child_identity),
            kr_ipc::identity::ProcessState::Ended
        ) {
            assert!(
                kr_worker::windows::job::holding(root).is_none(),
                "and nothing is left holding the job"
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("process {child} is still running after the last handle to its job was closed");
}

/// KR-REQ-07.63, the job's half: a process started as a plain child of the test, not through the
/// job, is not among the job's processes, and ending the job does not end it. That the worker
/// starts such a program for the owner and the closure lists it is
/// `a_program_the_worker_starts_outside_the_job_is_listed_by_the_closure_and_outlives_it`.
#[test]
fn a_resource_started_outside_the_job_is_not_held_by_it() {
    // A program with a lifetime of its own is started outside the session's job. This starts one as
    // a plain child of this test process, which is not in the job, and checks the two halves of the
    // promise the *job* makes: it does not hold such a resource, and ending it does not end one.
    let (_pty, _reader, mut shell) = powershell_in_a_console("Start-Sleep -Seconds 120");
    let root = u32::try_from(shell.identity().pid.get()).expect("an identifier");
    let job = kr_worker::windows::job::holding(root).expect("the session's job");

    let mut outside = std::process::Command::new(powershell())
        .args([
            "-NoLogo",
            "-NoProfile",
            "-Command",
            "Start-Sleep -Seconds 30",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("a resource outside the session");
    let external = outside.id();
    // Declared after the handle that keeps the process's number, so it runs first; the guard opens
    // a handle of its own and ends the process through that one.
    let _ends = EndedOnDrop::of(external).expect("the system describes the resource");

    let held = job.process_ids().expect("the job's process list");
    assert!(
        !held.contains(&external),
        "the job holds {held:?}, which must not include the external resource {external}"
    );

    job.terminate(1).expect("the job ends");
    shell.wait().expect("the shell ends");

    // Still there: closing a session never ends a browser, a simulator or anything else started
    // for somebody else's lifetime.
    assert!(
        outside.try_wait().expect("the external process").is_none(),
        "the external resource survived the session's closure"
    );
}

/// A program in the system directory, which every Windows machine has.
fn system_program(name: &str) -> std::path::PathBuf {
    std::path::Path::new(&std::env::var_os("SystemRoot").expect("a system directory"))
        .join("System32")
        .join(name)
}

/// Starts a system program in `job` the way a launch does, with no streams of its own.
fn start_in(
    job: &kr_worker::windows::job::AgentJob,
    name: &str,
    arguments: &[&str],
) -> kr_worker::windows::launch::Child {
    let arguments: Vec<String> = arguments
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
    kr_worker::windows::launch::start(&kr_worker::windows::launch::Spec {
        program: &system_program(name),
        arguments: &arguments,
        directory: &std::env::temp_dir(),
        environment: &kr_worker::windows::launch::Environment::of_this_process_with(&[])
            .expect("an environment"),
        session: None,
        agent: job,
        stdin: kr_worker::windows::launch::Stdio::Null,
        stdout: kr_worker::windows::launch::Stdio::Null,
        stderr: kr_worker::windows::launch::Stdio::Null,
    })
    .expect("the program starts in its job")
}

/// A process that waits far longer than any test takes, ended when the test ends however it ends:
/// `ping` is on every Windows machine.
struct Waiting(std::process::Child);

impl Waiting {
    fn start() -> Self {
        Self(
            std::process::Command::new("ping.exe")
                .args(["-n", "600", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("a process that waits starts"),
        )
    }

    fn identity(&self) -> kr_protocol::identity::ProcessStartIdentity {
        kr_ipc::identity::process_start_identity(self.0.id())
            .expect("the operating system describes it")
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// KR-REQ-07.61: the kernel's record of when a process started is believed on this machine, and a
/// process created between two readings of the clock it is recorded on started between them. This
/// is the check the worker makes before it orders anything by that clock, run again here so that a
/// Windows build that changes the class fails in the job that runs it.
#[test]
fn the_kernels_record_of_a_start_lies_between_the_readings_around_the_creation() {
    kr_worker::windows::lineage::start_clock().expect("the kernel's record of a start is believed");
    for _ in 0..20 {
        let before = kr_worker::windows::lineage::interrupt_now().expect("the clock reads");
        let child = Waiting::start();
        let after = kr_worker::windows::lineage::interrupt_now().expect("the clock reads");
        let started = kr_worker::windows::lineage::monotonic_start(&child.identity())
            .expect("the start of a running process is read");
        assert!(
            before <= started && started <= after,
            "a process created between {before} and {after} started at {started}"
        );
    }
}

/// KR-REQ-07.61: processes created one after another start in that order on the clock every launch
/// is placed by, and the start of a process that has ended is not a start at all.
#[test]
fn processes_created_in_turn_start_in_turn_and_an_ended_one_has_no_start() {
    let children: Vec<Waiting> = (0..10).map(|_| Waiting::start()).collect();
    let starts: Vec<u64> = children
        .iter()
        .map(|child| {
            kr_worker::windows::lineage::monotonic_start(&child.identity()).expect("a start")
        })
        .collect();
    assert!(
        starts.windows(2).all(|pair| pair[0] <= pair[1]),
        "created in turn, started in turn: {starts:?}"
    );
    let mut ended = Waiting::start();
    let identity = ended.identity();
    ended.0.kill().expect("it ends");
    ended.0.wait().expect("and is collected");
    let refused = kr_worker::windows::lineage::monotonic_start(&identity)
        .expect_err("a process that has ended has no start to place");
    assert!(
        refused.contains("ended") || refused.contains("not the process"),
        "{refused}"
    );
}

/// A process is started by the process the kernel's record names when that process was running
/// first, and by nobody else. A parent that has ended is still named by Windows and is refused
/// here.
#[test]
fn a_child_is_started_by_its_running_parent_and_by_no_other_process() {
    let me = kr_ipc::identity::current_process_start_identity().expect("this process's identity");
    let child = Waiting::start();
    let child_identity = child.identity();
    assert_eq!(
        kr_worker::windows::lineage::parent_of(&child_identity),
        Ok(me.clone()),
        "the kernel names this process, which was running before its child"
    );
    assert_eq!(
        kr_worker::windows::lineage::started_by(&child_identity, &me),
        Ok(())
    );
    // Control: another running process did not start it.
    let other = Waiting::start();
    let refused = kr_worker::windows::lineage::started_by(&child_identity, &other.identity())
        .expect_err("another process did not start it");
    assert!(refused.contains("not by process"), "{refused}");
    // The same identifier with another start is another process.
    let mut replaced = me.clone();
    replaced.start_value = kr_protocol::scalars::U64::new(replaced.start_value.get() + 1);
    assert!(kr_worker::windows::lineage::started_by(&child_identity, &replaced).is_err());
}

/// KR-REQ-07.61: a process whose parent has ended names that parent still, and is not started by
/// anything this host can show.
#[test]
fn a_process_whose_parent_has_ended_is_started_by_nobody_the_host_can_show() {
    let job = kr_worker::windows::job::AgentJob::create().expect("a job");
    // `start /b` runs `ping` as a child of `cmd` and `cmd` ends without waiting for it.
    let mut shell = start_in(
        &job,
        "cmd.exe",
        &[
            "/d",
            "/c",
            "start",
            "/b",
            "ping.exe",
            "-n",
            "600",
            "127.0.0.1",
        ],
    );
    let shell_identity = kr_ipc::identity::started_process_identity(shell.id()).expect("identity");
    shell
        .wait()
        .expect("the shell ends once it has started its child");
    let deadline = Instant::now() + Duration::from_secs(30);
    let ping = loop {
        let held = job.process_ids().expect("the job's list");
        if let Some(pid) = held
            .into_iter()
            .find(|pid| *pid != u32::try_from(shell_identity.pid.get()).unwrap_or(0))
            && let Ok(identity) = kr_ipc::identity::process_start_identity(pid)
        {
            break identity;
        }
        assert!(
            Instant::now() < deadline,
            "the shell's child never appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let refused = kr_worker::windows::lineage::started_by(&ping, &shell_identity)
        .expect_err("its parent has ended");
    assert!(refused.contains("has ended"), "{refused}");
    job.terminate(1).expect("the job ends");
}

/// A process held at the end of its life, by a debugger that has not answered the event which says
/// the process has exited.
///
/// A process that is ending is not yet ended: it cannot be ended again, and it is not signalled
/// until its last thread has gone. A debugger holds it at that point for as long as it likes, which
/// no wait and no race can do on a machine of any speed, so a test that needs the process in that
/// state asks for it here rather than hoping to meet it.
mod held_end {
    #![expect(
        unsafe_code,
        reason = "attaching a debugger to a process and answering its events are native calls, \
                  which have no safe interface"
    )]

    use windows_sys::Win32::Foundation::{
        CloseHandle, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED, EXCEPTION_BREAKPOINT,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CREATE_PROCESS_DEBUG_EVENT, ContinueDebugEvent, DEBUG_EVENT, DebugActiveProcess,
        DebugActiveProcessStop, DebugSetProcessKillOnExit, EXCEPTION_DEBUG_EVENT,
        EXIT_PROCESS_DEBUG_EVENT, LOAD_DLL_DEBUG_EVENT, WaitForDebugEvent,
    };

    /// How long one debug event is waited for. The events are the process's own, and arrive as it
    /// runs, so this bounds a hang and measures nothing.
    const EVENT_PATIENCE_MS: u32 = 60_000;

    /// The calling thread, as the debugger of one process.
    ///
    /// The thread that attaches is the thread the process's events are delivered to, so every call
    /// on a value of this type is made on that thread.
    pub struct Debugger {
        process: u32,
        /// The thread of the exit event this debugger has not answered, once it holds one.
        held: Option<u32>,
        /// Keeps a debugger on the thread that attached it: a raw pointer is neither `Send` nor
        /// `Sync`.
        _thread: std::marker::PhantomData<*const ()>,
    }

    impl Debugger {
        /// Attaches to the running process `process`, and returns once the attach is complete.
        pub fn attach(process: u32) -> Self {
            // SAFETY: both calls take a process identifier and nothing this function owns.
            unsafe {
                assert_ne!(DebugActiveProcess(process), 0, "the process is attached to");
                // The process is not ended when the debugger lets go of it.
                DebugSetProcessKillOnExit(0);
            }
            let debugger = Self {
                process,
                held: None,
                _thread: std::marker::PhantomData,
            };
            // The attach is complete when the breakpoint the system breaks the process in with
            // has been seen and answered.
            loop {
                let event = debugger.next();
                let breakpoint = event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT && {
                    // SAFETY: the code says the event holds an exception.
                    let exception = unsafe { event.u.Exception };
                    exception.ExceptionRecord.ExceptionCode == EXCEPTION_BREAKPOINT
                };
                debugger.answer(&event, breakpoint);
                if breakpoint {
                    return debugger;
                }
            }
        }

        /// Waits for the process's next event.
        fn next(&self) -> DEBUG_EVENT {
            // SAFETY: an all-zero event is a valid value, and the call fills it in.
            let mut event: DEBUG_EVENT = unsafe { std::mem::zeroed() };
            // SAFETY: the pointer is to a live event of the type the call writes.
            let waited = unsafe { WaitForDebugEvent(&raw mut event, EVENT_PATIENCE_MS) };
            assert_ne!(waited, 0, "an event of the process arrived");
            assert_eq!(
                event.dwProcessId, self.process,
                "the only process attached to is this one"
            );
            event
        }

        /// Lets the thread that raised `event` go on, having closed the file the event gave this
        /// debugger, which it has to. An exception is passed on to the process unless `expected`
        /// says the debugger raised it.
        fn answer(&self, event: &DEBUG_EVENT, expected: bool) {
            // SAFETY: the code says which member of the union the event holds, and the handle is
            // one the system gave this debugger with the event, to be closed once.
            unsafe {
                let file = match event.dwDebugEventCode {
                    CREATE_PROCESS_DEBUG_EVENT => event.u.CreateProcessInfo.hFile,
                    LOAD_DLL_DEBUG_EVENT => event.u.LoadDll.hFile,
                    _ => std::ptr::null_mut(),
                };
                if !file.is_null() && file != INVALID_HANDLE_VALUE {
                    CloseHandle(file);
                }
            }
            let status = if event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT && !expected {
                DBG_EXCEPTION_NOT_HANDLED
            } else {
                DBG_CONTINUE
            };
            // SAFETY: the call names an event this debugger was given and has not answered.
            let answered = unsafe { ContinueDebugEvent(self.process, event.dwThreadId, status) };
            assert_ne!(answered, 0, "the event is answered");
        }

        /// Answers every event of the process up to the one that says it has exited, and leaves
        /// that one unanswered: the process is then ending, and stays so until this value is
        /// dropped.
        pub fn hold_the_end(&mut self) {
            loop {
                let event = self.next();
                if event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT {
                    self.held = Some(event.dwThreadId);
                    return;
                }
                self.answer(&event, false);
            }
        }
    }

    impl Drop for Debugger {
        /// Lets the process finish ending, and lets go of it.
        fn drop(&mut self) {
            if let Some(thread) = self.held.take() {
                // SAFETY: as for the answer.
                unsafe { ContinueDebugEvent(self.process, thread, DBG_CONTINUE) };
            }
            // SAFETY: the call takes a process identifier. A process that has ended is no longer
            // attached to, and the call then says so, which is the outcome wanted.
            unsafe { DebugActiveProcessStop(self.process) };
        }
    }
}

/// A process that is ending refuses to be ended again, because the end it was given is under way.
/// Ending it is not a failure: the outcome wanted is the one it is on its way to, and it is
/// collected once it has finished.
#[test]
fn a_process_that_is_already_ending_is_not_a_failure_to_end() {
    // Kill-on-close, so that a process the debugger could not be attached to is ended with the job
    // whichever way the test ends.
    let job = kr_worker::windows::job::AgentJob::create_owning().expect("a job");
    let mut child = start_in(&job, "ping.exe", &["-n", "600", "127.0.0.1"]);
    let mut debugger = held_end::Debugger::attach(child.id());
    child.kill().expect("a running process is ended");
    debugger.hold_the_end();
    assert!(
        child.try_wait().expect("its state is read").is_none(),
        "the process is ending and has not finished"
    );

    let ended_again = child.kill();

    drop(debugger);
    child.wait().expect("the process finishes and is collected");
    let _ = job.terminate(1);
    ended_again.expect("a process that is ending is ended again without a failure");
    child.kill().expect("and so is one that has finished");
}

/// The root shell a session's closure ends is ended by the same rule. A shell that is ending when
/// the closure ends it, because it was asked to stop and is going, is not a failure of the closure,
/// which has the processes it owns still to end.
#[test]
fn a_root_shell_that_is_already_ending_is_not_a_failure_to_force_stop() {
    let (pty, _reader, mut shell) = powershell_in_a_console("Start-Sleep -Seconds 600");
    let process = u32::try_from(shell.identity().pid.get()).expect("an identifier");
    let mut debugger = held_end::Debugger::attach(process);
    shell.force_stop().expect("a running shell is stopped");
    debugger.hold_the_end();
    assert!(
        shell.try_wait().expect("its state is read").is_none(),
        "the shell is ending and has not finished"
    );

    let stopped_again = shell.force_stop();

    drop(debugger);
    shell.wait().expect("the shell finishes and is collected");
    drop(pty);
    stopped_again.expect("a shell that is ending is stopped again without a failure");
}

/// A scratch tree under the temporary directory, removed with the test: junctions in it are removed
/// as links and never followed.
struct Tree(std::path::PathBuf);

impl Tree {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("kr-pin-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&root).expect("a scratch tree");
        Self(root)
    }

    /// A directory beneath the tree, made with its parents.
    fn dir(&self, relative: &str) -> std::path::PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(&path).expect("a directory");
        path
    }
}

impl Drop for Tree {
    /// Removes the tree, again while the removal is refused and for no longer than the patience.
    ///
    /// A case that holds a path of the tree on purpose lets go of it before the tree goes, so a
    /// removal that is still refused when the patience is over is a holder that was not let go of:
    /// the case fails for it, and says which tree is left.
    fn drop(&mut self) {
        let begun = Instant::now();
        loop {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if begun.elapsed() < PATIENCE => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => {
                    eprintln!(
                        "{} is left in the temporary folder, its removal is refused: {error}",
                        self.0.display()
                    );
                    // A case that is already failing is not made to panic twice.
                    assert!(
                        std::thread::panicking(),
                        "{} is left: {error}",
                        self.0.display()
                    );
                    return;
                }
            }
        }
    }
}

fn text(path: &std::path::Path) -> &str {
    path.to_str().expect("a text path")
}

/// Whether a failed operation was refused for a sharing violation, which is what a held path says.
fn held(result: std::io::Result<()>) -> bool {
    result.is_err_and(|error| error.raw_os_error() == Some(32))
}

/// Makes a junction from `link` to `target`, as `mklink /J` does.
fn junction(link: &std::path::Path, target: &std::path::Path) {
    let made = std::process::Command::new(system_program("cmd.exe"))
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("cmd.exe runs");
    assert!(
        made.status.success(),
        "the junction is made: {}",
        String::from_utf8_lossy(&made.stdout)
    );
}

/// Turns an empty directory into a junction to `target` in place, as a principal that may write to
/// the directory can whatever is held on it: the conversion changes what the path reaches and not
/// the object a handle holds.
#[expect(
    unsafe_code,
    reason = "setting a reparse point is a device control with a buffer only the caller can lay out"
)]
fn convert_to_a_junction(directory: &std::path::Path, target: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let opened = std::fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(directory)
        .expect("the directory opens for its attributes");
    let substitute: Vec<u16> = std::ffi::OsString::from(format!(r"\??\{}", target.display()))
        .encode_wide()
        .collect();
    let printed: Vec<u16> = target.as_os_str().encode_wide().collect();
    let substitute_bytes = u16::try_from(substitute.len() * 2).expect("short");
    let printed_bytes = u16::try_from(printed.len() * 2).expect("short");
    let mut buffer: Vec<u8> = Vec::new();
    buffer.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    let data_length = 8 + usize::from(substitute_bytes) + 2 + usize::from(printed_bytes) + 2;
    buffer.extend(u16::try_from(data_length).expect("short").to_le_bytes());
    buffer.extend(0_u16.to_le_bytes());
    buffer.extend(0_u16.to_le_bytes());
    buffer.extend(substitute_bytes.to_le_bytes());
    buffer.extend((substitute_bytes + 2).to_le_bytes());
    buffer.extend(printed_bytes.to_le_bytes());
    for unit in &substitute {
        buffer.extend(unit.to_le_bytes());
    }
    buffer.extend(0_u16.to_le_bytes());
    for unit in &printed {
        buffer.extend(unit.to_le_bytes());
    }
    buffer.extend(0_u16.to_le_bytes());
    let mut returned = 0_u32;
    // SAFETY: the handle is open for the call, the buffer is a local laid out as the control
    // documents, and the count is another local.
    let set = unsafe {
        DeviceIoControl(
            opened.as_raw_handle().cast(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            u32::try_from(buffer.len()).expect("short"),
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        set,
        0,
        "the directory becomes a junction: {}",
        std::io::Error::last_os_error()
    );
}

/// KR-REQ-12.16: a path held from its drive's root to its directory cannot be renamed or deleted at
/// any component while it is held, and is let go of with the pin. Control: the same operations land
/// once the pin is dropped.
#[test]
fn kr_req_12_16_a_held_path_cannot_be_renamed_or_deleted_and_is_let_go_of_with_the_pin() {
    let tree = Tree::new();
    let leaf = tree.dir(r"a\b\work");
    let pin = kr_worker::windows::pin::pin(text(&leaf)).expect("the path is held");
    assert!(held(std::fs::rename(
        &leaf,
        tree.0.join("a").join("b").join("moved")
    )));
    assert!(held(std::fs::rename(
        tree.0.join("a").join("b"),
        tree.0.join("a").join("c")
    )));
    assert!(held(std::fs::rename(tree.0.join("a"), tree.0.join("z"))));
    assert!(held(std::fs::remove_dir(&leaf)));
    assert_eq!(
        pin.recheck(),
        Ok(()),
        "and it is still the directory it was"
    );
    drop(pin);
    std::fs::rename(&leaf, tree.0.join("a").join("b").join("moved"))
        .expect("a directory nothing holds renames");
}

/// KR-REQ-12.16: every spelling of one directory is held as the same object, and it is the object
/// the directory grant names: the case of a name, forward slashes, a trailing separator and dot
/// segments walk to one directory.
#[test]
fn kr_req_12_16_every_spelling_of_a_directory_is_held_as_the_object_a_grant_names() {
    let tree = Tree::new();
    let leaf = tree.dir(r"Case\Sensitive\Work");
    let granted = kr_transfer::authority::AuthorisedDirectory::open_root(
        kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([4; 16])),
        &leaf,
    )
    .expect("the directory is opened");
    let plain = text(&leaf).to_owned();
    for spelling in [
        plain.clone(),
        plain.to_lowercase(),
        plain.to_uppercase(),
        plain.replace('\\', "/"),
        format!("{plain}\\"),
        format!("{plain}\\.\\..\\Work"),
        format!("{plain}\\."),
    ] {
        let pin = kr_worker::windows::pin::pin(&spelling)
            .unwrap_or_else(|why| panic!("{spelling} is held: {why}"));
        assert_eq!(
            pin.identity(),
            granted.identity(),
            "{spelling} is the object the grant names"
        );
    }
}

/// KR-REQ-12.16: a path through a link, a file, a directory that is not there, and any path that is
/// not an absolute path on a drive are not held, each by name. Control: the real directory is.
#[test]
fn kr_req_12_16_a_link_a_file_or_a_missing_directory_is_not_held() {
    let tree = Tree::new();
    let real = tree.dir(r"real\work");
    assert!(kr_worker::windows::pin::pin(text(&real)).is_ok());
    junction(&tree.0.join("link"), &tree.0.join("real"));
    let through = tree.0.join("link").join("work");
    let why = kr_worker::windows::pin::pin(text(&through)).expect_err("a junction is not walked");
    assert!(why.contains("is a link"), "{why}");
    std::os::windows::fs::symlink_dir(&real, tree.0.join("symbolic")).expect("a symbolic link");
    let why = kr_worker::windows::pin::pin(text(&tree.0.join("symbolic")))
        .expect_err("a symbolic link is not walked");
    assert!(why.contains("is a link"), "{why}");
    std::fs::write(tree.0.join("file.txt"), b"x").expect("a file");
    let why = kr_worker::windows::pin::pin(text(&tree.0.join("file.txt")))
        .expect_err("a file is not a directory");
    assert!(why.contains("is not a directory"), "{why}");
    assert!(kr_worker::windows::pin::pin(text(&tree.0.join("missing"))).is_err());
    for refused in [r"\\localhost\C$\Windows", r"\\?\C:\Windows", r"..\x", "x"] {
        assert!(kr_worker::windows::pin::pin(refused).is_err(), "{refused}");
    }
}

/// What a drive says, for a case no machine here has.
struct Facts(DriveFactsOf);

type DriveFactsOf = kr_worker::windows::pin::DriveFacts;

impl kr_worker::windows::pin::Drives for Facts {
    fn facts(&self, _letter: char) -> Result<kr_worker::windows::pin::DriveFacts, String> {
        Ok(self.0.clone())
    }
}

/// KR-REQ-12.16: a drive whose letter names a path and not a volume (a `subst` drive), and a volume
/// that is not NTFS, are not held. Control: this machine's own drive is.
#[test]
fn kr_req_12_16_a_drive_that_is_not_a_local_ntfs_volume_is_not_held() {
    let tree = Tree::new();
    let leaf = tree.dir("work");
    let fat = Facts(DriveFactsOf {
        device: r"\Device\HarddiskVolume9".to_owned(),
        file_system: "FAT32".to_owned(),
    });
    let why = kr_worker::windows::pin::pin_with(&fat, text(&leaf)).expect_err("FAT");
    assert!(why.contains("FAT32"), "{why}");
    let remapped = Facts(DriveFactsOf {
        device: r"\??\C:\work".to_owned(),
        file_system: "NTFS".to_owned(),
    });
    let why = kr_worker::windows::pin::pin_with(&remapped, text(&leaf)).expect_err("subst");
    assert!(why.contains("not a local volume"), "{why}");
    // The system's own answer for a drive that names a path: a letter this machine does not use.
    let letter = ('H'..='Y')
        .find(|letter| !std::path::Path::new(&format!("{letter}:\\")).exists())
        .expect("a free drive letter");
    let drive = format!("{letter}:");
    let made = std::process::Command::new(system_program("subst.exe"))
        .arg(&drive)
        .arg(&leaf)
        .output()
        .expect("subst runs");
    assert!(made.status.success(), "a substituted drive is made");
    struct Removed(String);
    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = std::process::Command::new(system_program("subst.exe"))
                .args([self.0.as_str(), "/d"])
                .output();
        }
    }
    let _removed = Removed(drive.clone());
    let why = kr_worker::windows::pin::pin(&format!("{drive}\\")).expect_err("a substituted drive");
    assert!(why.contains("not a local volume"), "{why}");
    assert!(
        kr_worker::windows::pin::pin(text(&leaf)).is_ok(),
        "the same directory by its real path is held"
    );
}

/// KR-REQ-12.16: a directory converted to a junction in place, whatever is held on it, is seen by the
/// pin's next read of its attributes; the grant opened before keeps naming the held object and a
/// read through it afterwards is refused, never served from the junction's target.
#[test]
fn kr_req_12_16_a_directory_converted_to_a_link_is_seen_and_its_grant_reads_nothing() {
    let tree = Tree::new();
    let leaf = tree.dir("work");
    let target = tree.dir("target");
    std::fs::write(target.join("secret.txt"), b"secret").expect("a file in the target");
    let pin = kr_worker::windows::pin::pin(text(&leaf)).expect("the path is held");
    let granted = kr_transfer::authority::AuthorisedDirectory::open_root(
        kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([4; 16])),
        &leaf,
    )
    .expect("the directory is opened after it is held");
    assert_eq!(granted.identity(), pin.identity());
    assert_eq!(pin.recheck(), Ok(()));
    convert_to_a_junction(&leaf, &target);
    assert_eq!(
        std::fs::read(leaf.join("secret.txt")).expect("by its path it reaches the target"),
        b"secret"
    );
    let why = pin.recheck().expect_err("the directory is a link now");
    assert!(why.contains("is a link"), "{why}");
    let refused = granted.open_read(
        &kr_transfer::authority::RelativeName::parse("secret.txt").expect("a name"),
        kr_transfer::authority::ObjectPolicy::ReadableFile,
    );
    assert!(
        refused.is_err(),
        "a read through the grant is refused and never served from the target"
    );
}

/// Runs a case that hosts workers over a tree of its own, on a runtime of its own, and fails when
/// the tree is still in the temporary folder once the runtime has ended.
///
/// A worker's service is served by tasks of the runtime, and some of them (the host's maintenance,
/// which waits out a beat of a minute) are not ended by anything but the runtime ending; they hold
/// the worker's journal until then, and a folder with a file held open is not removed. So the tree
/// is made outside the runtime and is let go of after the runtime has ended, and the files are
/// free by then, as they are when a worker's process ends. The runtime is the multi-thread kind that
/// a case which hosts a worker runs on.
fn on_a_tree(
    case: for<'a> fn(
        &'a kr_ipc::testing::TempHost,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>,
) {
    let temp = kr_ipc::testing::TempHost::create();
    let root = temp.root().to_path_buf();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(case(&temp));
    drop(runtime);
    drop(temp);
    // The tree's own removal gives up after its patience and says so; what is left is removed again
    // here, for as long as a case is given to wait for anything, and the case fails when it stays.
    let begun = Instant::now();
    while root.exists() {
        let removed = std::fs::remove_dir_all(&root);
        assert!(
            begun.elapsed() < PATIENCE || removed.is_ok(),
            "{} is left in the temporary folder: {removed:?}",
            root.display()
        );
        if removed.is_err() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A worker this test hosts: a session whose root shell is PowerShell, served on the environment's
/// endpoint for its display number, and the descriptor a local caller finds it by.
struct Worker {
    service: std::sync::Arc<kr_worker::service::WorkerService>,
    session_id: kr_protocol::ids::SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    descriptor: kr_protocol::worker::WorkerDescriptor,
    journal: std::path::PathBuf,
}

fn build() -> kr_protocol::ids::BuildId {
    kr_protocol::ids::BuildId::new("kr-test/0").expect("a build identifier")
}

/// Starts a worker for a new session in `temp`'s environment, under `display`.
async fn worker(temp: &kr_ipc::testing::TempHost, display: u64) -> Worker {
    worker_running(temp, display, "Start-Sleep -Seconds 300").await
}

/// As [`worker`], for a session whose root shell runs `command`.
async fn worker_running(temp: &kr_ipc::testing::TempHost, display: u64, command: &str) -> Worker {
    worker_of(
        temp,
        display,
        command,
        kr_protocol::identity::WorkerProfile::HeadlessUser,
    )
    .await
}

/// As [`worker_running`], for a worker of the profile `profile`: a desktop-bound one is what admits
/// a request for a program outside the session's job.
async fn worker_of(
    temp: &kr_ipc::testing::TempHost,
    display: u64,
    command: &str,
    profile: kr_protocol::identity::WorkerProfile,
) -> Worker {
    use kr_protocol::ids::{ControllerGeneration, SessionEpoch, SessionId};

    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let display = kr_protocol::session::DisplayNumber::new(display);
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = std::sync::Arc::new(
        kr_ipc::verify::WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            kr_protocol::hello::PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    // An in-memory store rather than the platform's credential store: all this needs is a
    // controller key the worker checks a generation token against.
    let store = kr_crypto::store::MemoryStore::new();
    let controller = kr_ipc::verify::ControllerIdentity::initialise(&store, environment_id)
        .expect("a controller identity");
    let journal = environment.journal_database(session_id);
    let config = kr_worker::session::SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: display,
        shell: powershell_command(command),
        shell_mode: kr_protocol::session::ShellMode::NativeCompat,
        worker_profile: profile,
        desktop: kr_protocol::identity::DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal.clone()),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = kr_worker::session::Session::open(config).expect("opens the session");
    session.launch().expect("launches the root shell");
    let runtime = std::sync::Arc::new(
        kr_worker::runtime::SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts the runtime"),
    );
    let endpoint = environment.worker_endpoint(display).expect("an endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the endpoint");
    let service = std::sync::Arc::new(
        kr_worker::service::WorkerService::new(
            std::sync::Arc::clone(&runtime),
            std::sync::Arc::clone(&identity),
            endpoint.clone(),
            kr_worker::service::ServiceBinding {
                environment_id,
                boot_identity: boot.clone(),
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                build_id: build(),
                journal_path: Some(journal.clone()),
            },
        )
        .expect("a worker service"),
    );
    tokio::spawn(std::sync::Arc::clone(&service).serve(listener));
    let descriptor = kr_protocol::worker::WorkerDescriptor {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: display,
        boot_identity: boot,
        process_start_identity: process,
        protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
        endpoint: endpoint.as_text(),
        worker_public_key: *identity.public_key(),
        worker_profile: profile,
        published_at_ms: kr_protocol::scalars::TimestampMs::new(0),
    };
    Worker {
        service,
        session_id,
        environment_id,
        endpoint,
        descriptor,
        journal,
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // The root shell waits for minutes; the session's job ends it, and with it everything the
        // test left running in the console.
        let root = self.service.runtime().session().root_identity();
        if let Some(job) = root
            .and_then(|root| u32::try_from(root.pid.get()).ok())
            .and_then(kr_worker::windows::job::holding)
        {
            let _ = job.terminate(1);
        }
    }
}

/// Opens a worker's pipe as a client, waiting while every instance of it is taken.
fn open_pipe(endpoint: &kr_ipc::paths::Endpoint) -> std::fs::File {
    /// The operating system's answer when every instance of a pipe is connected.
    const ERROR_PIPE_BUSY: i32 = 231;

    let name = format!(r"\\.\pipe\{}", endpoint.as_text());
    let deadline = Instant::now() + PATIENCE;
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
        {
            Ok(pipe) => return pipe,
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("the owner opens {name}: {error}"),
        }
    }
}

/// KR-REQ-02.04: each worker keeps its receipts in a SQLite journal of its own, written ahead, and
/// is reached on an endpoint of its own; no two sessions share either.
/// KR-REQ-05.02: a worker's endpoint carries the operating system's access control. On this
/// platform it is a named pipe, which carries its own list: read back from a handle to the pipe the
/// worker serves, the list is protected, owned by this account and grants nobody the machine does
/// not already trust, and the worker behind it answers the challenge of the descriptor it is
/// published under.
#[test]
fn each_worker_keeps_a_journal_of_its_own_and_is_reached_on_a_pipe_of_its_own() {
    on_a_tree(|temp| Box::pin(each_worker_keeps_a_journal_of_its_own(temp)));
}

async fn each_worker_keeps_a_journal_of_its_own(temp: &kr_ipc::testing::TempHost) {
    use std::os::windows::io::AsHandle as _;

    let workers = [worker(temp, 1).await, worker(temp, 2).await];
    assert_ne!(
        workers[0].journal, workers[1].journal,
        "one journal per worker"
    );
    assert_ne!(
        workers[0].endpoint, workers[1].endpoint,
        "one endpoint per worker"
    );

    for hosted in &workers {
        let header = std::fs::read(&hosted.journal)
            .unwrap_or_else(|error| panic!("reads {}: {error}", hosted.journal.display()));
        assert!(
            header.starts_with(b"SQLite format 3\0"),
            "{} is a SQLite database",
            hosted.journal.display()
        );
        let journal = kr_worker::journal::Journal::open_read_only(&hosted.journal)
            .expect("a second connection to the journal");
        assert_eq!(
            journal
                .pragma_string("journal_mode")
                .expect("the mode")
                .to_lowercase(),
            "wal",
            "the journal is written ahead"
        );

        let pipe = open_pipe(&hosted.endpoint);
        kr_ipc::paths::check_access_list(pipe.as_handle(), "the worker's pipe", true)
            .expect("the pipe's list is protected and its owner's");
        drop(pipe);

        let mut client = kr_ipc::client::LocalClient::connect(
            &hosted.endpoint,
            kr_protocol::local::LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("the owner reaches the worker on its pipe");
        client
            .verify_worker(&hosted.descriptor)
            .await
            .expect("the worker answers the challenge of the descriptor it is published under");
    }
}

/// KR-REQ-02.07: a command line on this machine is authenticated by the operating system: the
/// worker's pipe admits its owner and nobody else, and the process on the other end is named by
/// the pipe rather than by anything it sends. What it does is recorded under the local owner, and
/// nothing it sends names anyone else. The worker still checks the scope of every request itself,
/// so a mutation aimed at another session is refused rather than served.
#[test]
fn a_local_caller_on_a_workers_pipe_is_served_as_its_owner_and_held_to_its_session() {
    on_a_tree(|temp| Box::pin(a_local_caller_is_served_as_its_owner(temp)));
}

async fn a_local_caller_is_served_as_its_owner(temp: &kr_ipc::testing::TempHost) {
    use kr_protocol::scalars::Nullable;

    let hosted = worker(temp, 1).await;
    let mut client = kr_ipc::client::LocalClient::connect(
        &hosted.endpoint,
        kr_protocol::local::LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("the owner reaches the worker on its pipe");
    let target = |session_id| kr_protocol::envelope::ActionTarget {
        environment_id: hosted.environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    let action_id = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    client
        .mutate(
            kr_protocol::method::Method::SessionAttach,
            action_id,
            target(hosted.session_id),
            &kr_protocol::attachment::SessionAttachParams {
                session_id: hosted.session_id,
                mode: kr_protocol::attachment::AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attach succeeds");
    let owner = kr_protocol::ids::ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
        .expect("a principal");
    assert!(
        hosted
            .service
            .runtime()
            .session()
            .journal()
            .expect("a journal")
            .read(owner, action_id)
            .expect("reads the journal")
            .is_some(),
        "the attach is recorded under the local owner the pipe admitted"
    );

    let elsewhere = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
    let outcome = client
        .mutate(
            kr_protocol::method::Method::SessionClose,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            target(elsewhere),
            &kr_protocol::session::SessionCloseParams {
                session_id: elsewhere,
            },
        )
        .await
        .expect("the call reaches the worker");
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(kr_protocol::error::ErrorCode::StaleSession),
        "an authenticated local caller is still held to the scope of this session"
    );
    assert_eq!(hosted.service.runtime().state().as_str(), "live");
}

/// KR-REQ-08.53, KR-REQ-08.52: key records written to a session whose terminal is a real
/// pseudo-console reach the application as the console's own key events.
///
/// The pseudo-console asks for key records with `CSI ?9001h`, and the worker records that. A
/// record is then written to the console in the documented sequence with every field. The
/// application reads one key with the console's own call and prints what it was given, then a
/// marker that ends the line. Shift and Return is the key this is shown with: its legacy spelling is
/// a bare carriage return, which the console reads back as Return with no modifier, so an
/// application that is told Return with Shift held was given the record and not the legacy bytes.
#[test]
fn key_records_written_to_a_real_pseudo_console_reach_the_application_as_key_events() {
    on_a_tree(|temp| Box::pin(key_records_reach_the_application(temp)));
}

async fn key_records_reach_the_application(temp: &kr_ipc::testing::TempHost) {
    use kr_ipc::client::LocalClient;
    use kr_protocol::attachment::{
        AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    };
    use kr_protocol::input::{ConsoleKey, InputAcquireParams, InputAcquireResult, InputContent};
    use kr_protocol::local::LocalClientKind;
    use kr_protocol::scalars::{CanonicalSet, Nullable};

    let hosted = worker_running(
        temp,
        1,
        "Write-Host 'kr-ready.'; \
         $key = [Console]::ReadKey($true); \
         Write-Host ('kr-key:{0}:{1}:{2}:kr-end' -f [int]$key.Key, [int]$key.KeyChar, $key.Modifiers); \
         Start-Sleep -Seconds 300",
    )
    .await;
    let runtime = hosted.service.runtime();
    common::retained_carrying(runtime, b"kr-ready.", 1, PATIENCE).await;
    // The request is the first thing the console writes, so it has been through the engine and
    // been recorded by the time the application says it is ready.
    let seen = common::retained(runtime);
    assert!(
        seen.windows(b"\x1b[?9001h".len())
            .any(|window| window == b"\x1b[?9001h"),
        "the pseudo-console asked for key records: {:?}",
        String::from_utf8_lossy(&seen)
    );
    drop(runtime.session());

    let mut client = LocalClient::connect(&hosted.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let target = kr_protocol::envelope::ActionTarget {
        environment_id: hosted.environment_id,
        session_id: Nullable::some(hosted.session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    let attached: SessionAttachResult = client
        .mutate(
            kr_protocol::method::Method::SessionAttach,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &SessionAttachParams {
                session_id: hosted.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("kalareach-companion".to_owned()),
                requested,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    let lease: InputAcquireResult = client
        .mutate(
            kr_protocol::method::Method::InputAcquire,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            target,
            &InputAcquireParams {
                session_id: hosted.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("acquires")
        .to_typed()
        .expect("decodes");

    // Shift and Return: virtual key 13, scan code 0x1c, the carriage return, Shift held.
    client
        .request(
            kr_protocol::method::Method::InputWrite,
            &kr_protocol::input::InputWriteParams {
                session_id: hosted.session_id,
                attachment_id,
                epoch: lease.lease.epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::ConsoleKeys {
                    keys: vec![ConsoleKey {
                        virtual_key: 0x0d,
                        scan_code: 0x1c,
                        unicode: 0x0d,
                        key_down: true,
                        control_keys: 0x0010,
                        repeat: 1,
                    }],
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the worker takes the key records");
    let seen = common::retained_carrying(runtime, b":kr-end", 1, PATIENCE).await;
    let shown = String::from_utf8_lossy(&seen);
    assert!(
        shown.contains("kr-key:13:13:Shift:kr-end"),
        "the application was given Return with Shift held: {shown:?}"
    );
}

/// KR-REQ-07.63: the owner's request on a desktop-bound worker's pipe starts a program outside the
/// session's job, the session's closure through the same pipe ends the session's own root shell
/// and not the program, and the closure's record lists the program.
///
/// The program is a classic desktop program that stays open (`charmap.exe`; the packaged Notepad,
/// Paint and Calculator can hand off to another process and exit). It is the one process this test
/// starts besides the root shell, and the test ends it by the identity the answer names, which the
/// kernel checks against the process's start, on any end of the case. Controls: the job does hold
/// the root shell and not the program, and the program is running before the closure.
#[test]
fn a_program_the_owner_starts_outside_the_job_is_listed_by_the_closure_and_outlives_it() {
    on_a_tree(|temp| Box::pin(a_program_started_outside_the_job_outlives_the_closure(temp)));
}

fn the_target(hosted: &Worker) -> kr_protocol::envelope::ActionTarget {
    kr_protocol::envelope::ActionTarget {
        environment_id: hosted.environment_id,
        session_id: kr_protocol::scalars::Nullable::some(hosted.session_id),
        session_epoch: kr_protocol::scalars::Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: kr_protocol::scalars::Nullable::null(),
        agent_binding_revision: kr_protocol::scalars::Nullable::null(),
    }
}

async fn a_program_started_outside_the_job_outlives_the_closure(temp: &kr_ipc::testing::TempHost) {
    let hosted = worker_of(
        temp,
        1,
        "Start-Sleep -Seconds 300",
        kr_protocol::identity::WorkerProfile::DesktopBound,
    )
    .await;
    let mut client = kr_ipc::client::LocalClient::connect(
        &hosted.endpoint,
        kr_protocol::local::LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("the owner reaches the worker on its pipe");
    let answer = client
        .mutate(
            kr_protocol::method::Method::SessionExternalStart,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            the_target(&hosted),
            &kr_protocol::session_external::SessionExternalStartParams {
                session_id: hosted.session_id,
                program: system_program("charmap.exe").to_string_lossy().into_owned(),
                arguments: Vec::new(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner's request starts the program");
    let started: kr_protocol::session_external::SessionExternalStartResult =
        answer.to_typed().expect("the answer names the program");
    let _ends = EndedOnDrop::named(started.process.clone());
    assert!(
        started.name.eq_ignore_ascii_case("charmap.exe"),
        "the answer names the executable: {}",
        started.name
    );

    let root = hosted
        .service
        .runtime()
        .session()
        .root_identity()
        .expect("the root shell runs");
    let root_pid = u32::try_from(root.pid.get()).expect("an identifier");
    let job = kr_worker::windows::job::holding(root_pid).expect("the session's job");
    let held = job.process_ids().expect("the job's process list");
    let program = u32::try_from(started.process.pid.get()).expect("an identifier");
    assert!(
        held.contains(&root_pid),
        "control: the job holds the root shell"
    );
    assert!(
        !held.contains(&program),
        "the job holds {held:?}, which must not include the program {program}"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&started.process),
        kr_ipc::identity::ProcessState::Running,
        "control: the program runs before the closure"
    );

    // The closure, through the production path: the request, then the release of the gate that
    // ends what the session owns.
    client
        .mutate(
            kr_protocol::method::Method::SessionClose,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            the_target(&hosted),
            &kr_protocol::session::SessionCloseParams {
                session_id: hosted.session_id,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner closes the session");
    let closure = tokio::time::timeout(PATIENCE, hosted.service.runtime().wait_closed())
        .await
        .expect("the closure finishes");
    assert_eq!(
        kr_ipc::identity::process_state(&root),
        kr_ipc::identity::ProcessState::Ended,
        "the session's own root shell ended with the closure"
    );

    let listed: Vec<_> = closure
        .surviving
        .iter()
        .filter(|resource| resource.kind == kr_worker::ownership::EXTERNAL)
        .collect();
    assert_eq!(
        listed.len(),
        1,
        "the closure lists the program: {closure:?}"
    );
    assert!(
        listed[0]
            .detail
            .to_ascii_lowercase()
            .contains("charmap.exe")
            && listed[0]
                .detail
                .contains(&format!("process {}", started.process.pid)),
        "it is named by its executable and its process: {}",
        listed[0].detail
    );
    assert!(
        !closure
            .terminated
            .iter()
            .any(|ended| ended.identity == started.process),
        "the closure did not end it"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&started.process),
        kr_ipc::identity::ProcessState::Running,
        "the program survived the session's closure"
    );
}

/// KR-REQ-07.63: a program the platform would not start as that program is refused as
/// `INVALID_ARGUMENT` before anything is written: a batch file, which `cmd.exe` would run, leaves no
/// line in the record that says a program was started.
#[test]
fn a_program_the_platform_would_not_start_is_invalid_and_leaves_no_line() {
    on_a_tree(|temp| Box::pin(a_batch_file_is_refused_before_a_line_is_written(temp)));
}

async fn a_batch_file_is_refused_before_a_line_is_written(temp: &kr_ipc::testing::TempHost) {
    let hosted = worker_of(
        temp,
        1,
        "Start-Sleep -Seconds 300",
        kr_protocol::identity::WorkerProfile::DesktopBound,
    )
    .await;
    let mut client = kr_ipc::client::LocalClient::connect(
        &hosted.endpoint,
        kr_protocol::local::LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("the owner reaches the worker on its pipe");
    let outcome = client
        .mutate(
            kr_protocol::method::Method::SessionExternalStart,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            the_target(&hosted),
            &kr_protocol::session_external::SessionExternalStartParams {
                session_id: hosted.session_id,
                program: system_program("cmd.exe")
                    .with_file_name("anything.bat")
                    .to_string_lossy()
                    .into_owned(),
                arguments: Vec::new(),
            },
        )
        .await
        .expect("the call reaches the worker");
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(kr_protocol::error::ErrorCode::InvalidArgument),
        "a batch file is refused as an invalid argument"
    );
    let record = hosted
        .service
        .runtime()
        .session()
        .journal()
        .expect("a journal")
        .read_owned(hosted.session_id)
        .expect("reads the record");
    assert!(
        record.is_none_or(|record| !record
            .limits
            .contains(&kr_worker::ownership::EXTERNAL_START_LIMIT.to_owned())),
        "no line says a program was started"
    );
}

/// KR-REQ-07.63: the owner on a worker's pipe who is outside the session is refused by name when
/// the worker is headless, and nothing starts. The refusal is `UNSUPPORTED_CAPABILITY`, not
/// `PERMISSION_DENIED`: the pipe's caller is the person at this machine, outside the session, and
/// what the worker refuses is its own desktop.
#[test]
fn a_headless_worker_refuses_the_owner_a_program_outside_its_job_by_name() {
    on_a_tree(|temp| Box::pin(a_headless_worker_refuses_a_program_outside_its_job(temp)));
}

async fn a_headless_worker_refuses_a_program_outside_its_job(temp: &kr_ipc::testing::TempHost) {
    use kr_protocol::scalars::Nullable;

    let hosted = worker(temp, 1).await;
    let mut client = kr_ipc::client::LocalClient::connect(
        &hosted.endpoint,
        kr_protocol::local::LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("the owner reaches the worker on its pipe");
    let outcome = client
        .mutate(
            kr_protocol::method::Method::SessionExternalStart,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            kr_protocol::envelope::ActionTarget {
                environment_id: hosted.environment_id,
                session_id: Nullable::some(hosted.session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &kr_protocol::session_external::SessionExternalStartParams {
                session_id: hosted.session_id,
                program: system_program("ping.exe").to_string_lossy().into_owned(),
                arguments: Vec::new(),
            },
        )
        .await
        .expect("the call reaches the worker");
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(kr_protocol::error::ErrorCode::UnsupportedCapability),
        "a headless worker refuses by name"
    );
    let record = hosted
        .service
        .runtime()
        .session()
        .journal()
        .expect("a journal")
        .read_owned(hosted.session_id)
        .expect("reads the record");
    assert!(
        record.is_none_or(|record| !record
            .limits
            .contains(&kr_worker::ownership::EXTERNAL_START_LIMIT.to_owned())),
        "nothing recorded that a program was started"
    );
}

/// What the helper below is told: the path of the file in which the case leaves the worker's
/// endpoint and identifiers. The helper is run only by the case that sets it.
const JOB_CHILD_READY: &str = "KR_JOB_CHILD_READY";

/// The side of the next case that runs inside the session: this test program, started by the
/// session's root shell, so a member of the session's job. It waits for the case to say where the
/// worker is, asks the worker for a program outside the job as the owner would, and writes the
/// refusal's code to a file beside that one.
#[test]
fn the_job_child_asks_the_worker_for_a_program_outside_the_job() {
    let Some(ready) = std::env::var_os(JOB_CHILD_READY).map(std::path::PathBuf::from) else {
        return;
    };
    let begun = Instant::now();
    let said = loop {
        if let Ok(said) = std::fs::read_to_string(&ready) {
            break said;
        }
        assert!(
            begun.elapsed() < PATIENCE,
            "the case never said where the worker is"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let fields: Vec<&str> = said.trim().split('|').collect();
    let [endpoint, environment_id, session_id] = fields[..] else {
        panic!("three fields were expected: {said:?}");
    };
    let endpoint = kr_ipc::paths::Endpoint::from_path(endpoint).expect("an endpoint");
    let environment_id: kr_protocol::ids::EnvironmentId = environment_id.parse().expect("an id");
    let session_id: kr_protocol::ids::SessionId = session_id.parse().expect("an id");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let code = runtime.block_on(async {
        let mut client = kr_ipc::client::LocalClient::connect(
            &endpoint,
            kr_protocol::local::LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("the session's own process reaches the worker on its pipe");
        let outcome = client
            .mutate(
                kr_protocol::method::Method::SessionExternalStart,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                kr_protocol::envelope::ActionTarget {
                    environment_id,
                    session_id: kr_protocol::scalars::Nullable::some(session_id),
                    session_epoch: kr_protocol::scalars::Nullable::some(
                        kr_protocol::ids::SessionEpoch::V1,
                    ),
                    application_instance_id: kr_protocol::scalars::Nullable::null(),
                    agent_binding_revision: kr_protocol::scalars::Nullable::null(),
                },
                &kr_protocol::session_external::SessionExternalStartParams {
                    session_id,
                    // A program that ends by itself, in case the request is wrongly let through.
                    program: system_program("ping.exe").to_string_lossy().into_owned(),
                    arguments: vec!["-n".to_owned(), "1".to_owned(), "127.0.0.1".to_owned()],
                },
            )
            .await
            .expect("the call reaches the worker");
        match outcome {
            Ok(_) => "STARTED".to_owned(),
            Err(error) => format!("{:?}", error.code),
        }
    });
    // The case reads this file when it exists, so it is written whole and then given its name.
    let answer = ready.with_extension("answer");
    let partial = ready.with_extension("partial");
    std::fs::write(&partial, code).expect("writes the answer");
    std::fs::rename(&partial, &answer).expect("names the answer");
}

/// KR-REQ-07.63, the refusal at the real boundary: the session's own root shell runs a process, a
/// member of the session's job, and when that process asks the worker for a program outside the
/// job the worker finds it inside the session and refuses it as `PERMISSION_DENIED`, before the
/// request is read; no line says a program was started. The request is the one the owner makes in
/// the case that starts a program for the owner outside the session.
#[test]
fn a_process_the_session_started_is_refused_a_program_outside_its_job() {
    on_a_tree(|temp| Box::pin(a_job_child_asks_for_a_program_outside_the_job(temp)));
}

async fn a_job_child_asks_for_a_program_outside_the_job(temp: &kr_ipc::testing::TempHost) {
    let ready = temp.root().join("job-child-ready.txt");
    let answer = ready.with_extension("answer");
    let me = std::env::current_exe().expect("this program");
    // The root shell starts this test program as the helper, which is the session's process. A
    // single quote in a path is doubled, which is how PowerShell reads one inside a string.
    let quoted = |path: &std::path::Path| path.to_string_lossy().replace('\'', "''");
    let command = format!(
        "$env:{JOB_CHILD_READY} = '{}'; & '{}' --exact \
         the_job_child_asks_the_worker_for_a_program_outside_the_job --nocapture \
         --test-threads=1; Start-Sleep -Seconds 300",
        quoted(&ready),
        quoted(&me),
    );
    let hosted = worker_of(
        temp,
        1,
        &command,
        kr_protocol::identity::WorkerProfile::DesktopBound,
    )
    .await;
    let saying = ready.with_extension("saying");
    std::fs::write(
        &saying,
        format!(
            "{}|{}|{}",
            hosted.endpoint.as_text(),
            hosted.environment_id,
            hosted.session_id
        ),
    )
    .expect("says where the worker is");
    std::fs::rename(&saying, &ready).expect("names what it said");

    let begun = Instant::now();
    let code = loop {
        if let Ok(code) = std::fs::read_to_string(&answer) {
            break code;
        }
        assert!(
            begun.elapsed() < PATIENCE,
            "the process the session started never wrote the worker's answer"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        code,
        format!("{:?}", kr_protocol::error::ErrorCode::PermissionDenied),
        "a process inside the session is refused a program outside its job"
    );
    let record = hosted
        .service
        .runtime()
        .session()
        .journal()
        .expect("a journal")
        .read_owned(hosted.session_id)
        .expect("reads the record");
    assert!(
        record.is_none_or(|record| !record
            .limits
            .contains(&kr_worker::ownership::EXTERNAL_START_LIMIT.to_owned())),
        "nothing recorded that a program was started"
    );
}

/// What the probe's panic carries, so that a case that fails for another reason is not taken for it.
const PROBE_FAILURE: &str = "an assertion that fails before the case's last line";

/// A case that fails before its last line leaves no process of its own running: the guard ends each
/// process the case made by its identity as the failed case unwinds. The process is shown running
/// before the failure, so that its absence afterwards is the guard's doing.
#[test]
fn a_process_a_case_made_is_ended_by_its_guard_when_an_assertion_fails_before_the_end() {
    let mut child = std::process::Command::new(system_program("ping.exe"))
        .args(["-n", "600", "127.0.0.1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("a process that waits starts");
    let process = child.id();
    let outcome = std::panic::catch_unwind(|| {
        let ends = EndedOnDrop::of(process).expect("the system describes the process");
        assert_eq!(
            kr_ipc::identity::process_state(ends.identity()),
            kr_ipc::identity::ProcessState::Running,
            "control: the process runs until the case fails"
        );
        std::panic::panic_any(PROBE_FAILURE);
    });
    // The case failed by the probe's own panic, and not by its control: a control that failed would
    // also have unwound the guard.
    assert_eq!(
        outcome
            .err()
            .and_then(|payload| payload.downcast_ref::<&str>().copied()),
        Some(PROBE_FAILURE),
        "the case failed before its end by the probe's own panic"
    );
    // The handle this test holds on the process says when it has gone.
    let deadline = Instant::now() + PATIENCE;
    let mut ended = child.try_wait().expect("the process is asked about");
    while ended.is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        ended = child.try_wait().expect("the process is asked about");
    }
    if ended.is_none() {
        // Only a guard that did not end the process leaves anything to end here: this probe leaves
        // no process behind either way.
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(
        ended.is_some(),
        "the guard ended the process the failed case made"
    );
}

/// The variable that asks the program a shell runs to say where it is.
const REPORT_DIRECTORY: &str = "KR_REPORT_DIRECTORY_IDENTITY";

/// The name of the case that a shell runs as a program, to read the identity of its own current
/// directory.
const REPORTING_CASE: &str = "a_process_reads_and_reports_the_identity_of_its_current_directory";

/// A process reads the volume serial and the file index of its own current directory from the
/// directory itself, and says them when a shell that a case started asks it to. Run on its own it
/// only reads them.
#[test]
fn a_process_reads_and_reports_the_identity_of_its_current_directory() {
    use std::os::windows::io::AsHandle as _;

    let here = kr_transfer::open_start_directory(std::path::Path::new("."))
        .expect("the current directory opens");
    let facts = kr_transfer::volume_facts(here.as_handle()).expect("the volume describes it");
    assert!(
        facts.serial != 0 && facts.file_index != 0,
        "the current directory has a serial and an index to report: {facts:?}"
    );
    if std::env::var_os(REPORT_DIRECTORY).is_some() {
        println!("kr-identity:{}:{}:done", facts.serial, facts.file_index);
    }
}

/// The shells that a start is tried with.
#[derive(Clone, Copy, Debug)]
enum Shell {
    Cmd,
    PowerShell,
}

/// The identities of the folder at `path` and of every folder above it, read from a handle on it as
/// the host and the worker read them.
fn chain_of(path: &std::path::Path) -> Vec<kr_transfer::ObjectIdentity> {
    let opened = kr_transfer::open_start_directory(path).expect("the folder opens");
    let copy = kr_transfer::dir_from_descriptor(&opened).expect("a second handle on it");
    kr_transfer::identity_chain_from(copy)
        .expect("the chain of the folder reads")
        .into_parts()
        .0
}

/// The command that starts `shell` in `cwd`, running this test program for the one case that
/// reports its own current directory.
fn command_that_reports_where_it_is(
    shell: Shell,
    cwd: &std::path::Path,
    expected_start: Option<Vec<kr_transfer::ObjectIdentity>>,
) -> kr_worker::pty::ShellCommand {
    let program = std::env::current_exe().expect("the path of this test program");
    let program = program.display().to_string();
    assert!(
        !program.contains([' ', '\'', '"']),
        "the path of this test program has a space or a quote in it, which this case does not quote for a shell: {program}"
    );
    let mut command = powershell_command("");
    command.cwd = cwd.display().to_string();
    command.expected_start = expected_start;
    command
        .environment
        .push((REPORT_DIRECTORY.to_owned(), "1".to_owned()));
    let report = format!("{program} --exact {REPORTING_CASE} --nocapture");
    match shell {
        Shell::Cmd => {
            command.program = system_program("cmd.exe").display().to_string();
            command.arguments = ["/d", "/s", "/c", report.as_str()]
                .map(str::to_owned)
                .to_vec();
        }
        Shell::PowerShell => {
            command.arguments = vec![
                "-NoLogo".to_owned(),
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                format!("& '{program}' --exact {REPORTING_CASE} --nocapture"),
            ];
        }
    }
    command
}

/// What came of starting a command in a console.
struct Started {
    /// How many times the start asked for the admission: none when it was refused before the
    /// first, which is before any process exists.
    admissions: usize,
    /// The refusal, when the start was refused.
    refusal: Option<String>,
    /// The volume serial and the file index that the shell's program reported for its own current
    /// directory, when it reported them.
    reported: Option<(u64, u64)>,
    /// What the console showed, when the shell ran.
    console: String,
}

/// Starts the command in a console, waits for the shell to end (the wait gives up after a minute
/// and ends the shell with the console) and says what came of it.
fn started_in_a_console(command: &kr_worker::pty::ShellCommand) -> Started {
    let mut pty = Pty::open(Dimensions::new(200, 24)).expect("the console opens");
    let mut reader = pty.reader().expect("a reader");
    let mut admissions = 0_usize;
    let launched = pty.launch(command, |_| {
        admissions += 1;
        Ok(())
    });
    let mut shell = match launched {
        Ok(shell) => shell,
        Err(refusal) => {
            return Started {
                admissions,
                refusal: Some(refusal.to_string()),
                reported: None,
                console: String::new(),
            };
        }
    };
    let (_, console) = drain_until_it_ends(&pty, &mut reader, &mut shell);
    let marker = "kr-identity:";
    let reported = console
        .find(marker)
        .map(|at| &console[at + marker.len()..])
        .and_then(|rest| rest.split(":done").next())
        .and_then(|numbers| {
            let (serial, index) = numbers.split_once(':')?;
            Some((serial.parse().ok()?, index.parse().ok()?))
        });
    Started {
        admissions,
        refusal: None,
        reported,
        console,
    }
}

/// A start that carries the chain the host read, started by `cmd.exe` and by PowerShell, runs in
/// the folder that was held: the identity its program reads from its own current directory is the
/// held folder's. A process that is merely created does not show it; this reads where the process
/// really is. The report tells one folder from another: the same shell started in a second folder
/// reports that one's.
#[test]
fn cmd_and_powershell_run_in_the_folder_that_was_held_when_the_start_was_checked() {
    let host = kr_ipc::testing::TempHost::create();
    let start = host.root().join("start");
    let other = host.root().join("other");
    std::fs::create_dir_all(&start).expect("the start folder");
    std::fs::create_dir_all(&other).expect("a second folder");
    let chain = chain_of(&start);
    let held = (chain[0].device, chain[0].file_id);
    let second = chain_of(&other)[0];
    for shell in [Shell::Cmd, Shell::PowerShell] {
        let command = command_that_reports_where_it_is(shell, &start, Some(chain.clone()));
        let started = started_in_a_console(&command);
        assert_eq!(
            started.reported,
            Some(held),
            "{shell:?} runs in the folder that was held, and not in another (refusal {:?}, console {:?})",
            started.refusal,
            started.console
        );
        let command = command_that_reports_where_it_is(shell, &other, None);
        let apart = started_in_a_console(&command);
        assert_eq!(
            apart.reported,
            Some((second.device, second.file_id)),
            "{shell:?} reports the second folder when it starts there (refusal {:?}, console {:?})",
            apart.refusal,
            apart.console
        );
        assert_ne!(
            apart.reported, started.reported,
            "{shell:?}: the report tells one folder from the other"
        );
    }
}

/// A folder made by its verbatim name, which the system reads literally, and a second folder whose
/// name is the first's without the last characters: the system, given the first's name without the
/// prefix, would enter the second.
struct Lookalikes {
    /// The name of the held folder, with the prefix.
    held: std::path::PathBuf,
    /// The identity of the second folder, which the system would enter.
    sibling: (u64, u64),
    /// Keeps the folders until the case ends. It is declared last, so the folders are removed
    /// after every field that could hold one of them.
    _host: kr_ipc::testing::TempHost,
}

impl Lookalikes {
    /// Makes `start` followed by `tail`, by its verbatim name, and `start` beside it.
    fn make(tail: &str) -> Self {
        let host = kr_ipc::testing::TempHost::create();
        let root = std::fs::canonicalize(host.root()).expect("the verbatim name of the root");
        let sibling = root.join("start");
        let held = root.join(format!("start{tail}"));
        std::fs::create_dir(&sibling).expect("the second folder");
        std::fs::create_dir(&held).expect("the held folder, by its verbatim name");
        let identity = chain_of(&sibling)[0];
        assert_ne!(
            chain_of(&held)[0],
            identity,
            "the two folders are two folders"
        );
        Self {
            sibling: (identity.device, identity.file_id),
            held,
            _host: host,
        }
    }
}

/// A folder whose name ends in a period, made by its verbatim name, is not started in under the
/// name of the folder beside it that lacks the period.
#[test]
fn a_start_folder_whose_name_ends_in_a_period_is_refused_before_any_process_exists() {
    let folders = Lookalikes::make(".");
    let chain = chain_of(&folders.held);
    for shell in [Shell::Cmd, Shell::PowerShell] {
        let command = command_that_reports_where_it_is(shell, &folders.held, Some(chain.clone()));
        let started = started_in_a_console(&command);
        assert!(
            started.refusal.as_deref().is_some_and(|words| {
                words.contains(
                "the place the session was to start in could not be read while the session started"
            )
            }),
            "{shell:?} in a folder named with a period at its end: the start is refused in the \
             words of a place that could not be read (refusal {:?}; the shell reported {:?}, and \
             the second folder reads {:?})",
            started.refusal,
            started.reported,
            folders.sibling
        );
        assert_eq!(
            started.admissions, 0,
            "{shell:?}: the refusal came before the first admission"
        );
        assert_eq!(
            started.reported, None,
            "{shell:?}: no shell ran, so none reported a folder"
        );
    }
}

/// A folder whose name ends in a space, made by its verbatim name, is not started in under the
/// name of the folder beside it that lacks the space.
#[test]
fn a_start_folder_whose_name_ends_in_a_space_is_refused_before_any_process_exists() {
    let folders = Lookalikes::make(" ");
    let chain = chain_of(&folders.held);
    for shell in [Shell::Cmd, Shell::PowerShell] {
        let command = command_that_reports_where_it_is(shell, &folders.held, Some(chain.clone()));
        let started = started_in_a_console(&command);
        assert!(
            started.refusal.as_deref().is_some_and(|words| {
                words.contains(
                "the place the session was to start in could not be read while the session started"
            )
            }),
            "{shell:?} in a folder named with a space at its end: the start is refused in the \
             words of a place that could not be read (refusal {:?}; the shell reported {:?}, and \
             the second folder reads {:?})",
            started.refusal,
            started.reported,
            folders.sibling
        );
        assert_eq!(
            started.admissions, 0,
            "{shell:?}: the refusal came before the first admission"
        );
        assert_eq!(
            started.reported, None,
            "{shell:?}: no shell ran, so none reported a folder"
        );
    }
}

/// A start in a folder whose drive form is longer than the path limit of the system never ends in
/// another folder: it is refused, or its shell runs in the held folder. What it does is printed.
#[test]
fn a_start_folder_whose_drive_form_is_longer_than_the_path_limit_never_starts_another_folder() {
    let host = kr_ipc::testing::TempHost::create();
    let root = std::fs::canonicalize(host.root()).expect("the verbatim name of the root");
    let mut held = root;
    for level in [
        "a".repeat(90),
        "b".repeat(90),
        "c".repeat(90),
        "start".to_owned(),
    ] {
        held.push(level);
    }
    std::fs::create_dir_all(&held).expect("the long folder, by its verbatim name");
    assert!(
        held.to_string_lossy().len() > 260 + 4,
        "the drive form is longer than the path limit: {held:?}"
    );
    let identity = chain_of(&held)[0];
    let held_identity = (identity.device, identity.file_id);
    let chain = chain_of(&held);
    for shell in [Shell::Cmd, Shell::PowerShell] {
        let command = command_that_reports_where_it_is(shell, &held, Some(chain.clone()));
        let started = started_in_a_console(&command);
        println!(
            "kr-finding: {shell:?} in a folder whose drive form is longer than the limit: refusal {:?}, reported {:?}",
            started.refusal, started.reported
        );
        assert!(
            started.refusal.is_some() || started.reported == Some(held_identity),
            "{shell:?}: the start is refused or runs in the held folder, and never in another \
             (reported {:?}, console {:?})",
            started.reported,
            started.console
        );
    }
}

/// The name of the case that a case runs as a program, to say what start the worker gives a
/// session whose create names no directory.
const DEFAULT_START_CASE: &str =
    "a_process_reports_the_start_it_gives_a_create_that_names_no_directory";

/// A process says the directory the worker would start a session in when the create names none,
/// and where that came from, when a case that started it asks; run on its own it only checks that
/// the answer names a directory that is there.
#[test]
fn a_process_reports_the_start_it_gives_a_create_that_names_no_directory() {
    let (directory, source) = kr_worker::pty::start_directory(None);
    assert!(
        std::path::Path::new(&directory).is_dir(),
        "the default start is a directory that is there: {directory:?}"
    );
    if std::env::var_os(REPORT_DIRECTORY).is_some() {
        println!("kr-default-start|{directory}|{}|done", source.as_str());
    }
}

/// The start the worker gives a create that names no directory is the root of the volume the
/// system directory is on, said as the worker's default, whichever directory the worker is in: a
/// process that is in a folder on another volume than the system's gives the same answer, and a
/// shell started in the directory it names runs in that root. The root is read from the system
/// directory's own drive and not from the default. When no other volume can be had for the
/// process's current directory the case says that it cannot show the difference.
#[test]
fn a_create_that_names_no_directory_starts_the_shell_in_the_root_of_the_system_volume() {
    let system =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("a system directory"));
    let mut root = std::path::PathBuf::new();
    for component in system.components().take(2) {
        root.push(component.as_os_str());
    }
    let volume_of = |path: &std::path::Path| {
        path.components()
            .next()
            .map(|c| c.as_os_str().to_ascii_uppercase())
    };
    let candidates = [
        std::env::current_dir().expect("a current directory"),
        std::env::temp_dir(),
    ];
    let elsewhere = candidates
        .iter()
        .find(|folder| volume_of(folder) != volume_of(&system));
    let in_folder = elsewhere.unwrap_or(&candidates[1]);
    let mut program =
        std::process::Command::new(std::env::current_exe().expect("this test program"))
            .args(["--exact", DEFAULT_START_CASE, "--nocapture"])
            .env(REPORT_DIRECTORY, "1")
            .current_dir(in_folder)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("the test program starts");
    let mut stdout = program.stdout.take().expect("its output is piped");
    let reading = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    // The wait has a bound of its own: a program that gives no answer is ended, and the case fails.
    let deadline = Instant::now() + PATIENCE;
    let mut ended = false;
    while Instant::now() < deadline {
        if program.try_wait().expect("the program is asked").is_some() {
            ended = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !ended {
        let _ = program.kill();
    }
    // Collected on every path: at once when it ended, and after the kill when it did not.
    let _ = program.wait();
    let seen = String::from_utf8_lossy(&reading.join().expect("the output is read")).into_owned();
    assert!(
        ended,
        "the test program ended within {PATIENCE:?}; it had written {seen:?}"
    );
    let reported = seen
        .split_once("kr-default-start|")
        .and_then(|(_, rest)| rest.split_once("|done"))
        .and_then(|(fields, _)| fields.split_once('|'))
        .unwrap_or_else(|| panic!("the program reported no start: {seen:?}"));
    let (directory, source) = reported;
    assert_eq!(
        source, "worker_default",
        "the worker says the default is its own"
    );
    let expected = chain_of(&root)[0];
    let named = chain_of(std::path::Path::new(directory))[0];
    assert_eq!(
        named, expected,
        "a worker in {in_folder:?} starts the shell in the root of the system volume {root:?}, and not in {directory:?}"
    );
    let command =
        command_that_reports_where_it_is(Shell::PowerShell, std::path::Path::new(directory), None);
    let started = started_in_a_console(&command);
    assert_eq!(
        started.reported,
        Some((expected.device, expected.file_id)),
        "the shell runs in the root of the system volume (refusal {:?}, console {:?})",
        started.refusal,
        started.console
    );
    println!(
        "kr-finding: the worker was in {in_folder:?}: {}",
        if elsewhere.is_some() {
            "on another volume than the system's, so the default does not follow the current drive"
        } else {
            "on the system volume, so this case cannot show that the default does not follow the current drive"
        }
    );
}

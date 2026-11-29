//! What a case that runs the vendor's real Codex program is isolated by.
//!
//! The program runs with a private home whose `config.toml` turns off what the release lets a
//! configuration turn off (the update check, telemetry, the plugin startup sync, model discovery),
//! with no sign-in, no model turn and no key in its environment. Every proxy variable names a port
//! this case opens itself and records each connection on; the two lower-case spellings of the same
//! variables are never set and no bypass list is present, so a request that honours the proxy
//! variables reaches the recorder and nothing else. That is not a guard on its own: a request that
//! ignores them goes where the system sends it, so the run also needs the host's firewall rule for
//! the account, which this checks in place, with the program it names, before the first vendor
//! process starts.
//!
//! The record is complete from before the first vendor process to the end of cleanup: each line is
//! printed as it is made and kept, so the log of the run holds it after the run folder is gone.
//! An absent line never shows that no attempt was made; it shows that none reached the recorder.
//! The program runs from the path the host names and is never copied: the rule blocks that path,
//! so a copy elsewhere would run outside the rule. It is hashed where it stands, and the account
//! must not be able to write it.
//!
//! Every case that runs the real program uses this module: the unelevated server case and, later,
//! the cases of the elevated setup.

#![allow(
    dead_code,
    reason = "each test binary compiles the whole module and uses the part that case needs"
)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kr_protocol::scalars::Digest256;
use sha2::{Digest as _, Sha256};

/// The program's own configuration for a run: every off key the release has for what would call
/// out, and the sandbox this run measures. Sections are read at
/// <https://github.com/openai/codex/tree/rust-v0.155.1> (`core/config.schema.json`).
pub const CONFIG: &str = r#"check_for_update_on_startup = false

[analytics]
enabled = false

[feedback]
enabled = false

[otel]
exporter = "none"
metrics_exporter = "none"
trace_exporter = "none"

[features]
plugins = false
remote_plugin = false
apps = false
tool_suggest = false
api_key_model_discovery = false

[windows]
sandbox = "unelevated"
"#;

/// The variables of the account's own environment that the program is given: what a program needs
/// to find the system's programs and the account's profile, and nothing that names a key, a proxy
/// or a Codex home.
const PASSED: [&str; 17] = [
    "PATH",
    "SystemRoot",
    "windir",
    "SystemDrive",
    "ComSpec",
    "PATHEXT",
    "USERPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "APPDATA",
    "LOCALAPPDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "ProgramData",
    "ALLUSERSPROFILE",
    "PUBLIC",
    "NUMBER_OF_PROCESSORS",
];

/// How long a gate waits for the host's answer; a gate that is not answered in this time fails
/// the case.
const GATE_BOUND: Duration = Duration::from_secs(90);

/// How often a gate looks for the host's answer.
const GATE_POLL: Duration = Duration::from_millis(250);

/// Waits up to `bound` for `path` to exist, looking every `poll`. Returns how long the wait took
/// when the file is there, and the time spent when it is not.
pub fn wait_for_file(path: &Path, bound: Duration, poll: Duration) -> Result<Duration, Duration> {
    let started = Instant::now();
    while !path.exists() && started.elapsed() < bound {
        std::thread::sleep(poll);
    }
    if path.exists() {
        Ok(started.elapsed())
    } else {
        Err(started.elapsed())
    }
}

/// The lines a run keeps, each also printed as it is made.
#[derive(Debug)]
pub struct Evidence {
    begun: Instant,
    lines: Mutex<Vec<String>>,
}

impl Evidence {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            begun: Instant::now(),
            lines: Mutex::new(Vec::new()),
        })
    }

    pub fn note(&self, text: impl AsRef<str>) {
        let line = format!(
            "evidence {:8.3}s {}",
            self.begun.elapsed().as_secs_f64(),
            text.as_ref()
        );
        eprintln!("{line}");
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line);
    }

    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// A listener the case opens, which records each connection made to it and closes it.
#[derive(Debug)]
pub struct Proxy {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Proxy {
    fn open(evidence: &Arc<Evidence>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a port for the recorder");
        listener
            .set_nonblocking(true)
            .expect("the recorder does not block");
        let address = listener.local_addr().expect("its address");
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let thread = {
            let (stop, seen, evidence) =
                (Arc::clone(&stop), Arc::clone(&seen), Arc::clone(evidence));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, peer)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                            let mut first = [0_u8; 256];
                            let got = stream.read(&mut first).unwrap_or(0);
                            let text = String::from_utf8_lossy(&first[..got]);
                            let line = format!(
                                "connection from {peer}: {}",
                                text.lines().next().unwrap_or("(nothing sent)")
                            );
                            evidence.note(format!("proxy {line}"));
                            seen.lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(line);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            })
        };
        evidence.note(format!("proxy recorder open on {address}"));
        Self {
            address,
            stop,
            seen,
            thread: Some(thread),
        }
    }

    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// What the recorder saw, in order.
    #[must_use]
    pub fn connections(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn close(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.close();
    }
}

/// How long the host's firewall tool is given for one question.
const FIREWALL_BOUND: Duration = Duration::from_secs(20);

/// How long PowerShell is given to read the active policy: it starts a runtime and a CIM session.
const POLICY_BOUND: Duration = Duration::from_secs(60);

/// How long a process that was told to end is given to do so.
const END_GRACE: Duration = Duration::from_secs(5);

/// How long a process's output is given to end once the process has ended. A process it started
/// can hold the pipe open for as long as it lives.
const OUTPUT_GRACE: Duration = Duration::from_secs(2);

/// What a bounded run needs of a child process.
pub trait Running {
    /// Tells the child to end.
    ///
    /// # Errors
    ///
    /// Returns why the child could not be told to end.
    fn kill(&mut self) -> std::io::Result<()>;

    /// Reads whether the child has ended.
    ///
    /// # Errors
    ///
    /// Returns why the child's state could not be read.
    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>>;
}

impl Running for Child {
    fn kill(&mut self) -> std::io::Result<()> {
        Self::kill(self)
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        Self::try_wait(self)
    }
}

/// Tells `child` to end and confirms it has, within `grace`. The answer says which: a kill that
/// was refused, or a child that is still running, is never reported as an end.
pub fn end_child(child: &mut impl Running, grace: Duration) -> String {
    if let Err(why) = child.kill() {
        return match child.try_wait() {
            Ok(Some(_)) => "had already ended".to_owned(),
            _ => format!("could not be ended: kill refused ({why})"),
        };
    }
    let told = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return "was ended".to_owned(),
            Ok(None) if told.elapsed() < grace => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => return format!("is still running {grace:?} after it was told to end"),
            Err(why) => return format!("could not be confirmed ended: {why}"),
        }
    }
}

/// Waits for `child` to end, reading its state every `poll`, for at most `bound`.
///
/// # Errors
///
/// Returns why not: the bound passed, or the child's state could not be read; the child is then
/// told to end and the answer says whether it did.
pub fn watch(
    child: &mut impl Running,
    bound: Duration,
    poll: Duration,
) -> Result<ExitStatus, String> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(why) => {
                let ended = end_child(child, END_GRACE);
                return Err(format!("its state could not be read ({why}); it {ended}"));
            }
        }
        if started.elapsed() >= bound {
            let ended = end_child(child, END_GRACE);
            return Err(format!("did not finish within {bound:?}; it {ended}"));
        }
        std::thread::sleep(poll);
    }
}

/// What a child printed, read on a thread of its own that is never waited for without a bound.
struct Collector {
    bytes: Arc<Mutex<Vec<u8>>>,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Collector {
    fn start(mut source: impl Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let thread = {
            let (bytes, done) = (Arc::clone(&bytes), Arc::clone(&done));
            std::thread::spawn(move || {
                let mut chunk = [0_u8; 4096];
                while let Ok(got) = source.read(&mut chunk) {
                    if got == 0 {
                        break;
                    }
                    bytes
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .extend_from_slice(&chunk[..got]);
                }
                done.store(true, Ordering::Release);
            })
        };
        Self {
            bytes,
            done,
            thread: Some(thread),
        }
    }

    /// What was read, and whether the output had ended; waits up to `grace` for it to end. A
    /// reader that has not ended is left to end by itself when the pipe closes.
    fn finish(mut self, grace: Duration) -> (Vec<u8>, bool) {
        let waited = Instant::now();
        while !self.done.load(Ordering::Acquire) && waited.elapsed() < grace {
            std::thread::sleep(Duration::from_millis(10));
        }
        let complete = self.done.load(Ordering::Acquire);
        if complete && let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let bytes = self
            .bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        (bytes, complete)
    }
}

/// Runs `command` with no input and standard error discarded, and returns its exit status and
/// everything it printed on standard output, when it ends within `bound` and its output ends
/// within a short grace after it.
///
/// # Errors
///
/// Returns why not: it could not start, it did not finish within `bound` (it is told to end and
/// the answer says whether it did), its state could not be read, or its output did not end.
pub fn run_child(mut command: Command, bound: Duration) -> Result<(ExitStatus, Vec<u8>), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|why| format!("not started: {why}"))?;
    let Some(output) = child.stdout.take() else {
        let ended = end_child(&mut child, END_GRACE);
        return Err(format!("it has no output pipe; it {ended}"));
    };
    let collector = Collector::start(output);
    let outcome = watch(&mut child, bound, Duration::from_millis(20));
    let (bytes, complete) = collector.finish(OUTPUT_GRACE);
    let status = outcome?;
    if complete {
        Ok((status, bytes))
    } else {
        Err(format!(
            "its output did not end within {OUTPUT_GRACE:?} after it ended (a process it started holds the pipe)"
        ))
    }
}

/// Runs `command` and returns what it printed on standard output, when it ends with success
/// within `bound`.
///
/// # Errors
///
/// Returns why not: see [`run_child`], or its exit status was not success.
pub fn run_bounded(command: Command, bound: Duration) -> Result<String, String> {
    let (status, bytes) = run_child(command, bound)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if status.success() {
        Ok(text)
    } else {
        Err(format!(
            "exit {:?}: {}",
            status.code(),
            text.lines().take(6).collect::<Vec<_>>().join(" | ")
        ))
    }
}

/// The state each profile of the host's firewall shows in `netsh advfirewall show allprofiles
/// state`, as `Domain ON, Private ON, Public ON`, when all three are on.
///
/// # Errors
///
/// Returns why the profiles cannot be shown to be on: a rule in a firewall that is off blocks
/// nothing.
pub fn judge_profiles(listing: &str) -> Result<String, String> {
    let mut states: Vec<(String, String)> = Vec::new();
    let mut current: Option<String> = None;
    for line in listing.lines().map(str::trim) {
        if let Some(name) = line.strip_suffix(" Profile Settings:") {
            current = Some(name.to_owned());
        } else if let (Some(name), Some(state)) = (&current, line.strip_prefix("State")) {
            states.push((name.clone(), state.trim().to_ascii_uppercase()));
            current = None;
        }
    }
    let shown = states
        .iter()
        .map(|(name, state)| format!("{name} {state}"))
        .collect::<Vec<_>>()
        .join(", ");
    let on = |name: &str| {
        states
            .iter()
            .filter(|(profile, _)| profile == name)
            .map(|(_, state)| state.as_str())
            .eq(["ON"])
    };
    if ["Domain", "Private", "Public"].into_iter().all(on) && states.len() == 3 {
        Ok(shown)
    } else {
        Err(format!(
            "the firewall is not shown on for Domain, Private and Public (saw: {})",
            if shown.is_empty() { "nothing" } else { &shown }
        ))
    }
}

/// Whether `listing`, the host's words for the rule named `rule`, show the one rule of that name
/// to be an enabled outbound block of `program`.
///
/// # Errors
///
/// Returns why not.
pub fn judge_rule(listing: &str, rule: &str, program: &Path) -> Result<(), String> {
    let fields = |name: &str| -> Vec<String> {
        listing
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
            .collect()
    };
    let is = |name: &str, want: &str| {
        fields(name)
            .first()
            .is_some_and(|got| got.eq_ignore_ascii_case(want))
    };
    let named = program.to_string_lossy();
    if fields("Rule Name").len() == 1
        && is("Enabled", "Yes")
        && is("Direction", "Out")
        && is("Action", "Block")
        && is("Program", &named)
    {
        Ok(())
    } else {
        Err(format!(
            "the rule `{rule}` is not the one enabled outbound block of `{named}`: {}",
            listing.lines().take(14).collect::<Vec<_>>().join(" | ")
        ))
    }
}

/// Whether `listing`, the active policy as `policy_in_place` asks for it, shows every profile on
/// and not dropping the rules made on this host, and shows the one rule named `rule` as an
/// enabled outbound block of `program`. A profile that is on does not apply a rule made here when
/// its policy turns the merge of local rules off, and a rule the active policy does not hold
/// blocks nothing.
///
/// # Errors
///
/// Returns why the rule cannot be shown to be in force.
pub fn judge_policy(listing: &str, rule: &str, program: &Path) -> Result<String, String> {
    let words = |line: &str| {
        line.split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut profiles: Vec<(String, bool)> = Vec::new();
    let mut rules: Vec<Vec<String>> = Vec::new();
    for line in listing.lines().map(words) {
        match line.as_slice() {
            [kind, name, on_key, on, local_key, local]
                if kind == "profile" && on_key == "enabled" && local_key == "local-rules" =>
            {
                let applies = on == "True" && (local == "True" || local == "NotConfigured");
                profiles.push((name.clone(), applies));
            }
            [kind, ..] if kind == "active-rule" => rules.push(line),
            _ => {}
        }
    }
    let every_profile = ["Domain", "Private", "Public"].into_iter().all(|name| {
        profiles
            .iter()
            .filter(|(profile, _)| profile == name)
            .map(|(_, applies)| *applies)
            .eq([true])
    }) && profiles.len() == 3;
    let named = program.to_string_lossy();
    let the_rule = matches!(
        rules.as_slice(),
        [one] if one.len() >= 10
            && one[1] == rule
            && one[2] == "enabled" && one[3] == "True"
            && one[4] == "action" && one[5] == "Block"
            && one[6] == "direction" && one[7] == "Outbound"
            && one[8] == "program" && one[9..].join(" ").eq_ignore_ascii_case(&named)
    );
    if every_profile && the_rule {
        Ok(format!(
            "the active policy applies local rules on Domain, Private and Public and holds `{rule}`"
        ))
    } else {
        Err(format!(
            "the active policy is not shown to apply the rule `{rule}` to `{named}`: {}",
            listing.lines().take(8).collect::<Vec<_>>().join(" | ")
        ))
    }
}

/// The PowerShell text that lists the active policy for `judge_policy`: each profile's state and
/// the rule named `rule` with the program of its application filter.
///
/// # Panics
///
/// Panics when `rule` holds a character other than a letter, a digit, a dot, a dash or an
/// underscore: the name goes into the text as it is.
pub fn policy_script(rule: &str) -> String {
    assert!(
        rule.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte)),
        "the rule's name is letters, digits, dot, dash and underscore"
    );
    format!(
        "$ErrorActionPreference = 'Stop'; \
         foreach ($p in @(Get-NetFirewallProfile -PolicyStore ActiveStore)) {{ 'profile ' + $p.Name + ' enabled ' + $p.Enabled + ' local-rules ' + $p.AllowLocalFirewallRules }}; \
         foreach ($r in @(Get-NetFirewallRule -PolicyStore ActiveStore -Name '{rule}' -ErrorAction SilentlyContinue)) {{ \
           $f = $r | Get-NetFirewallApplicationFilter; \
           'active-rule ' + $r.Name + ' enabled ' + $r.Enabled + ' action ' + $r.Action + ' direction ' + $r.Direction + ' program ' + $f.Program }}"
    )
}

/// What the host's active policy says: for each profile whether it is on and applies the rules
/// made on this host, and the rule named `rule` as the active policy holds it.
///
/// # Errors
///
/// Returns why the rule cannot be shown to be in force: a run that cannot check it does not start
/// the program.
pub fn policy_in_place(rule: &str, program: &Path) -> Result<String, String> {
    let script = policy_script(rule);
    let mut command = Command::new("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    let text = run_bounded(command, POLICY_BOUND)
        .map_err(|why| format!("the active policy could not be read: {why}"))?;
    judge_policy(&text, rule, program)
        .map(|said| format!("{said} | {}", text.lines().collect::<Vec<_>>().join(" | ")))
}

/// Whether `folder`, where the host writes its answers, is one this account cannot write in: a
/// file made there is refused. The folder is made and protected by the host for this run.
///
/// # Errors
///
/// Returns why the folder is not shown to be protected.
pub fn gates_protected(folder: &Path) -> Result<String, String> {
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!(
            "{} is not the full path of an existing folder",
            folder.display()
        ));
    }
    let probe = folder.join(format!("probe-{}.tmp", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let removed = std::fs::remove_file(&probe);
            Err(format!(
                "this account can write in {} (the probe file was removed: {})",
                folder.display(),
                removed.is_ok()
            ))
        }
        Err(why) => Ok(format!(
            "this account cannot write in {} ({why})",
            folder.display()
        )),
    }
}

/// What the host's firewall says about `rule`: all three profiles are on, and the rule is the one
/// rule of that name, enabled, blocking outbound traffic, and naming `program` as the program it
/// applies to. The text returned is the profiles' states and the rule's listing.
///
/// # Errors
///
/// Returns why the guard cannot be shown to be in place: a run that cannot check it does not
/// start the program.
pub fn firewall_in_place(rule: &str, program: &Path) -> Result<String, String> {
    let mut profiles = Command::new("netsh");
    profiles.args(["advfirewall", "show", "allprofiles", "state"]);
    let states = judge_profiles(
        &run_bounded(profiles, FIREWALL_BOUND)
            .map_err(|why| format!("the firewall's profiles could not be read: {why}"))?,
    )?;
    let mut listing = Command::new("netsh");
    listing
        .args(["advfirewall", "firewall", "show", "rule"])
        .arg(format!("name={rule}"))
        .arg("verbose");
    let text = run_bounded(listing, FIREWALL_BOUND)
        .map_err(|why| format!("the rule `{rule}` could not be read: {why}"))?;
    judge_rule(&text, rule, program)?;
    Ok(format!(
        "the firewall is on for all three profiles ({states}) | {text}"
    ))
}

/// The lower-case hex of a digest.
fn hex_of(digest: &Digest256) -> String {
    digest
        .as_bytes()
        .iter()
        .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"))
}

/// A run folder holding the program's home, the working folder it is told to write in, a second
/// writable folder and its temporary folder, with the recorder open. The program itself stays
/// where the host put it.
#[derive(Debug)]
pub struct Isolation {
    pub evidence: Arc<Evidence>,
    pub proxy: Proxy,
    folder: tempfile::TempDir,
    pub home: PathBuf,
    pub work: PathBuf,
    pub extra: PathBuf,
    pub temp: PathBuf,
    pub executable: PathBuf,
    pub digest: Digest256,
}

impl Isolation {
    /// Prepares a run: checks the firewall guard named by `firewall_rule` is the one outbound
    /// block of `program`, checks `program` is the release asset whose SHA-256 is `pinned` and
    /// that this account cannot write it, makes the run folder, writes the home's configuration
    /// and opens the recorder. No vendor process has started when this returns.
    ///
    /// # Panics
    ///
    /// Panics, before anything of the vendor's runs, when the guard cannot be shown in place, the
    /// file is not the one named, or this account can write it.
    #[must_use]
    pub fn prepare(program: &Path, pinned: &str, firewall_rule: &str) -> Self {
        let evidence = Evidence::new();
        evidence.note(format!(
            "run begins before the first vendor process; account {}",
            std::env::var("USERNAME").unwrap_or_default()
        ));
        assert!(program.is_absolute(), "the program is named by a full path");
        match firewall_in_place(firewall_rule, program) {
            Ok(text) => evidence.note(format!(
                "firewall rule `{firewall_rule}` is an enabled outbound block of {}: {}",
                program.display(),
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('-'))
                    .collect::<Vec<_>>()
                    .join(" | ")
            )),
            Err(why) => panic!("STOP: the firewall guard is not in place for this run: {why}"),
        }
        match policy_in_place(firewall_rule, program) {
            Ok(text) => evidence.note(format!("active policy: {text}")),
            Err(why) => panic!("STOP: the active policy is not shown to enforce the guard: {why}"),
        }
        if let Some(folder) = std::env::var_os("KR_CODEX_GATES") {
            match gates_protected(Path::new(&folder)) {
                Ok(text) => evidence.note(format!("gate folder: {text}")),
                Err(why) => panic!("STOP: the gate folder is not protected: {why}"),
            }
        }
        let bytes = std::fs::read(program).expect("the program is read");
        let digest = Digest256::from_bytes(Sha256::digest(&bytes).into());
        drop(bytes);
        assert_eq!(
            hex_of(&digest),
            pinned,
            "{} is not the release asset",
            program.display()
        );
        let refused = match std::fs::OpenOptions::new().append(true).open(program) {
            Ok(_) => panic!("STOP: this account can write {}", program.display()),
            Err(why) => why,
        };
        evidence.note(format!(
            "program {} has sha256 {pinned} and is not writable by this account ({refused})",
            program.display()
        ));
        let folder = tempfile::Builder::new()
            .prefix("kr-codex-")
            .tempdir()
            .expect("a run folder");
        let root = folder.path();
        let (home, work, extra, temp) = (
            root.join("home"),
            root.join("work"),
            root.join("extra"),
            root.join("temp"),
        );
        for directory in [&home, &work, &extra, &temp] {
            std::fs::create_dir(directory).expect("a folder of the run");
        }
        std::fs::write(home.join("config.toml"), CONFIG).expect("the configuration");
        evidence.note(format!(
            "run folder {}; home config.toml written",
            root.display()
        ));
        let proxy = Proxy::open(&evidence);
        let isolation = Self {
            evidence,
            proxy,
            folder,
            home,
            work,
            extra,
            temp,
            executable: program.to_path_buf(),
            digest,
        };
        isolation.note_profile_files("before the run");
        isolation
    }

    /// The run folder.
    #[must_use]
    pub fn folder(&self) -> &Path {
        self.folder.path()
    }

    /// The environment the program is given: the passed variables, the home, the temporary
    /// folder, and the three proxy variables, each once. `NO_PROXY` and `no_proxy` are never
    /// present; the names are case-insensitive on this system, so there is one spelling of each.
    #[must_use]
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut variables: BTreeMap<String, OsString> = BTreeMap::new();
        for name in PASSED {
            if let Some(value) = std::env::var_os(name) {
                variables.insert(name.to_owned(), value);
            }
        }
        let proxy = OsString::from(self.proxy.url());
        for (name, value) in [
            ("CODEX_HOME", self.home.clone().into_os_string()),
            ("TEMP", self.temp.clone().into_os_string()),
            ("TMP", self.temp.clone().into_os_string()),
            ("HTTP_PROXY", proxy.clone()),
            ("HTTPS_PROXY", proxy.clone()),
            ("ALL_PROXY", proxy),
        ] {
            variables.insert(name.to_owned(), value);
        }
        assert!(
            !variables
                .keys()
                .any(|name| name.eq_ignore_ascii_case("NO_PROXY")),
            "no bypass list"
        );
        variables
            .into_iter()
            .map(|(name, value)| (OsString::from(name), value))
            .collect()
    }

    /// Runs the program with `arguments` in the working folder, in the environment above and
    /// nothing else, and returns what it printed on standard output. It is ended when `bound`
    /// passes.
    ///
    /// # Errors
    ///
    /// Returns why the program could not be run, or that it did not finish within `bound`.
    pub fn run(
        &self,
        arguments: &[&str],
        bound: Duration,
    ) -> Result<(Option<i32>, Vec<u8>), String> {
        self.evidence.note(format!(
            "vendor process starts: codex.exe {}",
            arguments.join(" ")
        ));
        let mut command = Command::new(&self.executable);
        command
            .args(arguments)
            .current_dir(&self.work)
            .env_clear()
            .envs(self.environment());
        let (status, bytes) = run_child(command, bound)?;
        self.evidence.note(format!(
            "vendor process ended: exit {:?}, {} bytes on standard output",
            status.code(),
            bytes.len()
        ));
        Ok((status.code(), bytes))
    }

    /// Notes what the account's profile holds in `.sbx-denybin`, the one place the release writes
    /// outside the run folder, which the host's removal of the account's profile takes.
    pub fn note_profile_files(&self, when: &str) {
        let folder = std::env::var_os("USERPROFILE")
            .map(|profile| PathBuf::from(profile).join(".sbx-denybin"));
        let names: Vec<String> = folder
            .as_deref()
            .and_then(|folder| std::fs::read_dir(folder).ok())
            .map(|entries| {
                let mut names: Vec<String> = entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                names
            })
            .unwrap_or_default();
        self.evidence.note(format!(
            "{when}: {} holds [{}]",
            folder
                .map(|folder| folder.display().to_string())
                .unwrap_or_default(),
            names.join(", ")
        ));
    }

    /// A point at which the host may read something of the run's folder. With `KR_CODEX_GATES`
    /// set to the folder the host made and protected for its answers, the run says the gate's
    /// name and its own folder and waits up to a bound for the host to write `gate-<name>.go` in
    /// that folder, where this account cannot write; without it, the gate is only noted.
    ///
    /// # Panics
    ///
    /// Panics when the host's answer is there before the gate was reached, and when it is not
    /// there within the bound: a run whose host lists were taken at an unknown time fails.
    pub fn gate(&self, name: &str) {
        let Some(folder) = std::env::var_os("KR_CODEX_GATES") else {
            self.evidence.note(format!("gate {name}: not requested"));
            return;
        };
        let go = PathBuf::from(folder).join(format!("gate-{name}.go"));
        assert!(
            !go.exists(),
            "STOP: the host's answer {} is there before gate {name}",
            go.display()
        );
        self.evidence.note(format!(
            "gate {name} run folder {}",
            self.folder().display()
        ));
        self.evidence
            .note(format!("gate {name} waits for {}", go.display()));
        match wait_for_file(&go, GATE_BOUND, GATE_POLL) {
            Ok(took) => self
                .evidence
                .note(format!("gate {name} answered after {took:?}")),
            Err(took) => {
                self.evidence
                    .note(format!("gate {name} was not answered after {took:?}"));
                panic!(
                    "STOP: the host did not answer gate {name} within {GATE_BOUND:?}, so its list \
                     of the run folder is not tied to this point of the run"
                );
            }
        }
    }

    /// Ends the run: the recorder is closed and what it saw is noted, the last gate is passed,
    /// and the folder is removed and shown gone. Returns every connection the recorder saw.
    pub fn finish(mut self) -> Vec<String> {
        self.proxy.close();
        let connections = self.proxy.connections();
        self.evidence.note(format!(
            "recorder closed: {} connections recorded",
            connections.len()
        ));
        self.gate("before-removal");
        self.note_profile_files("after the run");
        let root = self.folder.path().to_path_buf();
        let removed = std::mem::replace(
            &mut self.folder,
            tempfile::tempdir().expect("a placeholder"),
        )
        .close();
        self.evidence.note(format!(
            "run folder removal: {:?}; present afterwards: {}",
            removed.map_err(|why| why.to_string()),
            root.exists()
        ));
        connections
    }
}

//! A trap that runs `emulate` while another `emulate` is still setting its options.
//!
//! Zsh runs the trap of a signal from the signal handler, on the stack of whatever the shell was
//! doing. `emulate` fills an array of its own, a local of the builtin, through two statics that the
//! scan of the option table reads, so a trap that comes in the middle of that scan and runs its own
//! `emulate` has to leave the statics as it found them. The case runs
//! `fixtures/shells/emulate-in-trap.zsh` in the built shell, with another process signalling the
//! shell while it runs, and reads back every option the interrupted `emulate` left.
//!
//! The script ends when the trap has run a fixed number of times, and a shell that ends sooner or
//! never ends is the failure the case reports, so the case does not wait for it without a bound.

use std::process::{ExitStatus, Stdio};

use super::*;

/// The traps a run has to have had for the options it read back to say anything.
const INTERRUPTS_NEEDED: u64 = 100;

/// What the script printed on one of its pipes, read as it came.
struct Pipe {
    text: Arc<Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<()>,
}

impl Pipe {
    fn of(mut pipe: impl Read + Send + 'static) -> Self {
        let text = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&text);
        let reader = std::thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            while let Ok(read @ 1..) = pipe.read(&mut chunk) {
                kept.lock()
                    .expect("the pipe's text")
                    .extend_from_slice(&chunk[..read]);
            }
        });
        Self { text, reader }
    }

    /// What the pipe carried by `deadline`, which is all of it once the pipe has closed.
    fn text_by(self, deadline: Instant) -> String {
        while !self.reader.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let bytes = self.text.lock().expect("the pipe's text").clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// How the script ended and what it printed, with the shell's output first and its errors after.
///
/// # Panics
///
/// Panics when the shell does not start, and when it has not ended within [`REPLY`]: the shell is
/// then ended, and the failure says that it did not end and what it had printed.
fn run_script(package: &Package, script: &Path) -> (ExitStatus, String) {
    let mut child = package
        .command()
        .arg("-f")
        .arg(script)
        .env_remove("KR_SHELL_BRIDGE")
        .env_remove("KR_SHELL_BRIDGE_SECRET")
        .env_remove("KR_SESSION")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the package's shell starts");
    let out = Pipe::of(child.stdout.take().expect("the shell's output pipe"));
    let err = Pipe::of(child.stderr.take().expect("the shell's error pipe"));
    let deadline = Instant::now() + REPLY;
    let status = loop {
        if let Some(status) = child.try_wait().expect("the shell's state") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().expect("the shell that did not end is ended");
            child.wait().expect("the ended shell is reaped");
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let printed_by = Instant::now() + Duration::from_secs(5);
    let said = format!("{}{}", out.text_by(printed_by), err.text_by(printed_by));
    let Some(status) = status else {
        panic!("the shell did not end within {REPLY:?}, and printed:\n{said}");
    };
    (status, said)
}

/// One number of the script's count line.
fn count_of(line: &str, name: &str) -> Option<u64> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
}

/// An `emulate` that a trap interrupts leaves the same options as one that nothing interrupts.
///
/// A signal reaches the scan of the option table only now and then, so a package with the fault
/// fails this case in most runs and passes in some: a regression shows in some runs only, and one
/// passing run does not show that the fault is gone.
///
/// # Panics
///
/// Panics when this tree's Zsh package is not here, when the shell does not end in time, when the
/// script does not end with its count line, when an interrupted `emulate` left other options, or
/// when the trap ran too few times.
pub fn an_emulate_that_a_trap_interrupts_leaves_every_option_it_sets() {
    let package = Package::built(ShellKind::Zsh);
    let script = repository_root().join("fixtures/shells/emulate-in-trap.zsh");
    let (status, said) = run_script(&package, &script);
    println!("{said}");
    let line = said
        .lines()
        .find(|line| line.starts_with("emulate-in-trap: rounds="))
        .unwrap_or_else(|| panic!("the script ended with {status} and no count line:\n{said}"));
    let misses = count_of(line, "misses").expect("the count line has the rounds that differed");
    let interrupts = count_of(line, "interrupts").expect("the count line has the traps that ran");
    assert_eq!(
        misses, 0,
        "an emulate that a trap interrupted left other options than one that nothing did:\n{said}"
    );
    assert!(status.success(), "the script ended with {status}:\n{said}");
    assert!(
        interrupts >= INTERRUPTS_NEEDED,
        "the trap ran {interrupts} times, and the case needs {INTERRUPTS_NEEDED}:\n{said}"
    );
}

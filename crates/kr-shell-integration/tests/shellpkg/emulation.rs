//! A trap that runs `emulate` while another `emulate` is still setting its options.
//!
//! Zsh runs the trap of a signal from the signal handler, on the stack of whatever the shell was
//! doing. `emulate` fills an array of its own, a local of the builtin, through two statics that the
//! scan of the option table reads, so a trap that comes in the middle of that scan and runs its own
//! `emulate` has to leave the statics as it found them. The case runs
//! `fixtures/shells/emulate-in-trap.zsh` in the built shell, with another process signalling the
//! shell while it runs, and reads back every option the interrupted `emulate` left.

use super::*;

/// The traps a run has to have had for the options it read back to say anything.
const INTERRUPTS_NEEDED: u64 = 100;

/// One number of the script's count line.
fn count_of(line: &str, name: &str) -> Option<u64> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
}

/// An `emulate` that a trap interrupts leaves the same options as one that nothing interrupts.
///
/// # Panics
///
/// Panics when this tree's Zsh package is not here, when the script does not end with its count
/// line, when an interrupted `emulate` left other options, or when the trap ran too few times.
pub fn an_emulate_that_a_trap_interrupts_leaves_every_option_it_sets() {
    let package = Package::built(ShellKind::Zsh);
    let script = repository_root().join("fixtures/shells/emulate-in-trap.zsh");
    let output = package
        .command()
        .arg("-f")
        .arg(&script)
        .env_remove("KR_SHELL_BRIDGE")
        .env_remove("KR_SHELL_BRIDGE_SECRET")
        .env_remove("KR_SESSION")
        .output()
        .expect("the package's shell runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{said}");
    let line = said
        .lines()
        .find(|line| line.starts_with("emulate-in-trap: rounds="))
        .unwrap_or_else(|| {
            panic!(
                "the script ended with {} and no count line:\n{said}",
                output.status
            )
        });
    let misses = count_of(line, "misses").expect("the count line has the rounds that differed");
    let interrupts = count_of(line, "interrupts").expect("the count line has the traps that ran");
    assert_eq!(
        misses, 0,
        "an emulate that a trap interrupted left other options than one that nothing did:\n{said}"
    );
    assert!(
        output.status.success(),
        "the script ended with {}:\n{said}",
        output.status
    );
    assert!(
        interrupts >= INTERRUPTS_NEEDED,
        "the trap ran {interrupts} times, and the case needs {INTERRUPTS_NEEDED}:\n{said}"
    );
}

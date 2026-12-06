//! A trap that runs inside the commands of another trap while the line editor is active.
//!
//! While the editor reads, Zsh makes the editor's parameters again before every trap, `$registers`
//! among them, and takes them away after it. The commands of a trap that is set as a string run at
//! the level of that setup, so a trap that runs inside them meets the `$registers` hash of the trap
//! around it, and the second setup has to leave that hash as it is. The case sets such a pair of
//! traps at the package's own prompt and gives the shell one Ctrl-C, once the editor reads again.

use super::*;

/// What the interrupt trap prints before it signals the shell: `1` where `$registers` exists, which
/// is only while the editor is active.
const EDITOR_ACTIVE: &str = "kr-editor-1";

/// What the nested trap prints, which is on the screen only because the trap ran.
const NESTED_RAN: &str = "kr-nested-ran";

/// What the interrupt trap prints when its commands have run to their end.
const OUTER_ENDED: &str = "kr-outer-ended";

/// How often the wait for the interrupt trap looks at whether the shell has ended.
const LOOK: Duration = Duration::from_millis(25);

/// Waits until the terminal shows `marker` after `start`, or the shell ends, and says whether the
/// marker came.
fn shows_before_the_shell_ends(session: &mut Session, start: usize, marker: &str) -> bool {
    let deadline = session.window(REPLY);
    session.expecting_the_bridge_to_go(|session| {
        loop {
            if session.wait_for_output_after_by(start, marker, Deadline::after(LOOK)) {
                return true;
            }
            if !session.alive() || deadline.passed() {
                return false;
            }
        }
    })
}

/// How the shell stands when the interrupt trap did not run to its end: how it ended, or that it
/// runs on.
fn how_the_shell_stands(session: &mut Session) -> String {
    session.how_the_shell_ended_soon().unwrap_or_else(|| {
        "the shell ran on, and the trap that signals it again did not run to its end".to_owned()
    })
}

/// A Ctrl-C whose trap signals the shell again, with a trap for that signal, leaves the shell
/// running and answering at its prompt.
///
/// The interrupt trap is a string, so its commands run at the level of the editor's setup for it,
/// and `kill` runs with signals unqueued, so the second trap runs inside the first. The Ctrl-C goes
/// in only after the editor has entered again for the prompt that follows the traps' line, and the
/// interrupt trap says whether `$registers` exists when it runs, so a Ctrl-C that met a shell
/// outside the editor fails the case's set-up and never passes it.
///
/// # Panics
///
/// Panics when this tree's Zsh package is not here, when the shell does not take the traps or the
/// editor does not enter again for the next prompt, when the Ctrl-C did not meet the editor, when
/// the interrupt trap does not run to its end because the shell ended or the second trap did not
/// run inside it, or when the shell does not answer afterwards.
pub fn a_trap_inside_a_trap_at_the_prompt_leaves_the_shell_answering() {
    let package = Package::built(ShellKind::Zsh);
    let mut session = Session::start(&package);
    session.first_prompt();
    session.forget_events();
    assert!(
        session.answered("kr-ready"),
        "the shell did not answer before the traps were set:\n{}",
        session.terminal_output()
    );
    // The editor entry of the prompt that line returned to is taken off the queue here, so the
    // entry taken after the traps' line is the one that line brings.
    let before = session.next_prompt();

    // Each trap prints its words out of two pieces, so the typed line cannot put them on the
    // screen. The commands are joined with `&&`, so the line prints its marker only when both traps
    // are set: a trap that failed to set cannot turn into a shell that dies of the signal.
    let traps = format!(
        "trap 'printf \"%s%s\\n\" kr-nested- ran' USR1 && \
         trap 'printf \"%s%s\\n\" kr-editor- ${{+registers}}; kill -USR1 $$; \
         printf \"%s%s\\n\" kr-outer- ended' INT && {}",
        print_assembled(ShellKind::Zsh, "kr-armed")
    );
    assert!(
        session.run(&traps, "kr-armed"),
        "the shell did not take the traps:\n{}",
        session.terminal_output()
    );
    // Zsh prints the marker before it returns to the editor, and a Ctrl-C in between would run the
    // traps with no editor active. The editor's own entry says it reads again.
    let entry = session.next_prompt();
    assert!(
        (entry.prompt_generation, entry.reader_revision)
            != (before.prompt_generation, before.reader_revision),
        "the editor entry taken after the traps' line is the one from before it:\n{}",
        session.terminal_output()
    );

    let start = session.written();
    session.type_bytes(CTRL_C);
    let finished = shows_before_the_shell_ends(&mut session, start, OUTER_ENDED);
    assert!(
        finished,
        "after one Ctrl-C, {}:\n{}",
        how_the_shell_stands(&mut session),
        session.terminal_output()
    );
    assert!(
        session.last_shown(EDITOR_ACTIVE).is_some(),
        "the Ctrl-C did not meet the line editor, so no trap made its parameters:\n{}",
        session.terminal_output()
    );
    // The second trap ran inside the first: it printed before the first reached its end.
    let nested = session.last_shown(NESTED_RAN);
    let outer = session.last_shown(OUTER_ENDED);
    assert!(
        nested.is_some() && nested < outer,
        "the second trap did not run inside the first:\n{}",
        session.terminal_output()
    );
    assert!(
        session.alive() && session.answered("kr-after-the-interrupt"),
        "the shell did not answer after the Ctrl-C:\n{}",
        session.terminal_output()
    );
}

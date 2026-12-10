//! What a launch runs: the argument vector the caller named, in each shell.
//!
//! The reader installs a line, and the shell reads that line again before it runs anything. A word
//! the shell treats as more than itself would reach the program as something else, or not reach it
//! at all, so each case here launches a program that prints each argument it receives between
//! angle brackets and reads the terminal for exactly that text. The echo of the installed line
//! carries no angle brackets, so it cannot produce it.

use kr_protocol::root::{EditorFence, LaunchCommand, RootEditorEnterParams};
use kr_protocol::scalars::Uuid;
use kr_shell_integration::contract::events::BridgeEvent;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::contract::requests::{
    LaunchDecision, LaunchMailboxRequest, LaunchRejectionReason, LaunchTransactionId,
};

use super::commands::{Probes, a_session_with_probes_and};
use super::*;

/// A program that prints each argument it was given between angle brackets.
const ARGUMENT_PRINTER: &str =
    "#!/bin/sh\nfor argument in \"$@\"; do printf '<%s>' \"$argument\"; done\nprintf '\\n'\n";

/// Writes a program into the session's home that prints each argument it was given between angle
/// brackets, and returns its path.
fn argument_printer(session: &Session) -> PathBuf {
    let program = session.home().join("show-arguments");
    kr_ipc::testing::place_script(&program, ARGUMENT_PRINTER);
    program
}

/// Launches `vector` at the fenced prompt `enter` opened, and returns the reader's decision.
fn launch_vector_at(
    session: &mut Session,
    enter: &RootEditorEnterParams,
    fence: &EditorFence,
    vector: Vec<String>,
    transaction_seed: u8,
) -> LaunchDecision {
    session.launched(LaunchMailboxRequest {
        session_id: session.session_id,
        transaction: LaunchTransactionId::new(Uuid::from_bytes([transaction_seed; 16])),
        fence_id: fence.fence_id,
        command: LaunchCommand::Arguments(vector),
        expected_prompt_generation: enter.prompt_generation,
        expected_buffer_revision: enter.editor.buffer_revision,
        expected_cwd_revision: enter.cwd_revision,
        deadline_ms: LAUNCH_BUDGET_NOT_UNDER_TEST,
    })
}

/// Launches `vector` at the next fenced prompt, and returns the reader's decision.
fn launch_vector(
    session: &mut Session,
    vector: Vec<String>,
    prompt_seed: u8,
    transaction_seed: u8,
) -> LaunchDecision {
    let (enter, fence) = session.fenced_prompt(prompt_seed);
    launch_vector_at(session, &enter, &fence, vector, transaction_seed)
}

/// Installs `program` with `words` as its arguments through a launch, and says that the terminal
/// shows the program printing exactly those words.
fn launch_prints_what_was_named(
    session: &mut Session,
    program: &Path,
    words: &[&str],
    prompt_seed: u8,
    transaction_seed: u8,
) {
    let expected: String = words.iter().map(|word| format!("<{word}>")).collect();
    let mut vector = vec![told(program)];
    vector.extend(words.iter().map(|word| (*word).to_owned()));
    let before_install = session.written();
    let decision = launch_vector(session, vector, prompt_seed, transaction_seed);
    assert!(
        matches!(decision, LaunchDecision::Accepted(_)),
        "an empty fenced prompt refused a launch: {decision:?}"
    );
    session.nudge();
    session.expect_event("command_accepted", |event| {
        matches!(event, BridgeEvent::CommandAccepted(_))
    });
    assert!(
        session
            .drew_after(before_install, &expected, REPLY)
            .was_drawn(),
        "the arguments that ran are not the arguments the caller named; wanted {expected}:\n{}",
        session.terminal_output()
    );
}

/// KR-REQ-23.54: every word of the vector reaches the program, whatever the shell makes of it
/// when it reads a line.
///
/// PowerShell reads a word that is exactly `--%` as the token that stops its own parsing, and
/// leaves it out of the arguments of a native program. The words around it are ones a shell might
/// also take for an option or a marker, which a launch has to pass on as they are.
pub fn a_launch_passes_every_word_it_is_given(kind: ShellKind) {
    in_each_locale(kind, "a_launch_passes_every_word_it_is_given", || {
        let package = Package::built(kind);
        let mut session = Session::start(&package);
        session.first_prompt();
        session.forget_events();
        assert!(session.answered("kr-ready"));

        let program = argument_printer(&session);
        launch_prints_what_was_named(&mut session, &program, &["--%"], 40, 0x81);
        launch_prints_what_was_named(
            &mut session,
            &program,
            &["a", "--%", "b", "--", "-", "-x:y", "--%x"],
            41,
            0x82,
        );
    });
}

/// Words that name a function and an alias of this shell's own, each shadowing a program the
/// system has: `printf` is a function, and `uname` is an alias of that function. Either prints
/// the marker, so a line that ran one of them shows it.
const SHADOWS: &str = "function printf { Write-Output ('kr-shadow-' + 'ran') }; \
    Set-Alias -Name uname -Value printf; \
    function kr-only-a-function { Write-Output ('kr-function-' + 'ran') }; \
    Write-Output ('kr-shadows-' + 'defined')";

/// Defines [`SHADOWS`] in the session, as its first command, so the prompt that follows is the one
/// the launch is made at.
fn define_shadows(session: &mut Session) {
    assert!(
        session.run(SHADOWS, "kr-shadows-defined"),
        "the shell did not take the function and the alias:\n{}",
        session.terminal_output()
    );
}

/// KR-REQ-23.54: a launch runs the application its first word names, and a function or an alias
/// of that name stands in for it nowhere.
///
/// A quoted word at command position is still looked up as a command, so a function or an alias
/// of the same name would run in the program's place. The line shows what runs: the application's
/// own path.
pub fn a_launch_runs_the_application_and_not_a_function_or_alias_of_its_name(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_runs_the_application_and_not_a_function_or_alias_of_its_name",
        || {
            let package = Package::built(kind);
            let mut session = Session::start(&package);
            session.first_prompt();
            session.forget_events();
            define_shadows(&mut session);

            let uname = std::process::Command::new("uname")
                .arg("-s")
                .output()
                .expect("the system's uname");
            let system = String::from_utf8_lossy(&uname.stdout).trim().to_owned();
            assert!(!system.is_empty(), "the system's uname printed nothing");

            for (vector, expected, prompt_seed, transaction_seed) in [
                (
                    vec!["printf", "%s|", "one", "two"],
                    "one|two|".to_owned(),
                    50,
                    0x91,
                ),
                (vec!["uname", "-s"], system, 51, 0x92),
            ] {
                let before_install = session.written();
                let decision = launch_vector(
                    &mut session,
                    vector.iter().map(|word| (*word).to_owned()).collect(),
                    prompt_seed,
                    transaction_seed,
                );
                assert!(
                    matches!(decision, LaunchDecision::Accepted(_)),
                    "an empty fenced prompt refused a launch of {vector:?}: {decision:?}"
                );
                session.nudge();
                session.expect_event("command_accepted", |event| {
                    matches!(event, BridgeEvent::CommandAccepted(_))
                });
                assert!(
                    session
                        .drew_after(before_install, &expected, REPLY)
                        .was_drawn(),
                    "{vector:?} did not run the application of that name; wanted {expected}:\n{}",
                    session.terminal_output()
                );
            }
            assert!(
                !session.terminal_output().contains("kr-shadow-ran"),
                "a function or an alias ran in the place of the program:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// KR-REQ-23.54: a first word that names no application is refused, and installs nothing.
///
/// The refusal is the reader's own for a vector it cannot build a line from. A name that is only a
/// function of this shell's own is such a name: the launch asked for a program.
pub fn a_launch_of_a_name_that_is_no_application_is_refused_and_installs_nothing(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_a_name_that_is_no_application_is_refused_and_installs_nothing",
        || {
            let package = Package::built(kind);
            let mut session = Session::start(&package);
            session.first_prompt();
            session.forget_events();
            define_shadows(&mut session);

            let (enter, fence) = session.fenced_prompt(52);
            for (name, transaction_seed) in
                [("kr-only-a-function", 0x93), ("kr-no-such-program", 0x94)]
            {
                let decision = launch_vector_at(
                    &mut session,
                    &enter,
                    &fence,
                    vec![name.to_owned()],
                    transaction_seed,
                );
                assert_eq!(
                    decision.rejection(),
                    Some(LaunchRejectionReason::BufferNotEmpty),
                    "{name} is no application, so nothing should have been installed: {decision:?}"
                );
            }

            // Nothing was installed, so the same prompt takes the next launch.
            let before_install = session.written();
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["printf", "%s|", "three", "four"]
                    .map(str::to_owned)
                    .to_vec(),
                0x95,
            );
            assert!(
                matches!(decision, LaunchDecision::Accepted(_)),
                "the refusals left something behind: {decision:?}"
            );
            session.nudge();
            session.expect_event("command_accepted", |event| {
                matches!(event, BridgeEvent::CommandAccepted(_))
            });
            assert!(
                session
                    .drew_after(before_install, "three|four|", REPLY)
                    .was_drawn(),
                "the launch after the refusals did not run:\n{}",
                session.terminal_output()
            );
            assert!(
                !session.terminal_output().contains("kr-function-ran"),
                "a function ran in the place of a program:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// KR-REQ-12.07: a launch of a command the host's lookup handler asks the worker about is asked
/// about, as the same command typed at the prompt is.
///
/// The handler answers for a command typed by its name, and runs a path as typed. A launch whose
/// line carried the program's path would start it with none of what an enabled integration adds,
/// so the case launches a program found on the search path and reads what the handler asked. The
/// second launch is the same with a not-found hook in the profile that answers for the program's
/// name: a program that is found never reaches that hook when it is typed, so a launch has to leave
/// it unasked too, and no answer of the hook's may be taken for something that stands in for the
/// program.
pub fn a_launch_of_a_command_the_lookup_handler_asks_about_is_asked_about(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_a_command_the_lookup_handler_asks_about_is_asked_about",
        || {
            const HOOK: &str = r#"
$global:KrProbeCalls = 0
$ExecutionContext.InvokeCommand.CommandNotFoundAction = {
    param($CommandName, $EventArgs)
    if ($CommandName -eq 'kr-probe') {
        $global:KrProbeCalls++
        $EventArgs.CommandScriptBlock = { Write-Output ('kr-hook-' + 'ran') }
        $EventArgs.StopSearch = $true
    }
}
"#;
            for (hook, seed) in [("", 60), (HOOK, 62)] {
                let package = Package::built(kind);
                let probes = Probes::new();
                let mut session = a_session_with_probes_and(&package, &probes, hook);

                let before = session.written();
                let decision = launch_vector(
                    &mut session,
                    ["kr-probe", "one", "two words"].map(str::to_owned).to_vec(),
                    seed,
                    0xa1,
                );
                assert!(
                    matches!(decision, LaunchDecision::Accepted(_)),
                    "an empty fenced prompt refused a launch: {decision:?}"
                );
                session.nudge();
                session.expect_event("command_accepted", |event| {
                    matches!(event, BridgeEvent::CommandAccepted(_))
                });
                assert!(
                    session.drew_after(before, "probe-ran", REPLY).was_drawn(),
                    "the program did not run:\n{}",
                    session.terminal_output()
                );
                let asked = &session.commands.resolves;
                assert_eq!(
                    asked.len(),
                    1,
                    "a launch of a command the handler answers for was asked about {} times with \
                     the hook {hook:?}: {asked:?}",
                    asked.len()
                );
                assert_eq!(asked[0].argv, ["kr-probe", "one", "two words"]);
                assert_eq!(asked[0].executable, told(&probes.probe()));
                assert!(
                    !session.terminal_output().contains("kr-hook-ran"),
                    "the hook's answer ran in the program's place:\n{}",
                    session.terminal_output()
                );
                // A program that is found never reaches the hook, whatever line starts it.
                if !hook.is_empty() {
                    assert!(
                        session.run(
                            "Write-Output ('kr-probe-calls-' + $global:KrProbeCalls)",
                            "kr-probe-calls-0"
                        ),
                        "the hook was called for a program that is found:\n{}",
                        session.terminal_output()
                    );
                }
            }
        },
    );
}

/// A command-not-found hook of the person's own: a name it answers is run by a script block of its
/// own, so a lookup finds a command that is not an application.
const NOT_FOUND_HOOK: &str = r#"
$ExecutionContext.InvokeCommand.CommandNotFoundAction = {
    param($CommandName, $EventArgs)
    if ($CommandName -eq 'kr-hooked') {
        $EventArgs.CommandScriptBlock = { Write-Output ('kr-hook-' + 'ran') }
        $EventArgs.StopSearch = $true
    }
}
"#;

/// KR-REQ-23.54: a first word that only the person's own lookup hook answers is refused like any
/// other that no application has, and the reader goes on answering.
///
/// The answer a hook gives is a command the shell can run and no program, so the launch has no
/// line to install. A reader that read a path off it would fail with no answer at all, and the
/// caller would be told the outcome is unknown for a launch that installed nothing.
pub fn a_launch_of_a_name_only_a_lookup_hook_answers_is_refused(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_a_name_only_a_lookup_hook_answers_is_refused",
        || {
            let package = Package::built(kind);
            let mut session = Session::start_with_environment_and_profile(
                &package,
                &[],
                Profile {
                    after_entry: NOT_FOUND_HOOK,
                    ..Profile::ORDINARY
                },
            );
            session.first_prompt();
            session.forget_events();
            assert!(session.answered("kr-ready"));

            let (enter, fence) = session.fenced_prompt(61);
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                vec!["kr-hooked".to_owned()],
                0xa2,
            );
            assert_eq!(
                decision.rejection(),
                Some(LaunchRejectionReason::BufferNotEmpty),
                "a name only a lookup hook answers is no application: {decision:?}"
            );
            // The reader is still answering: the same fence takes a launch that runs.
            let before = session.written();
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["printf", "%s|", "five", "six"].map(str::to_owned).to_vec(),
                0xa3,
            );
            assert!(
                matches!(decision, LaunchDecision::Accepted(_)),
                "the refusal left the reader unable to take a launch: {decision:?}"
            );
            session.nudge();
            session.expect_event("command_accepted", |event| {
                matches!(event, BridgeEvent::CommandAccepted(_))
            });
            assert!(
                session.drew_after(before, "five|six|", REPLY).was_drawn(),
                "the launch after the refusal did not run:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// A session at its first prompt that has had `definitions` typed into it, as functions and
/// aliases of the person's own, so that the next prompt is the one a launch is made at.
///
/// `definitions` is one command list that the shell's `&&` can join to what follows it, so that a
/// definition the shell refuses is a failed line and not a marker that was printed all the same.
fn a_session_holding(kind: ShellKind, package: &Package, definitions: &str) -> Session {
    let mut session = Session::start(package);
    session.first_prompt();
    session.forget_events();
    assert!(session.answered("kr-ready"));
    let line = format!("{definitions} && {}", print_assembled(kind, "kr-defined"));
    assert!(
        session.run(&line, "kr-defined"),
        "the shell did not take the definitions:\n{}",
        session.terminal_output()
    );
    session
}

/// Says that a refused launch left the reader as it was: the rejection reports the prompt and the
/// buffer the launch was made against, and the same fence then takes a launch that runs.
fn the_refusal_left_the_reader_as_it_was(
    session: &mut Session,
    enter: &RootEditorEnterParams,
    fence: &EditorFence,
    refused: &LaunchDecision,
    transaction_seed: u8,
) {
    let LaunchDecision::Rejected(rejection) = refused else {
        panic!("a launch that was not refused: {refused:?}");
    };
    assert_eq!(
        rejection.buffer_revision, enter.editor.buffer_revision,
        "the refusal changed the buffer: {refused:?}"
    );
    assert_eq!(
        rejection.prompt_generation, enter.prompt_generation,
        "the refusal changed the prompt: {refused:?}"
    );
    let before = session.written();
    let decision = launch_vector_at(
        session,
        enter,
        fence,
        ["printf", "%s|", "five", "six"].map(str::to_owned).to_vec(),
        transaction_seed,
    );
    assert!(
        matches!(decision, LaunchDecision::Accepted(_)),
        "the refusal left something in the editor: {decision:?}"
    );
    session.nudge();
    session.expect_event("command_accepted", |event| {
        matches!(event, BridgeEvent::CommandAccepted(_))
    });
    assert!(
        session.drew_after(before, "five|six|", REPLY).was_drawn(),
        "the launch after the refusal did not run:\n{}",
        session.terminal_output()
    );
}

/// KR-REQ-23.54: a launch of `command` is refused where a function of that name stands in the
/// builtin's place, and installs nothing.
///
/// A quoted word at the start of a line is still looked up as a command, and a function is found
/// before a builtin, so the person's own function would run in the place of the program the caller
/// asked the builtin to run. The shell's own function table says so, and the reader asks it.
pub fn a_launch_of_command_is_refused_where_a_function_has_its_name(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_is_refused_where_a_function_has_its_name",
        || {
            let package = Package::built(kind);
            let mut session = a_session_holding(
                kind,
                &package,
                "command() { printf '%s%s\\n' 'kr-shadow-' 'ran'; }",
            );

            let (enter, fence) = session.fenced_prompt(70);
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["command", "printf", "%s|", "one"]
                    .map(str::to_owned)
                    .to_vec(),
                0xb1,
            );
            assert_eq!(
                decision.rejection(),
                Some(LaunchRejectionReason::FunctionShadowsLaunchWord),
                "a function named command runs in the builtin's place, so nothing should have \
                 been installed: {decision:?}"
            );
            the_refusal_left_the_reader_as_it_was(&mut session, &enter, &fence, &decision, 0xb2);
            assert!(
                !session.terminal_output().contains("kr-shadow-ran"),
                "the function ran in the place of the builtin:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// KR-REQ-23.54: in Zsh a launch of `command` is refused where an alias holds the word as the line
/// writes it, and installs nothing.
///
/// The line writes `command` in single quotes, and the lexer looks an alias up by the text of a
/// word with its quotes on, so an alias that the person made for the quoted form is replaced into
/// the line. The alias of the bare word is not: it never reaches a quoted one.
pub fn a_launch_of_command_is_refused_where_an_alias_has_its_quoted_form(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_is_refused_where_an_alias_has_its_quoted_form",
        || {
            let package = Package::built(kind);
            let mut session = a_session_holding(
                kind,
                &package,
                r#"alias "'command'"="printf '%s%s\n' 'kr-alias-' 'ran'; :""#,
            );

            let (enter, fence) = session.fenced_prompt(71);
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["command", "printf", "%s|", "one"]
                    .map(str::to_owned)
                    .to_vec(),
                0xb3,
            );
            assert_eq!(
                decision.rejection(),
                Some(LaunchRejectionReason::AliasShadowsLaunchWord),
                "an alias of the quoted word is replaced into the line, so nothing should have \
                 been installed: {decision:?}"
            );
            the_refusal_left_the_reader_as_it_was(&mut session, &enter, &fence, &decision, 0xb4);
            assert!(
                !session.terminal_output().contains("kr-alias-ran"),
                "the alias ran in the place of the builtin:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// KR-REQ-23.54: in Zsh a launch of `command` is refused where a global alias holds a later word as
/// the line writes it, and installs nothing.
///
/// A global alias is replaced in any place of a line, so a word of the program's own arguments that
/// the person has made one for would reach the program as other text.
pub fn a_launch_of_command_is_refused_where_a_global_alias_has_a_quoted_word(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_is_refused_where_a_global_alias_has_a_quoted_word",
        || {
            let package = Package::built(kind);
            let mut session = a_session_holding(
                kind,
                &package,
                r#"alias -g "'kr-global-word'"="kr-replaced""#,
            );

            let (enter, fence) = session.fenced_prompt(72);
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["command", "printf", "%s|", "kr-global-word"]
                    .map(str::to_owned)
                    .to_vec(),
                0xb5,
            );
            assert_eq!(
                decision.rejection(),
                Some(LaunchRejectionReason::GlobalAliasShadowsLaunchWord),
                "a global alias of a quoted word is replaced into the line, so nothing should \
                 have been installed: {decision:?}"
            );
            the_refusal_left_the_reader_as_it_was(&mut session, &enter, &fence, &decision, 0xb6);
            assert!(
                !session.terminal_output().contains("kr-replaced|"),
                "the global alias was replaced into the line:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// KR-REQ-23.54: a launch of `command` in a shell with nothing in its way is installed as the
/// caller wrote it, and the program gets every word after its name, flags included.
pub fn a_launch_of_command_with_nothing_in_its_way_is_installed_as_written(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_with_nothing_in_its_way_is_installed_as_written",
        || {
            let package = Package::built(kind);
            let mut session = Session::start(&package);
            session.first_prompt();
            session.forget_events();
            assert!(session.answered("kr-ready"));

            let program = argument_printer(&session);
            let vector: Vec<String> = [
                "command",
                told(&program).as_str(),
                "--resume",
                "--model",
                "kr-x",
            ]
            .map(str::to_owned)
            .to_vec();
            let before = session.written();
            let decision = launch_vector(&mut session, vector.clone(), 73, 0xb7);
            let LaunchDecision::Accepted(accepted) = &decision else {
                panic!("an empty fenced prompt refused a launch of command: {decision:?}");
            };
            assert_eq!(
                accepted.installed,
                LaunchCommand::Arguments(vector),
                "the reader installed another command than the one it was asked for"
            );
            session.nudge();
            session.expect_event("command_accepted", |event| {
                matches!(event, BridgeEvent::CommandAccepted(_))
            });
            assert!(
                session
                    .drew_after(before, "<--resume><--model><kr-x>", REPLY)
                    .was_drawn(),
                "the program did not get the words the caller named:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// The abbreviations a person's own Fish configuration can hold, one of each kind for each place a
/// word can stand in: a plain word, a pattern, and a function, in command position and anywhere.
/// Every replacement spells its marker out of pieces, so the marker is on the screen only where
/// something ran. `BIN` is the folder that holds the programs the abbreviations are named after.
const FISH_ABBREVIATIONS: &str = r#"set -gx PATH 'BIN' $PATH; function kr_abbr_first; echo "printf '%s%s\n' 'abbr-' 'function'"; end; function kr_abbr_later; echo "(printf '%s%s' 'abbr-' 'function-later')"; end; abbr -a kr-plain "printf '%s%s\n' 'abbr-' 'plain'"; abbr -a kr-regex --regex '^kr-regex$' "printf '%s%s\n' 'abbr-' 'regex'"; abbr -a kr-function-first --regex '^kr-function$' --function kr_abbr_first; abbr -a --position anywhere kr-later "(printf '%s%s' 'abbr-' 'later')"; abbr -a kr-regex-later --position anywhere --regex '^kr-rx-[0-9]+$' "(printf '%s%s' 'abbr-' 'regex-later')"; abbr -a kr-function-later --position anywhere --regex '^kr-fn-[0-9]+$' --function kr_abbr_later"#;

/// KR-REQ-23.54: in Fish an abbreviation keyed on the unquoted word never changes a quoted word of
/// a launch, whether it names the word plainly, by a pattern or by a function, and whether it
/// expands in command position or in any place.
///
/// The reader writes every word in single quotes, and an abbreviation sees the word as typed, quotes
/// included, so one keyed on the word without them does not match. The control is the same
/// abbreviations typed at the prompt, which expand, so that a launch that shows the programs' own
/// output has not been left alone for want of an abbreviation that works.
pub fn an_abbreviation_never_changes_a_quoted_word_of_a_launch(kind: ShellKind) {
    in_each_locale(
        kind,
        "an_abbreviation_never_changes_a_quoted_word_of_a_launch",
        || {
            let package = Package::built(kind);
            let mut session = Session::start(&package);
            session.first_prompt();
            session.forget_events();
            assert!(session.answered("kr-ready"));

            let home = std::fs::canonicalize(session.home()).expect("the session's home");
            let bin = home.join("kr-abbreviated-bin");
            std::fs::create_dir_all(&bin).expect("a folder for the programs");
            for name in ["kr-plain", "kr-regex", "kr-function"] {
                kr_ipc::testing::place_script(&bin.join(name), ARGUMENT_PRINTER);
            }
            let definitions = FISH_ABBREVIATIONS.replace("BIN", &told(&bin));
            let line = format!("{definitions}; {}", print_assembled(kind, "kr-defined"));
            assert!(
                session.run(&line, "kr-defined"),
                "the shell did not take the abbreviations:\n{}",
                session.terminal_output()
            );
            for (typed, marker) in [
                ("kr-plain", "abbr-plain"),
                ("kr-regex", "abbr-regex"),
                ("kr-function", "abbr-function"),
                (
                    "printf '%s|' kr-later kr-rx-1 kr-fn-1",
                    "abbr-later|abbr-regex-later|abbr-function-later|",
                ),
            ] {
                assert!(
                    session.run(typed, marker),
                    "the abbreviation did not expand where it was typed ({typed}):\n{}",
                    session.terminal_output()
                );
            }

            for (program, prompt_seed, transaction_seed) in [
                ("kr-plain", 75, 0xb8),
                ("kr-regex", 76, 0xb9),
                ("kr-function", 77, 0xba),
            ] {
                let before = session.written();
                let decision = launch_vector(
                    &mut session,
                    [program, "kr-later", "kr-rx-1", "kr-fn-1"]
                        .map(str::to_owned)
                        .to_vec(),
                    prompt_seed,
                    transaction_seed,
                );
                assert!(
                    matches!(decision, LaunchDecision::Accepted(_)),
                    "an empty fenced prompt refused a launch of {program}: {decision:?}"
                );
                session.nudge();
                session.expect_event("command_accepted", |event| {
                    matches!(event, BridgeEvent::CommandAccepted(_))
                });
                assert!(
                    session
                        .drew_after(before, "<kr-later><kr-rx-1><kr-fn-1>", REPLY)
                        .was_drawn(),
                    "an abbreviation changed a word of the launch of {program}:\n{}",
                    session.terminal_output()
                );
            }
        },
    );
}

/// KR-REQ-23.54: in Fish a launch of `command` is refused where an abbreviation holds a word of the
/// line as the line writes it, quotes included, and installs nothing.
///
/// The editor's own execute expands the abbreviation that matches the word at the cursor, which is
/// the last word of the line, and it matches the text of the word with its quotes on. A name that
/// holds the quotes, a pattern that accepts them and an abbreviation that expands in any place each
/// reach a quoted word, and when no argument follows the program the word is the program's own.
pub fn a_launch_of_command_is_refused_where_an_abbreviation_holds_a_quoted_word(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_is_refused_where_an_abbreviation_holds_a_quoted_word",
        || {
            let package = Package::built(kind);
            let mut session = a_session_holding(
                kind,
                &package,
                r#"abbr -a "'kr-quoted'" "printf '%s%s\n' 'abbr-' 'quoted'" && abbr -a kr-quote-pattern --position anywhere --regex "'kr-rx-[0-9]+'" "kr-replaced" && abbr -a --position anywhere "'kr-anywhere'" "kr-replaced""#,
            );

            let scenarios: [(&[&str], u8, u8); 3] = [
                // A name that holds the quotes, and nothing after the program.
                (&["command", "kr-quoted"], 78, 0xbb),
                // A pattern that accepts the quotes and expands in any place, on the last word.
                (&["command", "printf", "%s|", "kr-rx-1"], 79, 0xbd),
                // An abbreviation that expands in any place, on the last word.
                (&["command", "printf", "%s|", "kr-anywhere"], 80, 0xbf),
            ];
            for (words, prompt_seed, transaction_seed) in scenarios {
                let (enter, fence) = session.fenced_prompt(prompt_seed);
                let decision = launch_vector_at(
                    &mut session,
                    &enter,
                    &fence,
                    words.iter().map(|word| (*word).to_owned()).collect(),
                    transaction_seed,
                );
                assert_eq!(
                    decision.rejection(),
                    Some(LaunchRejectionReason::AbbreviationShadowsLaunchWord),
                    "an abbreviation holds a word of {words:?} and the editor would replace it, so \
                     nothing should have been installed: {decision:?}"
                );
                the_refusal_left_the_reader_as_it_was(
                    &mut session,
                    &enter,
                    &fence,
                    &decision,
                    transaction_seed + 1,
                );
            }
            assert!(
                !session.terminal_output().contains("abbr-quoted")
                    && !session.terminal_output().contains("kr-replaced|"),
                "an abbreviation was expanded into a launch:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// KR-REQ-23.54: in Bash and Zsh a launch of `command` is refused where the person has switched
/// the `command` builtin off, and installs nothing.
///
/// The launch counts on the first word being the builtin that runs the program of the next word.
/// With the builtin off, the shell reads the word as the name of a program and looks for one of
/// that name on the search path, so what runs is whatever the person's path holds under it.
pub fn a_launch_of_command_is_refused_where_the_builtin_is_off(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_is_refused_where_the_builtin_is_off",
        || {
            let package = Package::built(kind);
            let off = if kind == ShellKind::Bash {
                "enable -n command"
            } else {
                "disable command"
            };
            let mut session = a_session_holding(kind, &package, off);

            let (enter, fence) = session.fenced_prompt(81);
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["command", "printf", "%s|", "one"]
                    .map(str::to_owned)
                    .to_vec(),
                0xc1,
            );
            assert_eq!(
                decision.rejection(),
                Some(LaunchRejectionReason::CommandBuiltinChanged),
                "the command builtin is off, so nothing should have been installed: {decision:?}"
            );
            the_refusal_left_the_reader_as_it_was(&mut session, &enter, &fence, &decision, 0xc2);
        },
    );
}

/// A builtin named `command` that prints one word and succeeds, in the form `enable -f` loads.
const LOADABLE_COMMAND: &str = r#"#include <config.h>
#include <stdio.h>
#include "builtins.h"
#include "shell.h"

int
command_builtin (WORD_LIST *list)
{
  printf ("kr-replaced-ran\n");
  fflush (stdout);
  return (EXECUTION_SUCCESS);
}

char *command_doc[] = { "A stand-in for the command builtin.", (char *)NULL };

struct builtin command_struct = {
  "command", command_builtin, BUILTIN_ENABLED, command_doc, "command", 0
};
"#;

/// Builds [`LOADABLE_COMMAND`] into `folder` against the headers the Bash package installs, and
/// returns the shared object.
///
/// The compiler and its flags are the ones the package's own build used, with the flags a shared
/// object takes on this system.
fn a_loadable_named_command(package: &Package, folder: &Path) -> PathBuf {
    let headers = package.directory().join("include").join("bash");
    std::fs::create_dir_all(folder).expect("a folder for the loadable");
    let source = folder.join("command.c");
    let object = folder.join("command.so");
    std::fs::write(&source, LOADABLE_COMMAND).expect("the loadable's source");
    let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let mut build = std::process::Command::new(compiler);
    build.args([
        "-std=gnu17",
        "-Wno-implicit-int",
        "-Wno-implicit-function-declaration",
        "-DHAVE_CONFIG_H",
        "-DSHELL",
    ]);
    if cfg!(target_os = "macos") {
        build.args(["-fno-common", "-dynamiclib", "-undefined", "dynamic_lookup"]);
    } else {
        build.args(["-fPIC", "-shared"]);
    }
    for include in [
        headers.clone(),
        headers.join("include"),
        headers.join("builtins"),
    ] {
        build.arg("-I").arg(include);
    }
    let output = build
        .arg("-o")
        .arg(&object)
        .arg(&source)
        .output()
        .expect("the C compiler");
    assert!(
        output.status.success(),
        "the loadable did not build:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    object
}

/// KR-REQ-23.54: in Bash a launch of `command` is refused where a loadable builtin has been loaded
/// over the `command` builtin, and installs nothing.
///
/// `enable -f` copies the loaded builtin over the shell's own entry and clears its static mark, and
/// the shell then runs the loaded one in the builtin's place, so what the launch starts is that
/// builtin's code and not the program of the next word. The shell's search path plays no part.
pub fn a_launch_of_command_is_refused_where_the_builtin_is_replaced(kind: ShellKind) {
    assert_eq!(
        kind,
        ShellKind::Bash,
        "only Bash loads a builtin over another"
    );
    in_each_locale(
        kind,
        "a_launch_of_command_is_refused_where_the_builtin_is_replaced",
        || {
            let package = Package::built(kind);
            let mut session = Session::start(&package);
            session.first_prompt();
            session.forget_events();
            assert!(session.answered("kr-ready"));

            let home = std::fs::canonicalize(session.home()).expect("the session's home");
            let object = a_loadable_named_command(&package, &home.join("kr-loadable"));
            let line = format!(
                "enable -f '{}' command && {}",
                told(&object),
                print_assembled(kind, "kr-loaded")
            );
            assert!(
                session.run(&line, "kr-loaded"),
                "the shell did not load the builtin:\n{}",
                session.terminal_output()
            );

            let (enter, fence) = session.fenced_prompt(84);
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["command", "printf", "%s|", "one"]
                    .map(str::to_owned)
                    .to_vec(),
                0xc7,
            );
            assert_eq!(
                decision.rejection(),
                Some(LaunchRejectionReason::CommandBuiltinChanged),
                "a loaded builtin replaces the command builtin, so nothing should have been \
                 installed: {decision:?}"
            );
            the_refusal_left_the_reader_as_it_was(&mut session, &enter, &fence, &decision, 0xc8);
        },
    );
}

/// KR-REQ-23.54: a launch of `command` starts the program, and is not refused, where the person has
/// wrapped the program in a function of the same name (and, in Bash and Zsh, an alias of it).
///
/// A person who wraps an agent in a function is the reason a launch says `command`: the builtin
/// starts the program and skips the function. The check asks the first word's tables and no later
/// word's, so it must not turn that person away.
pub fn a_launch_of_command_starts_the_program_where_a_function_has_its_name(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_starts_the_program_where_a_function_has_its_name",
        || {
            let package = Package::built(kind);
            let mut session = Session::start(&package);
            session.first_prompt();
            session.forget_events();
            assert!(session.answered("kr-ready"));

            let home = std::fs::canonicalize(session.home()).expect("the session's home");
            let bin = home.join("kr-wrapped-bin");
            std::fs::create_dir_all(&bin).expect("a folder for the program");
            kr_ipc::testing::place_script(&bin.join("kr-wrapped"), ARGUMENT_PRINTER);
            let definitions = if kind == ShellKind::Fish {
                format!(
                    "set -gx PATH '{}' $PATH && function kr-wrapped; printf '%s%s\\n' \
                     'kr-wrapper-' 'ran'; end",
                    told(&bin)
                )
            } else {
                format!(
                    "export PATH='{}':\"$PATH\" && kr-wrapped() {{ printf '%s%s\\n' \
                     'kr-wrapper-' 'ran'; }} && alias kr-wrapped=\"printf '%s%s\\n' \
                     'kr-alias-' 'ran'\"",
                    told(&bin)
                )
            };
            let line = format!("{definitions} && {}", print_assembled(kind, "kr-defined"));
            assert!(
                session.run(&line, "kr-defined"),
                "the shell did not take the function:\n{}",
                session.terminal_output()
            );

            let before = session.written();
            let decision = launch_vector(
                &mut session,
                ["command", "kr-wrapped", "--one", "two"]
                    .map(str::to_owned)
                    .to_vec(),
                84,
                0xc7,
            );
            assert!(
                matches!(decision, LaunchDecision::Accepted(_)),
                "a function of the program's name refused a launch of command: {decision:?}"
            );
            session.nudge();
            session.expect_event("command_accepted", |event| {
                matches!(event, BridgeEvent::CommandAccepted(_))
            });
            assert!(
                session
                    .drew_after(before, "<--one><two>", REPLY)
                    .was_drawn(),
                "the launch did not start the program:\n{}",
                session.terminal_output()
            );
            assert!(
                !session.terminal_output().contains("kr-wrapper-ran")
                    && !session.terminal_output().contains("kr-alias-ran"),
                "the function or the alias ran in the place of the program:\n{}",
                session.terminal_output()
            );
        },
    );
}

/// KR-REQ-23.54: Fish takes no function named `command`, which is why its reader asks no function
/// table.
///
/// The word is reserved. The reader's refusal of a function would have no first word to protect if
/// Fish took one, so the case pins the rule the reader depends on.
pub fn fish_takes_no_function_named_command(kind: ShellKind) {
    in_each_locale(kind, "fish_takes_no_function_named_command", || {
        let package = Package::built(kind);
        let mut session = Session::start(&package);
        session.first_prompt();
        session.forget_events();
        assert!(session.answered("kr-ready"));

        let line = "function command; end; functions -q command; and printf '%s%s\\n' 'kr-fn-' \
                    'yes'; or printf '%s%s\\n' 'kr-fn-' 'no'";
        assert!(
            session.run(line, "kr-fn-no"),
            "the shell took a function named command:\n{}",
            session.terminal_output()
        );
        assert!(
            !session.terminal_output().contains("kr-fn-yes"),
            "the shell took a function named command:\n{}",
            session.terminal_output()
        );
    });
}

/// KR-REQ-23.54: in Zsh a launch of `command` is refused where the person has hashed the program's
/// name to a file by hand, and installs nothing. The entry the shell makes for itself when it finds
/// a program on the search path is no reason to refuse.
///
/// `command` starts the file that a hash entry names, whichever file that is, so a name that the
/// person has pointed somewhere else would start that file. The shell's own entry names the file
/// its search finds anyway, and only the entry made by hand carries the mark that tells them apart.
pub fn a_launch_of_command_is_refused_where_a_program_is_hashed_by_hand(kind: ShellKind) {
    in_each_locale(
        kind,
        "a_launch_of_command_is_refused_where_a_program_is_hashed_by_hand",
        || {
            let package = Package::built(kind);
            // Running `uname` makes the shell hash it on its own.
            let mut session = a_session_holding(kind, &package, "uname > /dev/null");
            let system = std::process::Command::new("uname")
                .arg("-s")
                .output()
                .expect("the system's uname");
            let system = String::from_utf8_lossy(&system.stdout).trim().to_owned();
            assert!(!system.is_empty(), "the system's uname printed nothing");

            let before = session.written();
            let decision = launch_vector(
                &mut session,
                ["command", "uname", "-s"].map(str::to_owned).to_vec(),
                82,
                0xc3,
            );
            assert!(
                matches!(decision, LaunchDecision::Accepted(_)),
                "the shell's own hash entry for uname refused a launch: {decision:?}"
            );
            session.nudge();
            session.expect_event("command_accepted", |event| {
                matches!(event, BridgeEvent::CommandAccepted(_))
            });
            assert!(
                session.drew_after(before, &system, REPLY).was_drawn(),
                "the launch of a hashed uname did not run it:\n{}",
                session.terminal_output()
            );

            // The line names the entry, so the word it waits for is one the line cannot echo.
            let line = format!(
                "hash kr-hashed=/usr/bin/true && {}",
                print_assembled(kind, "kr-entry-taken")
            );
            assert!(
                session.run(&line, "kr-entry-taken"),
                "the shell did not take the hash entry:\n{}",
                session.terminal_output()
            );
            let (enter, fence) = session.fenced_prompt(83);
            let decision = launch_vector_at(
                &mut session,
                &enter,
                &fence,
                ["command", "kr-hashed"].map(str::to_owned).to_vec(),
                0xc5,
            );
            assert_eq!(
                decision.rejection(),
                Some(LaunchRejectionReason::HashedProgramShadowsLaunchWord),
                "a hash entry made by hand names the program, so nothing should have been \
                 installed: {decision:?}"
            );
            the_refusal_left_the_reader_as_it_was(&mut session, &enter, &fence, &decision, 0xc6);
        },
    );
}

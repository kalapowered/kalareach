//! The qualified PSReadLine package, driven through the installed host in a real pseudo-terminal.
//!
//! Section 7 puts a reader-thread request queue and a signal behind this package rather than a
//! patched shell: PSReadLine is the editor the person already has, and the module binds into it.
//! The queue is answered on the reader's own thread, with the editor's real buffer and invocation
//! state, and the end-of-file decision is taken there too, under the configured gesture. Each test
//! below drives one of those through the host the qualification recorded, against the expectations
//! in `fixtures/shell-bridge/`.
//!
//! The cases that drive the package need this tree's qualified package, which an ordinary run does
//! not have, so they are left out of one. A run that published the qualification runs them with
//! `--include-ignored`, as continuous integration's shell-packages job does, and there a package
//! that is not this tree's fails the case that needed it.
//!
//! Running the module on Windows is qualified separately, with the host's own named pipe and the
//! configured chord; this file drives the Unix host, where the harness speaks over a Unix socket.

#![cfg(unix)]

#[path = "batch_launch/mod.rs"]
mod batch_launch;
mod shellpkg;

use kr_shell_integration::contract::qualification::ShellKind;

const PWSH: ShellKind = ShellKind::PowerShell;

/// KR-REQ-07.16: the cases that ask the package's host something start it with the launch
/// environment its record holds, as a session does.
#[test]
fn a_case_that_asks_the_packages_host_starts_it_with_the_launch_environment_its_record_holds() {
    shellpkg::the_packages_host_is_started_with_the_launch_environment_its_record_holds();
}

/// KR-REQ-08.49: steps and the first byte of a character, typed into the terminal of an idle
/// editor, are input the reader has not taken, counted from the bytes the decoder holds. The editor
/// is given no device-attributes answers here, because ahead of its cursor reply they break it; the
/// count of what the runtime has read from the terminal and not handed on is shown by
/// `the_reader_counts_bytes_the_runtime_has_read_from_the_terminal_as_input_it_has_not_taken`.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_counts_steps_and_half_a_character_typed_into_its_terminal_as_input_it_has_not_taken()
{
    shellpkg::bytes_the_host_put_into_the_terminal_are_input_the_reader_has_not_taken(PWSH);
}

/// KR-REQ-08.49: the first byte of a character the terminal delivered in two parts is input the
/// reader has not taken.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_counts_half_a_character_the_terminal_delivered_as_input_it_has_not_taken() {
    shellpkg::half_a_character_the_terminal_delivered_is_input_the_reader_has_not_taken(PWSH);
}

/// KR-REQ-08.49: a byte waiting in the terminal's queue is input the reader has not taken.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_counts_a_byte_waiting_in_the_terminals_queue_as_input_it_has_not_taken() {
    shellpkg::a_byte_waiting_in_the_terminals_queue_is_input_the_reader_has_not_taken(PWSH);
}

/// KR-REQ-08.49: bytes the runtime has read from the terminal and not handed on are input the
/// reader has not taken.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_counts_bytes_the_runtime_has_read_from_the_terminal_as_input_it_has_not_taken() {
    shellpkg::bytes_the_runtime_has_read_from_the_terminal_are_input_the_reader_has_not_taken(PWSH);
}

/// KR-REQ-08.48, KR-REQ-08.49: the host's answer to a terminal query, reaching the terminal of an
/// idle editor, does not reach its line.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_hosts_answer_to_a_terminal_query_never_reaches_the_line_the_editor_reads() {
    shellpkg::a_hosts_answer_to_a_terminal_query_never_reaches_the_line_the_editor_reads(PWSH);
}

/// KR-REQ-08.48, KR-REQ-08.49: taking a host's answer out of the editor's keys does not wait for the
/// terminal to send the rest of a character it has half delivered.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_dropped_answer_does_not_hold_the_reader_while_the_terminal_has_half_a_character() {
    shellpkg::a_dropped_answer_does_not_wait_for_the_rest_of_a_character_the_terminal_has_half_delivered(PWSH);
}

/// KR-REQ-07.37: a history search goes on across a line accepted with the editor's
/// accept-and-get-next.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_history_search_goes_on_across_a_line_the_editor_accepts_and_gets_the_next_for() {
    shellpkg::a_history_search_goes_on_across_a_line_accepted_with_accept_and_get_next(PWSH);
}

/// KR-REQ-08.49: the reader does not report itself idle, which is where a fence is first proved,
/// before its editor has the terminal's reply to the question where the cursor is.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_reports_itself_idle_only_once_its_editor_has_the_cursors_reply() {
    shellpkg::a_reader_reports_itself_idle_only_once_its_editor_has_the_cursors_reply(PWSH);
}

/// KR-REQ-08.48, KR-REQ-08.49: the editor does not start its read until the worker has answered
/// the entry of the read, so the worker's hold on its answers is in place before the editor asks
/// where the cursor is.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_editor_does_not_start_its_read_until_the_worker_has_answered_its_entry() {
    shellpkg::the_editor_does_not_start_its_read_until_the_worker_has_answered_its_entry(PWSH);
}

/// KR-REQ-08.48, KR-REQ-08.49: the host's answers that are in the terminal's input when a read
/// begins are taken out of it before the editor asks where the cursor is.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn host_answers_in_the_terminal_when_a_read_begins_are_taken_out_before_the_editor_asks() {
    shellpkg::host_answers_in_the_terminal_when_a_read_begins_are_taken_out_before_the_editor_asks(
        PWSH,
    );
}

/// KR-REQ-08.48: the keys a person typed ahead of a read reach the editor whole and in order, with
/// the host's answers among them taken out.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn keys_typed_ahead_of_a_read_reach_the_editor_whole_and_in_order_among_the_hosts_answers() {
    shellpkg::keys_typed_ahead_of_a_read_reach_the_editor_whole_and_in_order_among_the_hosts_answers(
        PWSH,
    );
}

/// KR-REQ-08.48: a chord the person bound on an Escape runs when its keys were typed ahead of a read.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_chord_the_person_bound_on_an_escape_runs_when_it_was_typed_ahead_of_a_read() {
    shellpkg::a_chord_the_person_bound_on_an_escape_runs_when_it_was_typed_ahead_of_a_read(PWSH);
}

/// KR-REQ-08.48: a chord the person bound behind another key runs when its keys were typed ahead of a read.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_chord_the_person_bound_behind_another_key_runs_when_it_was_typed_ahead_of_a_read() {
    shellpkg::a_chord_the_person_bound_behind_another_key_runs_when_it_was_typed_ahead_of_a_read(
        PWSH,
    );
}

/// KR-REQ-08.48: a chord the person binds after the first prompt runs when it was typed ahead of a read.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_chord_the_person_binds_after_the_first_prompt_runs_when_it_was_typed_ahead_of_a_read() {
    shellpkg::a_chord_the_person_binds_after_the_first_prompt_runs_when_it_was_typed_ahead_of_a_read(
        PWSH,
    );
}

/// KR-REQ-08.48: an Escape the person binds alone after the first prompt leaves the keys behind it theirs.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn an_escape_the_person_binds_after_the_first_prompt_leaves_the_keys_behind_it_theirs() {
    shellpkg::an_escape_the_person_binds_after_the_first_prompt_leaves_the_keys_behind_it_theirs(
        PWSH,
    );
}

/// KR-REQ-08.48: the keys typed while the module asks the terminal for its settings are the person's own.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn keys_typed_while_the_module_asks_the_terminal_for_its_settings_are_the_persons_own() {
    shellpkg::keys_typed_while_the_module_asks_the_terminal_for_its_settings_are_the_persons_own(
        PWSH,
    );
}

/// KR-REQ-07.73: a program of the current directory is not run for an empty entry of the path.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_program_of_the_current_directory_is_not_run_for_an_empty_entry_of_the_path() {
    shellpkg::a_program_of_the_current_directory_is_not_run_for_an_empty_entry_of_the_path(PWSH);
}

/// KR-REQ-08.48: in the Windows edit mode the keys typed ahead of a read are the person's own.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn keys_typed_ahead_of_a_read_in_the_windows_edit_mode_are_the_persons_own() {
    shellpkg::keys_typed_ahead_of_a_read_in_the_windows_edit_mode_are_the_persons_own(PWSH);
}

/// KR-REQ-08.49: a read that the module queues no key for reports itself idle only once its editor
/// has the cursor's reply.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_read_with_no_key_of_the_modules_own_reports_idle_only_once_its_editor_has_the_cursors_reply() {
    shellpkg::a_read_with_no_key_of_the_modules_own_reports_idle_only_once_its_editor_has_the_cursors_reply(
        PWSH,
    );
}

/// KR-REQ-07.40: the module holds no secret bytes once the handshake is accepted.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_bootstrap_secret_is_cleared_once_the_handshake_is_accepted() {
    shellpkg::the_powershell_bootstrap_secret_is_cleared_once_the_handshake_is_accepted();
}

/// KR-REQ-07.40: the decoded secret is one byte array, and the clear reaches it.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_decoded_secret_is_one_byte_array_that_is_cleared() {
    shellpkg::the_powershell_secret_is_decoded_into_one_byte_array_that_is_cleared();
}

/// KR-REQ-07.37: an answer the bridge cannot decode leaves it unregistered.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn an_error_in_the_handshake_leaves_the_bridge_unregistered() {
    shellpkg::an_error_in_the_powershell_handshake_leaves_the_bridge_unregistered();
}

/// KR-REQ-07.37: a hello the worker refuses is reported to the person, with the reason the worker
/// gave.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_hello_the_worker_refuses_is_reported_to_the_person() {
    shellpkg::a_hello_the_worker_refuses_is_reported_to_the_person();
}

/// KR-REQ-08.48: the keys of an answer the module was reading when its read failed reach the editor.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_keys_of_an_answer_the_drain_was_reading_when_it_failed_reach_the_editor() {
    shellpkg::the_keys_of_an_answer_the_drain_was_reading_when_it_failed_reach_the_editor(PWSH);
}

/// KR-REQ-08.48: an answer behind one that was cut short is taken out before the editor starts.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn an_answer_behind_one_that_was_cut_short_is_taken_out_before_the_editor_starts() {
    shellpkg::an_answer_behind_one_that_was_cut_short_is_taken_out_before_the_editor_starts(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_offers_the_protocol_of_its_kind() {
    shellpkg::the_reader_offers_the_protocol_of_its_kind(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.85
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_handshake_declares_the_qualified_editor_and_the_module_tree_it_binds_into() {
    shellpkg::the_handshake_declares_the_packaged_reader(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_child_of_the_managed_root_shell_inherits_no_activation() {
    shellpkg::a_child_shell_has_nothing_to_activate_from(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_reports_its_boundaries_and_proves_its_own_queues() {
    shellpkg::the_reader_reports_its_boundaries_and_proves_its_own_state(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn an_eligible_gesture_under_a_fence_becomes_an_attributable_detach() {
    shellpkg::an_eligible_gesture_under_a_fence_is_an_attributable_detach(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn an_unattributable_gesture_is_consumed_with_one_hint_per_prompt() {
    shellpkg::an_unattributable_gesture_is_consumed_with_one_hint_per_prompt(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_detach_the_worker_refuses_is_consumed_with_the_hint() {
    shellpkg::a_refused_detach_is_consumed_with_the_hint(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn outside_the_detach_condition_the_state_handler_keeps_the_key() {
    shellpkg::the_detach_condition_excludes_what_the_corpus_names(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_launch_is_installed_and_accepted_on_the_reader_thread() {
    shellpkg::a_launch_is_installed_and_accepted_on_the_reader_thread(PWSH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_launch_is_quoted_for_its_own_shell_and_never_evaluated() {
    shellpkg::a_launch_is_quoted_for_its_own_shell_and_never_evaluated(PWSH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_named_command_runs_in_the_shells_directory_and_is_found_on_the_shells_path() {
    shellpkg::a_named_command_runs_in_the_shells_directory_and_is_found_on_the_shells_path(PWSH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn powershell_bypasses_a_shadowing_alias_or_function_and_types_the_full_path() {
    shellpkg::powershell_bypasses_a_shadowing_alias_or_function_and_types_the_full_path(PWSH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_program_that_names_no_application_has_no_line_in_powershell_and_the_press_is_a_draft_conflict()
{
    shellpkg::a_program_that_names_no_application_has_no_line_in_powershell_and_the_press_is_a_draft_conflict(
        PWSH,
    );
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_refuses_a_launch_its_own_state_does_not_match() {
    shellpkg::the_reader_refuses_a_launch_its_own_state_does_not_match(PWSH);
}

/// KR-REQ-23.38: the reader refuses a launch for another working directory and installs nothing.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_launch_for_another_working_directory_is_a_conflict_and_installs_nothing() {
    shellpkg::a_launch_for_another_working_directory_is_a_conflict_and_installs_nothing(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_revoked_launch_installs_nothing() {
    shellpkg::a_revoked_launch_installs_nothing(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_revocation_in_the_same_read_binds_its_launch_whichever_order_it_arrives_in() {
    shellpkg::a_revocation_in_the_same_read_binds_the_launch(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_reader_reports_itself_idle_so_a_withheld_fence_can_be_retried() {
    shellpkg::the_reader_reports_itself_idle(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_reader_that_reported_idle_reports_again_when_its_fence_is_withheld() {
    shellpkg::a_reader_reports_itself_idle_again_when_the_worker_withholds_a_fence(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_shell_whose_bridge_has_gone_still_consumes_an_eligible_gesture() {
    shellpkg::a_lost_bridge_does_not_restore_a_native_empty_prompt_end_of_file(PWSH);
}

/// KR-REQ-07.37
///
/// This editor runs a nested read of its own for each operation that waits for another key, and
/// nothing of this package's runs on the reader's thread while one is running, so it has no key
/// wait a takeover or a cancellation can end. What a cancellation does to a reader with nothing in
/// progress is this case; the takeover case the other packages have is not one of this editor's.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_cancellation_that_ends_nothing_leaves_the_next_sequence_alone() {
    shellpkg::a_cancellation_that_ends_nothing_leaves_the_next_sequence_alone(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn an_unbound_gesture_key_does_what_the_editor_does_with_an_unbound_key() {
    shellpkg::an_unbound_gesture_key_does_what_the_editor_does_with_an_unbound_key(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_key_that_promotes_a_changed_gesture_runs_what_was_bound_to_it() {
    shellpkg::the_key_that_promotes_a_changed_gesture_runs_what_was_bound_to_it(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73, `psreadline-chord-gesture`
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_configured_chord_detaches_and_any_other_key_is_the_editors_own() {
    shellpkg::the_configured_chord_carries_the_detach_and_any_other_key_is_the_editors_own(PWSH);
}

/// KR-REQ-07.37
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_launch_read_before_the_editors_read_starts_is_refused_whatever_the_buffer_says() {
    shellpkg::a_launch_is_refused_while_the_editor_is_not_reading(PWSH);
}

/// KR-REQ-12.07, KR-REQ-07.45
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn an_interactive_command_asks_once_before_it_starts_and_a_bypass_runs_it_as_typed() {
    shellpkg::an_interactive_command_asks_once_and_runs_as_typed(PWSH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_command_that_is_not_the_whole_of_its_line_never_asks_and_a_lone_native_command_does() {
    shellpkg::forms_the_root_shell_does_not_start_itself_never_ask(PWSH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_path_as_the_name_runs_as_typed_and_asks_nothing() {
    shellpkg::an_absolute_path_invocation_runs_as_typed(PWSH);
}

/// KR-REQ-07.34, KR-REQ-07.35
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn frames_that_arrive_while_a_command_waits_reach_the_reader_once() {
    shellpkg::frames_that_arrive_while_a_command_waits_reach_the_reader_once(PWSH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_worker_that_does_not_answer_leaves_the_command_as_typed_after_the_deadline() {
    shellpkg::an_unanswered_question_runs_the_command_as_typed_after_the_deadline(PWSH);
}

/// KR-REQ-12.07, KR-REQ-07.45
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_backend_runs_the_command_through_the_launcher_it_names() {
    shellpkg::a_backend_runs_the_command_through_the_launcher_it_names(PWSH);
}

/// KR-REQ-12.07, KR-REQ-07.45
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_name_the_person_defined_runs_as_defined_and_the_worker_is_never_asked_about_it() {
    shellpkg::a_name_the_person_has_defined_is_never_asked_about(PWSH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_handler_the_person_runs_after_the_search_is_asked_once_and_chooses_the_command() {
    shellpkg::a_handler_the_person_runs_after_the_search_is_asked_once_and_chooses_the_command(
        PWSH,
    );
}

/// KR-REQ-01.06, KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_program_the_worker_does_not_take_leaves_the_status_it_left() {
    shellpkg::a_program_the_worker_does_not_take_leaves_the_status_it_left(PWSH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_command_a_later_handler_replaces_leaves_the_status_of_what_ran() {
    shellpkg::a_command_a_later_handler_replaces_leaves_the_status_of_what_ran(PWSH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_launcher_that_cannot_start_runs_the_program_once_and_one_that_fails_is_not_followed() {
    shellpkg::a_launcher_that_cannot_start_runs_the_program_once_and_one_that_fails_is_not_followed(
        PWSH,
    );
}

/// KR-REQ-25.05
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn each_line_reports_its_command_block_with_status_duration_and_directory() {
    shellpkg::each_line_reports_its_block_with_status_duration_and_directory(PWSH);
}

/// KR-REQ-07.84
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_line_exports_the_capability_minted_for_it_and_no_other() {
    shellpkg::a_line_exports_the_capability_minted_for_it(PWSH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_entry_points_answer_by_origin_and_never_fail() {
    shellpkg::the_entry_points_answer_by_origin_and_never_fail(PWSH);
}

/// KR-REQ-25.05
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_line_reports_the_status_the_shell_would_show() {
    shellpkg::a_line_reports_the_status_the_shell_would_show(PWSH);
}

/// KR-REQ-25.05
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_block_reports_the_file_system_directory() {
    shellpkg::a_block_reports_the_file_system_directory(PWSH);
}

/// KR-REQ-12.07, KR-REQ-25.05
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_launcher_leaves_its_exit_status_as_the_lines() {
    shellpkg::a_launcher_leaves_its_exit_status_as_the_lines(PWSH);
}

/// KR-REQ-07.84, KR-REQ-25.05
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_prompt_a_line_opens_keeps_the_lines_block_and_capability() {
    shellpkg::a_prompt_a_line_opens_keeps_the_lines_block_and_capability(PWSH);
}

/// KR-REQ-07.84
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_cancellation_during_an_unanswered_acceptance_leaves_the_prompt_working() {
    shellpkg::a_cancellation_during_an_unanswered_acceptance_leaves_the_prompt_working(PWSH);
}

/// KR-REQ-07.73: the gesture follows the terminal's own end-of-file character. This editor's host
/// puts the terminal's settings back after every command, so a character the person changes from
/// inside the shell does not last, and the reader announces the one the terminal started with: a
/// moved gesture takes the key it names, and a terminal with none has no gesture.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_gesture_follows_the_end_of_file_character_the_terminal_started_with() {
    shellpkg::the_gesture_a_terminal_starts_with_is_the_one_the_reader_announces(PWSH);
}

/// The editors this suite stands in for the real one with: each is a .NET type with the two fields
/// the module reads its queue from and the read of the next key it takes a host's answer out of the
/// keys with, or something short of that.
///
/// `live` is what the qualified editor looks like from the module's side: a static instance whose
/// queue holds two keys. The others each leave out one thing a fence rests on, and each was
/// accepted by a check that only asked whether the two fields existed.
const STAND_IN_EDITORS: &str = r#"
using System.Collections.Generic;
public class KrKey { public char KeyChar = 'x'; public System.ConsoleKeyInfo AsConsoleKeyInfo() { return new System.ConsoleKeyInfo('x', System.ConsoleKey.X, false, false, false); } }
public class KrEditorLive { private static KrEditorLive _singleton = new KrEditorLive(); private Queue<object> _queuedKeys = new Queue<object>(new object[] { 1, 2 }); private static KrKey ReadKey() { return new KrKey(); } }
public class KrEditorNoKeyRead { private static KrEditorNoKeyRead _singleton = new KrEditorNoKeyRead(); private Queue<object> _queuedKeys = new Queue<object>(new object[] { 1, 2 }); }
public class KrEditorKeyOfNoUse { private static KrEditorKeyOfNoUse _singleton = new KrEditorKeyOfNoUse(); private Queue<object> _queuedKeys = new Queue<object>(new object[] { 1, 2 }); private static object ReadKey() { return null; } }
public class KrEditorRenamed { private static KrEditorRenamed _singleton = new KrEditorRenamed(); private Queue<object> _pendingKeys = new Queue<object>(); }
public class KrEditorNoInstance { private static KrEditorNoInstance _singleton = null; private Queue<object> _queuedKeys = new Queue<object>(); }
public class KrEditorNoQueue { private static KrEditorNoQueue _singleton = new KrEditorNoQueue(); private Queue<object> _queuedKeys = null; }
public class KrEditorNotAQueue { private static KrEditorNotAQueue _singleton = new KrEditorNotAQueue(); private string _queuedKeys = "none"; }
"#;

/// KR-REQ-07.85: the package qualifies an editor only when the queue a fence rests on answers and
/// the read of the next key a host's answer is dropped with can be called.
///
/// A check that the queue's two fields exist accepts an editor whose instance is not made yet,
/// whose queue is null or whose field holds something that is not a queue, and the reader would then
/// report every queue clear because it read nothing. The module reads the live queue instead, through
/// the function a fence reads it with. An editor with a queue and no read of the next key is refused
/// by name, because the module could not take a host's answer out of its keys and would leave it in
/// the line. Each stand-in editor here is put in the module's place in turn, and the control is the
/// editor the package was qualified against, which the module read before any of them was.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_package_refuses_an_editor_whose_key_queue_it_cannot_read() {
    let package = shellpkg::Package::built(PWSH);
    let directory = package.directory();
    let module = directory
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module '{module}'; \
         Add-Type -IgnoreWarnings -WarningAction SilentlyContinue -TypeDefinition @'{STAND_IN_EDITORS}'@; \
         $module = Get-Module KalaReach.ShellBridge; \
         $real = & $module {{ @{{ Reason = (Test-KrQualifiedEditor).Reason; Keys = Get-KrQueuedKeys }} }}; \
         Write-Output \"kr-queue[real]=[$($real.Reason)] keys=[$($real.Keys)]\"; \
         foreach ($name in 'KrEditorLive', 'KrEditorNoKeyRead', 'KrEditorKeyOfNoUse', 'KrEditorRenamed', 'KrEditorNoInstance', 'KrEditorNoQueue', 'KrEditorNotAQueue') {{ \
             $answer = & $module {{ param($editor) \
                 $script:SingletonField = $null; $script:QueuedKeysField = $null; $script:KeyReadMethod = $null; $script:Rl = $editor; \
                 @{{ Reason = (Test-KrQualifiedEditor).Reason; Keys = Get-KrQueuedKeys }} }} ([type]$name); \
             Write-Output \"kr-queue[$name]=[$($answer.Reason)] keys=[$($answer.Keys)]\" \
         }}"
    );
    let asked = package
        .command()
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env_remove("KR_SHELL_BRIDGE")
        .env_remove("KR_SHELL_BRIDGE_SECRET")
        .env_remove("KR_SESSION")
        .output()
        .expect("the package's host runs");
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    let told = String::from_utf8_lossy(&asked.stderr);
    let answer = |name: &str| -> (String, String) {
        let line = said
            .lines()
            .find_map(|line| line.strip_prefix(&format!("kr-queue[{name}]=[")))
            .unwrap_or_else(|| panic!("the module said nothing about {name}:\n{said}\n{told}"));
        let (reason, keys) = line.split_once("] keys=[").expect("the answer's shape");
        (reason.to_owned(), keys.trim_end_matches(']').to_owned())
    };

    assert_eq!(
        answer("real"),
        (String::new(), "0".to_owned()),
        "the editor the package was qualified against reads as an empty queue and is accepted"
    );
    assert_eq!(
        answer("KrEditorLive"),
        (String::new(), "2".to_owned()),
        "an editor whose queue answers is read for what it holds, not for whether it has fields"
    );
    for stand_in in ["KrEditorNoKeyRead", "KrEditorKeyOfNoUse"] {
        assert_eq!(
            answer(stand_in),
            ("psreadline_key_read_unreadable".to_owned(), "2".to_owned()),
            "{stand_in} has no read of the next key the module can use, and was qualified: a host's answer would reach its line"
        );
    }
    for stand_in in [
        "KrEditorRenamed",
        "KrEditorNoInstance",
        "KrEditorNoQueue",
        "KrEditorNotAQueue",
    ] {
        assert_eq!(
            answer(stand_in),
            ("psreadline_queue_unreadable".to_owned(), "0".to_owned()),
            "{stand_in} keeps no queue the module can read, and the package qualified it anyway"
        );
    }
}

/// KR-REQ-07.87: the package qualifies an editor only inside the versions it was qualified against,
/// and names the refusal when it is outside them.
///
/// The range runs from 2.3.4 to below 3.0.0, compared as the editor's four-part version, which has
/// no pre-release part: the pre-release of a version reads as that version, so a pre-release of
/// 3.0.0 is refused and one of 2.3.4 is not. A version inside the range gets past this check and is
/// then judged against the editor the package published; the real editor is the one installed
/// here, so each version is put in the place of what the module reads the editor's version from,
/// and the version of the editor itself is the control that is accepted whole. The refusal is
/// `psreadline_version_unqualified` for every version outside the range, and never for one inside.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_package_refuses_an_editor_version_outside_the_range_it_was_qualified_against() {
    let package = shellpkg::Package::built(PWSH);
    let module = package
        .directory()
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    // The table below is drawn around these two bounds, so a package qualified over another range
    // is a reason to redraw it and not a reason for a silent pass.
    let qualified = &package.record["qualified"];
    assert_eq!(
        (
            qualified["psreadline_from"].as_str(),
            qualified["psreadline_before"].as_str()
        ),
        (Some("2.3.4"), Some("3.0.0")),
        "the package was qualified over another range of editor versions than this case draws"
    );
    let real = qualified["psreadline_found"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let versions = [
        "1.2.3",
        "2.3.3",
        "2.3.3.65535",
        "2.3.4",
        "2.3.4.1",
        "2.9.9.9",
        "3.0.0",
        "3.0.0.1",
        "3.1.0",
        "10.0.0",
    ];
    let listed = versions
        .iter()
        .map(|version| format!("'{version}'"))
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module PSReadLine; Import-Module '{module}'; \
         $module = Get-Module KalaReach.ShellBridge; \
         $control = & $module {{ (Test-KrQualifiedEditor).Reason }}; \
         Write-Output \"kr-version[real]=[$control]\"; \
         foreach ($v in @({listed})) {{ \
             $reason = & $module {{ param($v) \
                 $script:ShadowVersion = $v; \
                 Set-Item function:script:Get-KrPSReadLineVersion -Value {{ [version]$script:ShadowVersion }}; \
                 (Test-KrQualifiedEditor).Reason }} $v; \
             Write-Output \"kr-version[$v]=[$reason]\" }}"
    );
    let asked = package.ask(&script);
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    let told = String::from_utf8_lossy(&asked.stderr);
    let reason = |name: &str| -> String {
        said.lines()
            .find_map(|line| line.strip_prefix(&format!("kr-version[{name}]=[")))
            .unwrap_or_else(|| panic!("the module said nothing about {name}:\n{said}\n{told}"))
            .trim_end_matches(']')
            .to_owned()
    };

    assert_eq!(
        reason("real"),
        "",
        "the editor the package was qualified against ({real}) is accepted whole"
    );
    for version in versions {
        let outside = matches!(
            version,
            "1.2.3" | "2.3.3" | "2.3.3.65535" | "3.0.0" | "3.0.0.1" | "3.1.0" | "10.0.0"
        );
        let found = reason(version);
        if version == real {
            assert_eq!(
                found, "",
                "PSReadLine {version} is the editor the package was qualified against and is accepted whole"
            );
        } else if outside {
            assert_eq!(
                found, "psreadline_version_unqualified",
                "PSReadLine {version} is outside the qualified range and was not refused for it"
            );
        } else {
            assert_ne!(
                found, "psreadline_version_unqualified",
                "PSReadLine {version} is inside the qualified range and was refused as outside it"
            );
            assert_eq!(
                found, "psreadline_not_the_qualified_editor",
                "PSReadLine {version} is inside the range, so it is judged against the published editor"
            );
        }
    }
}

/// What the module's two waits are asked while the time of day is set under them. The module's
/// handshake wait and its send deadline are each read from one clock, and the probe puts a clock
/// of its own in the place of each: the monotonic one moves only when the probe moves it, and the
/// time of day is set an hour forward or back at the moment the probe chooses. Nothing in it waits
/// for time to pass, so the verdict is what the module does with the two clocks and not how long
/// the probe took.
const CLOCK_PROBE: &str = r#"
$ErrorActionPreference = 'Stop'
Import-Module $env:KR_PROBE_MODULE
$module = Get-Module KalaReach.ShellBridge

# The handshake wait, with the time of day set while the worker's answer is awaited. The answer is
# on the endpoint at the second look, so it is taken unless the wait is over by then. Set forward,
# the wait has not run out, because no time has passed on the clock that only goes forward. Set
# back, the wait has run out, because the clock that only goes forward has passed its length.
foreach ($scenario in 'set-forward', 'set-back') {
    $answer = & $module {
        param($scenario)
        $script:Probe = @{ Wall = [uint64]1700000000000; Tick = [uint64]60000; Looks = 0; Scenario = $scenario }
        $body = ConvertTo-KrCbor @{ handshake = @{ accepted = @{} } }
        $framed = [byte[]]::new($body.Length + 4)
        $framed[3] = [byte]$body.Length
        [Array]::Copy($body, 0, $framed, 4, $body.Length)
        $script:Probe.Frame = $framed
        Set-Item function:script:Get-KrNowMs -Value { $script:Probe.Wall }
        Set-Item function:script:Get-KrTickMs -Value { $script:Probe.Tick }
        Set-Item function:script:Receive-KrAvailable -Value {
            $script:Probe.Looks++
            if ($script:Probe.Looks -eq 1) {
                if ($script:Probe.Scenario -eq 'set-forward') {
                    $script:Probe.Wall += 3600000
                } else {
                    $script:Probe.Wall -= 3600000
                    $script:Probe.Tick += (Get-KrHandshakeWaitMs) + 1
                }
            } elseif ($script:Probe.Looks -eq 2) {
                $script:Kr.Incoming.AddRange($script:Probe.Frame)
            } else {
                return $false
            }
            $true
        }
        $script:Kr.Socket = [object]::new()
        $script:Kr.Incoming.Clear()
        $verdict = @(Wait-KrHandshake)[-1]
        "$verdict looks=$($script:Probe.Looks)"
    } $scenario
    Write-Output "kr-clock[handshake $scenario]=[$answer]"
}

# The send deadline, with the time of day set under a send that waits for room in a full socket.
# Each look at the clock that only goes forward is 700 ms after the one before, and each look sets
# the time of day an hour one way or the other; a look at the time of day moves it an hour forward.
$directory = Join-Path ([System.IO.Path]::GetTempPath()) ("kr-send-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $directory | Out-Null
$endpoint = [System.Net.Sockets.UnixDomainSocketEndPoint]::new((Join-Path $directory 's'))
$listener = [System.Net.Sockets.Socket]::new('Unix', 'Stream', 'Unspecified')
$listener.Bind($endpoint)
$listener.Listen(1)
$client = [System.Net.Sockets.Socket]::new('Unix', 'Stream', 'Unspecified')
$client.Connect($endpoint)
$peer = $listener.Accept()
$client.Blocking = $false
try {
    $answer = & $module {
        param($client)
        $script:Probe = @{ Wall = [uint64]1700000000000; Tick = [uint64]60000; Reads = 0; First = [uint64]0; Looks = 0 }
        # A send that reads either clock more than a hundred times has not given up, whichever
        # clock it reads, and the probe says so instead of waiting on a socket that nobody reads.
        # The time of day is an hour later at every look at it.
        Set-Item function:script:Get-KrNowMs -Value {
            if (++$script:Probe.Looks -gt 100) { throw 'the send did not give up' }
            $script:Probe.Wall += 3600000
            $script:Probe.Wall
        }
        Set-Item function:script:Get-KrTickMs -Value {
            if (++$script:Probe.Looks -gt 100) { throw 'the send did not give up' }
            $script:Probe.Reads++
            if ($script:Probe.Reads -eq 1) { $script:Probe.First = $script:Probe.Tick }
            else { $script:Probe.Tick += 700 }
            if ($script:Probe.Reads % 2 -eq 0) { $script:Probe.Wall += 3600000 } else { $script:Probe.Wall -= 3600000 }
            $script:Probe.Tick
        }
        $script:Kr.Socket = $client
        $sent = Send-KrBytes ([byte[]]::new(16777216))
        "$sent after=$($script:Probe.Tick - $script:Probe.First) reads=$($script:Probe.Reads)"
    } $client
    Write-Output "kr-clock[send]=[$answer]"
} finally {
    $peer.Dispose()
    $listener.Dispose()
    Remove-Item -Recurse -Force $directory
}
"#;

/// What the module makes of a refusal that is on the endpoint together with the end of the
/// connection, as the worker leaves them: it writes the refusal and drops the connection. Both are
/// there before the module first looks, so the probe does not depend on how the two arrive.
const REFUSAL_PROBE: &str = r#"
$ErrorActionPreference = 'Stop'
Import-Module $env:KR_PROBE_MODULE
$module = Get-Module KalaReach.ShellBridge

$directory = Join-Path ([System.IO.Path]::GetTempPath()) ("kr-refused-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Path $directory | Out-Null
$endpoint = [System.Net.Sockets.UnixDomainSocketEndPoint]::new((Join-Path $directory 's'))
$listener = [System.Net.Sockets.Socket]::new('Unix', 'Stream', 'Unspecified')
$listener.Bind($endpoint)
$listener.Listen(1)
$client = [System.Net.Sockets.Socket]::new('Unix', 'Stream', 'Unspecified')
$client.Connect($endpoint)
$peer = $listener.Accept()
$client.Blocking = $false
try {
    $body = & $module {
        ConvertTo-KrCbor @{
            handshake = @{
                refused = @{
                    reason = 'process_mismatch'
                    error  = @{ code = 'PERMISSION_DENIED'; message = 'the connecting process is not the root shell this session started' }
                }
            }
        }
    }
    $framed = [byte[]]::new($body.Length + 4)
    $framed[2] = [byte](($body.Length -shr 8) -band 0xFF)
    $framed[3] = [byte]($body.Length -band 0xFF)
    [Array]::Copy($body, 0, $framed, 4, $body.Length)
    $null = $peer.Send($framed)
    $peer.Shutdown([System.Net.Sockets.SocketShutdown]::Both)
    $peer.Dispose()
    $answer = & $module {
        param($client)
        $script:Kr.Socket = $client
        $script:Kr.Incoming.Clear()
        $verdict = @(Wait-KrHandshake)[-1]
        "$verdict"
    } $client
    Write-Output "kr-refusal[verdict]=[$answer]"
} finally {
    $client.Dispose()
    $listener.Dispose()
    Remove-Item -Recurse -Force $directory
}
"#;

/// A refusal the worker writes with the end of its connection is read before the end, and the
/// person is told why the hello was refused.
///
/// The probe is [`REFUSAL_PROBE`]. A module that reads the end of the connection in the same look
/// as the refusal discards the refusal with the connection, and the shell starts without its
/// integration and without a word.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_refusal_the_worker_writes_with_the_end_of_its_connection_is_read_before_the_end() {
    let package = shellpkg::Package::built(PWSH);
    let module = package
        .directory()
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1");
    let scratch = tempfile::tempdir().expect("a directory on the internal disk");
    let probe = scratch.path().join("refusal-probe.ps1");
    std::fs::write(&probe, REFUSAL_PROBE).expect("the probe is written");
    let asked = package
        .command()
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(&probe)
        .env("KR_PROBE_MODULE", &module)
        .env_remove("KR_SHELL_BRIDGE")
        .env_remove("KR_SHELL_BRIDGE_SECRET")
        .env_remove("KR_SESSION")
        .env_remove("KR_SHELL_BRIDGE_HANDSHAKE_WAIT_MS")
        .output()
        .expect("the package's host runs");
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    let told = String::from_utf8_lossy(&asked.stderr).into_owned();
    assert!(
        said.contains("kr-refusal[verdict]=[False]"),
        "the handshake wait did not end as refused:\n{said}\n{told}"
    );
    assert!(
        told.contains("process_mismatch"),
        "the person was not told why the hello was refused:\n{said}\n{told}"
    );
}

/// The module measures its handshake wait and its send deadline on a clock that only goes forward,
/// so setting the time of day neither shortens nor lengthens either.
///
/// The probe is [`CLOCK_PROBE`]. A handshake wait read from the time of day gives up on an answer
/// that is a moment away when the time of day is set an hour forward, and waits on past its length
/// when it is set an hour back. The send gives up once the clock that only goes forward has passed
/// two seconds, however the time of day was set while it waited for room in a socket that nobody
/// reads.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_bridges_waits_are_measured_on_a_clock_that_only_goes_forward() {
    let package = shellpkg::Package::built(PWSH);
    let module = package
        .directory()
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1");
    let scratch = tempfile::tempdir().expect("a directory on the internal disk");
    let probe = scratch.path().join("clock-probe.ps1");
    std::fs::write(&probe, CLOCK_PROBE).expect("the probe is written");
    let asked = package
        .command()
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(&probe)
        .env("KR_PROBE_MODULE", &module)
        .env_remove("KR_SHELL_BRIDGE")
        .env_remove("KR_SHELL_BRIDGE_SECRET")
        .env_remove("KR_SESSION")
        .env_remove("KR_SHELL_BRIDGE_HANDSHAKE_WAIT_MS")
        .output()
        .expect("the package's host runs");
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    let told = String::from_utf8_lossy(&asked.stderr);
    let answer = |name: &str| -> String {
        said.lines()
            .find_map(|line| line.strip_prefix(&format!("kr-clock[{name}]=[")))
            .unwrap_or_else(|| panic!("the probe said nothing about {name}:\n{said}\n{told}"))
            .trim_end_matches(']')
            .to_owned()
    };

    assert!(
        answer("handshake set-forward").starts_with("True "),
        "a time of day set an hour forward ended a handshake wait that no time had passed on: {}",
        answer("handshake set-forward")
    );
    assert!(
        answer("handshake set-back").starts_with("False "),
        "a time of day set an hour back kept a handshake wait going past its length: {}",
        answer("handshake set-back")
    );
    let send = answer("send");
    let (after, reads) = send
        .strip_prefix("False after=")
        .and_then(|rest| rest.split_once(" reads="))
        .unwrap_or_else(|| panic!("the send did not give up on a socket nobody reads: {send}"));
    let after: u64 = after
        .parse()
        .expect("the probe says how far the clock had moved");
    assert!(
        (2001..=2700).contains(&after),
        "the send gave up {after} ms into its two seconds on the clock that only goes forward, \
         after {reads} looks at it, with the time of day set under it"
    );
}

/// KR-REQ-08.49: the package qualifies a runtime only when the reader it counts unread input in
/// can be read.
///
/// A fence counts what the runtime has read from the terminal and not handed to the editor. A
/// runtime that keeps that reader where the module cannot find it would be read as holding nothing,
/// and the fence would say the terminal's input was drained because the module saw none. The module
/// refuses such a runtime, as it refuses an editor whose queue it cannot read. The stand-in is the
/// module's own lookup of the reader finding none, and the control is the runtime the package was
/// qualified against.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_package_refuses_a_runtime_whose_reader_of_the_terminal_it_cannot_read() {
    let package = shellpkg::Package::built(PWSH);
    let directory = package.directory();
    let module = directory
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module '{module}'; \
         $module = Get-Module KalaReach.ShellBridge; \
         $real = & $module {{ (Test-KrQualifiedEditor).Reason }}; \
         Write-Output \"kr-runtime[real]=[$real]\"; \
         $none = [scriptblock]::Create('$null'); \
         $absent = & $module {{ param($none) \
             Set-Item function:script:Get-KrRuntimeReader -Value $none; \
             (Test-KrQualifiedEditor).Reason }} $none; \
         Write-Output \"kr-runtime[absent]=[$absent]\""
    );
    let asked = package.ask(&script);
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    let told = String::from_utf8_lossy(&asked.stderr);
    let reason = |name: &str| -> String {
        said.lines()
            .find_map(|line| line.strip_prefix(&format!("kr-runtime[{name}]=[")))
            .unwrap_or_else(|| panic!("the module said nothing about {name}:\n{said}\n{told}"))
            .trim_end_matches(']')
            .to_owned()
    };

    assert_eq!(
        reason("real"),
        "",
        "the runtime the package was qualified against is accepted"
    );
    assert_eq!(
        reason("absent"),
        "runtime_reader_unreadable",
        "a runtime whose reader of the terminal cannot be found is refused by name"
    );
}

/// KR-REQ-07.85: what the module takes for the editor's own read-line function is decided against
/// the editor's own file, never against anything a profile that ran first could have changed.
///
/// Each case is a host of its own. The first function is the editor's as the module finds it, and
/// whether it is the editor's is asked of the text the editor's file defines it with. A person's
/// function put in its place inside the editor's module scope and exported before the module loads
/// is not the editor's, and is not made one by being what was there first; the editor imported
/// again puts the real one back, and that is. A function whose text differs from the editor's by a
/// character that is not seen, a soft hyphen, is not the editor's either: the comparison is
/// ordinal, where a culture-aware one passes it. The control is the editor itself.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_editors_read_line_function_is_judged_against_the_editors_own_file() {
    let replace = r#"& (Get-Module PSReadLine) { Set-Item function:script:PSConsoleHostReadLine -Value { 'person' } };
           Import-Module PSReadLine;"#;
    let soft_hyphen = r#"$text = (Get-Module PSReadLine).ExportedFunctions['PSConsoleHostReadLine'].ScriptBlock.ToString();
           $at = $text.IndexOf('$lastRunStatus');
           if ($at -lt 0) { throw 'the editor keeps no $lastRunStatus to put a character before' };
           $text = $text.Insert($at, [string][char]0x00AD);
           & (Get-Module PSReadLine) { param($text) Set-Item function:script:PSConsoleHostReadLine -Value ([scriptblock]::Create($text)) } $text;
           Import-Module PSReadLine;"#;
    let package = shellpkg::Package::built(PWSH);
    let directory = package.directory();
    let module = directory
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    let asked = |before: &str, after: &str| -> String {
        let script = format!(
            "$ErrorActionPreference = 'Stop'; Import-Module PSReadLine; {before} \
             Import-Module '{module}'; $module = Get-Module KalaReach.ShellBridge; \
             {after}"
        );
        let output = package
            .command()
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .env_remove("KR_SHELL_BRIDGE")
            .env_remove("KR_SHELL_BRIDGE_SECRET")
            .env_remove("KR_SESSION")
            .output()
            .expect("the package's host runs");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "the host ended with {:?}:\n{said}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        said
    };
    // Put in front of what is there, the way the module does when it loads, and ask whether what
    // it went in front of is the editor's.
    let inner = "& $module { Install-KrReadLineWrapper; Write-Output \"kr-key[inner]=[$(Test-KrInnerReadLine)]\" };";
    let current = "$f = (Get-Command PSConsoleHostReadLine -CommandType Function).ScriptBlock; \
         Write-Output \"kr-key[now]=[$(& $module { param($f) Test-KrEditorsReadLine $f } $f)]\"";

    let control = asked("", inner);
    assert_eq!(
        said(&control, "inner"),
        "True",
        "the editor itself is the editor's: {control}"
    );

    // Replaced before the module loads: what the module finds first is somebody else's.
    let replaced = asked(replace, inner);
    assert_eq!(
        said(&replaced, "inner"),
        "False",
        "a function put in the editor's place before the module loaded was taken for the editor's: {replaced}"
    );
    // The editor imported again puts the real function back, and the module goes in front of that.
    let restored = asked(
        replace,
        &format!(
            "{inner} Import-Module PSReadLine -Force; & $module {{ Install-KrReadLineWrapper; \
             Write-Output \"kr-key[again]=[$(Test-KrInnerReadLine)]\" }};"
        ),
    );
    assert_eq!(
        said(&restored, "again"),
        "True",
        "the editor's own function, put back, was refused: {restored}"
    );

    // A character nobody sees: the function the module went in front of was the editor's, and what
    // a profile puts in its place afterwards is not, whatever a culture-aware comparison says.
    let hyphen = asked("", &format!("{inner} {soft_hyphen} {current}"));
    assert_eq!(
        said(&hyphen, "now"),
        "False",
        "a function that differs from the editor's by a soft hyphen was taken for the editor's: {hyphen}"
    );
    // The control for it: the editor's own function, imported again, is still the editor's.
    let again = asked(
        "",
        &format!("{inner} Import-Module PSReadLine -Force; {current}"),
    );
    assert_eq!(
        said(&again, "now"),
        "True",
        "the editor imported again was refused: {again}"
    );
}

/// Runs a script in a host of its own with the package's module imported, and returns what it
/// printed.
///
/// The script is given the module as `$module`, and reaches the module's own functions through it.
/// The host is one the editor has no terminal for, so a script drives the module's binding
/// functions and reads the editor's own table back, which is all these cases need.
fn in_the_package_host(script: &str) -> String {
    let package = shellpkg::Package::built(PWSH);
    let directory = package.directory();
    let module = directory
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module '{module}'; \
         $module = Get-Module KalaReach.ShellBridge; {script}"
    );
    let asked = package.ask(&script);
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    let told = String::from_utf8_lossy(&asked.stderr);
    assert!(
        asked.status.success(),
        "the host ended with {:?}:\n{said}\n{told}",
        asked.status
    );
    said
}

/// Returns one line a script printed as `kr-key[name]=[value]`.
fn said(output: &str, name: &str) -> String {
    let prefix = format!("kr-key[{name}]=[");
    output
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("the script said nothing about {name}:\n{output}"))
        .strip_suffix(']')
        .expect("the line's shape")
        .to_owned()
}

/// KR-REQ-08.48: the chords the module drops a host's answer with are bound in the Emacs edit mode,
/// where nothing is bound on them, and nowhere else.
///
/// The Vi and Windows modes bind Escape alone, to the operation that leaves insert mode and the one
/// that reverts the line, and a binding of a chord that begins with Escape would make the editor wait
/// for a second key before it ran either. So those modes get no chord and keep Escape's own
/// operation. A chord the person has bound is left as it is, and so is one they bind after the
/// module's, when the module goes.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_chords_that_drop_a_hosts_answer_are_bound_in_the_emacs_mode_and_never_over_the_persons() {
    let emacs = in_the_package_host(
        r#"Set-PSReadLineOption -EditMode Emacs;
           Set-PSReadLineKeyHandler -Chord 'Escape,]' -ScriptBlock { 'theirs' };
           $bound = & $module { $script:Hooks.Replies = @(Install-KrReplyHandlers); $script:Hooks.Replies };
           function Show-KrChords {
               foreach ($chord in 'Escape,[', 'Escape,]', 'Escape,P') {
                   $held = Get-PSReadLineKeyHandler -Chord $chord | Where-Object { $_.Key -ceq $chord };
                   if ($held) { "$chord=$($held.Function)" }
               }
           };
           Write-Output "kr-key[bound]=[$((@('Escape,[', 'Escape,]', 'Escape,P') | Where-Object { @($bound) -contains $_ }) -join ' ')]";
           Write-Output "kr-key[held]=[$(@(Show-KrChords) -join ' ')]";
           Set-PSReadLineKeyHandler -Chord 'Escape,P' -ScriptBlock { 'theirs since' };
           & $module { Restore-KrReplyHandlers };
           Write-Output "kr-key[after]=[$(@(Show-KrChords) -join ' ')]""#,
    );
    assert_eq!(
        said(&emacs, "bound"),
        "Escape,[ Escape,P",
        "the module did not bind the chords nothing was bound on, or bound one the person had:\n{emacs}"
    );
    assert_eq!(
        said(&emacs, "held"),
        "Escape,[=KalaReachReply Escape,]=CustomAction Escape,P=KalaReachReply",
        "the editor does not hold the chords the module says it bound, or lost the person's:\n{emacs}"
    );
    assert_eq!(
        said(&emacs, "after"),
        "Escape,]=CustomAction Escape,P=CustomAction",
        "taking the module's chords off took off one that is the person's, or left one that is not:\n{emacs}"
    );

    for (mode, operation) in [("Vi", "ViCommandMode"), ("Windows", "RevertLine")] {
        let other = in_the_package_host(&format!(
            r#"Set-PSReadLineOption -EditMode {mode};
               $bound = & $module {{ Install-KrReplyHandlers }};
               $escape = Get-PSReadLineKeyHandler -Chord 'Escape' | Where-Object {{ $_.Key -ceq 'Escape' }};
               Write-Output "kr-key[bound]=[$(@($bound).Count)]";
               Write-Output "kr-key[escape]=[$($escape.Function)]""#
        ));
        assert_eq!(
            said(&other, "bound"),
            "0",
            "the module bound a chord that begins with Escape in the {mode} edit mode:\n{other}"
        );
        assert_eq!(
            said(&other, "escape"),
            operation,
            "Escape alone is no longer the {mode} edit mode's own operation:\n{other}"
        );
    }
}

/// KR-REQ-08.49: the key the module queues for itself when a read starts is bound in every edit mode,
/// where nothing is bound on it, and it is queued once for the read; where the person has bound it the
/// module binds nothing and queues nothing.
///
/// The key is what keeps the editor's queue from being clear until the editor has started, so a read
/// that cannot queue it reports itself idle at once, as the module did before. A person's binding of
/// the key is theirs, whether it stood there before the module's or came after it, and stays when the
/// module's goes.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_key_the_module_queues_when_a_read_starts_is_bound_in_every_edit_mode_and_never_over_the_persons()
 {
    for mode in ["Emacs", "Vi", "Windows"] {
        let own = in_the_package_host(&format!(
            r#"Set-PSReadLineOption -EditMode {mode};
               function Show-KrStart {{ Get-PSReadLineKeyHandler -Bound | Where-Object {{ $_.Key -ceq 'Ctrl+Alt+F24' }} }};
               $bound = & $module {{ $script:Hooks.Start = Install-KrStartHandler; $script:Hooks.Start }};
               $held = Show-KrStart;
               $before = & $module {{ Get-KrQueuedKeys }};
               $queued = & $module {{ Add-KrStartKey }};
               $after = & $module {{ Get-KrQueuedKeys }};
               & $module {{ Restore-KrStartHandler }};
               Write-Output "kr-key[bound]=[$bound]";
               Write-Output "kr-key[held]=[$($held.Function)]";
               Write-Output "kr-key[queued]=[$queued $($after - $before)]";
               Write-Output "kr-key[after]=[$(@(Show-KrStart).Count)]""#
        ));
        assert_eq!(
            said(&own, "bound"),
            "True",
            "the module bound nothing on the key in the {mode} edit mode:\n{own}"
        );
        assert_eq!(
            said(&own, "held"),
            "KalaReachStart",
            "the editor does not hold the module's binding of the key in the {mode} edit mode:\n{own}"
        );
        assert_eq!(
            said(&own, "queued"),
            "True 1",
            "the module did not queue the key once in the {mode} edit mode:\n{own}"
        );
        assert_eq!(
            said(&own, "after"),
            "0",
            "the module's binding of the key stayed when the module went in the {mode} edit mode:\n{own}"
        );
    }

    let before = in_the_package_host(
        r#"Set-PSReadLineKeyHandler -Chord 'Ctrl+Alt+F24' -ScriptBlock { 'theirs' };
           $bound = & $module { $script:Hooks.Start = Install-KrStartHandler; $script:Hooks.Start };
           $queued = & $module { Add-KrStartKey };
           & $module { Restore-KrStartHandler };
           $held = Get-PSReadLineKeyHandler -Bound | Where-Object { $_.Key -ceq 'Ctrl+Alt+F24' };
           Write-Output "kr-key[bound]=[$bound]";
           Write-Output "kr-key[queued]=[$queued]";
           Write-Output "kr-key[held]=[$($held.Function)]""#,
    );
    assert_eq!(
        (said(&before, "bound"), said(&before, "queued")),
        ("False".to_owned(), "False".to_owned()),
        "the module bound or queued a key the person had bound:\n{before}"
    );
    assert_eq!(
        said(&before, "held"),
        "CustomAction",
        "the person's binding of the key did not stay:\n{before}"
    );

    let after = in_the_package_host(
        r#"$bound = & $module { $script:Hooks.Start = Install-KrStartHandler; $script:Hooks.Start };
           Set-PSReadLineKeyHandler -Chord 'Ctrl+Alt+F24' -ScriptBlock { 'theirs since' };
           $queued = & $module { Add-KrStartKey };
           & $module { Restore-KrStartHandler };
           $held = Get-PSReadLineKeyHandler -Bound | Where-Object { $_.Key -ceq 'Ctrl+Alt+F24' };
           Write-Output "kr-key[queued]=[$queued]";
           Write-Output "kr-key[held]=[$($held.Function)]""#,
    );
    assert_eq!(
        said(&after, "queued"),
        "False",
        "the module queued a key whose binding is the person's since:\n{after}"
    );
    assert_eq!(
        said(&after, "held"),
        "CustomAction",
        "taking the module's binding off took off the person's:\n{after}"
    );
}

/// KR-REQ-07.37, KR-REQ-08.49: the module queues its start key only into an empty queue, only for a
/// read that starts in the insert table and only where the editor carries no history search into the
/// read, and takes the key out of the queue when it goes.
///
/// A key the person typed ahead is first in the queue, and a key of the module's behind it can be
/// taken as the second key of a chord the person began with an Escape, which leaves the read with
/// no key of the module's to report it idle. The queue is not clear in that case either, so no fence
/// is proved before the editor has asked. A search the person was in the middle of goes on across a
/// line accepted with accept-and-get-next only if the next read starts at its first key; a key of the
/// module's ahead of the person's would end it. A read that starts in the Vi command table, as one
/// does after a line cancelled from it, has nothing bound on the key, which would then never run and
/// leave the reader silent. A start key left in the queue when the module goes
/// would reach the editor with nothing of the module's bound on it, or with a binding of the
/// person's, so it is taken out and the person's keys stay in their order.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_module_queues_its_start_key_only_into_an_empty_queue_and_over_no_search_and_takes_it_out_when_it_goes()
 {
    let said_in_turn = in_the_package_host(
        r#"$bound = & $module { $script:Hooks.Start = Install-KrStartHandler; $script:Hooks.Start };
           & $module {
               $info = [System.ConsoleKeyInfo]::new([char]27, [System.ConsoleKey]::Escape, $false, $false, $false);
               $script:TypedKey = $script:Rl.Assembly.GetType('Microsoft.PowerShell.PSKeyInfo').GetMethod(
                   'FromConsoleKeyInfo', [type[]]@([System.ConsoleKeyInfo])).Invoke($null, @($info));
               $script:NextHistory = $script:Rl.GetField('_getNextHistoryIndex', 'NonPublic,Instance')
           };
           function Show-KrQueue { & $module { Get-KrQueuedKeys } };
           function Clear-KrQueue { & $module { (Get-KrKeyQueue).Clear() } };
           $first = & $module { Add-KrStartKey };
           Write-Output "kr-key[empty]=[$first $(Show-KrQueue)]";
           $again = & $module { Add-KrStartKey };
           Write-Output "kr-key[again]=[$again $(Show-KrQueue)]";
           Clear-KrQueue;
           & $module { (Get-KrKeyQueue).Enqueue($script:TypedKey) };
           $behind = & $module { Add-KrStartKey };
           Write-Output "kr-key[typed]=[$behind $(Show-KrQueue)]";
           Clear-KrQueue;
           & $module { $script:NextHistory.SetValue($script:SingletonField.GetValue($null), 3) };
           $chained = & $module { Add-KrStartKey };
           Write-Output "kr-key[chain]=[$chained $(Show-KrQueue)]";
           & $module { $script:NextHistory.SetValue($script:SingletonField.GetValue($null), 0) };
           $over = & $module { Add-KrStartKey };
           Write-Output "kr-key[over]=[$over $(Show-KrQueue)]";
           Clear-KrQueue;
           Set-PSReadLineOption -EditMode Vi;
           $null = & $module { $script:Hooks.Start = Install-KrStartHandler };
           & $module {
               $script:Dispatch = $script:Rl.GetField('_dispatchTable', 'NonPublic,Instance');
               $editor = $script:SingletonField.GetValue($null);
               $script:InsertTable = $script:Dispatch.GetValue($editor);
               $script:Dispatch.SetValue($editor, $script:Rl.GetField('_viCmdKeyMap', 'NonPublic,Static').GetValue($null))
           };
           $command = & $module { Add-KrStartKey };
           Write-Output "kr-key[command]=[$command $(Show-KrQueue)]";
           & $module { $script:Dispatch.SetValue($script:SingletonField.GetValue($null), $script:InsertTable) };
           $insert = & $module { Add-KrStartKey };
           Write-Output "kr-key[insert]=[$insert $(Show-KrQueue)]";
           Clear-KrQueue;
           & $module {
               $letter = [System.ConsoleKeyInfo]::new('a', [System.ConsoleKey]::A, $false, $false, $false);
               $script:TypedLetter = $script:Rl.Assembly.GetType('Microsoft.PowerShell.PSKeyInfo').GetMethod(
                   'FromConsoleKeyInfo', [type[]]@([System.ConsoleKeyInfo])).Invoke($null, @($letter));
               $queue = Get-KrKeyQueue;
               $queue.Enqueue($script:TypedKey); $queue.Enqueue((Get-KrStartKey)); $queue.Enqueue($script:TypedLetter)
           };
           $before = Show-KrQueue;
           & $module { Restore-KrStartHandler };
           $kept = & $module { (Get-KrKeyQueue).ToArray() | ForEach-Object { $_.AsConsoleKeyInfo().Key } };
           Write-Output "kr-key[removed]=[$before $(Show-KrQueue) $($kept -join ' ')]""#,
    );
    for (name, expected, what) in [
        (
            "empty",
            "True 1",
            "the module queued no start key into an empty queue",
        ),
        (
            "again",
            "False 1",
            "the module queued a second start key behind the first",
        ),
        (
            "typed",
            "False 1",
            "the module queued a start key behind a key the person typed ahead",
        ),
        (
            "chain",
            "False 0",
            "the module queued a start key ahead of a search the editor carries into the read",
        ),
        (
            "over",
            "True 1",
            "the module queued no start key once the editor carried no search",
        ),
        (
            "command",
            "False 0",
            "the module queued a start key for a read that starts in the Vi command table, where nothing is bound on it",
        ),
        (
            "insert",
            "True 1",
            "the module queued no start key for a read that starts in the Vi insert table",
        ),
        (
            "removed",
            "3 2 Escape A",
            "taking the start key off left it in the queue, or took a key of the person's, or changed their order",
        ),
    ] {
        assert_eq!(
            said(&said_in_turn, name),
            expected,
            "{what}:\n{said_in_turn}"
        );
    }
}

/// KR-REQ-12.07: when the hooks go, the handler the person had before the module's still runs
/// through a handler of the person's set after the module's.
///
/// The later handler calls the module's, as the person's chain of handlers does, and the module's
/// calls the one that stood before it. Taking the hooks off cannot put the earlier handler back,
/// since the later one holds the engine, so the module's goes on calling it and does nothing of its
/// own. Each lookup is counted by the earlier handler: once before the hooks go, and once after.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_handler_the_person_set_before_the_hooks_is_still_called_through_a_later_one_after_they_go() {
    let output = in_the_package_host(
        r#"function kr-chain { };
           $global:KrEarlier = 0;
           $ExecutionContext.InvokeCommand.PostCommandLookupAction = {
               param($n, $e) if ($n -eq 'kr-chain') { $global:KrEarlier++ } };
           & $module { Install-KrLookupHandler };
           $kr_ours = $ExecutionContext.InvokeCommand.PostCommandLookupAction;
           $ExecutionContext.InvokeCommand.PostCommandLookupAction = {
               param($n, $e) $kr_ours.Invoke($n, $e) }.GetNewClosure();
           $null = $ExecutionContext.InvokeCommand.GetCommand('kr-chain', 'All');
           Write-Output "kr-key[before]=[$global:KrEarlier]";
           Remove-KalaReachHooks;
           $null = $ExecutionContext.InvokeCommand.GetCommand('kr-chain', 'All');
           Write-Output "kr-key[after]=[$global:KrEarlier]""#,
    );
    assert_eq!(said(&output, "before"), "1", "{output}");
    assert_eq!(
        said(&output, "after"),
        "2",
        "the handler that stood before the module's was dropped from the chain: {output}"
    );
}

/// A package is published only for a host it can name: a file, called `pwsh`, at an absolute path.
/// The refusal is by name, and the host the publish runs in is the control that is accepted.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_host_a_package_cannot_name_is_refused_by_name() {
    let output = in_the_package_host(
        r#"foreach ($case in @(@('another', '/bin/sh'), @('relative', 'pwsh'), @('missing', '/nonexistent/directory/pwsh'))) {
               $answer = & $module { param($path) Test-KrHostCanBeStarted $path } $case[1];
               Write-Output "kr-key[$($case[0])]=[$($answer.Reason)]"
           }
           $own = [System.Diagnostics.Process]::GetCurrentProcess().MainModule.FileName;
           $answer = & $module { param($path) Test-KrHostCanBeStarted $path } $own;
           Write-Output "kr-key[own]=[$($answer.Reason)]""#,
    );
    assert_eq!(said(&output, "another"), "powershell_host_not_pwsh");
    assert_eq!(said(&output, "relative"), "powershell_host_unnamed");
    assert_eq!(said(&output, "missing"), "powershell_host_missing");
    assert_eq!(
        said(&output, "own"),
        "",
        "the host this runs in can be named"
    );
}

/// A publish that is refused for its host writes nothing: the prefix it was given is as it was.
///
/// The publish runs from this tree's module, as a person's does, and the host it qualifies is
/// stood in for by one no package can name, since the one these cases run in is the one that can
/// be named.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_publish_refused_for_its_host_leaves_nothing_in_the_prefix() {
    let package = shellpkg::Package::built(PWSH);
    let module = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../shells/psreadline/module/KalaReach.ShellBridge.psd1");
    let prefix = tempfile::tempdir().expect("a directory on the internal disk");
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'; Import-Module '{module}';
           & (Get-Module KalaReach.ShellBridge) {{
               function script:Get-KrQualifiedHost {{ [pscustomobject]@{{ executable = '/bin/sh' }} }} }};
           try {{ Publish-KalaReachQualification -Prefix '{prefix}' | Out-Null }}
           catch {{ Write-Output "kr-key[refused]=[$($_.Exception.Message)]" }}"#,
        module = module.display(),
        prefix = prefix.path().display()
    );
    let asked = package.ask(&script);
    let refused = String::from_utf8_lossy(&asked.stdout).into_owned();
    assert!(
        said(&refused, "refused").contains("powershell_host_not_pwsh"),
        "the publish was not refused for its host: {refused}\n{}",
        String::from_utf8_lossy(&asked.stderr)
    );
    assert_eq!(
        std::fs::read_dir(prefix.path())
            .expect("the prefix is there")
            .count(),
        0,
        "a refused publish left something in the prefix"
    );
}

/// KR-REQ-07.34, KR-REQ-07.35: the start of its own process that the module names in the hello is
/// the microsecond the kernel recorded, whichever side of it the runtime's time falls on.
///
/// The worker compares the start the hello names with the one it reads from the kernel for the
/// connecting process, and refuses a shell that differs by one unit as a different process. The
/// runtime derives its time for a process from the kernel's by arithmetic that leaves it a few
/// hundred nanoseconds above or below the kernel's value, so the module takes the nearest
/// microsecond. These are the runtime's times for four shells and the starts the kernel recorded
/// for them, taken from running shells on macOS: one a little above its microsecond, two a little
/// below it, and one exact. The module truncated, and named the second and third one microsecond
/// too early.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_start_time_the_module_names_is_the_nearest_microsecond_of_the_runtimes() {
    const TIMES: [(u64, u64); 4] = [
        (17_939_325_722_104_412, 1_793_932_572_210_441),
        (17_939_325_736_990_098, 1_793_932_573_699_010),
        (17_939_325_738_553_938, 1_793_932_573_855_394),
        (17_939_325_725_070_580, 1_793_932_572_507_058),
    ];
    let package = shellpkg::Package::built(PWSH);
    let module = package
        .directory()
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module '{module}'; \
         $module = Get-Module KalaReach.ShellBridge; \
         foreach ($ticks in {ticks}) {{ \
             $start = & $module {{ param($ticks) ConvertTo-KrStartMicroseconds $ticks }} $ticks; \
             Write-Output \"kr-start[$ticks]=[$start]\" \
         }}",
        ticks = TIMES.map(|(ticks, _)| ticks.to_string()).join(", ")
    );
    let asked = package.ask(&script);
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    for (ticks, kernel) in TIMES {
        assert_eq!(
            said.lines()
                .find_map(|line| line.strip_prefix(&format!("kr-start[{ticks}]=[")))
                .and_then(|rest| rest.strip_suffix(']')),
            Some(kernel.to_string().as_str()),
            "the runtime's time {ticks} is not the kernel's microsecond {kernel}:\n{said}\n{}",
            String::from_utf8_lossy(&asked.stderr)
        );
    }
}

/// KR-REQ-07.73: the module binds only a chord the editor stores under the spelling it was given,
/// so a key of the person's is never taken over by a chord that means the same key.
///
/// The editor keeps `Ctrl+Alt+?` under the plain question mark, which is how a terminal sends it:
/// the two are one key. A chord that spells a key differently from how the editor stores it would
/// bind the other key, and what was on that one would be replaced by an operation of the editor's
/// the module meant for a different chord. The person's own function on the plain question mark
/// keeps running through the module's wrapper for it, and the person's own script keeps its
/// descriptions. Each case is a host of its own, because what one binds is what the next reads.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_chord_the_editor_spells_as_another_key_never_takes_that_key_over() {
    // A function of the editor's the person put on the plain question mark. The operation of the
    // same name on the spelled-out chord is processed after it, and would have replaced it.
    let function = in_the_package_host(
        r#"Set-PSReadLineKeyHandler -Chord '?' -Function AcceptAndGetNext;
           $null = & $module { Install-KrObservedHandlers };
           $held = Get-PSReadLineKeyHandler -Chord '?';
           Write-Output "kr-key[function]=[$($held.Description)]";
           $enter = Get-PSReadLineKeyHandler -Chord 'Enter';
           Write-Output "kr-key[control]=[$($enter.Description)]""#,
    );
    assert_eq!(
        said(&function, "function"),
        "KalaReach: AcceptAndGetNext",
        "the person's function on the plain question mark is what the module wrapped:\n{function}"
    );
    assert_eq!(
        said(&function, "control"),
        "KalaReach: AcceptLine",
        "a chord the editor stores as spelled is wrapped, so the check does not skip everything"
    );

    // A script of the person's, with descriptions of its own.
    let script = in_the_package_host(
        r#"Set-PSReadLineKeyHandler -Chord '?' -ScriptBlock { param($key, $arg) } `
               -BriefDescription 'theirs' -Description 'the person wrote this';
           $null = & $module { Install-KrObservedHandlers };
           $held = Get-PSReadLineKeyHandler -Chord '?';
           Write-Output "kr-key[script]=[$($held.Function)|$($held.Description)]""#,
    );
    assert_eq!(
        said(&script, "script"),
        "theirs|the person wrote this",
        "the person's script on the plain question mark kept its descriptions:\n{script}"
    );

    // The gesture's chord, which is bound by the module's own call and not by the loop.
    let gesture = in_the_package_host(
        r#"$answer = & $module { $script:Kr.GestureChord = 'Ctrl+Alt+?'; $script:Kr.GestureDisabled = $false; Install-KrGestureHandler };
           Write-Output "kr-key[unbindable]=[$($answer.Ok)|$($answer.Reason)]";
           $held = Get-PSReadLineKeyHandler -Chord '?';
           Write-Output "kr-key[question]=[$(@($held).Count)]";
           $answer = & $module { $script:Kr.GestureChord = 'Ctrl+d'; Install-KrGestureHandler };
           Write-Output "kr-key[bindable]=[$($answer.Ok)|$($answer.Reason)]";
           $held = Get-PSReadLineKeyHandler -Chord 'Ctrl+d';
           Write-Output "kr-key[detach]=[$($held.Description)]""#,
    );
    assert_eq!(
        said(&gesture, "unbindable"),
        "False|gesture_chord_unbindable",
        "a gesture chord the editor spells as another key is refused by name:\n{gesture}"
    );
    assert_eq!(
        said(&gesture, "question"),
        "0",
        "and the key it would have taken over is left unbound"
    );
    assert_eq!(
        said(&gesture, "bindable"),
        "True|",
        "a chord stored as spelled is bound"
    );
    assert_eq!(
        said(&gesture, "detach"),
        "KalaReach: detach at an empty root prompt"
    );
}

/// Runs `body` with the Vi editor in command mode, and puts the editor back in insert mode after.
///
/// The host has no console to switch the mode through, so the table the editor reads its keys from
/// is set to the command table, which is all the mode is.
fn in_vi_command_mode(body: &str) -> String {
    const ENTER: &str = r#"$editor = [Microsoft.PowerShell.PSConsoleReadLine];
           $singleton = $editor.GetField('_singleton', 'NonPublic,Static').GetValue($null);
           $table = $editor.GetField('_dispatchTable', 'NonPublic,Instance');
           $insert = $table.GetValue($singleton);
           $table.SetValue($singleton, $editor.GetField('_viCmdKeyMap', 'NonPublic,Static').GetValue($null));
           "#;
    const LEAVE: &str = "; $table.SetValue($singleton, $insert);\n";
    [ENTER, body, LEAVE].concat()
}

/// KR-REQ-07.37: what the module put on the gesture key comes off again, and a key the person has
/// bound since is theirs.
///
/// The module goes in front of every operation the editor binds, the gesture key's included, and
/// then puts its decision on that key over the wrapper it finds there. What goes back is the
/// editor's own operation, in the Emacs and in the Vi edit mode alike, and not the wrapper. A
/// binding the person made on the key after the decision went on is theirs, and taking the hooks off
/// leaves it as it is. The Vi editor's insert table is the one the module binds into, whichever
/// table the editor is in when the hooks go, and a key that table leaves unbound stays unbound. Each
/// case is a host of its own, because what one binds is what the next reads.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_gesture_key_goes_back_to_the_editors_own_operation_and_a_later_binding_stays_the_persons() {
    let own = in_the_package_host(
        r#"foreach ($mode in 'Emacs', 'Vi') {
               Set-PSReadLineOption -EditMode $mode;
               & $module { $script:Hooks.Wrapped = Install-KrObservedHandlers;
                           $script:Kr.GestureChord = 'Ctrl+d'; $script:Kr.GestureDisabled = $false;
                           $null = Install-KrGestureHandler };
               $during = Get-PSReadLineKeyHandler -Chord 'Ctrl+d' | Where-Object { $_.Key -ceq 'Ctrl+d' };
               Write-Output "kr-key[$mode-during]=[$($during.Description)]";
               & $module { Restore-KrGestureHandler; Restore-KrObservedHandlers };
               $held = Get-PSReadLineKeyHandler -Chord 'Ctrl+d' | Where-Object { $_.Key -ceq 'Ctrl+d' };
               Write-Output "kr-key[$mode]=[$($held.Function)|$($held.Description -like 'KalaReach*')]"
           }"#,
    );
    assert_eq!(
        said(&own, "Emacs-during"),
        "KalaReach: detach at an empty root prompt",
        "the decision was not on the gesture key while it was installed:\n{own}"
    );
    assert_eq!(
        said(&own, "Emacs"),
        "DeleteCharOrExit|False",
        "the key did not go back to the editor's own operation in Emacs mode:\n{own}"
    );
    assert_eq!(
        said(&own, "Vi-during"),
        "KalaReach: detach at an empty root prompt",
        "the decision was not on the gesture key while it was installed:\n{own}"
    );
    assert_eq!(
        said(&own, "Vi"),
        "ViAcceptLineOrExit|False",
        "the key did not go back to the editor's own operation in Vi mode:\n{own}"
    );

    let later = in_the_package_host(
        r#"& $module { $script:Kr.GestureChord = 'Ctrl+d'; $script:Kr.GestureDisabled = $false;
                       $null = Install-KrGestureHandler };
           Set-PSReadLineKeyHandler -Chord 'Ctrl+d' -Function BackwardDeleteChar;
           & $module { Restore-KrGestureHandler };
           $held = Get-PSReadLineKeyHandler -Chord 'Ctrl+d';
           Write-Output "kr-key[later]=[$($held.Function)]""#,
    );
    assert_eq!(
        said(&later, "later"),
        "BackwardDeleteChar",
        "a binding the person made after the decision went on was written over:\n{later}"
    );

    let script = in_the_package_host(
        r#"& $module { $script:Kr.GestureChord = 'Ctrl+d'; $script:Kr.GestureDisabled = $false;
                       $null = Install-KrGestureHandler };
           Set-PSReadLineKeyHandler -Chord 'Ctrl+d' -ScriptBlock { param($key, $arg) } `
               -BriefDescription 'theirs' -Description 'the person wrote this';
           & $module { Restore-KrGestureHandler };
           $held = Get-PSReadLineKeyHandler -Chord 'Ctrl+d';
           Write-Output "kr-key[script]=[$($held.Function)|$($held.Description)]""#,
    );
    assert_eq!(
        said(&script, "script"),
        "theirs|the person wrote this",
        "a script the person bound after the decision went on was written over:\n{script}"
    );

    // A chord of two keys is found in the editor's table of chords and goes back as well.
    let chord = in_the_package_host(
        r#"Set-PSReadLineOption -EditMode Emacs;
           & $module { $script:Hooks.Wrapped = Install-KrObservedHandlers };
           $during = Get-PSReadLineKeyHandler -Chord 'Escape,b';
           Write-Output "kr-key[chord-during]=[$($during.Description -like 'KalaReach*')]";
           & $module { Restore-KrObservedHandlers };
           $held = Get-PSReadLineKeyHandler -Chord 'Escape,b';
           Write-Output "kr-key[chord]=[$($held.Function)|$($held.Description -like 'KalaReach*')]""#,
    );
    assert_eq!(
        said(&chord, "chord-during"),
        "True",
        "the module was not in front of a chord of two keys while it was installed:\n{chord}"
    );
    assert_eq!(
        said(&chord, "chord"),
        "BackwardWord|False",
        "a chord of two keys did not go back to the editor's own operation:\n{chord}"
    );

    // A key the Vi insert table does not bind is unbound, whatever the command table holds on it.
    let unbound = in_the_package_host(
        r#"Set-PSReadLineOption -EditMode Vi;
           Remove-PSReadLineKeyHandler -Chord 'Ctrl+d';
           & $module { $script:Kr.GestureChord = 'Ctrl+d'; $script:Kr.GestureDisabled = $false;
                       $null = Install-KrGestureHandler; Restore-KrGestureHandler };
           $held = Get-PSReadLineKeyHandler -Chord 'Ctrl+d' | Where-Object { $_.Key -ceq 'Ctrl+d' };
           Write-Output "kr-key[unbound]=[$($held.Function)]""#,
    );
    assert_eq!(
        said(&unbound, "unbound"),
        "",
        "a key the person left unbound in the Vi insert table was bound to the command table's operation:\n{unbound}"
    );

    // The Vi editor in command mode lists its command table, and what the module bound is in the
    // insert table: the key still goes back to the editor's own operation.
    let command = in_the_package_host(&format!(
        "{}{}{}",
        r#"Set-PSReadLineOption -EditMode Vi;
           & $module { $script:Kr.GestureChord = 'Ctrl+d'; $script:Kr.GestureDisabled = $false;
                       $null = Install-KrGestureHandler };
           "#,
        in_vi_command_mode("& $module { Restore-KrGestureHandler }"),
        r#"$held = Get-PSReadLineKeyHandler -Chord 'Ctrl+d' | Where-Object { $_.Key -ceq 'Ctrl+d' };
           Write-Output "kr-key[command]=[$($held.Function)|$($held.Description -like 'KalaReach*')]""#,
    ));
    assert_eq!(
        said(&command, "command"),
        "ViAcceptLineOrExit|False",
        "the module's decision stayed on the gesture key after it went, in command mode:\n{command}"
    );

    // A script the person put on the key is theirs in command mode too, and goes back as they
    // described it.
    let command_script = in_the_package_host(&format!(
        "{}{}{}",
        r#"Set-PSReadLineOption -EditMode Vi;
           Set-PSReadLineKeyHandler -Chord 'Ctrl+d' -ScriptBlock { param($key, $arg) } `
               -BriefDescription 'theirs' -Description 'the person wrote this';
           "#,
        in_vi_command_mode(
            r#"& $module { $script:Kr.GestureChord = 'Ctrl+d'; $script:Kr.GestureDisabled = $false;
                           $null = Install-KrGestureHandler; Restore-KrGestureHandler }"#
        ),
        r#"$held = Get-PSReadLineKeyHandler -Chord 'Ctrl+d' | Where-Object { $_.Key -ceq 'Ctrl+d' };
           Write-Output "kr-key[command-script]=[$($held.Function)|$($held.Description)]""#,
    ));
    assert_eq!(
        said(&command_script, "command-script"),
        "theirs|the person wrote this",
        "a script the person bound was not found, or not put back, in command mode:\n{command_script}"
    );

    // A key spelled with a comma, and a chord whose first key is one, go back like any other.
    let comma = in_the_package_host(
        r#"Set-PSReadLineOption -EditMode Emacs;
           Set-PSReadLineKeyHandler -Chord ',' -Function ForwardWord;
           & $module { $script:Hooks.Wrapped = Install-KrObservedHandlers };
           & $module { Restore-KrObservedHandlers };
           $held = Get-PSReadLineKeyHandler -Chord ',' | Where-Object { $_.Key -ceq ',' };
           Write-Output "kr-key[comma]=[$($held.Function)|$($held.Description -like 'KalaReach*')]""#,
    );
    assert_eq!(
        said(&comma, "comma"),
        "ForwardWord|False",
        "a key spelled with a comma did not go back to the editor's own operation:\n{comma}"
    );
    let comma_chord = in_the_package_host(
        r#"Set-PSReadLineOption -EditMode Emacs;
           Set-PSReadLineKeyHandler -Chord ',,b' -Function BackwardWord;
           & $module { $script:Hooks.Wrapped = Install-KrObservedHandlers };
           & $module { Restore-KrObservedHandlers };
           $held = Get-PSReadLineKeyHandler -Chord ',,b';
           Write-Output "kr-key[comma-chord]=[$($held.Function)|$($held.Description -like 'KalaReach*')]""#,
    );
    assert_eq!(
        said(&comma_chord, "comma-chord"),
        "BackwardWord|False",
        "a chord whose first key is a comma did not go back to the editor's own operation:\n{comma_chord}"
    );

    // A first key the person has unbound since is gone, and a chord of it is not bound again.
    let prefix = in_the_package_host(
        r#"Set-PSReadLineOption -EditMode Emacs;
           & $module { $script:Hooks.Wrapped = Install-KrObservedHandlers };
           Remove-PSReadLineKeyHandler -Chord 'Escape';
           & $module { Restore-KrObservedHandlers };
           $held = Get-PSReadLineKeyHandler -Chord 'Escape,b';
           Write-Output "kr-key[prefix]=[$($held.Function)]""#,
    );
    assert_eq!(
        said(&prefix, "prefix"),
        "",
        "a chord's first key the person had unbound was bound again:\n{prefix}"
    );
}

/// KR-REQ-07.85: the module can read how the editor spells a chord, or it is not the editor the
/// package was qualified against.
///
/// The spelling comes from the editor's own key type, so a stand-in editor that does not have it
/// answers nothing, and the control is the editor the package was qualified against.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_module_reads_how_the_editor_spells_a_chord_and_refuses_one_that_does_not_say() {
    // The editor the package was qualified against is read first: what a case puts in the module's
    // place stays there for the rest of the host's run.
    let output = in_the_package_host(&format!(
        "Write-Output \"kr-key[real]=[$(& $module {{ Get-KrBoundSpelling 'Ctrl+Alt+?' }})]\"; \
         Write-Output \"kr-key[accepted]=[$(& $module {{ (Test-KrKeySpelling).Reason }})]\"; \
         Add-Type -IgnoreWarnings -WarningAction SilentlyContinue -TypeDefinition @'{STAND_IN_EDITORS}'@; \
         Write-Output \"kr-key[stand-in]=[$(& $module {{ param($editor) $script:Rl = $editor; Get-KrBoundSpelling 'Ctrl+d' }} ([type]'KrEditorLive'))]\"; \
         Write-Output \"kr-key[refused]=[$(& $module {{ (Test-KrKeySpelling).Reason }})]\""
    ));
    assert_eq!(
        said(&output, "real"),
        "?",
        "the editor says the spelled-out chord is the plain question mark:\n{output}"
    );
    assert_eq!(
        said(&output, "stand-in"),
        "",
        "a stand-in without the editor's key type says nothing"
    );
    assert_eq!(
        said(&output, "refused"),
        "psreadline_key_spelling_unreadable"
    );
    assert_eq!(
        said(&output, "accepted"),
        "",
        "the qualified editor is accepted"
    );
}

/// KR-REQ-07.23, KR-REQ-07.85: the read-line function the module goes in front of has to be the
/// editor's own, whoever defined what stood there before it, and what decides is whose function it is
/// and not what its text says.
///
/// A profile an administrator owns runs before the module loads, so a wrapper it defines is what the
/// module finds in front of the editor. One that calls the editor directly has the editor's call in
/// its text and is somebody else's reader all the same, and the module going around it would take a
/// tool's wrapper out of the host's path without a word. Each shape is a host of its own, because
/// the function is global and what one defines is what the next would find.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_module_goes_in_front_of_the_editors_own_read_line_and_of_nothing_else() {
    let in_front_of = |definition: &str| {
        in_the_package_host(&format!(
            "{definition}; \
             Write-Output \"kr-key[inner]=[$(& $module {{ Install-KrReadLineWrapper; Test-KrInnerReadLine }})]\""
        ))
    };
    let own = in_front_of("$null = 1");
    assert_eq!(
        said(&own, "inner"),
        "True",
        "the editor's own function is what the module goes in front of:\n{own}"
    );
    let calls_the_editor = in_front_of(
        "function global:PSConsoleHostReadLine { [Microsoft.PowerShell.PSConsoleReadLine]::ReadLine($host.Runspace, $ExecutionContext, $true) }",
    );
    assert_eq!(
        said(&calls_the_editor, "inner"),
        "False",
        "a wrapper that calls the editor directly is somebody else's reader:\n{calls_the_editor}"
    );
    let reads_another_way =
        in_front_of("function global:PSConsoleHostReadLine { [Console]::ReadLine() }");
    assert_eq!(said(&reads_another_way, "inner"), "False");
    // A function made inside the editor's own module scope reports the editor as its module, so
    // the module's name is no proof it is the editor's function.
    let inside = in_front_of(
        "& (Get-Module PSReadLine) { function global:PSConsoleHostReadLine { [Console]::ReadLine() } }",
    );
    assert_eq!(
        said(&inside, "inner"),
        "False",
        "a function that only lives in the editor's module is not the editor's reader:\n{inside}"
    );
    // The editor imported again is the editor's own function, which is what the module compares
    // with and not with what it saw first.
    let again = in_front_of("Import-Module PSReadLine -Force");
    assert_eq!(said(&again, "inner"), "True");
}

/// KR-REQ-07.85, KR-REQ-26.11
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn the_package_declares_the_qualified_baseline_and_its_reproducible_identity() {
    shellpkg::the_package_declares_the_baseline_the_specification_names(PWSH);
}

/// KR-REQ-07.37, KR-REQ-07.73
#[test]
fn every_committed_scenario_naming_powershell_holds_against_the_contract() {
    shellpkg::every_scenario_naming_this_shell_holds(PWSH);
}

/// KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_startup_prompt_reads_its_answer_and_the_session_is_ready_only_after_the_profile() {
    shellpkg::a_startup_prompt_reads_its_answer_and_readiness_waits_for_the_profile(PWSH);
}

/// KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_startup_prompt_nobody_answers_holds_readiness_without_hanging_the_shell() {
    shellpkg::a_startup_prompt_nobody_answers_holds_readiness_and_does_not_hang_the_shell(PWSH);
}

/// KR-REQ-07.22, KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_profile_that_fails_after_startup_closes_the_creating_session_with_its_diagnostics() {
    shellpkg::a_profile_that_fails_after_startup_closes_the_creating_session_with_its_diagnostics(
        PWSH,
    );
}

/// KR-REQ-07.23, KR-REQ-07.85
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_editor_the_profile_replaced_is_diagnosed_when_the_hooks_activate() {
    shellpkg::an_editor_the_profile_replaced_is_diagnosed_when_the_hooks_activate(PWSH);
}

/// KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_question_in_the_profile_every_host_reads_takes_its_answer_through_the_worker() {
    shellpkg::a_question_in_the_profile_every_host_reads_takes_its_answer_through_the_worker(PWSH);
}

/// KR-REQ-07.23, KR-REQ-07.85
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_profile_that_changes_the_read_line_entry_point_is_diagnosed_by_name() {
    shellpkg::a_profile_that_changes_the_read_line_entry_point_is_diagnosed_by_name(PWSH);
}

/// The cursor position query the editor asks at every prompt reaches the terminal in pieces on a
/// loaded machine, and the editor waits for its answer before it reads a key.
#[test]
fn the_terminal_answers_a_cursor_query_whichever_way_the_output_is_cut() {
    shellpkg::a_terminal_query_the_output_splits_across_reads_is_answered_once(
        b"\x1b[6n",
        b"\x1b[1;1R",
    );
}

/// KR-REQ-01.06
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn ordinary_commands_and_agent_names_run_as_they_do_without_the_integration() {
    shellpkg::ordinary_commands_and_agent_names_run_as_in_an_unmanaged_shell(PWSH);
}

/// KR-REQ-01.06
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_alias_that_changes_an_agent_name_is_reported_by_the_comparison() {
    shellpkg::a_planted_alias_that_changes_an_agent_name_is_reported_not_hidden(PWSH);
}

/// KR-REQ-07.44
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_integration_stays_in_the_root_shell_and_adds_no_global_accept_line_or_mark() {
    shellpkg::the_integration_stays_in_the_root_shell_and_adds_no_global_accept_line_or_mark(PWSH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_passes_every_word_it_is_given() {
    shellpkg::a_launch_passes_every_word_it_is_given(PWSH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_runs_the_application_and_not_a_function_or_alias_of_its_name() {
    shellpkg::a_launch_runs_the_application_and_not_a_function_or_alias_of_its_name(PWSH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_a_name_that_is_no_application_is_refused_and_installs_nothing() {
    shellpkg::a_launch_of_a_name_that_is_no_application_is_refused_and_installs_nothing(PWSH);
}

/// KR-REQ-07.37: what the module's wrapper of an editor operation is told is held as values, not
/// built into the text of the script block it runs.
///
/// The wrapper names the operation and the state it waits in. A name that holds script would run
/// as script if the wrapper were assembled as text, so the case gives one a state of that kind
/// and presses the key: the wrapper has to treat it as the word it is.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_wrapper_of_an_editor_operation_holds_the_state_it_is_given_as_a_value() {
    let output = in_the_package_host(
        r#"$q = [char]39;
           $hostile = $q + ' $($global:kr_injected = "yes") ' + $q;
           $null = & $module { param($state) $script:Observed = @(@{ Function = 'BackwardChar'; Pending = $state }); Install-KrObservedHandlers } $hostile;
           $chords = & $module { Get-KrScriptChords };
           Write-Output "kr-key[wrapped]=[$($chords.ContainsKey('Ctrl+b'))]";
           $global:kr_injected = $null;
           try { & $chords['Ctrl+b'] $null $null } catch { };
           Write-Output "kr-key[injected]=[$($global:kr_injected)]""#,
    );
    assert_eq!(
        said(&output, "wrapped"),
        "True",
        "the key the case presses is wrapped, so the check does not pass for want of a wrapper:\n{output}"
    );
    assert_eq!(
        said(&output, "injected"),
        "",
        "script held in a wrapper's state ran when the key was pressed:\n{output}"
    );
}

/// KR-REQ-07.37: the probe that starts the package as a child of the managed shell names the
/// package's executable as one word, whatever characters its path holds.
///
/// The case starts the package from a path with an apostrophe and a space in it, which is a home
/// directory some people have, and reads the probe's answer from the child. A probe that put the
/// path into the shell's text as it stood would end its string at the apostrophe.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_child_probe_starts_a_package_whose_path_holds_a_quote_and_a_space() {
    let package = shellpkg::Package::built(PWSH);
    let directory = tempfile::tempdir().expect("a temporary directory");
    let awkward = directory.path().join("it's here");
    std::fs::create_dir_all(&awkward).expect("a directory with a quote in its name");
    // A link to the package's host, which starts the same host from wherever it lies.
    let copy = awkward.join("pwsh");
    std::os::unix::fs::symlink(&package.executable, &copy).expect("a link to the package's host");
    let probe = shellpkg::child_probe(PWSH, &copy);
    let asked = package
        .command()
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &probe,
        ])
        .env_remove("KR_SHELL_BRIDGE")
        .env_remove("KR_SHELL_BRIDGE_SECRET")
        .env_remove("KR_SESSION")
        .output()
        .expect("the package's host runs");
    let said = String::from_utf8_lossy(&asked.stdout);
    assert!(
        said.contains("kr-child=[unset]"),
        "the probe did not start the package from {}:\n{said}\n{}",
        copy.display(),
        String::from_utf8_lossy(&asked.stderr)
    );
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_a_command_the_lookup_handler_asks_about_is_asked_about() {
    shellpkg::a_launch_of_a_command_the_lookup_handler_asks_about_is_asked_about(PWSH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_a_name_only_a_lookup_hook_answers_is_refused() {
    shellpkg::a_launch_of_a_name_only_a_lookup_hook_answers_is_refused(PWSH);
}

/// KR-REQ-23.54: a first word that no application has is refused even when PowerShell would run
/// another program for it, and a word that names a program of that kind is not.
///
/// A name with no dash and no backslash in it that nothing answers is looked for once more as
/// `get-` and the name, so a program called `get-krfallback` is what a typed `krfallback` starts.
/// A launch names a program, and that one is not the program it named, so there is no line to
/// install. The same holds when a function has the name and the program is only found for it by
/// that lookup. The name `get-krfallback` itself, written with a backslash path as PowerShell
/// reads one on every platform, is a program and has a line.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_a_name_only_the_get_fallback_answers_is_refused() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    for name in ["get-krfallback", "get-krfunction"] {
        let program = directory.path().join(name);
        kr_ipc::testing::place_script(&program, "#!/bin/sh\necho fallback-ran\n");
    }
    let here = batch_launch::single_quoted(&shellpkg::told(directory.path()));
    let output = in_the_package_host(&format!(
        "$env:PATH = '{here}' + [System.IO.Path]::PathSeparator + $env:PATH; \
         Set-Location '{here}'; \
         function krfunction {{ 'a function' }}; \
         $ask = {{ param($name) & $module {{ param($name) Get-KrLaunchText @{{ arguments = @($name, 'a') }} }} $name }}; \
         Write-Output \"kr-key[asked]=[$(& $ask 'krfallback')]\"; \
         Write-Output \"kr-key[function]=[$(& $ask 'krfunction')]\"; \
         Write-Output \"kr-key[named]=[$(& $ask 'get-krfallback')]\"; \
         Write-Output \"kr-key[path]=[$(& $ask '.\\get-krfallback')]\""
    ));
    assert_eq!(
        said(&output, "asked"),
        "",
        "a name only the fallback answers was given a line:\n{output}"
    );
    assert_eq!(
        said(&output, "function"),
        "",
        "a function's name was given the line of the program the fallback finds:\n{output}"
    );
    assert_eq!(
        said(&output, "named"),
        "& 'get-krfallback' 'a'",
        "the program's own name was refused:\n{output}"
    );
    assert_eq!(
        said(&output, "path"),
        "& '.\\get-krfallback' 'a'",
        "a path to the program, written with a backslash, was refused:\n{output}"
    );
}

/// The argument vectors a PowerShell launch is given, each with the line that is installed for
/// it. The companion shows a stock PowerShell session the same lines, and reads the same table.
const POWERSHELL_LAUNCH_LINES: &str =
    include_str!("../../../fixtures/shells/powershell-launch-lines.json");

/// KR-REQ-23.54, KR-REQ-07.21: the line the module installs for a launch is the line the table
/// lists for its vector.
///
/// Every word is one quoted string, the call operator comes first, and the one word PowerShell
/// reads as its stop-parsing token is written in the form that passes it on. A person who is shown
/// the table's line for a stock session types what a managed launch would have run. The module
/// refuses a first word that no application has, so the case makes each first word a program: a
/// name on the search path, or a path under the directory the host moves to.
#[test]
#[ignore = "drives this tree's built PSReadLine package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_installs_the_line_the_table_lists_for_its_vector() {
    let table: serde_json::Value =
        serde_json::from_str(POWERSHELL_LAUNCH_LINES).expect("the table of lines");
    let cases = table["cases"].as_array().expect("the table's cases");
    let programs = tempfile::tempdir().expect("a temporary directory");
    for case in cases {
        let Some(program) = case["vector"][0].as_str() else {
            continue;
        };
        let file = programs.path().join(program);
        std::fs::create_dir_all(file.parent().expect("a directory for the program"))
            .expect("the program's directory");
        kr_ipc::testing::place_script(&file, "#!/bin/sh\n");
    }
    let listed = tempfile::tempdir().expect("a temporary directory");
    let path = listed.path().join("powershell-launch-lines.json");
    std::fs::write(&path, POWERSHELL_LAUNCH_LINES).expect("the table");

    let here = batch_launch::single_quoted(&shellpkg::told(programs.path()));
    let output = in_the_package_host(&format!(
        "$env:PATH = '{here}' + [System.IO.Path]::PathSeparator + $env:PATH; \
         Set-Location '{here}'; \
         $cases = (Get-Content -Raw -Encoding utf8 '{table}' | ConvertFrom-Json).cases; \
         $index = 0; \
         foreach ($case in $cases) {{ \
             $line = & $module {{ param($vector) Get-KrLaunchText @{{ arguments = $vector }} }} ([object[]]@($case.vector)); \
             if ($null -eq $line) {{ Write-Output \"kr-refused[$index]\" }} \
             else {{ Write-Output \"kr-key[$index]=[$line]\" }}; \
             $index++ \
         }}",
        table = batch_launch::single_quoted(&shellpkg::told(&path))
    ));
    for (index, case) in cases.iter().enumerate() {
        let name = case["name"].as_str().expect("the case's name");
        assert!(
            !output.contains(&format!("kr-refused[{index}]")),
            "the module built no line for {name}:\n{output}"
        );
        assert_eq!(
            said(&output, &index.to_string()),
            case["line"].as_str().expect("the case's line"),
            "the line installed for {name} is not the table's:\n{output}"
        );
    }
}

/// A program that writes each of its first nine arguments, one `n=[word]` line each.
const SHOW_EACH: &str = "#!/bin/sh\ni=0\n: > \"$KR_CASE_OUT\"\nfor word in \"$@\"; do\n  i=$((i + 1))\n  printf '%s=[%s]\\n' \"$i\" \"$word\" >> \"$KR_CASE_OUT\"\ndone\n";

/// Writes the program a launch is made to into `directory`, in the places a launch finds it, and
/// says where they are.
fn write_show_each(directory: &std::path::Path) -> batch_launch::Programs {
    let write = |program: std::path::PathBuf| {
        kr_ipc::testing::place_script(&program, SHOW_EACH);
        program.display().to_string()
    };
    let each = write(directory.join("show-each"));
    let mut places = Vec::new();
    for name in ["100%dir", "bang!dir", "a&b^c (x86)"] {
        let inner = directory.join(name);
        std::fs::create_dir(&inner).expect("a directory");
        places.push(write(inner.join("show-each")));
    }
    batch_launch::Programs {
        each,
        by_name: "show-each",
        in_syntax_directory: places.pop().expect("a place"),
        in_bang_directory: places.pop().expect("a place"),
        in_percent_directory: places.pop().expect("a place"),
    }
}

/// KR-REQ-23.54: the decision about the words of a batch program's vector, on a platform with no
/// batch files.
///
/// PowerShell gives a `.cmd` or `.bat` file on Windows a line that cmd.exe reads a second time, and
/// the module builds no line for a vector holding a word cmd.exe would change. The decision is the
/// module's own and does not depend on cmd.exe, so the helper is told to treat the program as a
/// batch file and the same vectors are put to it: those with a word cmd.exe reads as more than
/// itself are refused and the program never starts, every other reaches the program as named.
/// Windows shows the arguments a real batch file receives.
#[test]
#[ignore = "needs a PowerShell on the path; it runs with --include-ignored where one is installed, as continuous integration's shell-packages job does"]
fn a_vector_for_a_batch_program_has_a_line_only_when_cmd_exe_would_read_every_word_as_named() {
    let refused = tempfile::tempdir().expect("a temporary directory");
    let programs = write_show_each(refused.path());
    batch_launch::assert_nothing_is_started_that_cmd_exe_would_change(
        refused.path(),
        &programs,
        true,
    );

    let carried = tempfile::tempdir().expect("a temporary directory");
    let programs = write_show_each(carried.path());
    batch_launch::assert_every_word_cmd_exe_reads_as_itself_arrives_as_named(
        carried.path(),
        &programs,
        true,
    );

    let separators = tempfile::tempdir().expect("a temporary directory");
    let programs = write_show_each(separators.path());
    let words = batch_launch::SEPARATORS.to_vec();
    let launched =
        batch_launch::launch_all(separators.path(), &[(programs.each, words.clone())], true);
    assert_eq!(launched[0].received(), words, "{}", launched[0].describe());

    let edges = tempfile::tempdir().expect("a temporary directory");
    let programs = write_show_each(edges.path());
    let cases: Vec<(String, Vec<&str>)> = batch_launch::EDGE_SEPARATORS
        .iter()
        .map(|words| (programs.each.clone(), words.to_vec()))
        .collect();
    let launched = batch_launch::launch_all(edges.path(), &cases, true);
    let wrong: Vec<String> = cases
        .iter()
        .zip(&launched)
        .filter(|((_, words), launch)| launch.received() != *words)
        .map(|((_, words), launch)| format!("{words:?}: {}", launch.describe()))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// KR-REQ-13.11: the line the module builds for a program that an alias or a function of the same
/// name would stand in front of holds the program's full path, and the program runs.
#[test]
#[ignore = "needs a PowerShell on the path; it runs with --include-ignored where one is installed, as continuous integration's shell-packages job does"]
fn a_shadowing_alias_or_function_is_bypassed_in_the_line_the_module_builds() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let programs = write_show_each(directory.path());
    batch_launch::assert_a_shadowing_function_or_alias_is_bypassed_and_the_full_path_is_typed(
        directory.path(),
        &programs,
        true,
    );
}

/// KR-REQ-13.11: a batch program runs with plain arguments, and is refused an empty or batch
/// character argument or a path with a percent sign or an exclamation mark; the decision is the
/// module's own, so it runs here with the programs treated as batch files.
#[test]
#[ignore = "needs a PowerShell on the path; it runs with --include-ignored where one is installed, as continuous integration's shell-packages job does"]
fn a_batch_program_runs_with_plain_arguments_and_is_refused_an_empty_or_batch_character_argument_or_a_path_with_percent_or_bang()
 {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let programs = write_show_each(directory.path());
    batch_launch::assert_a_batch_program_runs_with_plain_arguments_and_is_refused_what_cmd_exe_would_change(
        directory.path(),
        &programs,
        true,
    );
}

/// KR-REQ-13.11: a path is typed as it was written; a program word with a leading `~` is found
/// under the provider's home, as PowerShell does; an argument that begins with `~` reaches the
/// program as written. Both results are printed (read them with `--nocapture`).
#[test]
#[ignore = "needs a PowerShell on the path; it runs with --include-ignored where one is installed, as continuous integration's shell-packages job does"]
fn a_path_is_typed_as_written_a_tilde_program_word_is_found_under_the_home_and_a_tilde_argument_is_not_expanded()
 {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let programs = write_show_each(directory.path());
    batch_launch::assert_a_tilde_program_word_is_found_under_the_home_and_a_tilde_argument_is_not_expanded(
        directory.path(),
        &programs,
        true,
    );
}

/// A temporary root whose name holds an apostrophe, as the home folder of a person called O'Brien
/// does. PowerShell writes the apostrophe doubled inside a quoted word.
fn root_with_an_apostrophe() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("kr O'Brien ")
        .tempdir()
        .expect("a temporary directory")
}

/// KR-REQ-13.11: a program in a folder whose name holds an apostrophe is typed as its full path with
/// the apostrophe doubled, which reads back as the path, and the program runs.
#[test]
#[ignore = "needs a PowerShell on the path; it runs with --include-ignored where one is installed, as continuous integration's shell-packages job does"]
fn a_folder_with_an_apostrophe_is_typed_doubled_and_read_back_as_the_path() {
    let directory = root_with_an_apostrophe();
    let programs = write_show_each(directory.path());
    batch_launch::assert_a_shadowing_function_or_alias_is_bypassed_and_the_full_path_is_typed(
        directory.path(),
        &programs,
        true,
    );
}

/// KR-REQ-13.11: a home folder whose name holds an apostrophe is given to the shell as the text of
/// one quoted word, and a program word with a leading `~` is still found under it.
#[test]
#[ignore = "needs a PowerShell on the path; it runs with --include-ignored where one is installed, as continuous integration's shell-packages job does"]
fn a_home_folder_with_an_apostrophe_is_given_to_the_shell_quoted() {
    let directory = root_with_an_apostrophe();
    let programs = write_show_each(directory.path());
    batch_launch::assert_a_tilde_program_word_is_found_under_the_home_and_a_tilde_argument_is_not_expanded(
        directory.path(),
        &programs,
        true,
    );
}

/// KR-REQ-13.11: a program that names no application or script has no line in the module's
/// decision. The refusal the reader gives for it is the package case's, above.
#[test]
#[ignore = "needs a PowerShell on the path; it runs with --include-ignored where one is installed, as continuous integration's shell-packages job does"]
fn a_program_that_names_no_application_has_no_line_in_the_modules_decision() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    batch_launch::assert_a_program_that_names_no_application_has_no_line(directory.path(), true);
}

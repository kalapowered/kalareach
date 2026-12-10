//! The managed fish package, driven through the built shell in a real pseudo-terminal.
//!
//! Section 7 puts a reader-event bridge behind this package, against the shell's own Rust reader:
//! a mailbox the reader waits on alongside the terminal and reads at every key-sequence boundary,
//! immediate line acceptance through the editor's own execute, non-destructive cancellation of a
//! pending key wait, enter, leave and fence events, and an end-of-file decision taken by a named
//! binding with the actual reader context. Each test below drives one of those through the shell
//! the build script installed, against the expectations in `fixtures/shell-bridge/`.
//!
//! The cases that drive the package need this tree's built package, which an ordinary run does not
//! have, so they are left out of one. A run that built the packages runs them with
//! `--include-ignored`, as continuous integration's shell-packages job does, and there a package
//! that is not this tree's fails the case that needed it.

// This package is a Unix shell with a patched Unix reader, and the harness speaks to it over a
// Unix socket in a pseudo-terminal.
#![cfg(unix)]

mod shellpkg;

use kr_shell_integration::contract::qualification::ShellKind;

const FISH: ShellKind = ShellKind::Fish;

/// KR-REQ-07.88: no native file of the package depends on a library of the machine that built it.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_fish_package_links_no_library_of_the_machine_that_built_it() {
    shellpkg::the_shell_links_no_library_of_the_machine_that_built_it(FISH);
}

/// KR-REQ-08.49: bytes the host put into the terminal are input the reader has not taken.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_counts_what_the_host_put_into_its_terminal_as_input_it_has_not_taken() {
    shellpkg::bytes_the_host_put_into_the_terminal_are_input_the_reader_has_not_taken(FISH);
}

/// KR-REQ-08.49, the last clause for a Fish reader only: the shell bridge accounts for bytes the
/// host delivered that are not a person's keys. The host's answers alone in the terminal, with no
/// key behind them, are input the reader has not taken, and once it has read them they have not
/// reached its edit buffer. Not shown here: the other readers, which the case above shows, and the
/// clause's other parts (the replies' deadlines and queue limits, source loss closing paste
/// framing, and what a reply that does alter reader state does to the fence's proof).
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_counts_the_hosts_answers_alone_as_input_it_has_not_taken() {
    shellpkg::three_answers_alone_in_the_terminal_are_input_the_fish_reader_has_not_taken();
}

/// KR-REQ-08.48: the host's answers to a program's questions, written into the terminal in the
/// middle of what a person types, leave the keys whole and in order.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_keys_a_person_types_around_a_hosts_answers_arrive_whole_and_in_order() {
    shellpkg::the_keys_a_person_types_around_a_hosts_answers_arrive_whole_and_in_order(FISH);
}

/// KR-REQ-08.48: the byte behind the start of a device control string that is not one the reader
/// skips stays the person's.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_byte_behind_a_device_control_header_the_reader_does_not_skip_stays_the_persons() {
    shellpkg::the_byte_behind_a_device_control_header_the_reader_does_not_skip_stays_the_persons(
        FISH,
    );
}

/// KR-REQ-08.48: a cursor key behind the start of a device control string that is not one the
/// reader skips is still the cursor key.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_cursor_key_behind_a_device_control_header_the_reader_does_not_skip_still_moves_the_cursor() {
    shellpkg::a_cursor_key_behind_a_device_control_header_the_reader_does_not_skip_still_moves_the_cursor(
        FISH,
    );
}

/// KR-REQ-08.48: a long run of Escape pairs, each ahead of the start of a device control string that
/// is not one the reader skips, leaves the shell running.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_long_run_of_escape_pairs_before_a_device_control_header_leaves_the_shell_running() {
    shellpkg::a_long_run_of_escape_pairs_before_a_device_control_header_leaves_the_shell_running(
        FISH,
    );
}

/// KR-REQ-08.48: the Escape before a device control string that is not one the reader skips stays
/// ahead of the key behind the string while the reader waits for the terminal's answer.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_keys_around_a_device_control_header_keep_their_order_while_the_terminal_is_asked() {
    shellpkg::the_keys_around_a_device_control_header_keep_their_order_while_the_terminal_is_asked(
        FISH,
    );
}

/// KR-REQ-08.48: a bracketed paste with an unfinished device control string in its text still
/// ends, and the key typed behind it reaches the line.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_paste_with_an_unfinished_device_control_string_in_it_still_ends() {
    shellpkg::a_paste_with_an_unfinished_device_control_string_in_it_still_ends(FISH);
}

/// KR-REQ-08.48: a bracketed paste with the start of a device control string that is not one the
/// reader skips in its text still ends, and the text behind the start is pasted.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_paste_with_a_device_control_header_the_reader_does_not_skip_in_its_text_is_pasted_whole() {
    shellpkg::a_paste_with_a_device_control_header_the_reader_does_not_skip_in_its_text_is_pasted_whole(
        FISH,
    );
}

/// KR-REQ-08.48: the host's answer between the cursor keys a person presses leaves them working.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_hosts_answer_between_cursor_keys_leaves_the_cursor_keys_working() {
    shellpkg::a_hosts_answer_between_cursor_keys_leaves_the_cursor_keys_working(FISH);
}

/// KR-REQ-07.40: the bridge holds no copy of the bootstrap secret once the handshake is accepted.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_bootstrap_secret_is_wiped_once_the_handshake_is_accepted() {
    shellpkg::the_bootstrap_secret_does_not_outlive_the_accepted_handshake(FISH);
}

/// KR-REQ-07.40: the scan that looks for the secret does not report a region that went while it
/// read.
#[cfg(target_os = "linux")]
#[test]
fn a_mapping_that_goes_while_the_scan_reads_is_not_memory_left_unread() {
    shellpkg::a_mapping_that_goes_while_the_scan_reads_is_not_memory_left_unread();
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_offers_the_protocol_of_its_kind() {
    shellpkg::the_reader_offers_the_protocol_of_its_kind(FISH);
}

/// KR-REQ-07.36, KR-REQ-07.85, KR-REQ-20.03: the proof the package's own SHA-256 and HMAC-SHA-256
/// compute is the worker's HMAC-SHA-256 of the same transcript.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_handshake_declares_the_published_reader_patches_and_the_reader_they_build() {
    shellpkg::the_handshake_declares_the_packaged_reader(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_child_of_the_managed_root_shell_inherits_no_activation() {
    shellpkg::a_child_shell_has_nothing_to_activate_from(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_reports_its_boundaries_and_proves_its_own_queues() {
    shellpkg::the_reader_reports_its_boundaries_and_proves_its_own_state(FISH);
}

/// KR-REQ-07.36, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_eligible_gesture_under_a_fence_becomes_an_attributable_detach() {
    shellpkg::an_eligible_gesture_under_a_fence_is_an_attributable_detach(FISH);
}

/// KR-REQ-07.36, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_unattributable_gesture_is_consumed_with_one_hint_per_prompt() {
    shellpkg::an_unattributable_gesture_is_consumed_with_one_hint_per_prompt(FISH);
}

/// KR-REQ-07.36, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_detach_the_worker_refuses_is_consumed_with_the_hint() {
    shellpkg::a_refused_detach_is_consumed_with_the_hint(FISH);
}

/// KR-REQ-07.36, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn outside_the_detach_condition_the_named_binding_keeps_the_key() {
    shellpkg::the_detach_condition_excludes_what_the_corpus_names(FISH);
}

/// KR-REQ-07.73
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_gesture_follows_the_terminals_own_end_of_file_character() {
    shellpkg::the_gesture_follows_the_line_discipline(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_is_installed_and_accepted_on_the_reader_thread() {
    shellpkg::a_launch_is_installed_and_accepted_on_the_reader_thread(FISH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_is_quoted_for_its_own_shell_and_never_evaluated() {
    shellpkg::a_launch_is_quoted_for_its_own_shell_and_never_evaluated(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_refuses_a_launch_its_own_state_does_not_match() {
    shellpkg::the_reader_refuses_a_launch_its_own_state_does_not_match(FISH);
}

/// KR-REQ-23.38: the reader refuses a launch for another working directory and installs nothing.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_for_another_working_directory_is_a_conflict_and_installs_nothing() {
    shellpkg::a_launch_for_another_working_directory_is_a_conflict_and_installs_nothing(FISH);
}

/// KR-REQ-23.38: the reader refuses a launch over typed text and installs nothing.
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_over_typed_text_is_a_conflict_and_installs_nothing() {
    shellpkg::a_launch_over_typed_text_is_a_conflict_and_installs_nothing(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_revoked_launch_installs_nothing() {
    shellpkg::a_revoked_launch_installs_nothing(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_revocation_in_the_same_read_binds_its_launch_whichever_order_it_arrives_in() {
    shellpkg::a_revocation_in_the_same_read_binds_the_launch(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_reports_itself_idle_so_a_withheld_fence_can_be_retried() {
    shellpkg::the_reader_reports_itself_idle(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_reader_that_reported_idle_reports_again_when_its_fence_is_withheld() {
    shellpkg::a_reader_reports_itself_idle_again_when_the_worker_withholds_a_fence(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_reader_that_holds_input_does_not_report_idle_when_its_fence_is_withheld() {
    shellpkg::a_reader_that_holds_input_does_not_report_idle_again_when_the_worker_withholds_a_fence(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_shell_whose_bridge_has_gone_still_consumes_an_eligible_gesture() {
    shellpkg::a_lost_bridge_does_not_restore_a_native_empty_prompt_end_of_file(FISH);
}

/// KR-REQ-07.36, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_gesture_typed_while_the_editor_waits_for_the_terminal_is_still_a_gesture() {
    shellpkg::a_gesture_typed_while_the_editor_waits_for_the_terminal_is_still_a_gesture(FISH);
}

/// KR-REQ-07.36, KR-REQ-07.73
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_gesture_a_binding_hands_back_is_the_editors_own_input() {
    shellpkg::a_gesture_a_binding_hands_back_is_the_editors_own_input(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_takeover_ends_a_pending_key_wait_and_keeps_the_edit_buffer() {
    shellpkg::a_takeover_ends_a_pending_key_wait_and_keeps_the_buffer(FISH);
}

/// KR-REQ-07.36
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_cancellation_that_ends_nothing_leaves_the_next_sequence_alone() {
    shellpkg::a_cancellation_that_ends_nothing_leaves_the_next_sequence_alone(FISH);
}

/// KR-REQ-07.85, KR-REQ-26.11
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_package_declares_the_managed_fish_baseline_and_its_reproducible_identity() {
    shellpkg::the_package_declares_the_baseline_the_specification_names(FISH);
}

/// KR-REQ-07.36
#[test]
fn every_committed_scenario_naming_fish_holds_against_the_contract() {
    shellpkg::every_scenario_naming_this_shell_holds(FISH);
}

/// KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_startup_prompt_reads_its_answer_and_the_session_is_ready_only_after_the_profile() {
    shellpkg::a_startup_prompt_reads_its_answer_and_readiness_waits_for_the_profile(FISH);
}

/// KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_startup_prompt_nobody_answers_holds_readiness_without_hanging_the_shell() {
    shellpkg::a_startup_prompt_nobody_answers_holds_readiness_and_does_not_hang_the_shell(FISH);
}

/// KR-REQ-07.22, KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_profile_that_fails_after_startup_closes_the_creating_session_with_its_diagnostics() {
    shellpkg::a_profile_that_fails_after_startup_closes_the_creating_session_with_its_diagnostics(
        FISH,
    );
}

/// KR-REQ-01.06
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn ordinary_commands_and_agent_names_run_as_they_do_without_the_integration() {
    shellpkg::ordinary_commands_and_agent_names_run_as_in_an_unmanaged_shell(FISH);
}

/// KR-REQ-01.06
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_alias_that_changes_an_agent_name_is_reported_by_the_comparison() {
    shellpkg::a_planted_alias_that_changes_an_agent_name_is_reported_not_hidden(FISH);
}

/// KR-REQ-12.07, KR-REQ-07.45
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_interactive_command_asks_once_before_it_starts_and_a_bypass_runs_it_as_typed() {
    shellpkg::an_interactive_command_asks_once_and_runs_as_typed(FISH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_pipeline_group_substitution_background_job_sourced_file_function_event_or_script_never_asks() {
    shellpkg::forms_the_root_shell_does_not_start_itself_never_ask(FISH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn assignments_in_front_of_a_command_keep_it_out_of_the_questions_and_run_with_them() {
    shellpkg::assignments_in_front_of_a_command_run_what_they_select(FISH);
}

/// KR-REQ-07.44
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn diagnostics_that_cannot_be_written_never_hold_a_command_up() {
    shellpkg::diagnostics_that_cannot_be_written_never_hold_a_command_up(FISH);
}

/// KR-REQ-07.34, KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn frames_that_arrive_while_a_command_waits_reach_the_reader_once() {
    shellpkg::frames_that_arrive_while_a_command_waits_reach_the_reader_once(FISH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_absolute_path_invocation_runs_as_typed() {
    shellpkg::an_absolute_path_invocation_runs_as_typed(FISH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_worker_that_does_not_answer_leaves_the_command_as_typed_after_the_deadline() {
    shellpkg::an_unanswered_question_runs_the_command_as_typed_after_the_deadline(FISH);
}

/// KR-REQ-12.07, KR-REQ-07.45
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_backend_runs_the_command_through_the_launcher_it_names() {
    shellpkg::a_backend_runs_the_command_through_the_launcher_it_names(FISH);
}

/// KR-REQ-25.05
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn each_line_reports_its_command_block_with_status_duration_and_directory() {
    shellpkg::each_line_reports_its_block_with_status_duration_and_directory(FISH);
}

/// KR-REQ-07.84
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_line_exports_the_capability_minted_for_it_and_no_other() {
    shellpkg::a_line_exports_the_capability_minted_for_it(FISH);
}

/// KR-REQ-01.06, KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_enabled_integration_flags_only_the_named_agents_interactive_invocation() {
    shellpkg::an_enabled_integration_adds_its_flags_only_to_the_agents_interactive_invocation(FISH);
}

/// KR-REQ-12.07, KR-REQ-25.05
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_cancellation_while_the_worker_is_told_of_a_line_starts_nothing() {
    shellpkg::a_cancellation_while_the_worker_is_told_starts_nothing(FISH);
}

/// KR-REQ-12.07, KR-REQ-25.05
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_termination_while_the_worker_is_asked_starts_no_command_and_ends_the_shell() {
    shellpkg::a_termination_while_the_worker_is_asked_starts_nothing_and_ends_the_shell(FISH);
}

/// KR-REQ-25.05
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_cancellation_left_at_the_prompt_skips_no_line() {
    shellpkg::a_cancellation_left_at_the_prompt_skips_no_line(FISH);
}

/// KR-REQ-25.05
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_line_that_ends_the_shell_finishes_its_block() {
    shellpkg::a_line_that_ends_the_shell_finishes_its_block(FISH);
}

/// KR-REQ-07.84
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_capability_reaches_a_lines_commands_and_nothing_around_them() {
    shellpkg::the_capability_reaches_a_lines_commands_and_nothing_around_them(FISH);
}

/// KR-REQ-07.84, KR-REQ-25.05
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_reader_a_line_starts_keeps_the_lines_block_and_capability() {
    shellpkg::a_reader_a_line_starts_keeps_the_lines_block_and_capability(FISH);
}

/// KR-REQ-07.44
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_integration_stays_in_the_root_shell_and_adds_no_global_accept_line_or_mark() {
    shellpkg::the_integration_stays_in_the_root_shell_and_adds_no_global_accept_line_or_mark(FISH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_passes_every_word_it_is_given() {
    shellpkg::a_launch_passes_every_word_it_is_given(FISH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_with_nothing_in_its_way_is_installed_as_written() {
    shellpkg::a_launch_of_command_with_nothing_in_its_way_is_installed_as_written(FISH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_abbreviation_never_changes_a_quoted_word_of_a_launch() {
    shellpkg::an_abbreviation_never_changes_a_quoted_word_of_a_launch(FISH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_is_refused_where_an_abbreviation_holds_a_quoted_word() {
    shellpkg::a_launch_of_command_is_refused_where_an_abbreviation_holds_a_quoted_word(FISH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_starts_the_program_where_a_function_has_its_name() {
    shellpkg::a_launch_of_command_starts_the_program_where_a_function_has_its_name(FISH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn fish_takes_no_function_named_command() {
    shellpkg::fish_takes_no_function_named_command(FISH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_named_command_runs_in_the_shells_directory_and_is_found_on_the_shells_path() {
    shellpkg::a_named_command_runs_in_the_shells_directory_and_is_found_on_the_shells_path(FISH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_function_shadowing_the_program_runs_in_bash_zsh_and_fish() {
    shellpkg::a_function_shadowing_the_program_runs_in_bash_zsh_and_fish(FISH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's built Fish package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_program_the_shell_cannot_find_is_the_shells_own_message_in_bash_zsh_and_fish() {
    shellpkg::a_program_the_shell_cannot_find_is_the_shells_own_message_in_bash_zsh_and_fish(FISH);
}

//! The managed Bash package, driven through the built shell in a real pseudo-terminal.
//!
//! Section 7 puts a published patch to Bash's bundled Readline behind this package: a mailbox the
//! reader reads once it has consumed everything it had buffered, the same reader events, a
//! cancellation that keeps the edit buffer, and the end-of-file decision immediately before
//! Readline's own end-of-file branch, after the next character has been selected from its input
//! sources. Each test below drives one of those through the shell the build script installed,
//! against the expectations in `fixtures/shell-bridge/`.
//!
//! The cases that drive the package need this tree's built package, which an ordinary run does not
//! have, so they are left out of one. A run that built the packages runs them with
//! `--include-ignored`, as continuous integration's shell-packages job does, and there a package
//! that is not this tree's fails the case that needed it.

// The two packages this file drives are Unix shells with patched Unix readers, and the harness
// speaks to them over a Unix socket in a pseudo-terminal. Windows is a separate package.
#![cfg(unix)]

mod shellpkg;

use kr_shell_integration::contract::qualification::ShellKind;

const BASH: ShellKind = ShellKind::Bash;

/// KR-REQ-07.88: no native file of the package depends on a library of the machine that built it.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_bash_package_links_no_library_of_the_machine_that_built_it() {
    shellpkg::the_shell_links_no_library_of_the_machine_that_built_it(BASH);
}

/// KR-REQ-08.49: bytes the host put into the terminal are input the reader has not taken.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_counts_what_the_host_put_into_its_terminal_as_input_it_has_not_taken() {
    shellpkg::bytes_the_host_put_into_the_terminal_are_input_the_reader_has_not_taken(BASH);
}

/// KR-REQ-08.48: the host's answers to a program's questions, written into the terminal in the
/// middle of what a person types, leave the keys whole and in order.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_keys_a_person_types_around_a_hosts_answers_arrive_whole_and_in_order() {
    shellpkg::the_keys_a_person_types_around_a_hosts_answers_arrive_whole_and_in_order(BASH);
}

/// KR-REQ-08.48: the host's answer between the cursor keys a person presses leaves them working.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_hosts_answer_between_cursor_keys_leaves_the_cursor_keys_working() {
    shellpkg::a_hosts_answer_between_cursor_keys_leaves_the_cursor_keys_working(BASH);
}

/// KR-REQ-08.48: a run of bytes shaped like the host's answer inside a bracketed paste is the text
/// the person pasted.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_reply_shaped_run_inside_a_bracketed_paste_is_pasted_whole() {
    shellpkg::a_reply_shaped_run_inside_a_bracketed_paste_is_pasted_whole(BASH);
}

/// KR-REQ-08.48: the host's answer behind text a person has typed leaves the text on the screen.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_hosts_answer_behind_typed_text_leaves_the_text_drawn() {
    shellpkg::a_hosts_answer_behind_typed_text_leaves_the_text_drawn(BASH);
}

/// KR-REQ-08.48: an Escape a person presses, with the host's answer behind it in one delivery, is still the person's Escape.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_escape_and_a_hosts_answer_in_one_delivery_leave_the_escape_a_key() {
    shellpkg::an_escape_and_a_hosts_answer_in_one_delivery_leave_the_escape_a_key(BASH);
}

/// KR-REQ-08.48: the end-of-input gesture after an Escape sequence the editor does not know is still the gesture.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_gesture_after_an_unknown_escape_sequence_is_still_the_gesture() {
    shellpkg::a_gesture_after_an_unknown_escape_sequence_is_still_the_gesture(BASH);
}

/// KR-REQ-08.48: a bracketed paste into a search or a command name reaches that text whole, and nothing in it runs.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_bracketed_paste_inside_a_minibuffer_is_pasted_whole() {
    shellpkg::a_bracketed_paste_inside_a_minibuffer_is_pasted_whole(BASH);
}

/// KR-REQ-08.48: in vi insert mode, an Escape with a host's answer behind it in one delivery leaves
/// insert mode at once.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_escape_and_a_hosts_answer_in_one_delivery_leave_vi_insert_mode() {
    shellpkg::an_escape_and_a_hosts_answer_in_one_delivery_leave_vi_insert_mode(BASH);
}

/// KR-REQ-08.48: text pasted in vi replace mode, which Readline reads again key by key, reaches
/// the line whole.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_paste_read_again_in_vi_replace_mode_reaches_the_line_whole() {
    shellpkg::a_paste_read_again_in_vi_replace_mode_reaches_the_line_whole(BASH);
}

/// KR-REQ-08.48: the rest of a paste whose first byte Readline takes as a search target reaches the
/// editor's keys whole.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_rest_of_a_paste_read_as_a_search_target_reaches_the_keys_whole() {
    shellpkg::the_rest_of_a_paste_read_as_a_search_target_reaches_the_keys_whole(BASH);
}

/// KR-REQ-08.48: pasted bytes that Readline gives back after a key sequence fails are still pasted.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_key_sequence_that_fails_behind_pasted_bytes_gives_them_back_as_pasted() {
    shellpkg::a_key_sequence_that_fails_behind_pasted_bytes_gives_them_back_as_pasted(BASH);
}

/// KR-REQ-08.48: a byte of a paste that Readline reads again as a key is not the end-of-input
/// gesture.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_byte_of_a_paste_read_again_as_a_key_is_not_the_gesture() {
    shellpkg::a_byte_of_a_paste_read_again_as_a_key_is_not_the_gesture(BASH);
}

/// KR-REQ-08.48: the end-of-input gesture typed behind pasted bytes that a failed key sequence
/// gave back is still the gesture.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_gesture_typed_behind_bytes_a_failed_key_sequence_gave_back_is_still_the_gesture() {
    shellpkg::a_gesture_typed_behind_bytes_a_failed_key_sequence_gave_back_is_still_the_gesture(
        BASH,
    );
}

/// KR-REQ-07.40: the bridge holds no copy of the bootstrap secret once the handshake is accepted.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_bootstrap_secret_is_wiped_once_the_handshake_is_accepted() {
    shellpkg::the_bootstrap_secret_does_not_outlive_the_accepted_handshake(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_offers_the_protocol_of_its_kind() {
    shellpkg::the_reader_offers_the_protocol_of_its_kind(BASH);
}

/// KR-REQ-07.35, KR-REQ-07.85, KR-REQ-20.03: the proof the package's own SHA-256 and HMAC-SHA-256
/// compute is the worker's HMAC-SHA-256 of the same transcript.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_handshake_declares_the_published_readline_patches_and_the_reader_they_build() {
    shellpkg::the_handshake_declares_the_packaged_reader(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_child_of_the_managed_root_shell_inherits_no_activation() {
    shellpkg::a_child_shell_has_nothing_to_activate_from(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_readline_reader_reports_its_boundaries_and_proves_its_own_queues() {
    shellpkg::the_reader_reports_its_boundaries_and_proves_its_own_state(BASH);
}

/// KR-REQ-07.71
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_eligible_gesture_under_a_fence_becomes_an_attributable_detach() {
    shellpkg::an_eligible_gesture_under_a_fence_is_an_attributable_detach(BASH);
}

/// KR-REQ-07.71
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_unattributable_gesture_is_consumed_with_one_hint_per_prompt() {
    shellpkg::an_unattributable_gesture_is_consumed_with_one_hint_per_prompt(BASH);
}

/// KR-REQ-07.71
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_detach_the_worker_refuses_is_consumed_with_the_hint() {
    shellpkg::a_refused_detach_is_consumed_with_the_hint(BASH);
}

/// KR-REQ-07.71
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn outside_the_detach_condition_readline_keeps_the_key() {
    shellpkg::the_detach_condition_excludes_what_the_corpus_names(BASH);
}

/// KR-REQ-07.71
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_gesture_follows_the_terminals_own_end_of_file_character() {
    shellpkg::the_gesture_follows_the_line_discipline(BASH);
}

/// KR-REQ-07.71
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_decision_before_readlines_eof_branch_leaves_ignore_eof_alone() {
    shellpkg::the_ignore_eof_setting_is_left_as_the_person_set_it(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_is_installed_and_accepted_on_the_reader_thread() {
    shellpkg::a_launch_is_installed_and_accepted_on_the_reader_thread(BASH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_is_quoted_for_its_own_shell_and_never_evaluated() {
    shellpkg::a_launch_is_quoted_for_its_own_shell_and_never_evaluated(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_refuses_a_launch_its_own_state_does_not_match() {
    shellpkg::the_reader_refuses_a_launch_its_own_state_does_not_match(BASH);
}

/// KR-REQ-23.38: the reader refuses a launch for another working directory and installs nothing.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_for_another_working_directory_is_a_conflict_and_installs_nothing() {
    shellpkg::a_launch_for_another_working_directory_is_a_conflict_and_installs_nothing(BASH);
}

/// KR-REQ-23.38: the reader refuses a launch over typed text and installs nothing.
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_over_typed_text_is_a_conflict_and_installs_nothing() {
    shellpkg::a_launch_over_typed_text_is_a_conflict_and_installs_nothing(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_revoked_launch_installs_nothing() {
    shellpkg::a_revoked_launch_installs_nothing(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_revocation_in_the_same_read_binds_its_launch_whichever_order_it_arrives_in() {
    shellpkg::a_revocation_in_the_same_read_binds_the_launch(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_reader_reports_itself_idle_so_a_withheld_fence_can_be_retried() {
    shellpkg::the_reader_reports_itself_idle(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_reader_that_reported_idle_reports_again_when_its_fence_is_withheld() {
    shellpkg::a_reader_reports_itself_idle_again_when_the_worker_withholds_a_fence(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_reader_that_holds_input_does_not_report_idle_when_its_fence_is_withheld() {
    shellpkg::a_reader_that_holds_input_does_not_report_idle_again_when_the_worker_withholds_a_fence(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_shell_whose_bridge_has_gone_still_consumes_an_eligible_gesture() {
    shellpkg::a_lost_bridge_does_not_restore_a_native_empty_prompt_end_of_file(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_takeover_ends_a_pending_key_wait_and_keeps_the_edit_buffer() {
    shellpkg::a_takeover_ends_a_pending_key_wait_and_keeps_the_buffer(BASH);
}

/// KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_cancellation_that_ends_nothing_leaves_the_next_sequence_alone() {
    shellpkg::a_cancellation_that_ends_nothing_leaves_the_next_sequence_alone(BASH);
}

/// KR-REQ-12.07, KR-REQ-07.45
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_interactive_command_asks_once_before_it_starts_and_a_bypass_runs_it_as_typed() {
    shellpkg::an_interactive_command_asks_once_and_runs_as_typed(BASH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_pipeline_subshell_substitution_background_job_sourced_script_or_script_never_asks() {
    shellpkg::forms_the_root_shell_does_not_start_itself_never_ask(BASH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn assignments_in_front_of_a_command_run_the_file_and_vector_they_select() {
    shellpkg::assignments_in_front_of_a_command_run_what_they_select(BASH);
}

/// KR-REQ-07.44
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn diagnostics_that_cannot_be_written_never_hold_a_command_up() {
    shellpkg::diagnostics_that_cannot_be_written_never_hold_a_command_up(BASH);
}

/// KR-REQ-07.34, KR-REQ-07.35
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn frames_that_arrive_while_a_command_waits_reach_the_reader_once() {
    shellpkg::frames_that_arrive_while_a_command_waits_reach_the_reader_once(BASH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_absolute_path_invocation_runs_as_typed() {
    shellpkg::an_absolute_path_invocation_runs_as_typed(BASH);
}

/// KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_worker_that_does_not_answer_leaves_the_command_as_typed_after_the_deadline() {
    shellpkg::an_unanswered_question_runs_the_command_as_typed_after_the_deadline(BASH);
}

/// KR-REQ-12.07, KR-REQ-07.45
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_backend_runs_the_command_through_the_launcher_it_names() {
    shellpkg::a_backend_runs_the_command_through_the_launcher_it_names(BASH);
}

/// KR-REQ-25.05
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn each_line_reports_its_command_block_with_status_duration_and_directory() {
    shellpkg::each_line_reports_its_block_with_status_duration_and_directory(BASH);
}

/// KR-REQ-07.84
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_line_exports_the_capability_minted_for_it_and_no_other() {
    shellpkg::a_line_exports_the_capability_minted_for_it(BASH);
}

/// KR-REQ-07.85, KR-REQ-26.11
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_package_declares_the_managed_bash_baseline_and_its_reproducible_identity() {
    shellpkg::the_package_declares_the_baseline_the_specification_names(BASH);
}

/// KR-REQ-07.34, KR-REQ-07.35
#[test]
fn every_committed_scenario_naming_bash_holds_against_the_contract() {
    shellpkg::every_scenario_naming_this_shell_holds(BASH);
}

/// KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_startup_prompt_reads_its_answer_and_the_session_is_ready_only_after_the_profile() {
    shellpkg::a_startup_prompt_reads_its_answer_and_readiness_waits_for_the_profile(BASH);
}

/// KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_startup_prompt_nobody_answers_holds_readiness_without_hanging_the_shell() {
    shellpkg::a_startup_prompt_nobody_answers_holds_readiness_and_does_not_hang_the_shell(BASH);
}

/// KR-REQ-07.22, KR-REQ-07.23
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_profile_that_fails_after_startup_closes_the_creating_session_with_its_diagnostics() {
    shellpkg::a_profile_that_fails_after_startup_closes_the_creating_session_with_its_diagnostics(
        BASH,
    );
}

/// KR-REQ-01.06
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn ordinary_commands_and_agent_names_run_as_they_do_without_the_integration() {
    shellpkg::ordinary_commands_and_agent_names_run_as_in_an_unmanaged_shell(BASH);
}

/// KR-REQ-01.06
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_alias_that_changes_an_agent_name_is_reported_by_the_comparison() {
    shellpkg::a_planted_alias_that_changes_an_agent_name_is_reported_not_hidden(BASH);
}

/// KR-REQ-01.06, KR-REQ-12.07
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_enabled_integration_flags_only_the_named_agents_interactive_invocation() {
    shellpkg::an_enabled_integration_adds_its_flags_only_to_the_agents_interactive_invocation(BASH);
}

/// KR-REQ-07.44
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_integration_stays_in_the_root_shell_and_adds_no_global_accept_line_or_mark() {
    shellpkg::the_integration_stays_in_the_root_shell_and_adds_no_global_accept_line_or_mark(BASH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_passes_every_word_it_is_given() {
    shellpkg::a_launch_passes_every_word_it_is_given(BASH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_with_nothing_in_its_way_is_installed_as_written() {
    shellpkg::a_launch_of_command_with_nothing_in_its_way_is_installed_as_written(BASH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_is_refused_where_the_builtin_is_off() {
    shellpkg::a_launch_of_command_is_refused_where_the_builtin_is_off(BASH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_is_refused_where_the_builtin_is_replaced() {
    shellpkg::a_launch_of_command_is_refused_where_the_builtin_is_replaced(BASH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_starts_the_program_where_a_function_has_its_name() {
    shellpkg::a_launch_of_command_starts_the_program_where_a_function_has_its_name(BASH);
}

/// KR-REQ-23.54
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_launch_of_command_is_refused_where_a_function_has_its_name() {
    shellpkg::a_launch_of_command_is_refused_where_a_function_has_its_name(BASH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_named_command_runs_in_the_shells_directory_and_is_found_on_the_shells_path() {
    shellpkg::a_named_command_runs_in_the_shells_directory_and_is_found_on_the_shells_path(BASH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_function_shadowing_the_program_runs_in_bash_zsh_and_fish() {
    shellpkg::a_function_shadowing_the_program_runs_in_bash_zsh_and_fish(BASH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_alias_never_stands_in_for_the_program_in_bash_and_zsh() {
    shellpkg::an_alias_never_stands_in_for_the_program_in_bash_and_zsh(BASH);
}

/// KR-REQ-13.11
#[test]
#[ignore = "drives this tree's built Bash package; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn a_program_the_shell_cannot_find_is_the_shells_own_message_in_bash_zsh_and_fish() {
    shellpkg::a_program_the_shell_cannot_find_is_the_shells_own_message_in_bash_zsh_and_fish(BASH);
}

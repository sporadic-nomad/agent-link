//! Opt-in evidence checks for installed agent CLIs. Results and limits:
//! `docs/agent-launch-validation.md`.
//!
//! Each ignored test is one action. It runs only if `AGENT_LINK_EVIDENCE_CHECK` is its
//! exact name, so `--ignored` alone starts nothing. Run one at a time:
//!
//! ```sh
//! AGENT_LINK_EVIDENCE_CHECK=claude_model_lookup \
//! AGENT_LINK_EVIDENCE_PROGRAM=/absolute/path/to/claude \
//!   cargo test --locked --all-features --test evidence_live -- \
//!   --ignored --exact claude_model_lookup --test-threads=1 --nocapture
//! ```
//!
//! - `AGENT_LINK_EVIDENCE_CHECK`: the one check that may run. Any other check fails before
//!   it starts anything, even `--version`.
//! - `AGENT_LINK_EVIDENCE_PROGRAM`: the executable to test (default: found on `PATH`). Its
//!   file name must be the agent's launcher, such as `claude`. It can be a symlink, but not
//!   to another agent's launcher.
//! - `AGENT_LINK_EVIDENCE_VERSION`: stop before testing any other version.
//! - `AGENT_LINK_EVIDENCE_SAMPLE`: a file to write a sign-in check's sample to. Only
//!   sign-in checks save anything, and only fixed text chosen by a label.
//!
//! **Privacy.** CLI output stays in memory. These tests print only [`Label`]s, the
//! platform, numeric versions, and what the sandboxed key checks count themselves. The
//! panic hook prints fixed text. Errors carry a [`Label`], never output. A model lookup
//! only says whether the output fits its known format. **It can't save anything from a
//! list**, because even a list's size, order or flags can show an account's models,
//! providers or plan. The model lookup samples in `tests/fixtures` are made up.
//!
//! **Environment.** A child inherits only [`BASE_ENV`], then the login shell's startup
//! files run as they do for a normal launch. Nothing set by the program running these
//! tests, such as an agent session or a terminal manager, reaches the child.
//!
//! **Processes.** Every step and test has a deadline. [`Processes`] follows everything the
//! test starts, including children that move to their own process group, and ends
//! whatever is left, also after a failure or panic.
//!
//! [`Label`]: output::Label
//! [`BASE_ENV`]: run::BASE_ENV
//! [`Processes`]: processes::Processes
#![cfg(target_os = "macos")]

#[path = "evidence_live/acp.rs"]
mod acp;
#[path = "evidence_live/claude.rs"]
mod claude;
#[path = "evidence_live/codex.rs"]
mod codex;
#[path = "evidence_live/formats.rs"]
mod formats;
#[path = "evidence_live/lists.rs"]
mod lists;
#[path = "evidence_live/offline.rs"]
mod offline;
#[path = "evidence_live/offline_checks.rs"]
mod offline_checks;
#[path = "evidence_live/output.rs"]
mod output;
#[path = "evidence_live/processes.rs"]
mod processes;
#[path = "evidence_live/run.rs"]
mod run;
#[path = "evidence_live/sandbox.rs"]
mod sandbox;
#[path = "evidence_live/stubs.rs"]
mod stubs;

// Every `#[test]` stays in this file, because inside a module its name would gain a
// prefix. The command above needs the exact names, and so does `sandbox::prove_sandbox`,
// which starts this program again to run only `sandbox_stub`.

// ---------------------------------------------------------------- Claude

#[test]
#[ignore = "live: uses the signed-in Claude account; sends no user message"]
fn claude_model_lookup() {
    claude::claude_model_lookup();
}

#[test]
#[ignore = "live: uses the signed-in Claude account, sends up to three short prompts, saves a session"]
fn claude_resume_session_id_order() {
    claude::claude_resume_session_id_order();
}

#[test]
#[ignore = "live: uses the signed-in Claude account, sends one short prompt"]
fn claude_autocompact_option() {
    claude::claude_autocompact_option();
}

#[test]
#[ignore = "live: uses the signed-in Claude account for one sign-in status check"]
fn claude_sign_in_status() {
    claude::claude_sign_in_status();
}

// ---------------------------------------------------------------- Codex

#[test]
#[ignore = "live: uses the signed-in Codex account for one sign-in status check"]
fn codex_sign_in_status() {
    codex::codex_sign_in_status();
}

#[test]
#[ignore = "live: uses the signed-in Codex account; starts no thread"]
fn codex_model_lookup() {
    codex::codex_model_lookup();
}

#[test]
#[ignore = "live: uses the signed-in Codex account, sends up to one short prompt, saves threads"]
fn codex_thread_model_and_effort() {
    codex::codex_thread_model_and_effort();
}

// ---------------------------------------------------------------- list commands

#[test]
#[ignore = "live: uses the signed-in OpenCode account; sends no prompt"]
fn opencode_model_lookup() {
    lists::opencode_model_lookup();
}

#[test]
#[ignore = "live: uses the signed-in OpenCode account; sends no prompt"]
fn opencode_parent_plugin() {
    lists::opencode_parent_plugin();
}

#[test]
#[ignore = "live: uses the signed-in Pi account; sends no prompt"]
fn pi_model_lookup() {
    lists::pi_model_lookup();
}

#[test]
#[ignore = "live: uses the signed-in Antigravity account; sends no prompt"]
fn antigravity_model_lookup() {
    lists::antigravity_model_lookup();
}

// ---------------------------------------------------------------- ACP

#[test]
#[ignore = "live: uses the signed-in OpenCode account, sends two short prompts, saves sessions"]
fn opencode_full_access() {
    acp::opencode_full_access();
}

#[test]
#[ignore = "live: uses the signed-in OpenCode account, sends up to four short prompts, saves sessions"]
fn opencode_subagent_permissions() {
    acp::opencode_subagent_permissions();
}

#[test]
#[ignore = "live: uses the signed-in OpenCode account, sends up to four short prompts, saves sessions"]
fn opencode_full_access_with_config() {
    acp::opencode_full_access_with_config();
}

#[test]
#[ignore = "live: uses the signed-in OpenCode account, saves a session; sends no prompt"]
fn opencode_controls_and_resume() {
    acp::opencode_controls_and_resume();
}

#[test]
#[ignore = "live: uses the signed-in Antigravity account; sends no prompt"]
fn antigravity_acp_controls() {
    acp::antigravity_acp_controls();
}

// ---------------------------------------------------------------- sandboxed key test

#[test]
fn sandbox_stub() {
    sandbox::sandbox_stub();
}

#[test]
#[ignore = "live: runs the installed Antigravity CLI in a sandbox with an empty home and a dummy key, never a real account"]
fn antigravity_key_session() {
    sandbox::antigravity_key_session();
}

#[test]
#[ignore = "live: like antigravity_key_session, with a local test server; never a real account"]
fn antigravity_key_session_with_server() {
    sandbox::antigravity_key_session_with_server();
}

#[test]
#[ignore = "live: like antigravity_key_session_with_server, with the Gemini provider set in its temporary home; never a real account"]
fn antigravity_key_session_with_provider_setting() {
    sandbox::antigravity_key_session_with_provider_setting();
}

#[test]
#[ignore = "runs sandboxed stub programs and one blocked connection attempt; no CLI or real account"]
fn sandbox_blocks_programs_and_remote_connections() {
    sandbox::sandbox_blocks_programs_and_remote_connections();
}

// ---------------------------------------------------------------- offline checks

#[test]
fn json_formats_need_the_known_fields_and_types() {
    offline::json_formats_need_the_known_fields_and_types();
}

#[test]
fn text_formats_need_the_exact_separators_and_columns() {
    offline::text_formats_need_the_exact_separators_and_columns();
}

#[test]
fn sign_in_results_use_only_fixed_text() {
    offline::sign_in_results_use_only_fixed_text();
}

#[test]
fn codex_choices_differ_from_the_baseline_defaults_and_each_other() {
    offline::codex_choices_differ_from_the_baseline_defaults_and_each_other();
}

#[test]
fn codex_values_have_their_own_labels() {
    offline::codex_values_have_their_own_labels();
}

#[test]
fn autocompact_reports_are_read_without_keeping_text() {
    offline::autocompact_reports_are_read_without_keeping_text();
}

#[test]
fn permission_options_use_only_known_kinds() {
    offline::permission_options_use_only_known_kinds();
}

#[test]
fn turns_that_end_early_are_not_completed() {
    offline::turns_that_end_early_are_not_completed();
}

#[test]
fn only_reads_from_the_tested_session_count() {
    offline::only_reads_from_the_tested_session_count();
}

#[test]
fn stderr_mentions_of_the_option_are_noticed() {
    offline::stderr_mentions_of_the_option_are_noticed();
}

#[test]
fn frames_stop_at_the_deadline_even_if_more_are_waiting() {
    offline::frames_stop_at_the_deadline_even_if_more_are_waiting();
}

#[test]
fn versions_are_numbers_only() {
    offline::versions_are_numbers_only();
}

#[test]
fn children_inherit_only_the_base_environment() {
    offline::children_inherit_only_the_base_environment();
}

#[test]
#[ignore = "runs the login shell's startup files and a stub that reports variable names; no CLI or real account"]
fn login_shell_adds_no_agent_session_variables() {
    offline::login_shell_adds_no_agent_session_variables();
}

#[test]
fn processes_in_other_groups_are_found_and_ended() {
    offline::processes_in_other_groups_are_found_and_ended();
}

#[test]
fn live_checks_start_only_when_named_and_with_their_own_program() {
    offline_checks::live_checks_start_only_when_named_and_with_their_own_program();
}

#[test]
fn ignored_checks_all_need_their_own_name() {
    offline_checks::ignored_checks_all_need_their_own_name();
}

#[test]
fn codex_lookup_waits_for_its_marker_and_prints_only_labels() {
    offline_checks::codex_lookup_waits_for_its_marker_and_prints_only_labels();
}

#[test]
fn a_failed_sandbox_stub_proves_nothing() {
    offline::a_failed_sandbox_stub_proves_nothing();
}

#[test]
fn key_results_claim_only_what_the_sessions_show() {
    offline::key_results_claim_only_what_the_sessions_show();
}

#[test]
fn the_provider_setting_is_only_written_to_an_empty_temporary_home() {
    offline::the_provider_setting_is_only_written_to_an_empty_temporary_home();
}

#[test]
fn the_codex_thread_check_uses_a_new_folder_for_each_process() {
    offline_checks::the_codex_thread_check_uses_a_new_folder_for_each_process();
}

#[test]
fn model_lookups_print_one_answer_about_the_list_and_save_nothing() {
    offline_checks::model_lookups_print_one_answer_about_the_list_and_save_nothing();
}

#[test]
fn unclear_autocompact_mentions_are_inconclusive() {
    offline_checks::unclear_autocompact_mentions_are_inconclusive();
}

#[test]
fn opencode_subagent_results_need_full_access_in_the_main_session() {
    offline_checks::opencode_subagent_results_need_full_access_in_the_main_session();
}

#[test]
fn requests_the_adapter_refuses_rule_out_full_access() {
    offline_checks::requests_the_adapter_refuses_rule_out_full_access();
}

#[test]
fn config_access_needs_each_sessions_own_read_without_asking() {
    offline_checks::config_access_needs_each_sessions_own_read_without_asking();
}

#[test]
fn only_a_sessions_own_read_proves_its_access() {
    offline::only_a_sessions_own_read_proves_its_access();
}

#[test]
fn crashes_are_not_missing_features_or_timeouts() {
    offline_checks::crashes_are_not_missing_features_or_timeouts();
}

#[test]
fn the_opencode_resume_check_keeps_the_made_up_id_apart() {
    offline_checks::the_opencode_resume_check_keeps_the_made_up_id_apart();
}

#[test]
fn saved_model_samples_are_made_up_and_fit_their_formats() {
    offline::saved_model_samples_are_made_up_and_fit_their_formats();
}

#[test]
fn waits_that_do_not_fit_stop_the_check() {
    offline::waits_that_do_not_fit_stop_the_check();
}

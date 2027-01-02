//! The contract suite: every statement of the `Store` trait (T1 to D1, `stonetread-core`'s
//! `store.rs`) as tests written once against `dyn Store`, and the reads and sweeps that have no
//! statement of their own (`reads`).
//!
//! A store runs the suite through a [`Harness`] and the [`contract_tests!`] macro:
//!
//! ```ignore
//! #[macro_use]
//! mod contract;
//!
//! async fn harness() -> Option<contract::Harness> { .. }
//!
//! contract_tests!(crate::harness, any());
//! ```
//!
//! The constructor is async and makes a fresh, empty store for each test: for a database, one
//! empty database per test, since thread ids are fixed strings (`t-1`), the sweeps and counts
//! look across threads, and some tests compute ids that must not exist. Its cleanup belongs in
//! [`Harness::cleaned_up_by`], whose `Drop` also runs when the test panics. Returning `None`
//! skips the test (it should say why on stderr). Each test is named for its statement, and
//! the doc comment of every test that covers one of `schema_checks.sql`'s 28 groups names the
//! group.

pub mod attachments;
pub mod build;
pub mod concurrent;
pub mod delegated_receipts;
pub mod delegated_storage;
pub mod dispatch_answers;
pub mod dispatch_stop;
pub mod dispatch_subagents;
pub mod fence;
pub mod fenced;
pub mod grants;
pub mod input;
pub mod isolation;
pub mod limits;
pub mod outbox_prune_delete;
pub mod ownership;
pub mod reads;
pub mod reconcile;
pub mod requests;
pub mod run_writes;
pub mod standalone;
pub mod stop;
pub mod subagents;
pub mod teams;
pub mod time_and_keys;
pub mod usage;

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use stonetread_core::{ClockOffset, Store};

/// One store to run the suite on, and its time.
pub struct Harness {
    /// The store, as the first process.
    pub store: Arc<dyn Store>,
    /// The offset every handle of this harness adds to its clock.
    pub clock: ClockOffset,
    /// A second handle on the same database: another process, sharing `clock`.
    pub second: Arc<dyn Store>,
    /// Kept until the harness is dropped, after the stores: a store's cleanup (a MySQL test
    /// drops its database), which runs even when the test fails. Held only for its `Drop`.
    #[allow(dead_code)]
    cleanup: Option<Box<dyn Any + Send + Sync>>,
}

impl Harness {
    /// A harness on `store`; `second` is another handle on the same database, sharing `clock`.
    pub fn new(store: Arc<dyn Store>, clock: ClockOffset, second: Arc<dyn Store>) -> Self {
        Self {
            store,
            clock,
            second,
            cleanup: None,
        }
    }

    /// Keeps `cleanup` until the harness is dropped; its `Drop` cleans up after the test.
    // The memory harness has nothing to clean up.
    #[allow(dead_code)]
    #[must_use]
    pub fn cleaned_up_by(mut self, cleanup: impl Any + Send + Sync) -> Self {
        self.cleanup = Some(Box::new(cleanup));
        self
    }

    /// Lets time pass for every handle of this harness.
    pub fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }
}

/// Expands every test of the suite into a `#[tokio::test]` that runs it on the store the
/// constructor makes. The constructor is a path from the crate root, such as
/// `crate::harness`, to an `async fn() -> Option<Harness>`.
macro_rules! contract_tests {
    ($harness:path, $skip:meta) => {
        contract_tests! { @expand $harness, $skip;
            attachments: [
                each_run_id_keeps_its_ordered_files_after_absorption,
                standalone_retries_keep_the_original_delivery_and_version,
                history_echoes_cannot_reselect_or_replace_files,
                file_turns_wait_for_their_own_worker_and_resume_once,
                model_and_tool_files_commit_once_with_their_events,
                invalid_input_cannot_seed_a_file_selection,
                dispatch_steps_share_the_pinned_input,
            ],
            delegated_storage: [
                a_fixed_root_deadline_fences_an_answer_during_a_pause,
                expired_parent_prevents_a_grant_before_the_sweep,
                an_open_pause_extends_both_deadlines_at_commit,
                cancelled_parent_stops_an_approved_batch_before_start,
                the_same_child_can_continue_and_start_an_approved_call,
                archival_rolls_back_private_and_public_questions_together,
                archive_racing_an_answer_leaves_no_private_resume,
                a_private_run_cannot_open_a_question_after_owner_deletion,
                child_interrupt_waits_for_final_delivery,
                partial_answer_remembers_in_parent_and_cancels_only_the_carrier,
                archived_owner_never_resumes_a_child,
                stopping_a_task_prevents_a_late_grant,
                cancelling_the_first_team_run_reaches_its_approval_carrier,
            ],
            time_and_keys: [
                t1_now_is_utc,
                parity_lease_deadlines_use_whole_microseconds,
                t1_every_time_written_is_the_stores_clock,
                t2_advancing_the_offset_moves_the_clock_of_every_handle,
                t2_absolute_times_are_computed_from_the_durations_given,
                k1_the_first_request_makes_the_thread,
                k1_the_first_input_makes_the_thread,
                k1_an_unknown_thread_is_none,
                k1_stopping_or_closing_an_unknown_thread_is_thread_not_found,
                k2_a_run_id_may_be_used_again_in_another_thread,
                k3_message_seqs_count_from_one_without_gaps,
                k3_event_seqs_count_from_one_without_gaps,
                k4_a_message_id_already_in_the_thread_is_not_stored_again,
                k4_the_same_id_may_be_stored_once_for_each_agent,
                k5_an_archived_thread_refuses_requests_and_input,
                k5_an_archived_thread_starts_no_run,
                k5_a_deleted_thread_refuses_requests_and_input,
            ],
            delegated_receipts: [
                concurrent_resume_is_one_answer_and_one_parent_receipt,
                invalid_resume_cannot_leave_a_partial_effect,
                first_end_wins_even_after_another_worker_answers,
                approval_by_another_author_is_always_acknowledged_privately,
                stale_end_is_ignored_even_before_the_sweep,
                foreign_gate_is_pinned_at_admission_without_its_identity,
                only_an_actual_foreign_approval_can_finish_a_queued_turn,
            ],
            requests: [
                atomic_response_reservation,
                configured_response_replays_and_rolls_back_on_conflict,
                a_candidate_run_collision_does_not_consume_the_external_key,
                atomic_mixed_response_rolls_back_approval,
                r1_a_request_stores_its_messages_and_a_queued_run,
                r2_asking_again_with_an_existing_run_id_returns_that_run_and_stores_nothing,
                r3_a_second_request_of_the_same_agent_and_requester_is_absorbed,
                r3_absorbed_skills_are_added_without_duplicates,
                r3_absorbed_client_tools_replace_the_queued_runs_only_when_given,
                r3_an_absorbed_starts_after_replaces_the_queued_runs,
                r3_an_absorbed_request_without_starts_after_keeps_the_queued_runs,
                r3_an_absorbed_starts_after_is_dropped_when_the_queued_run_carries_a_step_on,
                r3_requests_by_different_people_queue_separately,
                r3_nobody_is_a_requester_like_any_other,
                r4_an_absorbed_request_with_a_given_run_id_leaves_a_merged_row,
                r4_an_absorbed_request_without_a_given_run_id_leaves_no_row,
                r5_starts_after_an_unknown_run_is_run_not_found_and_stores_nothing,
                r6_stored_messages_are_told_through_the_plan,
                r6_the_plan_is_not_called_when_nothing_visible_was_stored,
                r6_news_goes_inside_the_run_in_progress_and_wraps_otherwise,
                r3_a_run_never_waits_for_itself,
                absorbed_dependency_must_leave_the_queue_acyclic,
                tracked_question_message_retries_preserve_the_original_answer,
                mixed_response_verifies_settled_effects_before_committing,
                r5_starts_after_a_merged_run_waits_for_the_run_it_merged_into,
            ],
            standalone: [
                parity_standalone_purge_marks_the_head_and_preserves_the_cutoff,
                host_invocations_reserve_one_private_input_and_refuse_conflicting_replays,
                standalone_runs_have_private_input_and_independent_leases,
                standalone_admission_replays_or_rejects_the_original_immutable_input,
                standalone_takeover_reuses_the_fenced_journal_and_hides_conversation_summaries,
                standalone_input_and_cancel_cannot_create_a_scope,
                a_remembered_standalone_approval_stays_in_its_execution_scope,
                standalone_retention_respects_the_cutoff_and_reserves_the_root,
                two_standalone_admissions_with_the_same_id_store_input_once,
                concurrent_conflicting_standalone_admissions_keep_only_the_winner,
            ],
            ownership: [
                o1_start_run_makes_the_run_running_with_its_lease_and_run_started,
                o1_a_run_that_is_not_queued_does_not_start,
                o2_a_second_run_does_not_start_in_a_busy_thread,
                o2_a_busy_thread_refuses_a_start_from_another_process,
                o3_a_run_does_not_start_while_its_agent_waits_for_an_answer,
                o3_a_pending_client_tool_call_holds_the_agent_back,
                o3_another_agents_run_starts_meanwhile,
                o3_a_question_that_does_not_wait_holds_nothing_back,
                o4_a_run_waits_while_the_run_it_follows_is_queued,
                o4_a_run_waits_while_the_run_it_follows_is_running,
                o4_a_run_waits_while_the_run_it_follows_ended_on_a_pending_question,
                o4_a_run_waits_while_the_run_it_follows_has_a_client_tool_call_open,
                o4_a_run_starts_once_the_run_it_follows_has_ended,
                o4_a_run_starts_once_the_question_is_closed_and_nothing_carries_on,
                start_run_answers_with_the_first_check_that_holds,
                o3_an_agent_that_waits_answers_before_the_run_it_follows,
                o5_a_run_that_carries_a_step_on_waits_for_nothing,
                o6_take_over_waits_for_the_lease_to_pass,
                o6_take_over_raises_attempt_and_keeps_write_seq,
                o6_of_two_processes_that_take_over_one_gets_the_run,
                o6_only_a_running_run_is_taken_over,
                o7_renew_moves_the_lease_where_owner_and_attempt_match,
                o7_a_run_that_does_not_match_is_lost,
                o7_renew_reports_a_requested_stop,
                o7_renew_does_not_touch_write_seq,
                o8_a_released_run_can_be_taken_over_at_once,
                o8_a_release_by_another_owner_changes_nothing,
                o6_a_takeover_after_a_lapsed_lease_is_a_failed_attempt,
                o8_a_hand_over_is_no_failed_attempt_and_a_release_after_failure_is,
                o6_a_hand_over_counts_for_one_takeover_only,
                o8_a_runs_record_shows_its_handed_over_mark,
                o1_a_start_counts_no_failed_attempt,
                o9_startable_runs_lists_only_runs_that_could_start,
                o9_carrying_runs_come_first_then_oldest_first,
            ],
            fence: [
                w1_a_write_with_the_current_fence_is_applied_and_raises_write_seq,
                w1_every_fenced_write_raises_write_seq_by_one,
                w2_the_same_write_again_is_already_applied_and_writes_nothing,
                w2_a_repeated_step_stores_its_messages_once,
                w2_a_finish_written_again_is_already_applied,
                w3_after_a_takeover_the_old_fence_is_lost_and_the_new_one_writes,
                w3_a_finished_run_gives_lost,
                w1_a_flushed_payload_comes_back_unchanged,
                w4_any_other_mismatch_is_out_of_step,
                w5_methods_without_a_fence_never_change_write_seq,
                w5_queued_rows_and_a_cancelled_run_keep_their_write_seq,
                w6_each_batch_is_judged_on_its_own,
                w7_a_write_for_a_purged_run_is_lost,
                w7_starting_taking_over_or_stopping_an_unknown_run_is_run_not_found,
                w6_a_batch_without_events_refuses_the_whole_call,
            ],
            run_writes: [
                p1_prepare_run_stores_the_snapshot_model_and_first_boundary,
                p1_hidden_messages_are_hidden_and_for_the_runs_agent_only,
                p1_prepare_run_reads_the_agents_unread_answers,
                p1_answers_asked_for_another_requester_are_not_read,
                p1_another_agents_answers_are_not_read,
                b2_another_agents_answer_is_no_input,
                f3_a_finish_queues_no_reader_for_another_agents_answer,
                b1_every_step_stores_its_model_call_with_the_boundary_after_the_call,
                b2_without_input_the_boundary_stays,
                b2_an_answer_to_a_posted_question_is_read_at_the_next_step,
                b2_a_queued_run_of_the_same_requester_is_merged,
                b2_merge_checks_the_running_and_queued_bindings,
                b2_runs_that_waited_for_the_merged_run_wait_for_the_running_one,
                b2_nothing_is_merged_unless_asked,
                b2_a_queued_run_with_starts_after_is_not_merged,
                b2_a_queued_run_with_picked_skills_is_not_merged,
                b3_a_queued_run_of_another_requester_or_agent_is_never_merged,
                b3_after_a_merge_the_same_person_can_queue_again,
                s1_write_step_stores_messages_calls_events_and_usage,
                s1_a_step_that_fails_stores_nothing,
                s2_a_pending_call_starts_when_a_gate_let_it_through,
                s2_an_approved_call_starts_once,
                s2_a_call_in_another_status_is_left_alone,
                s3_a_call_let_through_by_a_live_grant_starts_and_records_it,
                s3_rechecks_the_entire_destination,
                s3_a_revoked_or_expired_grant_is_gone,
                s4_a_call_is_run_again_once,
                s4_a_retry_start_clears_the_calls_error,
                s5_a_call_changes_only_from_an_expected_status,
                s5_a_result_is_stored_once,
                s5_a_results_allowed_by_and_approved_by_read_back,
                s5_a_result_with_an_id_the_thread_has_is_refused,
                s5_a_call_a_gate_refused_is_denied_without_a_question,
                s5_a_call_of_an_earlier_run_can_be_updated,
                s6_the_account_is_written_once,
                s7_allowed_by_is_written_once,
                q1_post_question_stores_the_question_its_card_and_events,
                q1_asking_again_with_the_same_id_writes_the_question_once,
                q1_the_asked_result_is_written_with_the_question,
                m1_one_summary_per_thread_agent_and_range,
                m1_two_agents_may_summarize_the_same_range,
                m2_start_model_call_stores_a_row_without_a_boundary,
                m3_finishing_a_model_call_writes_its_usage,
                m1_a_summary_saved_again_still_finishes_its_model_call,
                f1_a_failed_runs_error_is_kept,
                f1_finish_writes_everything_and_frees_the_thread,
                f1_the_terminal_plan_sees_the_runs_new_interrupts,
                f1_an_interrupted_finish_of_a_run_asked_to_stop_is_written_cancelled,
                f1_any_other_finish_of_a_run_asked_to_stop_is_written_as_given,
                f1_a_finish_that_fails_writes_nothing,
                f2_a_blocking_question_moves_its_call_to_wait,
                f2_a_second_question_with_the_same_id_fails_the_finish,
                f3_an_unread_answer_gets_a_run_that_reads_it,
                f4_a_merged_run_gets_no_outbox_rows,
                f5_a_client_tool_question_gets_its_clock_when_no_interrupt_is_pending,
                f5_a_new_interrupt_stops_the_client_tool_clock,
                s1_tool_calls_without_their_assistant_message_are_invalid,
                s1_tool_calls_on_an_assistant_message_already_stored_are_invalid,
                public_message_ids_keep_their_source_and_run,
                s2_an_unknown_call_fails_the_whole_start,
                q1_a_posted_question_never_blocks,
                f1_a_finish_must_end_the_run,
            ],
            dispatch_answers: [
                reader_waits_for_approval_and_leaves_the_ordinary_queue_alone,
                approval_before_reply_keeps_one_carrier,
                approval_with_reply_keeps_one_carrier,
                expiry_releases_the_reserved_reader,
                late_reply_stays_outside_the_finished_dispatch,
                earlier_question_joins_the_current_waiter,
                earlier_questions_join_a_ready_carrier_across_interruptions,
                previous_step_reply_stays_separate_when_the_agent_repeats,
            ],
            input: [
                keyed_batch_rollback_and_replay,
                keyed_nonblocking_replies_keep_the_submitted_type,
                a1_a_call_that_fails_stores_nothing,
                a3_an_input_question_takes_no_approval,
                a3_an_approval_or_a_retry_takes_no_reply,
                c1_c3_x2_the_requesters_name_is_carried_on,
                a1_a_failed_call_leaves_no_grant_and_no_event,
                a2_an_answer_is_taken_only_while_its_question_is_pending,
                a2_late_answers_cannot_authorize_calls_before_the_expiry_sweep,
                a2_with_skip_a_closed_question_is_listed_and_the_rest_goes_on,
                a2_with_fail_a_closed_question_fails_the_call,
                a3_an_approval_approves_or_rejects_its_call,
                a3_a_retry_approves_or_goes_back_to_unknown,
                a3_an_input_reply_approves_and_a_reject_rejects,
                a3_the_question_keeps_the_answer_who_gave_it_and_when,
                a4_remembering_what_was_not_offered_is_refused,
                a4_thread_offer_rejects_wider_scope_atomically,
                a4_remembering_on_anything_but_an_approving_answer_is_refused,
                a5_an_approval_that_remembers_writes_the_grant_with_it,
                a5_a_different_connection_cannot_be_remembered,
                a5_a_remembered_approval_expires_when_the_offer_says,
                a5_remembering_again_renews_the_live_grant,
                a5_an_offer_for_anyone_remembered_always_holds_everywhere,
                a6_a_client_tool_result_answers_the_call_and_is_stored,
                a6_a_result_records_who_gave_it,
                a6_a_result_for_a_call_that_has_one_is_ignored,
                a6_a_result_for_an_unknown_call_is_refused,
                a7_a_message_naming_a_posted_question_answers_it,
                a7_a_message_naming_another_question_is_ordinary,
                a2_explicit_card_replies_check_pending_inside_the_write,
                a8_an_answer_to_a_question_that_did_not_wait_is_invalid,
                a9_answering_the_last_interrupt_starts_the_client_tool_clock,
                a10_the_plan_is_called_once_with_everything_the_call_did,
                c1_an_answer_picks_the_queued_run_of_the_agent_and_requester,
                c1_without_one_a_new_run_carries_the_step_on,
                c1_a_picked_run_keeps_its_request_as_it_is,
                c3_x2_a_run_the_store_makes_is_given_no_client_tools,
                c1_the_screens_client_tools_go_to_the_run_that_carries_on,
                c3_the_screens_client_tools_go_to_a_queued_reader_only,
                c1_a_client_tool_result_picks_the_carrying_run,
                c2_runs_that_waited_for_the_asking_run_wait_for_the_picked_one,
                c3_the_asking_run_reads_an_answer_while_it_runs,
                c3_else_the_agents_running_run_of_that_requester_reads_it,
                c3_else_its_queued_run_for_that_requester_reads_it,
                c3_else_a_new_run_and_never_one_of_another_requester,
                x1_cancelling_the_carrier_stops_the_step_it_carries_on,
                x1_cancelling_the_asking_run_stops_its_carrier,
                x1_a_stopped_thread_leaves_a_rejected_call_rejected,
                c1_a_queued_reader_picked_as_a_carrier_continues_the_step,
                p1_a_reader_picked_as_a_carrier_still_reads_its_answer,
                x1_stopping_a_reader_that_carries_a_step_stops_the_step,
                x1_stopping_the_carrier_of_a_rejected_call_leaves_it_rejected,
                x2_an_expired_approval_is_carried_by_the_queued_reader,
                a4_an_offer_without_a_key_offers_nothing,
                a5_remembering_without_who_answered_is_invalid,
                a6_a_result_is_stored_under_the_screens_message_id,
                a6_a_message_id_already_in_the_thread_is_refused,
                a6_a_result_for_a_call_that_no_longer_waits_is_ignored,
                a7_who_answered_is_the_author_or_the_sender,
                a8_an_answer_to_a_client_tool_question_is_invalid,
            ],
            dispatch_subagents: [
                a_result_before_the_asking_runs_finish_leaves_the_step_with_that_run,
                a_finish_after_the_last_result_goes_on_with_the_reserved_carrier,
                a_failed_asking_run_cancels_the_carrier_its_result_reserved,
                an_unread_answer_at_the_finish_is_read_by_the_reserved_carrier,
                a_failed_asking_run_closes_its_parked_calls,
                a_park_after_a_stop_is_stored_closed,
                archiving_a_parked_step_cancels_the_plan,
                archiving_a_parked_step_cancels_its_reserved_carrier,
                a_park_in_an_archived_thread_does_not_let_the_step_succeed,
                an_expired_client_wait_leaves_the_plan_working_on_its_sub_agent,
            ],
            dispatch_stop: [
                cancellation_before_client_tool_finish_survives_takeover,
                stopping_first_run_cancels_partial_reply_reservation,
                cancellation_before_expiry_closes_the_client_wait,
                partial_purge_keeps_the_plan_until_the_run_is_gone,
            ],
            reconcile: [
                delegated_observation_preserves_the_requester_and_owner,
                observation_only_rejects_a_resend_under_the_store_lock,
                a_stale_target_never_selects_the_call_by_its_key_alone,
                closed_or_overdue_waits_cannot_be_reconciled,
                a_real_answer_and_an_observation_cannot_both_win,
                observation_preserves_the_original_decision_and_sibling_waits,
                lost_observation_reply_recovers_exactly_once_and_rolls_back_bad_news,
            ],
            stop: [
                a_policy_withdrawal_preserves_siblings_and_the_client_clock,
                withdrawal_cannot_replace_a_decision_or_an_overdue_approval,
                x1_cancelling_a_running_run_asks_its_owner_to_stop,
                x1_cancelling_a_queued_run_cancels_it,
                observed_stop_survives_an_earlier_ack,
                x1_a_finished_run_keeps_its_status_and_its_questions_are_cancelled,
                x1_an_approved_call_never_runs_after_a_stop,
                x1_cancelling_a_thread_stops_every_run,
                x1_cancelling_an_absorbed_request_cancels_the_run_that_absorbed_it,
                x1_cancelling_a_merged_run_stops_the_run_it_was_merged_into,
                x2_only_a_pending_question_past_its_time_expires,
                x2_an_expired_question_expires_its_call_and_picks_the_carrying_run,
                x2_a_question_that_does_not_gate_its_call_queues_no_run,
                x2_the_call_of_a_question_that_does_not_wait_is_left_alone,
                x2_a_call_waiting_on_its_retry_is_left_alone_by_a_question_that_does_not_wait,
                x3_news_while_a_run_is_in_progress_carries_its_id,
                x3_closed_questions_are_told_through_the_plan,
                x3_expiring_the_last_interrupt_starts_the_client_tool_clock,
                x3_a_stop_that_closes_the_last_interrupt_starts_the_client_tool_clock,
                x4_cancel_requests_lists_running_runs_asked_to_stop,
                x4_an_empty_list_of_runs_or_threads_reads_nothing,
                x1_a_cancel_cancels_the_call_of_each_question_it_closes,
            ],
            usage: [
                scoped_synchronous_runs_and_pending_wait,
                team_status_and_tokens_do_not_depend_on_reconciliation,
            ],
            teams: [
                parity_a_late_finish_cannot_restore_a_purged_childs_state,
                keyed_steering_lost_revision_does_not_claim_the_id,
                revision_guards_state_and_news,
                selected_team_pages,
                publication_commits_once_with_its_revision,
                publication_matches_the_task_and_root,
                question_sequence_fences_the_snapshot,
                only_a_live_writer_can_retry_a_revision_conflict,
                late_foreground_commands_cannot_launch_or_mutate_teams,
                another_worker_resumes_the_private_journal,
                a_delayed_stop_cannot_cancel_a_followup,
                admission_needs_the_current_open_team,
                admission_checks_the_instance_owner,
                archived_team_reservations_never_start,
                purging_removes_only_the_owning_threads_teams,
            ],
            subagents: [
                sp1_parking_waits_for_the_sub_agents_with_their_questions,
                sp2_only_a_sub_agents_question_for_a_known_call_is_parked,
                sp2_only_a_pending_call_parks_under_its_own_question,
                k6_archiving_closes_the_parked_calls,
                f6_a_finish_tells_the_parked_calls_a_stop_closed_while_it_ran,
                a11_a_sub_agents_result_closes_its_call_and_question,
                a11_a_failed_or_stopped_sub_agent_leaves_its_status_and_error,
                a11_a_result_delivered_twice_is_taken_once,
                a11_the_last_result_picks_the_run_that_carries_on,
                a11_a_result_that_does_not_fit_is_refused,
                a11_a_clients_message_cannot_take_the_results_id,
                a6_a8_only_the_engine_gives_a_parked_call_its_result,
                o3_v4_a_sub_agent_holds_back_every_run_of_its_agent,
                o3_c1_a_message_while_sub_agents_work_waits_for_them,
                x2_an_expired_sub_agent_expires_its_call_and_the_last_carries_on,
                x1_a_stop_cancels_parked_calls_and_their_questions,
                rd_questions_are_read_by_kind_and_asking_run,
                d2_a_sub_agent_is_taken_only_while_its_parent_is_there,
                d2_new_child_needs_its_own_open_wait,
                d2_queued_child_rechecks_its_deadline,
                d2_purging_a_deleted_conversation_purges_its_sub_agents_first,
                d2_a_standalone_parent_is_purged_with_its_settled_sub_agents,
                a11_x2_one_result_and_one_expiry_carry_on_once,
                a11_a_result_while_the_asking_run_runs_waits_for_its_finish,
                a11_late_result_expires_before_the_sweep,
                f6_early_result_preserves_user_input_on_parent_failure,
                x1_a_stop_after_some_sub_agents_are_done_closes_the_rest,
                d1_deleting_a_thread_closes_its_parked_calls,
                sp1_a_standalone_parent_parks_carries_on_stops_and_is_purged,
            ],
            grants: [
                parity_grant_retention_uses_a_strict_cutoff,
                history_retention_preserves_live_grants_and_observer_cost_history,
                g1_a_grant_matches_its_agent_key_account_requester_and_thread,
                g1_connection_owner_and_target_are_independent_in_live_grants,
                g1_the_account_is_compared_byte_for_byte,
                g1_a_run_nobody_asked_for_matches_only_a_grant_for_anyone,
                g1_a_grant_for_every_thread_and_anyone_matches_elsewhere,
                g1_no_account_and_an_empty_account_are_the_same,
                g1_an_expired_grant_no_longer_matches,
                g2_the_narrower_grant_wins,
                g3_one_live_row_per_five_things_renewed_not_duplicated,
                g3_a_revoked_row_does_not_stand_in_the_way,
                g4_a_grant_must_say_whose_and_where,
                g1_an_account_with_a_trailing_space_is_another_account,
                g4_a_grant_names_a_thread_that_is_there_and_not_deleted,
                g4_a_bad_key_account_or_id_is_refused,
                g5_a_revoked_grant_stays_and_no_longer_matches,
                g6_purging_removes_the_threads_grants_and_unlinks_the_others,
            ],
            outbox_prune_delete: [
                parity_history_retention_is_oldest_first_across_scopes,
                parity_model_retention_uses_a_strict_cutoff,
                parity_purge_tracks_the_remaining_event_prefix,
                v1_due_observers_lists_rows_whose_time_has_come,
                v1_an_abandoned_row_is_never_due,
                v2_observers_untried_while_a_row_was_never_tried,
                v3_of_two_processes_one_claims_a_due_row,
                v3_a_delivered_row_is_removed,
                v3_a_failed_row_is_tried_again_later_or_abandoned,
                e1_old_events_are_pruned_from_the_oldest_up,
                e1_the_run_in_progress_keeps_its_events,
                e1_a_run_started_without_events_keeps_its_events,
                e1_pruning_stops_at_max_rows_and_says_there_is_more,
                e1_when_nothing_is_left_the_next_event_sets_the_oldest_time,
                e2_threads_to_prune_finds_threads_by_their_oldest_event,
                e2_a_thread_with_nothing_to_prune_is_no_candidate,
                d1_delete_marks_and_stops_the_thread_and_keeps_its_row,
                d1_deleting_a_deleted_thread_changes_nothing,
                d1_after_purging_nothing_is_left_but_the_row,
                d1_purging_a_live_thread_is_refused,
                d1_delete_clears_the_state_and_purge_the_running_run,
                e1_pruning_an_unknown_thread_removes_nothing,
            ],
            reads: [
                parity_deleted_summaries_are_filtered_before_limit,
                parity_repeated_scopes_have_one_head_each,
                parity_created_before_preserves_submicrosecond_cutoffs,
                rd1_messages_come_in_seq_order_by_their_filters,
                run_admission_separates_existing_first_and_vacant,
                rd1_tails_match_exact_scope_and_last_source_position,
                rd1_public_id_seeks_within_one_scope_and_preserves_projection,
                rd1_paged_messages_keep_only_their_own_calls_in_order,
                rd2_tool_calls_come_in_message_and_ordinal_order_by_their_filters,
                rd10_an_empty_id_list_reads_no_call_and_no_question,
                rd3_questions_come_in_the_order_they_were_made,
                rd3_runs_come_in_the_order_they_were_made,
                rd3_first_continuation_ignores_later_readers,
                rd3_runs_by_the_highest_input_first_made_before_a_time,
                reads_run_summaries_without_a_thread_list_read_every_thread,
                reads_run_summaries_with_a_thread_list_read_only_those_threads,
                reads_run_summaries_with_an_empty_thread_list_read_nothing,
                reads_run_summaries_newest_first,
                rd8_conversation_reads_what_a_joining_screen_needs,
                rd4_thread_heads_leave_unknown_threads_out,
                run_event_range_tracks_only_the_requested_foreground_run,
                rd5_revoking_what_is_not_live_is_false,
                rd6_the_latest_compaction_has_the_highest_through_seq,
                sweeps_list_runs_whose_lease_passed_more_than_grace_ago,
                rd7_messages_of_the_roles_asked_for,
                rd1_a_toolset_call_reads_back_with_its_toolset,
            ],
            isolation: [
                isolation_answers_results_and_expiries_stay_in_their_thread,
                isolation_call_writes_and_observers_stay_in_their_thread,
                isolation_leases_stay_in_their_thread,
                isolation_b2_never_merges_a_run_of_another_thread,
                isolation_e1_and_d1_touch_one_thread_only,
            ],
            fenced: [
                w2_w4_every_fenced_method_checks_the_fence,
                w3_w7_every_fenced_method_loses_an_old_or_purged_fence,
                w3_an_old_owners_finish_after_the_new_owner_finished_is_lost,
            ],
            limits: [
                limits_invalid_news_rolls_back_input,
                limits_invalid_terminal_payload_rolls_back_finish,
                limits_json_nested_deeper_than_a_hundred_is_refused,
                metadata_depth_includes_the_final_message_wrapper,
                limits_ids_out_of_the_rule_are_invalid_ids,
                limits_names_beyond_their_column_are_refused,
                limits_a_duration_beyond_a_thousand_years_is_refused,
                limits_a_payload_over_sixteen_mebibytes_is_refused_alike,
                limits_a_flush_of_no_batch_is_empty,
                limits_values_at_each_limit_are_stored,
                limits_an_id_and_an_account_at_their_limit_are_stored,
                limits_values_one_beyond_each_limit_are_refused,
                limits_a_payload_at_the_limit_is_stored,
                limits_a_client_tool_the_model_could_not_be_offered_is_refused,
                limits_a_model_call_to_a_name_no_tool_has_is_stored,
                limits_a_lease_owner_is_printable_ascii_without_spaces,
            ],
            ;
            concurrent: [
                r3_two_requests_of_one_person_make_one_queued_run,
                o2_of_two_starts_in_one_thread_exactly_one_runs,
                o6_of_two_take_overs_exactly_one_gets_the_run,
                v3_of_two_claims_of_a_due_row_one_gets_it,
                a2_of_two_answers_one_is_taken_and_the_call_starts_once,
                g3_two_grants_of_the_same_five_things_make_one_live_row,
                k3_a_reader_never_sees_a_gap,
                rd8_a_conversation_is_read_at_one_moment,
            ],
        }
    };
    (@expand $harness:path, $skip:meta; $( $module:ident: [ $( $test:ident ),* $(,)? ], )*;
        concurrent: [ $( $race:ident ),* $(,)? ], ) => {
        $(
            mod $module {
                $(
                    #[tokio::test]
                    #[cfg_attr($skip, ignore = "requires STONETREAD_TEST_MYSQL_URL")]
                    async fn $test() {
                        let Some(harness) = $harness().await else {
                            return;
                        };
                        crate::contract::$module::$test(&harness).await;
                    }
                )*
            }
        )*
        // The races run on several threads, so the two handles really meet.
        mod concurrent {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                #[cfg_attr($skip, ignore = "requires STONETREAD_TEST_MYSQL_URL")]
                async fn $race() {
                    let Some(harness) = $harness().await else {
                        return;
                    };
                    crate::contract::concurrent::$race(&harness).await;
                }
            )*
        }
    };
}

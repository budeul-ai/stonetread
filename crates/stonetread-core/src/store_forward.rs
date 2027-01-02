//! Signature groups for store wrappers. Plain delegation and counting happen
//! before the underlying future is polled. Methods with additional behavior
//! stay explicit in each wrapper.

#[doc(hidden)]
pub use serde_json::Value as JsonValue;
#[doc(hidden)]
pub use time::UtcDateTime;

/// Forwards groups of [`Store`](crate::Store) methods to an inner store field.
/// An optional hook receives the method name immediately before forwarding.
///
/// Inside a `Store` implementation, `forward_store_methods!((inner); reads);`
/// forwards the ordinary reads. Use `(inner, count)` to call `self.count(name)`
/// first. Implement intercepted methods explicitly instead of forwarding their
/// group. The groups are `event_writes`, `run_state`, `sweeps`, `observers`,
/// `grants`, `thread_admin`, `reads`, `maintenance` and `event_pages`.
/// An inherent impl can expose just the reads used by subscriptions, e.g.
/// `forward_store_methods!((pub(crate) inner); subscription_reads, event_pages);`.
/// The `reads` group includes `run_history`, `execution_context` and
/// `subscription_reads`. The latter includes `run_records` and `journal_reads`.
/// The `grants` group includes `grant_lookup`.
/// `recheck_questions` is opt-in. Use the default if your wrapper filters question candidates.
/// `public_messages` is a separate, opt-in group. Forward it only when
/// the inner store already applies every projection of [`Store::messages`](crate::Store::messages).
/// Otherwise the default uses the wrapper's own `messages` implementation.
/// Opt into `message_tails` only when both `thread` and `messages` are unfiltered.
/// Forward `run_admission` only if the wrapper preserves both `run` and `runs`.
/// Forward `run_event_range` only when `run` and `thread_heads` are unfiltered.
/// Enable `progress_rows` only on wrappers that preserve `run` and `questions` access.
/// To expose only run-body queries, forward `run_records, run_history, grant_lookup`.
/// [`Store::team_store`](crate::Store::team_store),
/// [`Store::supports_stop_observers`](crate::Store::supports_stop_observers),
/// [`Store::supports_public_id_hint`](crate::Store::supports_public_id_hint) and
/// [`Store::supports_delegated_approvals`](crate::Store::supports_delegated_approvals)
/// are outside these groups. Forward them explicitly only when the wrapper
/// supports all the corresponding reads and writes.
#[macro_export]
macro_rules! forward_store_methods {
    ($receiver:tt; $($group:ident),+ $(,)?) => {
        $($crate::forward_store_methods!(@group $receiver $group);)+
    };
    (@methods $receiver:tt; $(fn $name:ident $(<$lt:lifetime>)? (& $($borrow:lifetime)? self $(, $arg:ident: $ty:ty)* $(,)?) -> $ret:ty;)+) => {
        $($crate::forward_store_methods!(@method $receiver; fn $name $(<$lt>)? (& $($borrow)? self $(, $arg: $ty)*) -> $ret);)+
    };
    (@method ($vis:vis $inner:ident $(, $hook:ident)?); fn $name:ident $(<$lt:lifetime>)? (& $($borrow:lifetime)? self $(, $arg:ident: $ty:ty)*) -> $ret:ty) => {
        $vis fn $name $(<$lt>)? (& $($borrow)? self $(, $arg: $ty)*) -> $ret {
            $(self.$hook(stringify!($name));)?
            self.$inner.$name($($arg),*)
        }
    };
    (@group $receiver:tt recheck_questions) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn recheck_questions<'a>(
                &'a self,
                query: &'a $crate::store::QuestionSearch,
                known: &'a std::collections::BTreeMap<String, ($crate::ThreadId, u64)>,
            ) -> $crate::StoreFuture<'a, ($crate::store::QuestionBatch, Vec<String>)>;
        );
    };
    (@group $receiver:tt message_tails) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn message_tails<'a>(
                &'a self,
                threads: &'a [$crate::ThreadId],
            ) -> $crate::StoreFuture<'a, Vec<$crate::store::MessageTail>>;
        );
    };
    (@group $receiver:tt public_messages) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn public_messages<'a>(
                &'a self,
                keys: &'a [($crate::ThreadId, $crate::MessageId)],
            ) -> $crate::StoreFuture<'a, Vec<Option<$crate::StoredMessage>>>;
        );
    };
    (@group $receiver:tt run_admission) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn run_admission<'a>(&'a self, run: &'a $crate::RunRef, agent: &'a $crate::AgentKey) -> $crate::StoreFuture<'a, $crate::store::RunAdmission>;
        );
    };
    (@group $receiver:tt run_event_range) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn run_event_range<'a>(
                &'a self, run: &'a $crate::RunRef, by: &'a $crate::Author,
            ) -> $crate::StoreFuture<'a, Option<$crate::store::RunEventRange>>;
        );
    };
    (@group $receiver:tt run_records) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn run<'a>(&'a self, run: &'a $crate::RunRef) -> $crate::StoreFuture<'a, Option<$crate::RunRecord>>;
            fn messages<'a>(
                &'a self,
                query: &'a $crate::MessageQuery,
            ) -> $crate::StoreFuture<'a, Vec<$crate::StoredMessage>>;
            fn tool_calls<'a>(
                &'a self,
                query: &'a $crate::ToolCallQuery,
            ) -> $crate::StoreFuture<'a, Vec<$crate::ToolCallRecord>>;
            fn question_candidates<'a>(
                &'a self,
                query: &'a $crate::store::QuestionSearch,
            ) -> $crate::StoreFuture<'a, $crate::store::QuestionBatch>;
            fn questions<'a>(
                &'a self,
                query: &'a $crate::QuestionQuery,
            ) -> $crate::StoreFuture<'a, Vec<$crate::QuestionRecord>>;
        );
    };
    (@group $receiver:tt progress_rows) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn progress_rows<'a>(
                &'a self, runs: &'a [$crate::RunRef],
            ) -> $crate::StoreFuture<'a, Vec<($crate::RunRecord, Vec<$crate::QuestionRecord>)>>;
        );
    };
    (@group $receiver:tt run_history) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn runs<'a>(&'a self, query: &'a $crate::RunQuery) -> $crate::StoreFuture<'a, Vec<$crate::RunRecord>>;
            fn latest_compaction<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
                agent: &'a $crate::AgentKey,
            ) -> $crate::StoreFuture<'a, Option<$crate::CompactionRecord>>;
            fn model_calls<'a>(
                &'a self,
                run: &'a $crate::RunRef,
            ) -> $crate::StoreFuture<'a, Vec<$crate::ModelCallRecord>>;
            fn run_summaries<'a>(
                &'a self,
                query: &'a $crate::RunSummaryQuery,
            ) -> $crate::StoreFuture<'a, Vec<$crate::RunSummary>>;
        );
    };
    (@group $receiver:tt grant_lookup) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn find_grant<'a>(
                &'a self,
                lookup: &'a $crate::GrantLookup,
            ) -> $crate::StoreFuture<'a, Option<$crate::Grant>>;
        );
    };
    (@group $receiver:tt execution_context) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn tool_invocation<'a>(
                &'a self, root: &'a $crate::RunId,
            ) -> $crate::StoreFuture<'a, Option<$crate::ToolInvocation>>;
            fn scope_state<'a>(
                &'a self,
                scope: &'a $crate::ExecutionScope,
            ) -> $crate::StoreFuture<'a, Option<$crate::store_forward::JsonValue>>;
            fn dispatch_links<'a>(
                &'a self,
                scope: &'a $crate::ExecutionScope,
                inputs: &'a [$crate::MessageId],
            ) -> $crate::StoreFuture<'a, Vec<($crate::RunId, $crate::MessageId)>>;
        );
    };
    (@group $receiver:tt journal_reads) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn task_journal<'a>(
                &'a self, thread: &'a $crate::ThreadId, task_id: &'a str, by: &'a $crate::Author,
            ) -> $crate::StoreFuture<'a, Option<$crate::store::TaskJournal>>;
            fn first_continuation<'a>(
                &'a self,
                scope: &'a $crate::ExecutionScope,
                agent: &'a $crate::AgentKey,
                asking: &'a $crate::RunId,
            ) -> $crate::StoreFuture<'a, Option<$crate::RunId>>;
        );
    };
    (@group $receiver:tt event_writes) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn request_run<'a>(
                &'a self,
                request: $crate::NewRun,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::RunRequested>;
            fn dispatch_input<'a>(&'a self,input:$crate::ThreadInput,routes: ::std::collections::BTreeMap<$crate::MessageId,$crate::DispatchPlan>,events:$crate::EventPlan<'a>) -> $crate::StoreFuture<'a,$crate::InputOutcome>;
            fn record_dispatch<'a>(&'a self,thread:&'a $crate::ThreadId,message:$crate::Message,dispatch:$crate::DispatchPlan,events:$crate::EventPlan<'a>) -> $crate::StoreFuture<'a,$crate::DispatchAdmission>;
            fn dispatch_snapshot<'a>(&'a self,thread:&'a $crate::ThreadId,message:&'a $crate::MessageId) -> $crate::StoreFuture<'a,$crate::DispatchSnapshot>;
            fn request_tool_invocation<'a>(
                &'a self, request: $crate::ToolInvocation, plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::RunRequested>;
            fn accept_external_message<'a>(
                &'a self,
                request: $crate::ExternalMessageAdmission,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::ExternalMessageAccepted>;
            fn record_input<'a>(
                &'a self,
                input: $crate::ThreadInput,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::InputOutcome>;
            fn record_answer_once<'a>(
                &'a self,
                input: $crate::ThreadInput,
                request_id: &'a str,
                submitted: &'a [$crate::Answer],
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, Option<$crate::InputOutcome>>;
            fn finish_response<'a>(
                &'a self,
                scope: &'a $crate::ExecutionScope,
                request: &'a $crate::RunId,
                end: $crate::ResponseEnd,
            ) -> $crate::StoreFuture<'a, $crate::ResponseEnd>;
            fn record_response<'a>(
                &'a self,
                input: $crate::ThreadInput,
                agent: $crate::AgentKey,
                candidate_run_id: $crate::RunId,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::ResponseRecorded>;
            fn cancel<'a>(
                &'a self,
                target: $crate::CancelTarget,
                client_tool_timeout: ::std::time::Duration,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::CancelOutcome>;
            fn cancel_observed<'a>(
                &'a self,
                target: $crate::CancelTarget,
                client_tool_timeout: ::std::time::Duration,
                plan: $crate::EventPlan<'a>,
                observers: &'a [String],
            ) -> $crate::StoreFuture<'a, $crate::CancelOutcome>;
            fn expire_question<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
                question_id: &'a $crate::QuestionId,
                client_tool_timeout: ::std::time::Duration,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, Option<$crate::ExpiredQuestion>>;
            fn withdraw_approval<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                expected: &'a $crate::PendingQuestion,
                client_tool_timeout: ::std::time::Duration,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, (bool, Option<$crate::RunRecord>)>;
            fn reconcile_retry<'a>(
                &'a self,
                target: &'a $crate::store::RetryTarget,
                observation: &'a $crate::store::ToolObservation,
                client_tool_timeout: ::std::time::Duration,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, (bool, Option<$crate::RunRecord>)>;
            fn start_run<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                start: $crate::RunStartWrite,
            ) -> $crate::StoreFuture<'a, $crate::StartOutcome>;
            fn write_step<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                step: $crate::StepWrite,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<$crate::StepWritten>>;
            fn update_tool_calls<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                updates: Vec<$crate::ToolCallUpdate>,
                events: Vec<$crate::EventDraft>,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<Vec<bool>>>;
            fn post_question<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                post: $crate::PostQuestion,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<$crate::PostedQuestion>>;
            fn park_subagents<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                park: $crate::SubagentPark,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<()>>;
            fn flush_events(
                &self,
                batches: Vec<$crate::EventBatch>,
            ) -> $crate::StoreFuture<'_, Vec<$crate::Fenced<$crate::EventRange>>>;
            fn finish_run<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                finish: $crate::RunFinish,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<$crate::RunFinished>>;
            fn delete_thread<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::CancelOutcome>;
        );
    };
    (@group $receiver:tt run_state) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn now(&self) -> $crate::StoreFuture<'_, $crate::store_forward::UtcDateTime>;
            fn cancel_requests<'a>(&'a self, runs: &'a [$crate::RunRef]) -> $crate::StoreFuture<'a, Vec<$crate::RunRef>>;
            fn take_over<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                lease_owner: &'a str,
                lease_duration: ::std::time::Duration,
            ) -> $crate::StoreFuture<'a, Option<$crate::RunRecord>>;
            fn renew_leases<'a>(
                &'a self,
                lease_owner: &'a str,
                runs: &'a [($crate::RunRef,
                u32)],
                lease_duration: ::std::time::Duration,
            ) -> $crate::StoreFuture<'a, Vec<$crate::LeaseState>>;
            fn release_run<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                lease_owner: &'a str,
                attempt: u32,
                how: $crate::Release,
            ) -> $crate::StoreFuture<'a, ()>;
            fn prepare_run<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                preparation: $crate::RunPreparation,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<$crate::Prepared>>;
            fn begin_step<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                step: $crate::StepStart,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<$crate::StepInput>>;
            fn start_tool_calls<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                calls: Vec<$crate::ToolCallStart>,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<Vec<$crate::ToolCallStarted>>>;
            fn save_compaction<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                compaction: $crate::NewCompaction,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<()>>;
            fn start_model_call<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                call: $crate::ModelCallStart,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<u64>>;
            fn finish_model_call<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                fence: $crate::Fence,
                finish: $crate::ModelCallFinish,
            ) -> $crate::StoreFuture<'a, $crate::Fenced<()>>;
        );
    };
    (@group $receiver:tt sweeps) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn startable_runs(&self, limit: u32) -> $crate::StoreFuture<'_, Vec<$crate::RunRef>>;
            fn expired_leases(
                &self,
                grace: ::std::time::Duration,
                limit: u32,
            ) -> $crate::StoreFuture<'_, Vec<$crate::RunRef>>;
            fn expired_questions(
                &self,
                limit: u32,
            ) -> $crate::StoreFuture<'_, Vec<($crate::ExecutionScope, $crate::QuestionId)>>;
            fn threads_to_prune(
                &self,
                older_than: ::std::time::Duration,
                limit: u32,
            ) -> $crate::StoreFuture<'_, Vec<$crate::ExecutionScope>>;
            fn prune_events<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
                older_than: ::std::time::Duration,
                max_rows: u32,
            ) -> $crate::StoreFuture<'a, $crate::PruneOutcome>;
        );
    };
    (@group $receiver:tt observers) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn due_observers(&self, limit: u32) -> $crate::StoreFuture<'_, Vec<$crate::ObserverRow>>;
            fn due_observers_for<'a>(
                &'a self,
                names: &'a [String],
                limit: u32,
            ) -> $crate::StoreFuture<'a, Vec<$crate::ObserverRow>>;
            fn due_observer_times<'a>(
                &'a self,
                names: &'a [String],
                limit: u32,
            ) -> $crate::StoreFuture<'a, Vec<($crate::ObserverRow,Option<$crate::store_forward::UtcDateTime>)>>;
            fn claim_observer<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                observer: &'a str,
                hold_for: ::std::time::Duration,
            ) -> $crate::StoreFuture<'a, bool>;
            fn observer_delivered<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                observer: &'a str,
            ) -> $crate::StoreFuture<'a, ()>;
            fn observer_failed<'a>(
                &'a self,
                run: &'a $crate::RunRef,
                observer: &'a str,
                error: &'a str,
                retry_in: Option<::std::time::Duration>,
            ) -> $crate::StoreFuture<'a, ()>;
            fn undelivered_observers(&self) -> $crate::StoreFuture<'_, u64>;
        );
    };
    (@group $receiver:tt grants) => {
        $crate::forward_store_methods!(@group $receiver grant_lookup);
        $crate::forward_store_methods!(@methods $receiver;
            fn grant_approver<'a>(
                &'a self,
                scope: &'a $crate::ExecutionScope,
                agent: &'a $crate::AgentKey,
                grant_id: $crate::GrantId,
            ) -> $crate::StoreFuture<'a, Option<$crate::Author>>;
            fn grants<'a>(&'a self, query: &'a $crate::GrantQuery) -> $crate::StoreFuture<'a, Vec<$crate::Grant>>;
            fn put_grant(&self, grant: $crate::NewGrant) -> $crate::StoreFuture<'_, $crate::Grant>;
            fn revoke_grant<'a>(
                &'a self,
                grant_id: $crate::GrantId,
                by: &'a $crate::Author,
            ) -> $crate::StoreFuture<'a, bool>;
        );
    };
    (@group $receiver:tt thread_admin) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn archive_thread<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
                plan: $crate::EventPlan<'a>,
            ) -> $crate::StoreFuture<'a, $crate::CancelOutcome>;
            fn purge_thread<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
                max_rows: u32,
            ) -> $crate::StoreFuture<'a, bool>;
        );
    };
    (@group $receiver:tt reads) => {
        $crate::forward_store_methods!(@group $receiver execution_context);
        $crate::forward_store_methods!(@group $receiver run_history);
        $crate::forward_store_methods!(@group $receiver subscription_reads);
        $crate::forward_store_methods!(@methods $receiver;
            fn delegated_questions<'a>(
                &'a self,
                thread: &'a $crate::ThreadId,
                ids: &'a [$crate::QuestionId],
            ) -> $crate::StoreFuture<'a, Vec<$crate::QuestionRecord>>;
            fn thread_usage<'a>(
                &'a self, thread: &'a $crate::ThreadId, by: &'a $crate::Author,
            ) -> $crate::StoreFuture<'a, $crate::ThreadUsage>;
            fn task_usage<'a>(
                &'a self, thread: &'a $crate::ThreadId, task_id: &'a str, by: &'a $crate::Author,
            ) -> $crate::StoreFuture<'a, $crate::TaskUsage>;
        );
    };
    (@group $receiver:tt subscription_reads) => {
        $crate::forward_store_methods!(@group $receiver journal_reads);
        $crate::forward_store_methods!(@group $receiver run_records);
        $crate::forward_store_methods!(@methods $receiver;
            fn thread<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
            ) -> $crate::StoreFuture<'a, Option<$crate::ThreadRecord>>;
            fn thread_heads<'a>(
                &'a self,
                thread_ids: &'a [$crate::ExecutionScope],
            ) -> $crate::StoreFuture<'a, Vec<$crate::ThreadHead>>;
            fn thread_activity<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
            ) -> $crate::StoreFuture<'a, $crate::ThreadActivity>;
            fn conversation<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
            ) -> $crate::StoreFuture<'a, $crate::StoredConversation>;
            fn response_boundary<'a>(
                &'a self,
                scope: &'a $crate::ExecutionScope,
                request: &'a $crate::RunId,
            ) -> $crate::StoreFuture<'a, Option<$crate::store::ResponseBoundary>>;
            fn events<'a>(
                &'a self,
                thread_id: &'a $crate::ExecutionScope,
                after_seq: u64,
                through_seq: Option<u64>,
                limit: u32,
            ) -> $crate::StoreFuture<'a, Vec<$crate::StoredEvent>>;
        );
    };
    (@group $receiver:tt maintenance) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn prune_history(
                &self,
                inactive_grants_before: Option<$crate::store_forward::UtcDateTime>,
                completed_model_calls_before: Option<$crate::store_forward::UtcDateTime>,
                max_rows: u32,
            ) -> $crate::StoreFuture<'_, u32>;
            fn purge_standalone<'a>(
                &'a self,
                root: &'a $crate::RunId,
                finished_before: $crate::store_forward::UtcDateTime,
                max_rows: u32,
            ) -> $crate::StoreFuture<'a, bool>;
        );
    };
    (@group $receiver:tt event_pages) => {
        $crate::forward_store_methods!(@methods $receiver;
            fn event_page<'a>(
                &'a self,
                scope: &'a $crate::ExecutionScope,
                after_seq: u64,
                through_seq: Option<u64>,
                limit: u32,
                byte_limit: usize,
            ) -> $crate::StoreFuture<'a, Vec<$crate::StoredEvent>>;
        );
    };
}

//! The engine's settings and the constants that are not settings (runtime.md "담당과 인계",
//! "이벤트 쓰기와 속도", "끝난 run 알리기"; storage.md "이벤트 지우기", "보관과 삭제").

use std::time::Duration;

use stonetread_core::{Error, Result};

/// How long a store call may wait before its retries, in order (runtime.md "다시 하기": "같은
/// 쓰기 번호로 세 번까지 다시 한다").
pub(crate) const WRITE_RETRY_WAITS: [Duration; 3] = [
    Duration::from_millis(50),
    Duration::from_millis(200),
    Duration::from_millis(800),
];

/// How far past its lease a run must be before it is taken over (runtime.md "인계의 여유(1초)").
pub(crate) const TAKEOVER_GRACE: Duration = Duration::from_secs(1);

/// How long the finishing process keeps an observer row to itself (runtime.md "끝난 run 알리기":
/// 30초).
pub(crate) const OBSERVER_HOLD: Duration = Duration::from_secs(30);

/// The longest wait between two deliveries of one observer row (runtime.md: "300초까지").
pub(crate) const OBSERVER_MAX_RETRY: Duration = Duration::from_secs(300);

/// Events older than this are pruned (storage.md "이벤트 지우기": 24시간).
pub(crate) const PRUNE_AGE: Duration = Duration::from_hours(24);

/// Rows removed by one `prune_events` call (storage.md: "한 번에 1,000행").
pub(crate) const PRUNE_ROWS: u32 = 1_000;

/// `prune_events` calls for one thread in one sweep (storage.md: "thread 하나에 열 번").
pub(crate) const PRUNE_CALLS_PER_THREAD: u32 = 10;

/// Threads pruned in one sweep (storage.md: "점검 한 번에 thread 스무 개까지").
pub(crate) const PRUNE_THREADS: u32 = 20;

/// The most rows one find of the sweep asks for.
pub(crate) const SWEEP_LIMIT: u32 = 50;

/// Events read in one page when a run is taken over.
pub(crate) const EVENT_PAGE: u32 = 1_000;

/// The most events of one run that may wait to be written (runtime.md "아직 쓰지 않은 이벤트의
/// 한도": 10,000개).
pub(crate) const MAX_UNWRITTEN: usize = 10_000;

/// The most text one merged content delta holds, in bytes (F6). JSON escaping adds at most six
/// bytes a byte, so its payload stays far below core's `MAX_PAYLOAD_BYTES`.
pub(crate) const MAX_MERGED_DELTA_BYTES: usize = 64 * 1024;

/// Rows removed by one `purge_thread` call (storage.md "보관과 삭제": "한 번에 1,000행씩").
pub(crate) const PURGE_ROWS: u32 = 1_000;

/// Write jobs that may try a store call at once; the cycle call,
/// the lease and the sweep are outside this pool.
pub(crate) const WRITE_JOBS: usize = 8;

/// At the shutdown deadline, after the tools' cancel: how long the bodies get to end before they
/// are aborted, so a tool that stops cleanly is written `cancelled` by its body; inside
/// [`SHUTDOWN_MARGIN`].
pub(crate) const SHUTDOWN_TOOL_WAIT: Duration = Duration::from_millis(500);

/// After the shutdown deadline: the time left for the finishes, the last cycle and the releases.
pub(crate) const SHUTDOWN_MARGIN: Duration = Duration::from_secs(2);

/// The longest a lease, a write cycle, a sweep interval or a shutdown may be.
const MAX_SHORT_DURATION: Duration = Duration::from_hours(24);

/// The longest a client tool or a question may be waited for.
const MAX_LONG_DURATION: Duration = Duration::from_hours(366 * 24);

/// The most `delegate_task` calls one step may park (subagents.md "설정").
const MAX_SUBAGENTS_PER_STEP: usize = 64;

/// The longest wait between two looks of `RunHandle::wait` at the store.
pub(crate) const WAIT_POLL_MAX: Duration = Duration::from_secs(1);

/// A late write cycle lets out at most this many cycles' worth of text (carried over from the
/// trial's output hub).
pub(crate) const MAX_CYCLES_A_TICK: u32 = 4;

/// How the engine of one process runs (api.md "`Runtime`"). Each field has the default api.md
/// gives; `sweep_interval` is the engine's own (runtime.md "주기적으로 찾는다").
#[derive(Debug, Clone)]
pub struct EngineSettings {
    /// Optional token counters keyed by model name or by `provider:model`.
    #[cfg_attr(
        not(any(feature = "tiktoken", feature = "huggingface")),
        expect(
            clippy::zero_sized_map_values,
            reason = "Only the byte estimator exists in this build. Keep the public registry type and registration API independent of enabled tokenizers."
        )
    )]
    pub tokenizers: std::collections::BTreeMap<String, crate::TokenCounter>,
    /// The name written as `lease_owner`. Default: `worker-` and 12 hex digits of a UUID v7.
    pub worker_name: String,
    /// How long a lease lasts; it is renewed every third of it. Default 15 s.
    pub lease_duration: Duration,
    /// Deadline per fenced write, ownership operation or sweep query. Default 15 s.
    /// A timed-out fenced write is retried with its original input.
    pub store_write_timeout: Duration,
    /// Optional retry window after a fenced write's first store failure. Unset uses three retries.
    pub store_retry_for: Option<Duration>,
    /// Optional deadline for each application hook.
    pub hook_timeout: Option<Duration>,
    /// Require an explicit decision on every local tool, including skill candidates.
    pub require_declared_permissions: bool,
    /// Optional deadline for one tool execution after dispatch.
    pub tool_timeout: Option<Duration>,
    /// Maximum tool calls dispatched concurrently by one step; unlimited by default.
    pub max_parallel_tools: Option<usize>,
    /// Limit admitted model calls, including compactions, across a root operation and its continuations.
    pub operation_max_model_calls: Option<u32>,
    /// Stop dispatching more model work once reported or estimated operation tokens reach this total.
    pub operation_max_tokens: Option<u64>,
    /// Time spent in running runs of an operation; gaps between runs do not count.
    pub operation_timeout: Option<Duration>,
    /// Observer names explicitly retired by the application after draining their old workers.
    pub retired_observers: Vec<String>,
    /// The write cycle. Default 100 ms.
    pub flush_interval: Duration,
    /// How many runs this process runs at once. Default 64.
    pub max_concurrent_runs: u32,
    /// How many times a run may be taken on before it fails. Default 5.
    pub max_attempts: u32,
    /// How long `shutdown` waits for the runs. Default 20 s.
    pub shutdown_timeout: Duration,
    /// How long a client tool's result is waited for. Default 60 s.
    pub client_tool_timeout: Duration,
    /// When a question that does not say when it expires expires. Default: never.
    pub question_timeout: Option<Duration>,
    /// How often the sweep and the observer round run. Default 2 s.
    pub sweep_interval: Duration,
    /// How long a failing observer is tried again, counted from the run's finish; then it is
    /// given up with one ERROR line. Default 24 h; more than 0, at most
    /// 366 days.
    pub observer_retry_for: Duration,
    /// How long a sub-agent's task is waited for when its `Subagent` gives no timeout
    /// (subagents.md "설정"). Default 30 min; 1 s to 24 h.
    pub subagent_timeout: Duration,
    /// How many `delegate_task` calls one step may park; the calls past it fail without running.
    /// Default 8; 1 to 64.
    pub max_subagents_per_step: usize,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            tokenizers: std::collections::BTreeMap::new(),
            worker_name: default_worker_name(),
            store_write_timeout: Duration::from_secs(15),
            store_retry_for: None,
            retired_observers: Vec::new(),
            operation_max_model_calls: None,
            operation_max_tokens: None,
            operation_timeout: None,
            hook_timeout: None,
            require_declared_permissions: false,
            tool_timeout: None,
            max_parallel_tools: None,
            lease_duration: Duration::from_secs(15),
            flush_interval: Duration::from_millis(100),
            max_concurrent_runs: 64,
            max_attempts: 5,
            shutdown_timeout: Duration::from_secs(20),
            client_tool_timeout: Duration::from_mins(1),
            question_timeout: None,
            sweep_interval: Duration::from_secs(2),
            observer_retry_for: Duration::from_hours(24),
            subagent_timeout: Duration::from_mins(30),
            max_subagents_per_step: 8,
        }
    }
}

/// `worker-` and the last 12 hex digits of a UUID v7 (the random part, so two processes started
/// in the same millisecond differ).
fn default_worker_name() -> String {
    let uuid = uuid::Uuid::now_v7().simple().to_string();
    format!("worker-{}", &uuid[uuid.len() - 12..])
}

impl EngineSettings {
    /// Checks the rules of api.md "`Runtime`": `worker_name` is 1 to 128 graphic ASCII
    /// characters, every duration is above zero, a lease is at least three write cycles, and
    /// `max_concurrent_runs` and `max_attempts` are at least 1. `lease_duration`,
    /// `flush_interval`, `sweep_interval` and `shutdown_timeout` are at most 24 hours,
    /// `client_tool_timeout`, `question_timeout` and `observer_retry_for` at most 366 days.
    /// `subagent_timeout` is 1 s to 24 h and `max_subagents_per_step` 1 to 64.
    /// `INVALID_ARGUMENT` otherwise.
    pub fn validate(&self) -> Result<()> {
        stonetread_core::limits::check_lease_owner(&self.worker_name)?;
        for model in self.tokenizers.keys() {
            stonetread_core::limits::check_model_name(model)?;
            if model.trim().is_empty() {
                return Err(Error::invalid_argument("a tokenizer needs a model name"));
            }
        }
        let mut durations = vec![
            ("lease_duration", self.lease_duration, MAX_SHORT_DURATION),
            ("flush_interval", self.flush_interval, MAX_SHORT_DURATION),
            (
                "store_write_timeout",
                self.store_write_timeout,
                MAX_SHORT_DURATION,
            ),
            (
                "shutdown_timeout",
                self.shutdown_timeout,
                MAX_SHORT_DURATION,
            ),
            ("sweep_interval", self.sweep_interval, MAX_SHORT_DURATION),
            (
                "client_tool_timeout",
                self.client_tool_timeout,
                MAX_LONG_DURATION,
            ),
            (
                "observer_retry_for",
                self.observer_retry_for,
                MAX_LONG_DURATION,
            ),
        ];
        if let Some(duration) = self.store_retry_for {
            durations.push(("store_retry_for", duration, MAX_SHORT_DURATION));
        }
        if self.operation_max_model_calls == Some(0) || self.operation_max_tokens == Some(0) {
            return Err(Error::invalid_argument(
                "operation limits must be greater than zero",
            ));
        }
        if let Some(duration) = self.operation_timeout {
            durations.push(("operation_timeout", duration, MAX_LONG_DURATION));
        }
        if self.max_parallel_tools == Some(0) {
            return Err(Error::invalid_argument(
                "max_parallel_tools must be at least 1",
            ));
        }
        for (name, value) in [
            ("hook_timeout", self.hook_timeout),
            ("tool_timeout", self.tool_timeout),
        ] {
            if let Some(value) = value {
                durations.push((name, value, MAX_LONG_DURATION));
            }
        }
        if let Some(question_timeout) = self.question_timeout {
            durations.push(("question_timeout", question_timeout, MAX_LONG_DURATION));
        }
        for (name, duration, max) in durations {
            stonetread_core::limits::check_duration(name, duration)?;
            if duration.is_zero() {
                return Err(Error::invalid_argument(format!(
                    "{name} must be longer than zero"
                )));
            }
            if duration > max {
                return Err(Error::invalid_argument(format!(
                    "{name} ({duration:?}) must be at most {max:?}"
                )));
            }
        }
        if self.lease_duration < self.flush_interval * 3 {
            return Err(Error::invalid_argument(format!(
                "lease_duration ({:?}) must be at least three times flush_interval ({:?})",
                self.lease_duration, self.flush_interval
            )));
        }
        if self.max_concurrent_runs == 0 {
            return Err(Error::invalid_argument(
                "max_concurrent_runs must be at least 1",
            ));
        }
        if self.max_attempts == 0 {
            return Err(Error::invalid_argument("max_attempts must be at least 1"));
        }
        let (shortest, longest) = stonetread_core::SUBAGENT_TIMEOUT_RANGE;
        if self.subagent_timeout < shortest || self.subagent_timeout > longest {
            return Err(Error::invalid_argument(format!(
                "subagent_timeout ({:?}) must be from {shortest:?} to {longest:?}",
                self.subagent_timeout
            )));
        }
        if !(1..=MAX_SUBAGENTS_PER_STEP).contains(&self.max_subagents_per_step) {
            return Err(Error::invalid_argument(format!(
                "max_subagents_per_step must be from 1 to {MAX_SUBAGENTS_PER_STEP}"
            )));
        }
        Ok(())
    }

    /// How often a lease is renewed: a third of it (runtime.md "5초마다").
    pub(crate) fn renew_every(&self) -> Duration {
        self.lease_duration / 3
    }

    /// A run starts a model request or a tool only with at least this much lease left
    /// (runtime.md "run을 맡은 쪽도 자기 기한을 본다": "기한을 미루는 간격").
    pub(crate) fn lease_margin(&self) -> Duration {
        self.renew_every()
    }

    /// The uninterrupted span of successful store calls before this process takes a run over
    /// (runtime.md "남의 run은 조심해서 인계받는다").
    pub(crate) fn healthy_for(&self) -> Duration {
        self.lease_duration
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_worker_name_is_worker_and_twelve_hex_digits() {
        let name = EngineSettings::default().worker_name;
        let digits = name.strip_prefix("worker-").unwrap();
        assert_eq!(digits.len(), 12);
        assert!(digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
        EngineSettings::default().validate().unwrap();
    }

    #[test]
    fn the_lease_is_renewed_every_third_of_it() {
        let settings = EngineSettings::default();
        assert_eq!(settings.renew_every(), Duration::from_secs(5));
        assert_eq!(settings.lease_margin(), Duration::from_secs(5));
        assert_eq!(settings.healthy_for(), Duration::from_secs(15));
    }
}

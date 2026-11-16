-- StoneTread storage schema, draft 6 (2026-11-15). MySQL 8.4 or later (developed on 9.7),
-- InnoDB, utf8mb4.
--
-- Character sets. Nothing takes the database's default: every table says `utf8mb4` with
-- `utf8mb4_0900_bin`, and every text column says its own. Text that is compared (an account,
-- a lease owner, a model) is `utf8mb4_0900_bin`, which is NO PAD: compared byte for byte,
-- `'acme '` is not `'acme'`. Keys and ids are `ascii` with `ascii_bin`, which pads; the store
-- refuses an id with a space (`INVALID_ID`) before any statement, so padding never decides.
--
-- Draft 4 applied the decisions agreed on 2026-11-15 (docs/design/decisions.md, E to M): the
-- names from the naming review (docs/design/naming.md), questions that do not wait and input
-- read between steps (docs/design/mid-run-input.md), and a run that starts after another.
-- Draft 5 adds permissions (decisions Q1 to Q8, docs/design/permissions.md): how a tool call
-- was allowed and on which account (st_tool_calls), and remembered approvals (st_grants).
-- Draft 6 applies the last design review before implementation (docs/design/review.md): the
-- thread row says which run is in progress and how old its oldest event is, a tool call
-- counts its one retry, a question says whether answering it lets a tool call run and has a
-- kind for "run it again?", and a remembered approval says "anyone who asks" in a column of
-- its own.
-- Nothing has been deployed, so this file is rewritten in place rather than followed by a
-- second migration.
--
-- Rules the tables are built around
--   * State that changes, and anything a constraint or an index needs, is a column. Content
--     that is written once and read back whole is JSON: a message's body, an event, a run's
--     request, usage as the provider reported it. No row holds a document that grows.
--   * Every table is prefixed `st_`, so an application can keep its own tables in the same
--     database.
--   * Threads and runs have a BIGINT surrogate key for joins and a `*_key` string that the
--     outside world uses. A `*_key` here is what the API calls `*_id` and the wire `*Id`
--     (AG-UI threadId, runId); a `*_id` column is the BIGINT, used only inside the database.
--     Keys are printable ASCII compared byte for byte.
--   * Logs (messages, events) are clustered on (thread_id, seq), so one thread's rows sit
--     together on disk and are read back in order with a range scan.
--   * A sequence number is taken inside the transaction that writes the row, by raising the
--     counter on the thread row. That row stays locked until commit, so rows become visible
--     in sequence order and a reader never sees a gap.
--   * A row's own sequence number is `seq`: a message's in st_messages, an event's in
--     st_events. A `*_seq` column that points at another row, or bounds a range, is a message
--     sequence number unless `event` is in its name. A name that starts with `last_`
--     includes that number.
--   * Every transaction that writes for a run starts, once it holds the thread row, by
--     raising `st_runs.write_seq`, on the condition that `attempt` and `write_seq` still have
--     the values the writer expects. If no row changes, the writer has lost the run or has
--     already written this batch, and stops.
--   * Locks are taken in the order thread row, then run rows.
--   * Time is UTC_TIMESTAMP(6), in column defaults and in every statement. NOW() and
--     CURRENT_TIMESTAMP follow the session's time zone and are not used.
--
-- Checked against MySQL 9.7.4 in a scratch database on 2026-11-15 with
-- tests/schema_checks.sql; the checks are listed in docs/design/storage.md.

-- One conversation. `thread_key` is the AG-UI threadId. What a thread belongs to (a
-- project, a workspace) is the application's to record, in its own tables.
--
-- A thread row is never removed. Archiving sets `archived_at`: no run starts in it.
-- Deleting sets `deleted_at` and removes the thread's contents, and the row stays so that
-- its key and its sequence numbers are not used again.
CREATE TABLE st_threads (
  id                    BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  thread_key            VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- Last sequence numbers handed out in st_messages and st_events for this thread. A
  -- process that serves subscribers of threads it is not writing to reads
  -- `last_event_seq` to learn that there is something new.
  last_message_seq      BIGINT UNSIGNED NOT NULL DEFAULT 0,
  last_event_seq        BIGINT UNSIGNED NOT NULL DEFAULT 0,
  -- Events up to and including this seq have been pruned: an event is removed 24 hours
  -- after it was written, except the events of the run in progress. A subscriber whose next
  -- event would be at or below it is resynchronized from a snapshot.
  last_pruned_event_seq BIGINT UNSIGNED NOT NULL DEFAULT 0,
  -- When the oldest event that has not been pruned was written; NULL when there is none.
  -- Set by the write that stores the first event after a prune, moved on by the prune. The
  -- pruning sweep finds threads by it, so st_events needs no index of its own.
  oldest_event_at       DATETIME(6) NULL,
  -- The run in progress in this thread (st_runs.id), or NULL. Set by the transaction that
  -- starts a run and cleared by the one that ends it; both hold this row. A process that
  -- writes an event for something that happens outside its own run (a person's message, an
  -- answer, an expiry) holds this row as well and reads this column to decide: a CUSTOM
  -- event inside the run in progress, or a wrapping run of its own. It states the same fact
  -- as uq_runs_one_running, where the thread's lock makes it safe to read. Such a writer
  -- never touches st_runs.write_seq.
  running_run_id        BIGINT UNSIGNED NULL,
  -- The AG-UI shared state as the last finished run left it. It changes only in the
  -- transaction that finishes a run; a run in progress keeps its changes as events.
  state                 JSON NULL,
  metadata              JSON NULL,
  archived_at           DATETIME(6) NULL,
  deleted_at            DATETIME(6) NULL,
  created_at            DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  PRIMARY KEY (id),
  UNIQUE KEY uq_threads_key (thread_key),
  -- Threads with events old enough to prune.
  KEY ix_threads_oldest_event (oldest_event_at)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- One agent working on one request in one thread. `run_key` is the AG-UI runId.
CREATE TABLE st_runs (
  id                  BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  thread_id           BIGINT UNSIGNED NOT NULL,
  -- Chosen by the client or the application; unique within the thread. Asking again with a
  -- key that exists attaches to that run.
  run_key             VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- Which agent runs, as the application names it (Agent Navigator: the instance).
  agent_key           VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- The run whose interrupted step this one carries on, if any. This is not AG-UI's
  -- parentRunId, which is one agent calling another, and it is not sent as one.
  continues_run_id    BIGINT UNSIGNED NULL,
  -- The run that has to end before this one may start, if the application asked for an
  -- order. A run has not ended while a blocking question of its own is pending, whatever its
  -- status says (a run that called a client tool ends 'succeeded' with its question open).
  -- When another run carries that work on, or the run is merged into another, this is moved
  -- to that run in the same transaction, so the condition stays one look at one row. A run
  -- that is chosen to carry a stopped step on waits for nothing: this is cleared when it is
  -- chosen, so two runs can never wait for each other.
  starts_after_run_id BIGINT UNSIGNED NULL,
  -- 'merged': the run never started. It waited for an agent that was already running for
  -- the same person, and that run read its input at the start of a step.
  status              ENUM('queued', 'running', 'interrupted', 'succeeded', 'failed', 'cancelled',
                           'merged') NOT NULL DEFAULT 'queued',
  merged_into_run_id  BIGINT UNSIGNED NULL,
  -- Who asked for the work, as the application names them; '' when nobody did. A run that
  -- carries another on inherits it. Tools act for the person who asked for the run that
  -- made the call.
  requested_by        VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT '',
  model               VARCHAR(128) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NULL,
  -- What was asked for, kept so that any process can start the run or carry it on: the
  -- tools the client offers and settings given for this run alone.
  request             JSON NOT NULL,
  -- The agent as it was resolved when the run started: instructions, model settings, tool
  -- names, policy, and what the application's context sources added. A process that takes
  -- the run over uses this and resolves the agent again only for the tools' code.
  agent_snapshot      JSON NULL,
  -- The thread messages the run reads, up to this seq. Set when the run starts, after its
  -- hidden messages are stored. Raised at the start of a later step when input for this run
  -- has arrived: an answer to a question its agent asked without waiting, or a queued run
  -- of the same agent asked for by the same person, which is merged into this one in that
  -- transaction.
  -- Anything else that arrives waits for the next run.
  input_through_seq   BIGINT UNSIGNED NOT NULL DEFAULT 0,
  -- What the run was, for people and for later runs: {"request": "...", "response": "..."}.
  -- Written in the transaction that finishes the run, so whoever sees the run finished sees
  -- this. (A compaction's summary is a different thing; it is in st_compactions.)
  summary             JSON NULL,
  -- The run's span in st_events. RUN_STARTED is written in the transaction that starts the
  -- run and RUN_FINISHED in the one that finishes it.
  first_event_seq     BIGINT UNSIGNED NULL,
  last_event_seq      BIGINT UNSIGNED NULL,
  -- Totals when the run finished: steps and tokens.
  token_usage         JSON NULL,
  error_code          VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NULL,
  error_message       TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NULL,
  -- Who is running it. The process named in `lease_owner` holds the run until
  -- `lease_until` and keeps moving that forward. Once it has passed, any process may take
  -- the run, and taking it raises `attempt`. Past a limit the run is failed instead of
  -- taken.
  lease_owner         VARCHAR(128) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NULL,
  attempt             INT UNSIGNED NOT NULL DEFAULT 0,
  lease_until         DATETIME(6) NULL,
  -- The takeovers that followed a failure (a lease that lapsed, or one let go after a
  -- failure); the limit is on this, not on `attempt`, so a run handed along by deploys does
  -- not fail. Reset when the run starts.
  failed_attempts     INT UNSIGNED NOT NULL DEFAULT 0,
  -- The owner let go on purpose (a shutdown, a hand-back): the takeover that follows does
  -- not count in `failed_attempts`. Cleared by that takeover and by a start.
  lease_handed_over   TINYINT(1) NOT NULL DEFAULT 0,
  -- Raised by every transaction that writes for the run (see the rules at the top). With
  -- `attempt` it is what a writer has to match; it is not a statistic.
  write_seq           INT UNSIGNED NOT NULL DEFAULT 0,
  -- Set by whichever process received the request to stop. The lease owner sees it and ends
  -- the run as cancelled. A queued run is cancelled directly.
  cancel_requested_at DATETIME(6) NULL,
  metadata            JSON NULL,
  created_at          DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  started_at          DATETIME(6) NULL,
  finished_at         DATETIME(6) NULL,
  -- Set only while the run is running. With its unique key a thread has at most one run in
  -- progress, whichever process starts it.
  running_thread_id   BIGINT UNSIGNED
                        GENERATED ALWAYS AS (IF(status = 'running', thread_id, NULL)) VIRTUAL,
  -- Set only while the run waits its turn. With its unique key an agent waits at most once
  -- per thread for each person who asked: a later message from the same person is read by the run
  -- that already waits. Requests from different people are not merged, so the key includes
  -- `requested_by`.
  queued_thread_id    BIGINT UNSIGNED
                        GENERATED ALWAYS AS (IF(status = 'queued', thread_id, NULL)) VIRTUAL,
  PRIMARY KEY (id),
  UNIQUE KEY uq_runs_key (thread_id, run_key),
  UNIQUE KEY uq_runs_one_running (running_thread_id),
  UNIQUE KEY uq_runs_one_queued (queued_thread_id, agent_key, requested_by),
  -- An agent's runs in given threads: the run summaries an application hands to a later run.
  KEY ix_runs_agent (agent_key, thread_id, id),
  -- Runs that wait, oldest first (a queued run has no lease), and runs whose lease has passed.
  KEY ix_runs_status (status, lease_until, id),
  -- An agent's run summaries, newest first, without reading its whole history.
  KEY ix_runs_summaries (agent_key, status, finished_at, id),
  -- A thread's runs in the order they were made, read without a sort (a run row carries its
  -- request and agent snapshot, too large for a sort buffer).
  KEY ix_runs_thread (thread_id, id),
  KEY ix_runs_continues (continues_run_id),
  KEY ix_runs_starts_after (starts_after_run_id),
  KEY ix_runs_merged_into (merged_into_run_id),
  CONSTRAINT fk_runs_thread FOREIGN KEY (thread_id) REFERENCES st_threads (id) ON DELETE CASCADE,
  CONSTRAINT fk_runs_continues FOREIGN KEY (continues_run_id) REFERENCES st_runs (id) ON DELETE SET NULL,
  CONSTRAINT fk_runs_starts_after FOREIGN KEY (starts_after_run_id) REFERENCES st_runs (id) ON DELETE SET NULL,
  CONSTRAINT fk_runs_merged_into FOREIGN KEY (merged_into_run_id) REFERENCES st_runs (id) ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- The transcript. A row is one message, and a row is never rewritten, except an activity's
-- content when a run finishes. Text that is still streaming exists only as events until
-- its message ends. A message that was cut short (its run was cancelled or taken over) is
-- stored as far as it was sent, with "incomplete" in its body.
CREATE TABLE st_messages (
  thread_id     BIGINT UNSIGNED NOT NULL,
  seq           BIGINT UNSIGNED NOT NULL,
  -- With `for_agent_key`, unique in the thread. Storing a message whose key is already
  -- there does nothing, which is how a client's repeated list and context handed to a run
  -- are each stored once.
  message_key   VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- The run that produced it. NULL for what arrived from outside a run: a person's message.
  run_id        BIGINT UNSIGNED NULL,
  role          ENUM('system', 'developer', 'user', 'assistant', 'tool', 'reasoning', 'activity') NOT NULL,
  -- Who wrote it, as the application names participants. On the wire:
  -- metadata.stonetread.author.
  author        VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NULL,
  -- Whether a model reads it, and whether a person sees it. Reasoning is shown and not
  -- read back; context handed to a run by the application is read and not shown.
  in_context    TINYINT(1) NOT NULL DEFAULT 1,
  visible       TINYINT(1) NOT NULL DEFAULT 1,
  -- The one agent that reads it, by its key; '' is every agent in the thread.
  for_agent_key VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT '',
  -- The message itself: the speaker's name, text or content parts, the ids of the tool
  -- calls it made, the call a tool message answers, an activity's type and content,
  -- metadata (with the question it answers, if it is an answer), and whether it
  -- is incomplete.
  body          JSON NOT NULL,
  created_at    DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  PRIMARY KEY (thread_id, seq),
  UNIQUE KEY uq_messages_key (thread_id, for_agent_key, message_key),
  KEY ix_messages_run (run_id),
  CONSTRAINT fk_messages_thread FOREIGN KEY (thread_id) REFERENCES st_threads (id) ON DELETE CASCADE,
  CONSTRAINT fk_messages_run FOREIGN KEY (run_id) REFERENCES st_runs (id) ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- The tool calls an assistant message made, in order. A call's state changes on its own,
-- so it is a row here and not part of the message's body.
CREATE TABLE st_tool_calls (
  thread_id     BIGINT UNSIGNED NOT NULL,
  -- The assistant message that made the call (st_messages.seq).
  message_seq   BIGINT UNSIGNED NOT NULL,
  ordinal       SMALLINT UNSIGNED NOT NULL,
  -- Made by the framework. The id a model provider gives a call is not used: some
  -- providers repeat theirs.
  tool_call_key VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- The run that made the call. The tool acts for the person who asked for that run.
  run_id        BIGINT UNSIGNED NOT NULL,
  name          VARCHAR(128) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NOT NULL,
  -- Exactly what the model produced. Usually JSON, but a model can get it wrong, and it
  -- has to go back to the model unchanged.
  arguments     MEDIUMTEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NOT NULL,
  -- Where it runs: in the server process, in the client (a browser tool), or on a
  -- toolset's server (an MCP tool; its name is `toolset__tool`).
  runs_on       ENUM('server', 'client', 'toolset') NOT NULL DEFAULT 'server',
  -- The label of the account a toolset call uses. It is not a secret. It is written when
  -- the call is gated, shown in the question, and compared with the toolset's label just
  -- before an approved call runs: if they differ, the call is not sent. Compared byte for
  -- byte.
  account       VARCHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NULL,
  -- 'awaiting_approval' and 'awaiting_client' have a pending row in st_questions.
  -- 'approved': the answer came and the call has not run yet; the agent's next run starts
  -- with it. 'rejected': a person said no. 'denied': a gate refused, either when the call
  -- was made or when it was checked again before running; nobody was asked. 'cancelled':
  -- the run or the thread was stopped before the call ran, also when it was already
  -- approved. 'expired': its question (an approval, or a client tool call) was not answered
  -- in time. 'unknown': the process stopped while the call ran, so whether it took effect
  -- is not known.
  status        ENUM('pending', 'awaiting_approval', 'awaiting_client', 'approved', 'running',
                     'succeeded', 'failed', 'rejected', 'denied', 'cancelled', 'expired',
                     'unknown')
                  NOT NULL DEFAULT 'pending',
  -- How many times the call was started again after its result was unknown: 0 or 1. A tool
  -- declared idempotent is run again once on its own. Any other call that a person allowed
  -- (`allowed_by` is 'approval' or 'grant') gets one 'retry' question. The write that marks
  -- the call running again raises this, on the condition that it is 0.
  retries       TINYINT UNSIGNED NOT NULL DEFAULT 0,
  -- How the call came to run: the gates let it through, a person approved it (the question
  -- is the row in st_questions with this call's key), or a remembered approval matched
  -- (`grant_id`). NULL while the call has not been let through.
  allowed_by    ENUM('gate', 'approval', 'grant') NULL,
  -- The remembered approval that let it through (st_grants.id). A record, not a foreign
  -- key: a thread's grants are removed with the thread's contents, and so are its calls.
  grant_id      BIGINT UNSIGNED NULL,
  -- The tool message that holds the result (st_messages.seq).
  result_seq    BIGINT UNSIGNED NULL,
  error         TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NULL,
  created_at    DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  started_at    DATETIME(6) NULL,
  finished_at   DATETIME(6) NULL,
  PRIMARY KEY (thread_id, message_seq, ordinal),
  UNIQUE KEY uq_tool_calls_key (thread_id, tool_call_key),
  KEY ix_tool_calls_run (run_id),
  -- Calls that are approved and waiting for a run.
  KEY ix_tool_calls_status (status, thread_id),
  CONSTRAINT fk_tool_calls_message FOREIGN KEY (thread_id, message_seq)
    REFERENCES st_messages (thread_id, seq) ON DELETE CASCADE,
  CONSTRAINT fk_tool_calls_run FOREIGN KEY (run_id) REFERENCES st_runs (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- Something asked of the outside: a person's approval, a person's answer, or the result of
-- a tool the client runs. Only some of these are AG-UI interrupts (see `kind`), so the
-- table is not named for them.
--
-- `blocking` says whether the agent waits. 1: the run ended when it asked, and while the
-- row is pending the agent's runs in the thread do not start; other agents' runs go on.
-- 0: the run went on (a question asked with wait = false). Nothing waits for it, it does
-- not keep the thread from settling, and it is not sent as an interrupt.
CREATE TABLE st_questions (
  id                 BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  -- Derived from the tool call: the call's key for its approval, its input or its client
  -- tool call; `<call key>:retry` for the question whether to run it again; `<call key>:q<n>`
  -- for the n-th question a tool posted without waiting. A tool that is run again asks in
  -- the same order, so the keys repeat and no question is made twice.
  question_key       VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  thread_id          BIGINT UNSIGNED NOT NULL,
  -- The run that asked.
  run_id             BIGINT UNSIGNED NOT NULL,
  agent_key          VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- On the wire, a blocking 'approval', 'input' or 'retry' is an AG-UI interrupt.
  -- 'client_tool' is a tool call without a result. A question that does not wait ('input',
  -- blocking = 0) is an activity message. 'retry' asks whether to run again a call whose
  -- result is unknown; a call has at most one, it offers nothing to remember, and a
  -- remembered approval never answers it.
  kind               ENUM('approval', 'input', 'client_tool', 'retry') NOT NULL,
  blocking           TINYINT(1) NOT NULL DEFAULT 1,
  -- 1 when answering lets a tool call run: an approval, a retry, or input that a gate asked
  -- for. The default rule for who may answer goes by this and not by `kind`. 0 for a
  -- question the agent asked a person (`ask_user`, a posted question) and for a client tool
  -- call.
  gates_call         TINYINT(1) NOT NULL DEFAULT 0,
  tool_call_key      VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NULL,
  -- What is sent to the client: reason, message, choices, the schema of the answer,
  -- metadata. An approval also carries what is being approved (the tool's name and the
  -- stored arguments), the toolset, the account and the account's owner, and, when the
  -- gate offered it, what can be remembered (the key and whether it covers anyone who
  -- asks).
  body               JSON NOT NULL,
  status             ENUM('pending', 'answered', 'cancelled', 'expired') NOT NULL DEFAULT 'pending',
  -- The answer and who gave it. Whoever moves the row out of 'pending' first has answered;
  -- a second answer finds nothing to update.
  answer             JSON NULL,
  answered_by        VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NULL,
  answered_at        DATETIME(6) NULL,
  -- For a question that did not wait: the person's message that carries the answer
  -- (st_messages.seq), and the run that read it at the start of a step. An answered row
  -- with no reader is one that a run still has to be found or made for.
  answer_message_seq BIGINT UNSIGNED NULL,
  read_by_run_id     BIGINT UNSIGNED NULL,
  -- For a client tool call the clock runs only while no interrupt is pending in the thread
  -- (the standard client sends nothing until every interrupt is answered): NULL until
  -- then, and set by the answer that closes the thread's last pending interrupt.
  expires_at         DATETIME(6) NULL,
  created_at         DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  PRIMARY KEY (id),
  UNIQUE KEY uq_questions_key (thread_id, question_key),
  -- What is pending in a thread, and for which agent.
  KEY ix_questions_pending (thread_id, status, agent_key),
  KEY ix_questions_run (run_id),
  -- A thread's questions in the order they were made, read without a sort (a body can be
  -- large).
  KEY ix_questions_thread (thread_id, id),
  -- The questions of one tool call.
  KEY ix_questions_tool_call (thread_id, tool_call_key),
  -- Pending rows past their expiry.
  KEY ix_questions_expiry (status, expires_at),
  -- Answers to questions that did not wait and that no run has read.
  KEY ix_questions_unread (blocking, status, read_by_run_id),
  CONSTRAINT fk_questions_thread FOREIGN KEY (thread_id) REFERENCES st_threads (id) ON DELETE CASCADE,
  CONSTRAINT fk_questions_run FOREIGN KEY (run_id) REFERENCES st_runs (id) ON DELETE CASCADE,
  CONSTRAINT fk_questions_read_by FOREIGN KEY (read_by_run_id) REFERENCES st_runs (id) ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- A remembered approval: a person answered "keep allowing this", in this thread or
-- everywhere, so a later call that matches is not asked again. A gate that asks offers
-- this with a key; without a key there is nothing to remember.
--
-- A row matches a call by five things: the agent, the key, the account, who asked for the
-- run, and the thread. It never widens: another agent, another account or another key does
-- not match. A gate that refuses is never overridden; the gates run before this table is
-- read. It is not used for "the result is unknown, run it again?".
--
-- Before asking, the engine looks for a live row. The narrower row (this thread, this
-- person) is preferred to a wider one:
--   SELECT id FROM st_grants
--    WHERE agent_key = ? AND grant_key = ? AND account = ?
--      AND requested_by IN (?, '') AND thread_scope IN (?, 0)
--      AND live = 1 AND (expires_at IS NULL OR expires_at > UTC_TIMESTAMP(6))
--    ORDER BY thread_scope DESC, requested_by DESC LIMIT 1;
CREATE TABLE st_grants (
  id            BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  agent_key     VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- Chosen by the code that asks. Several tools that give the same key share one consent;
  -- a key with an argument in it ("github.push:acme/site") covers less.
  grant_key     VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- The account the call uses (st_tool_calls.account); '' for a call without one.
  account       VARCHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NOT NULL DEFAULT '',
  -- Whose requests it covers: the person who asked for the run that asked. When the asking
  -- code offered "anyone who asks", `any_requester` is 1 and this is ''. The two never
  -- disagree (ck_grants_requester), so '' here always means "anyone" and never "nobody": a
  -- run that nobody asked for is not offered anything to remember, and it matches only rows
  -- for anyone.
  requested_by  VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT '',
  any_requester TINYINT(1) NOT NULL DEFAULT 0,
  -- Where it holds. NULL is every thread in which this agent key is used.
  thread_id     BIGINT UNSIGNED NULL,
  granted_by    VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- The answer that created it. NULL when the application inserted it (a settings screen),
  -- or when the question went with its thread's contents.
  question_id   BIGINT UNSIGNED NULL,
  created_at    DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  expires_at    DATETIME(6) NULL,
  -- A revoked row stays, to say who revoked it and when.
  revoked_at    DATETIME(6) NULL,
  revoked_by    VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NULL,
  -- 0 stands for "every thread", so that two such rows collide in the unique key (NULLs
  -- would not).
  thread_scope  BIGINT UNSIGNED GENERATED ALWAYS AS (IFNULL(thread_id, 0)) VIRTUAL,
  -- Set only while the row is not revoked. With the unique key, one thing has one live
  -- row; granting it again renews that row (INSERT ... ON DUPLICATE KEY UPDATE), and a
  -- revoked row does not stand in the way of a new one.
  live          TINYINT GENERATED ALWAYS AS (IF(revoked_at IS NULL, 1, NULL)) VIRTUAL,
  PRIMARY KEY (id),
  UNIQUE KEY uq_grants_live (agent_key, grant_key, account, requested_by, thread_scope, live),
  -- What a person has allowed: the application's settings screen.
  KEY ix_grants_granted_by (granted_by, revoked_at),
  KEY ix_grants_thread (thread_id),
  CONSTRAINT fk_grants_thread FOREIGN KEY (thread_id) REFERENCES st_threads (id) ON DELETE CASCADE,
  CONSTRAINT fk_grants_question FOREIGN KEY (question_id) REFERENCES st_questions (id) ON DELETE SET NULL,
  CONSTRAINT ck_grants_requester CHECK ((any_requester = 1 AND requested_by = '')
                                        OR (any_requester = 0 AND requested_by <> ''))
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- What was sent, as AG-UI events, in the order every client received it. A row is one
-- event. An event is stored before it is sent, so every process sends the same events
-- with the same sequence numbers, and what a client has seen is always here.
--
-- This is the table written most often, so it has its primary key and nothing else: no
-- secondary index, and no foreign key to st_runs (which would need one). A run's events
-- are read by the range first_event_seq..=last_event_seq of its thread. Old rows are
-- pruned 24 hours after they were written, since the transcript is in st_messages;
-- st_threads.last_pruned_event_seq says how far and st_threads.oldest_event_at lets the
-- sweep find the threads. The events of a run in progress are never pruned: they are how a
-- late client joins it and how a process that takes it over rebuilds shared state.
CREATE TABLE st_events (
  thread_id  BIGINT UNSIGNED NOT NULL,
  seq        BIGINT UNSIGNED NOT NULL,
  -- NULL for events that belong to no run in st_runs: a person's message, or a change to a
  -- question, sent inside a run that exists only on the wire to wrap it.
  run_id     BIGINT UNSIGNED NULL,
  event_type VARCHAR(48) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- The event as it is sent.
  payload    JSON NOT NULL,
  created_at DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  PRIMARY KEY (thread_id, seq),
  CONSTRAINT fk_events_thread FOREIGN KEY (thread_id) REFERENCES st_threads (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- A summary that stands in for the start of a thread, up to and including `through_seq`,
-- when one agent's model reads it. It is made from the thread as that agent's model reads
-- it, so it belongs to that agent. The messages stay; only what the model is given changes.
CREATE TABLE st_compactions (
  id          BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  thread_id   BIGINT UNSIGNED NOT NULL,
  agent_key   VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  through_seq BIGINT UNSIGNED NOT NULL,
  summary     MEDIUMTEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NOT NULL,
  -- How it was made: strategy, model, tokens before and after.
  detail      JSON NULL,
  run_id      BIGINT UNSIGNED NULL,
  created_at  DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  PRIMARY KEY (id),
  UNIQUE KEY uq_compactions_through (thread_id, agent_key, through_seq),
  CONSTRAINT fk_compactions_thread FOREIGN KEY (thread_id) REFERENCES st_threads (id) ON DELETE CASCADE,
  CONSTRAINT fk_compactions_run FOREIGN KEY (run_id) REFERENCES st_runs (id) ON DELETE SET NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- One request to a model. The row is written when the request starts, so a response that
-- is cut off still leaves a record; its usage is then an estimate.
CREATE TABLE st_model_calls (
  id                BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  run_id            BIGINT UNSIGNED NOT NULL,
  attempt           INT UNSIGNED NOT NULL,
  step              INT UNSIGNED NOT NULL,
  -- 'step' is a step of the agent loop. The others are the framework's own requests.
  purpose           ENUM('step', 'compaction', 'run_summary') NOT NULL DEFAULT 'step',
  -- For a step: the thread messages the request was built from, up to this seq. It is the
  -- run's `input_through_seq` at that moment, kept because that one moves.
  input_through_seq BIGINT UNSIGNED NULL,
  provider          VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NOT NULL,
  model             VARCHAR(128) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NOT NULL,
  -- The two numbers that are summed in reports. Everything the provider reported is in
  -- `token_usage`.
  input_tokens      INT UNSIGNED NOT NULL DEFAULT 0,
  output_tokens     INT UNSIGNED NOT NULL DEFAULT 0,
  token_usage       JSON NULL,
  -- 1 when the numbers were counted here because the provider reported none.
  usage_estimated   TINYINT(1) NOT NULL DEFAULT 0,
  -- Timings, finish reason, the provider's request id, an error code.
  detail            JSON NULL,
  created_at        DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  finished_at       DATETIME(6) NULL,
  PRIMARY KEY (id),
  KEY ix_model_calls_run (run_id, id),
  KEY ix_model_calls_model (model, created_at),
  CONSTRAINT fk_model_calls_run FOREIGN KEY (run_id) REFERENCES st_runs (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

-- Finished runs that an application's observer has not been told about yet: one row for
-- each run and observer. This is an outbox, not a list of who observes what. The rows are
-- written in the transaction that finishes the run and a row is deleted when its observer
-- returns. If the process that is delivering a row stops, another delivers it, so an
-- observer can be called more than once for the same run.
CREATE TABLE st_observer_outbox (
  run_id          BIGINT UNSIGNED NOT NULL,
  observer        VARCHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  -- Any process may try the row once this time has come. The process that finishes the run
  -- sets it a little ahead and delivers the row itself; a failed try sets it to the time of
  -- the next one.
  next_attempt_at DATETIME(6) NOT NULL,
  attempt         INT UNSIGNED NOT NULL DEFAULT 0,
  last_error      TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NULL,
  -- Set when the tries ran out. The row stays for someone to look at.
  abandoned_at    DATETIME(6) NULL,
  created_at      DATETIME(6) NOT NULL DEFAULT (UTC_TIMESTAMP(6)),
  PRIMARY KEY (run_id, observer),
  KEY ix_observer_outbox_due (abandoned_at, next_attempt_at),
  CONSTRAINT fk_observer_outbox_run FOREIGN KEY (run_id) REFERENCES st_runs (id) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

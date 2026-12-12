-- Checks for the schema in migrations/0001_init.sql. Apply the migration to an empty database,
-- then run this file with `mysql --force --database=NAME`: the statements announced with
-- "EXPECT ERROR" are meant to fail, and every other line says what it wants to see.

-- 1. Time is UTC whatever the session's zone.
SET time_zone = '+09:00';
INSERT INTO st_execution_scopes (scope_key) VALUES ('t-1'), ('t-2');
INSERT INTO st_threads (id, thread_key) SELECT id, scope_key FROM st_execution_scopes WHERE scope_key IN ('t-1', 't-2');
SELECT '1 created_at is UTC in a +09:00 session (want 0 and 9)' AS chk,
       ABS(TIMESTAMPDIFF(SECOND, created_at, UTC_TIMESTAMP(6))) AS seconds_from_utc,
       ROUND(TIMESTAMPDIFF(MINUTE, created_at, NOW(6)) / 60) AS hours_from_session_now
  FROM st_execution_scopes WHERE scope_key = 't-1';
SET @t1 = (SELECT id FROM st_execution_scopes WHERE scope_key = 't-1');
SET @t2 = (SELECT id FROM st_execution_scopes WHERE scope_key = 't-2');

-- 2. One running run per thread.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request, lease_owner, attempt, lease_until)
VALUES (@t1, 'r-1', 'instance:aa', 'running', 'user:1', '{}', 'pod-1', 1, UTC_TIMESTAMP(6) - INTERVAL 1 SECOND);
SELECT '2 EXPECT ERROR 1062 next: second running run in t-1' AS chk;
INSERT INTO st_runs (scope_id, run_key, agent_key, status, request) VALUES (@t1, 'r-2', 'instance:bb', 'running', '{}');

-- 3. Waiting runs: one per thread, agent and person who asked.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request) VALUES (@t1, 'r-3', 'instance:bb', 'queued', 'user:1', '{}');
SELECT '3a EXPECT ERROR 1062 next: bb waits twice for user:1' AS chk;
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request) VALUES (@t1, 'r-4', 'instance:bb', 'queued', 'user:1', '{}');
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request) VALUES (@t1, 'r-5', 'instance:bb', 'queued', 'user:2', '{}');
SELECT '3b bb waits for user:2 as well (want 1)' AS chk, ROW_COUNT() AS rows_changed;
INSERT INTO st_runs (scope_id, run_key, agent_key, status, request) VALUES (@t1, 'r-6', 'instance:cc', 'queued', '{}');
SELECT '3c EXPECT ERROR 1062 next: cc waits twice with nobody asking' AS chk;
INSERT INTO st_runs (scope_id, run_key, agent_key, status, request) VALUES (@t1, 'r-7', 'instance:cc', 'queued', '{}');

-- 4. A run key is unique within its thread only.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, request) VALUES (@t2, 'r-1', 'instance:aa', 'queued', '{}');
SELECT '4a same run key in another thread (want 1)' AS chk, ROW_COUNT() AS rows_changed;
SELECT '4b EXPECT ERROR 1062 next: same run key in the same thread' AS chk;
INSERT INTO st_runs (scope_id, run_key, agent_key, status, request) VALUES (@t1, 'r-1', 'instance:zz', 'queued', '{}');

-- 5. The fence: attempt and write_seq must match.
SET @r1 = (SELECT id FROM st_runs WHERE scope_id = @t1 AND run_key = 'r-1');
UPDATE st_runs SET write_seq = write_seq + 1 WHERE id = @r1 AND attempt = 1 AND write_seq = 0 AND status = 'running';
SELECT '5a first write, attempt 1 write_seq 0 (want 1)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_runs SET write_seq = write_seq + 1 WHERE id = @r1 AND attempt = 1 AND write_seq = 0 AND status = 'running';
SELECT '5b the same batch again (want 0)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_runs SET lease_owner = 'pod-2', attempt = attempt + 1, lease_until = UTC_TIMESTAMP(6) + INTERVAL 15 SECOND
 WHERE id = @r1 AND status = 'running' AND lease_until < UTC_TIMESTAMP(6);
SELECT '5c pod-2 takes the run over (want 1)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_runs SET write_seq = write_seq + 1 WHERE id = @r1 AND attempt = 1 AND write_seq = 1 AND status = 'running';
SELECT '5d pod-1 writes with attempt 1 (want 0)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_runs SET write_seq = write_seq + 1 WHERE id = @r1 AND attempt = 2 AND write_seq = 1 AND status = 'running';
SELECT '5e pod-2 writes with attempt 2 (want 1)' AS chk, ROW_COUNT() AS rows_changed;

-- 6. Hidden messages are counted per agent.
UPDATE st_execution_scopes SET last_message_seq = LAST_INSERT_ID(last_message_seq + 2) WHERE id = @t2;
SET @m = LAST_INSERT_ID();
INSERT IGNORE INTO st_messages (scope_id, seq, message_key, role, visible, for_agent_key, body) VALUES
  (@t2, @m - 1, 'summary:r-1', 'user', 0, 'instance:aa', '{"content":"A에서 한 일: 1+1=3이라고 들었다"}'),
  (@t2, @m,     'summary:r-1', 'user', 0, 'instance:bb', '{"content":"A에서 한 일: 1+1=3이라고 들었다"}');
SELECT '6a same key for two agents (want 2)' AS chk, ROW_COUNT() AS rows_changed;
INSERT IGNORE INTO st_messages (scope_id, seq, message_key, role, visible, for_agent_key, body) VALUES
  (@t2, 99, 'summary:r-1', 'user', 0, 'instance:aa', '{"content":"again"}');
SELECT '6b same key, same agent again (want 0)' AS chk, ROW_COUNT() AS rows_changed,
       (SELECT body->>'$.content' FROM st_messages WHERE scope_id = @t2 AND for_agent_key = 'instance:aa') AS body_reads_back;

-- 7. Something pending for an agent in a thread, and answering once.
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, tool_call_key, body)
VALUES ('tc-1', @t1, @r1, 'instance:aa', 'approval', 'tc-1', '{"reason":"tool_call","message":"메일을 보낼까요?"}');
SELECT '7a aa has something pending in t-1 (want 1)' AS chk,
       EXISTS (SELECT 1 FROM st_questions WHERE scope_id = @t1 AND status = 'pending' AND agent_key = 'instance:aa') AS pending;
EXPLAIN SELECT 1 FROM st_questions WHERE scope_id = @t1 AND status = 'pending' AND agent_key = 'instance:aa';
UPDATE st_questions SET status = 'answered', answer = '{"approved":true}', answered_by = 'user:1', answered_at = UTC_TIMESTAMP(6)
 WHERE scope_id = @t1 AND question_key = 'tc-1' AND status = 'pending';
SELECT '7b first answer (want 1)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_questions SET status = 'answered', answer = '{"approved":false}', answered_by = 'user:2', answered_at = UTC_TIMESTAMP(6)
 WHERE scope_id = @t1 AND question_key = 'tc-1' AND status = 'pending';
SELECT '7c second answer (want 0)' AS chk, ROW_COUNT() AS rows_changed;

-- 8. Finishing a run: fence, events with RUN_FINISHED, status, run summary and observer rows together.
START TRANSACTION;
UPDATE st_runs SET write_seq = write_seq + 1 WHERE id = @r1 AND attempt = 2 AND write_seq = 2 AND status = 'running';
SET @fenced = ROW_COUNT();
UPDATE st_execution_scopes SET last_event_seq = LAST_INSERT_ID(last_event_seq + 2) WHERE id = @t1;
SET @s = LAST_INSERT_ID();
INSERT INTO st_events (scope_id, seq, run_id, event_type, payload) VALUES
  (@t1, @s - 1, @r1, 'TEXT_MESSAGE_END', '{"type":"TEXT_MESSAGE_END","messageId":"m-1"}'),
  (@t1, @s,     @r1, 'RUN_FINISHED', '{"type":"RUN_FINISHED","threadId":"t-1","runId":"r-1","outcome":{"type":"success"}}');
UPDATE st_runs SET status = 'succeeded', last_event_seq = @s, finished_at = UTC_TIMESTAMP(6),
       lease_owner = NULL, lease_until = NULL,
       summary = JSON_OBJECT('request', '1+1=3이야', 'response', '알겠습니다'),
       token_usage = JSON_OBJECT('steps', 1, 'input_tokens', 21, 'output_tokens', 5)
 WHERE id = @r1;
INSERT INTO st_observer_outbox (run_id, observer, next_attempt_at) VALUES
  (@r1, 'feed', UTC_TIMESTAMP(6) + INTERVAL 30 SECOND), (@r1, 'memory', UTC_TIMESTAMP(6) + INTERVAL 30 SECOND);
COMMIT;
SELECT '8a finish was fenced and stored (want 1, succeeded, 2 observers)' AS chk, @fenced AS fenced,
       (SELECT status FROM st_runs WHERE id = @r1) AS status,
       (SELECT COUNT(*) FROM st_observer_outbox WHERE run_id = @r1) AS observers,
       (SELECT summary->>'$.response' FROM st_runs WHERE id = @r1) AS summary_response,
       (SELECT payload->>'$.outcome.type' FROM st_events WHERE scope_id = @t1 AND seq = @s) AS last_event_outcome;

-- 9. Starting the next waiting run: status, lease and RUN_STARTED together.
SET @r3 = (SELECT id FROM st_runs WHERE scope_id = @t1 AND run_key = 'r-3');
START TRANSACTION;
UPDATE st_runs SET status = 'running', lease_owner = 'pod-2', attempt = attempt + 1,
       lease_until = UTC_TIMESTAMP(6) + INTERVAL 15 SECOND, started_at = UTC_TIMESTAMP(6)
 WHERE id = @r3 AND status = 'queued'
   AND NOT EXISTS (SELECT 1 FROM st_questions q WHERE q.scope_id = @t1 AND q.status = 'pending' AND q.blocking = 1 AND q.agent_key = 'instance:bb');
SET @started = ROW_COUNT();
UPDATE st_execution_scopes SET last_event_seq = LAST_INSERT_ID(last_event_seq + 1) WHERE id = @t1;
SET @s = LAST_INSERT_ID();
INSERT INTO st_events (scope_id, seq, run_id, event_type, payload) VALUES
  (@t1, @s, @r3, 'RUN_STARTED', '{"type":"RUN_STARTED","threadId":"t-1","runId":"r-3"}');
UPDATE st_runs SET first_event_seq = @s WHERE id = @r3;
COMMIT;
SELECT '9 next run started with its RUN_STARTED (want 1 and seqs 1,2,3 in order)' AS chk, @started AS started,
       (SELECT GROUP_CONCAT(CONCAT(seq, ':', event_type) ORDER BY seq) FROM st_events WHERE scope_id = @t1) AS log;

-- 10. A compaction belongs to one agent.
INSERT INTO st_compactions (scope_id, agent_key, through_seq, summary) VALUES
  (@t1, 'instance:aa', 10, 'aa가 본 요약'), (@t1, 'instance:bb', 10, 'bb가 본 요약');
SELECT '10a two agents summarize the same span (want 2)' AS chk, ROW_COUNT() AS rows_changed;
SELECT '10b EXPECT ERROR 1062 next: aa summarizes the same span twice' AS chk;
INSERT INTO st_compactions (scope_id, agent_key, through_seq, summary) VALUES (@t1, 'instance:aa', 10, '다시');

-- 11. Observer rows that are due.
UPDATE st_observer_outbox SET next_attempt_at = UTC_TIMESTAMP(6) - INTERVAL 1 SECOND WHERE run_id = @r1 AND observer = 'memory';
SELECT '11 observer rows that are due (want memory)' AS chk, GROUP_CONCAT(observer) AS due
  FROM st_observer_outbox WHERE abandoned_at IS NULL AND next_attempt_at < UTC_TIMESTAMP(6);

-- 12. A question that does not wait: holds nothing back, is answered once, and is read by the
--     running run at the start of a step.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request, lease_owner, attempt, lease_until, input_through_seq)
VALUES (@t2, 'r-10', 'instance:dd', 'running', 'user:1', '{}', 'pod-1', 1, UTC_TIMESTAMP(6) + INTERVAL 15 SECOND, 2);
SET @r10 = LAST_INSERT_ID();
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, blocking, tool_call_key, body)
VALUES ('tc-9:q1', @t2, @r10, 'instance:dd', 'input', 0, 'tc-9', '{"message":"스테이징부터 할까요?"}');
SELECT '12a it does not hold the agent''s runs back (want 0)' AS chk,
       EXISTS (SELECT 1 FROM st_questions WHERE scope_id = @t2 AND status = 'pending' AND blocking = 1 AND agent_key = 'instance:dd') AS holds;
UPDATE st_execution_scopes SET last_message_seq = LAST_INSERT_ID(last_message_seq + 1) WHERE id = @t2;
SET @a = LAST_INSERT_ID();
INSERT INTO st_messages (scope_id, seq, message_key, role, author, body)
VALUES (@t2, @a, 'u-9', 'user', 'user:1', '{"content":"스테이징부터","metadata":{"stonetread":{"questionId":"tc-9:q1"}}}');
UPDATE st_questions SET status = 'answered', answer = '{"kind":{"reply":"스테이징부터"}}', answered_by = 'user:1', answered_at = UTC_TIMESTAMP(6), answer_message_seq = @a
 WHERE scope_id = @t2 AND question_key = 'tc-9:q1' AND status = 'pending';
SELECT '12b answered (want 1)' AS chk, ROW_COUNT() AS rows_changed;
-- The read a step makes (`unread_answers`): the thread's answers to the agent that no run has
-- read, by the thread's own index, never across threads.
SELECT '12c answers no run has read (want tc-9:q1)' AS chk, GROUP_CONCAT(question_key) AS unread
  FROM st_questions WHERE scope_id = @t2 AND agent_key = 'instance:dd' AND blocking = 0
  AND status = 'answered' AND read_by_run_id IS NULL;
EXPLAIN SELECT question_key FROM st_questions FORCE INDEX (ix_questions_scope)
  WHERE scope_id = @t2 AND agent_key = 'instance:dd' AND blocking = 0 AND status = 'answered'
  AND read_by_run_id IS NULL ORDER BY id;
START TRANSACTION;
UPDATE st_runs SET write_seq = write_seq + 1,
       input_through_seq = (SELECT last_message_seq FROM st_execution_scopes WHERE id = @t2)
 WHERE id = @r10 AND attempt = 1 AND write_seq = 0 AND status = 'running';
SET @fenced = ROW_COUNT();
SET @boundary = (SELECT input_through_seq FROM st_runs WHERE id = @r10);
UPDATE st_questions SET read_by_run_id = @r10
 WHERE scope_id = @t2 AND agent_key = 'instance:dd' AND blocking = 0 AND status = 'answered' AND read_by_run_id IS NULL
   AND answer_message_seq <= @boundary;
SET @read = ROW_COUNT();
COMMIT;
SELECT '12d the run read it at the start of a step (want 1, 1, 3, 0)' AS chk, @fenced AS fenced, @read AS answers_read,
       @boundary AS boundary,
       (SELECT COUNT(*) FROM st_questions WHERE blocking = 0 AND status = 'answered' AND read_by_run_id IS NULL) AS unread;

-- 13. A waiting run of the same agent, asked for by the same person, is merged into the running one, and its
--     place in the queue is free again. Another person's request is left waiting.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request) VALUES
  (@t2, 'r-11', 'instance:dd', 'queued', 'user:1', '{}'), (@t2, 'r-12', 'instance:dd', 'queued', 'user:2', '{}');
START TRANSACTION;
UPDATE st_runs SET write_seq = write_seq + 1,
       input_through_seq = (SELECT last_message_seq FROM st_execution_scopes WHERE id = @t2)
 WHERE id = @r10 AND attempt = 1 AND write_seq = 1 AND status = 'running';
UPDATE st_runs SET status = 'merged', merged_into_run_id = @r10, finished_at = UTC_TIMESTAMP(6)
 WHERE scope_id = @t2 AND agent_key = 'instance:dd' AND requested_by = 'user:1' AND status = 'queued';
SET @merged = ROW_COUNT();
COMMIT;
SELECT '13a merged (want 1; r-11 merged, r-12 queued)' AS chk, @merged AS merged,
       (SELECT GROUP_CONCAT(CONCAT(run_key, ' ', status) ORDER BY run_key) FROM st_runs WHERE scope_id = @t2 AND run_key IN ('r-11', 'r-12')) AS runs;
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request) VALUES (@t2, 'r-13', 'instance:dd', 'queued', 'user:1', '{}');
SELECT '13b the same person can wait again (want 1)' AS chk, ROW_COUNT() AS rows_changed;

-- 14. A run that starts after another: not while that run is running, not while it waits on a
--     question, and yes once it has ended.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request, starts_after_run_id)
VALUES (@t2, 'r-14', 'instance:ee', 'queued', 'user:1', '{}', @r10);
SET @r14 = LAST_INSERT_ID();
SET @may_start = 'SELECT COUNT(*) INTO @n FROM st_runs w WHERE w.id = ? AND w.status = ''queued'' AND NOT EXISTS (
  SELECT 1 FROM st_runs o WHERE o.id = w.starts_after_run_id AND (o.status IN (''queued'', ''running'')
     OR EXISTS (SELECT 1 FROM st_questions p WHERE p.run_id = o.id AND p.status = ''pending'' AND p.blocking = 1)))';
PREPARE may_start FROM @may_start;
EXECUTE may_start USING @r14;
SELECT '14a the other run is running (want 0)' AS chk, @n AS may_start;
UPDATE st_runs SET status = 'interrupted', lease_owner = NULL, lease_until = NULL WHERE id = @r10;
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, tool_call_key, body)
VALUES ('tc-10', @t2, @r10, 'instance:dd', 'approval', 'tc-10', '{"message":"배포할까요?"}');
EXECUTE may_start USING @r14;
SELECT '14b it ended on a question that is pending (want 0)' AS chk, @n AS may_start;
UPDATE st_questions SET status = 'expired' WHERE scope_id = @t2 AND question_key = 'tc-10';
EXECUTE may_start USING @r14;
SELECT '14c the question is closed and nothing carries the run on (want 1)' AS chk, @n AS may_start;
UPDATE st_runs SET status = 'succeeded' WHERE id = @r10;
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, tool_call_key, body)
VALUES ('tc-11', @t2, @r10, 'instance:dd', 'client_tool', 'tc-11', '{}');
EXECUTE may_start USING @r14;
SELECT '14d it ended succeeded with a client tool call still open (want 0)' AS chk, @n AS may_start;
UPDATE st_questions SET status = 'answered' WHERE scope_id = @t2 AND question_key = 'tc-11';
EXECUTE may_start USING @r14;
SELECT '14e the client tool call is answered (want 1)' AS chk, @n AS may_start;
DEALLOCATE PREPARE may_start;

-- 15. A model call records the boundary its request was built with.
INSERT INTO st_model_calls (run_id, attempt, step, input_through_seq, provider, model) VALUES (@r10, 1, 2, 3, 'qwen', 'qwen3.7-plus');
SELECT '15 model call (want step, 3, 0)' AS chk, purpose, input_through_seq, usage_estimated FROM st_model_calls WHERE run_id = @r10;

-- 16. A deleted thread keeps its row, so its key is not used again.
DELETE FROM st_events WHERE scope_id = @t1;
DELETE FROM st_runs WHERE scope_id = @t1;
UPDATE st_execution_scopes SET deleted_at = UTC_TIMESTAMP(6), state = NULL WHERE id = @t1;
SELECT '16a contents gone, row kept (want 0, 0, 1)' AS chk,
       (SELECT COUNT(*) FROM st_runs WHERE scope_id = @t1) AS runs,
       (SELECT COUNT(*) FROM st_questions WHERE scope_id = @t1) AS questions,
       (SELECT COUNT(*) FROM st_execution_scopes WHERE id = @t1 AND deleted_at IS NOT NULL AND last_event_seq = 3) AS tombstone;
SELECT '16b EXPECT ERROR 1062 next: the key of a deleted thread' AS chk;
INSERT INTO st_execution_scopes (scope_key) VALUES ('t-1');

-- 17. Permissions. A call a gate refused is 'denied' and nobody was asked; a call a person
--     approved moves from 'approved' to 'running' once, and records how it was allowed and on
--     which account.
INSERT INTO st_execution_scopes (scope_key) VALUES ('t-3'), ('t-4');
INSERT INTO st_threads (id, thread_key) SELECT id, scope_key FROM st_execution_scopes WHERE scope_key IN ('t-3', 't-4');
SET @t3 = (SELECT id FROM st_execution_scopes WHERE scope_key = 't-3');
SET @t4 = (SELECT id FROM st_execution_scopes WHERE scope_key = 't-4');
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request, lease_owner, attempt, lease_until)
VALUES (@t3, 'r-20', 'instance:note', 'running', 'user:minsu', '{}', 'pod-1', 1, UTC_TIMESTAMP(6) + INTERVAL 15 SECOND);
SET @r20 = LAST_INSERT_ID();
UPDATE st_execution_scopes SET last_message_seq = LAST_INSERT_ID(last_message_seq + 1) WHERE id = @t3;
SET @m3 = LAST_INSERT_ID();
INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, body) VALUES (@t3, @m3, 'a-20', @r20, 'assistant', '{"content":""}');
INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, name, arguments, runs_on, account, status, error) VALUES
  (@t3, @m3, 0, 'tc-20', @r20, 'send_mail', '{"to":"all@example.com"}', 'server', NULL, 'denied', '메일을 보낼 권한이 없다'),
  (@t3, @m3, 1, 'tc-21', @r20, 'notion__create_page', '{"title":"회의록"}', 'toolset', 'jiyoung@example.com', 'awaiting_approval', NULL);
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, gates_call, tool_call_key, body)
VALUES ('tc-21', @t3, @r20, 'instance:note', 'approval', 1, 'tc-21',
        '{"message":"Notion에서 create_page를 실행할까요?","account":"jiyoung@example.com","account_owner":"user:jiyoung","remember":{"key":"notion.write"}}');
SET @q20 = LAST_INSERT_ID();
SELECT '17a refused call: no question for it (want denied, 0)' AS chk, status,
       (SELECT COUNT(*) FROM st_questions WHERE scope_id = @t3 AND tool_call_key = 'tc-20') AS questions
  FROM st_tool_calls WHERE scope_id = @t3 AND tool_call_key = 'tc-20';

-- 18. The answer, the remembered approval and the call's new status are one transaction.
START TRANSACTION;
UPDATE st_questions SET status = 'answered', answer = '{"approved":true,"remember":"thread"}', answered_by = 'user:jiyoung', answered_at = UTC_TIMESTAMP(6)
 WHERE id = @q20 AND status = 'pending';
SET @answered = ROW_COUNT();
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, scope_id, granted_by, question_id)
VALUES ('instance:note', 'notion.write', 'jiyoung@example.com', 'user:minsu', @t3, 'user:jiyoung', @q20);
UPDATE st_tool_calls SET status = 'approved' WHERE scope_id = @t3 AND tool_call_key = 'tc-21' AND status = 'awaiting_approval';
COMMIT;
SELECT '18a answered once with its grant (want 1, 1, approved)' AS chk, @answered AS answered,
       (SELECT COUNT(*) FROM st_grants WHERE question_id = @q20 AND granted_by = 'user:jiyoung') AS grants,
       (SELECT status FROM st_tool_calls WHERE scope_id = @t3 AND tool_call_key = 'tc-21') AS call_status;
UPDATE st_tool_calls SET status = 'running', allowed_by = 'approval', started_at = UTC_TIMESTAMP(6)
 WHERE scope_id = @t3 AND tool_call_key = 'tc-21' AND status = 'approved';
SELECT '18b the approved call starts (want 1)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_tool_calls SET status = 'running', allowed_by = 'approval'
 WHERE scope_id = @t3 AND tool_call_key = 'tc-21' AND status = 'approved';
SELECT '18c it does not start twice (want 0; approval, jiyoung@example.com)' AS chk, ROW_COUNT() AS rows_changed,
       (SELECT CONCAT(allowed_by, ', ', account) FROM st_tool_calls WHERE scope_id = @t3 AND tool_call_key = 'tc-21') AS recorded;

-- 19. What a remembered approval matches: the agent, the key, the account, who asked, the thread.
SET @find_grant = 'SELECT COUNT(*), MIN(scope_id), MIN(requested_by) INTO @hits, @hit_thread, @hit_who FROM (
  SELECT id, scope_id, requested_by FROM st_grants
   WHERE agent_key = ? AND grant_key = ? AND account = ? AND requested_by IN (?, '''') AND grant_scope IN (?, 0)
     AND live = 1 AND (expires_at IS NULL OR expires_at > UTC_TIMESTAMP(6))
   ORDER BY grant_scope DESC, requested_by DESC LIMIT 1) g';
PREPARE find_grant FROM @find_grant;
SET @ag = 'instance:note', @k = 'notion.write', @acc = 'jiyoung@example.com', @who = 'user:minsu';
EXECUTE find_grant USING @ag, @k, @acc, @who, @t3;
SELECT '19a same agent, key, account, person and thread (want 1)' AS chk, @hits AS hits;
EXECUTE find_grant USING @ag, @k, @acc, @who, @t4;
SELECT '19b another thread (want 0)' AS chk, @hits AS hits;
SET @other = 'user:hana';
EXECUTE find_grant USING @ag, @k, @acc, @other, @t3;
SELECT '19c another person asked (want 0)' AS chk, @hits AS hits;
SET @acc2 = 'team@example.com';
EXECUTE find_grant USING @ag, @k, @acc2, @who, @t3;
SELECT '19d another account (want 0)' AS chk, @hits AS hits;
SET @acc3 = 'Jiyoung@example.com';
EXECUTE find_grant USING @ag, @k, @acc3, @who, @t3;
SELECT '19e the account is compared byte for byte (want 0)' AS chk, @hits AS hits;
SET @ag2 = 'instance:mail';
EXECUTE find_grant USING @ag2, @k, @acc, @who, @t3;
SELECT '19f another agent (want 0)' AS chk, @hits AS hits;
SET @k2 = 'notion.delete';
EXECUTE find_grant USING @ag, @k2, @acc, @who, @t3;
SELECT '19g another key (want 0)' AS chk, @hits AS hits;

-- 20. One live row for one thing. Granting it again renews the row.
SELECT '20a EXPECT ERROR 1062 next: the same grant a second time' AS chk;
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, scope_id, granted_by)
VALUES ('instance:note', 'notion.write', 'jiyoung@example.com', 'user:minsu', @t3, 'user:jiyoung');
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, scope_id, granted_by, expires_at)
VALUES ('instance:note', 'notion.write', 'jiyoung@example.com', 'user:minsu', @t3, 'user:jiyoung', UTC_TIMESTAMP(6) + INTERVAL 30 DAY)
ON DUPLICATE KEY UPDATE granted_by = VALUES(granted_by), expires_at = VALUES(expires_at);
SELECT '20b renewed in place (want 1 live row with an expiry)' AS chk, COUNT(*) AS live_rows, SUM(expires_at IS NOT NULL) AS with_expiry
  FROM st_grants WHERE scope_id = @t3 AND live = 1;

-- 21. A grant for every thread and anyone who asks; the narrower row is preferred; revoking and
--     expiry end a grant, and a revoked row does not stand in the way of a new one.
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, any_requester, scope_id, granted_by, question_id)
VALUES ('instance:note', 'notion.write', 'jiyoung@example.com', '', 1, NULL, 'user:jiyoung', @q20);
EXECUTE find_grant USING @ag, @k, @acc, @other, @t4;
SELECT '21a another thread and another person now match the wide row (want 1, NULL thread)' AS chk, @hits AS hits, @hit_thread AS scope_id;
EXECUTE find_grant USING @ag, @k, @acc, @who, @t3;
SELECT '21b in t-3 for user:minsu the narrow row is taken (want 1, user:minsu)' AS chk, @hits AS hits, @hit_who AS requested_by;
SELECT '21c EXPECT ERROR 1062 next: two rows for every thread (NULL does not slip through)' AS chk;
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, any_requester, scope_id, granted_by)
VALUES ('instance:note', 'notion.write', 'jiyoung@example.com', '', 1, NULL, 'user:jiyoung');
UPDATE st_grants SET revoked_at = UTC_TIMESTAMP(6), revoked_by = 'user:jiyoung' WHERE scope_id IS NULL AND live = 1;
EXECUTE find_grant USING @ag, @k, @acc, @other, @t4;
SELECT '21d revoked (want 0)' AS chk, @hits AS hits;
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, any_requester, scope_id, granted_by, question_id)
VALUES ('instance:note', 'notion.write', 'jiyoung@example.com', '', 1, NULL, 'user:jiyoung', @q20);
SELECT '21e granted again after a revoke (want 2 rows, 1 live)' AS chk, COUNT(*) AS all_rows, SUM(live IS NOT NULL) AS live_rows
  FROM st_grants WHERE scope_id IS NULL;
UPDATE st_grants SET expires_at = UTC_TIMESTAMP(6) - INTERVAL 1 SECOND WHERE scope_id IS NULL AND live = 1;
EXECUTE find_grant USING @ag, @k, @acc, @other, @t4;
SELECT '21f expired (want 0)' AS chk, @hits AS hits;
UPDATE st_grants SET expires_at = NULL WHERE scope_id IS NULL AND live = 1;

-- 22. A call let through by a remembered approval records which one. The lookup reads the
--     unique key.
SET @g = (SELECT id FROM st_grants WHERE scope_id = @t3 AND live = 1);
UPDATE st_execution_scopes SET last_message_seq = LAST_INSERT_ID(last_message_seq + 1) WHERE id = @t3;
SET @m4 = LAST_INSERT_ID();
INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, body) VALUES (@t3, @m4, 'a-21', @r20, 'assistant', '{"content":""}');
INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, name, arguments, runs_on, account, status, allowed_by, grant_id)
VALUES (@t3, @m4, 0, 'tc-22', @r20, 'notion__update_page', '{"id":"p-1"}', 'toolset', 'jiyoung@example.com', 'running', 'grant', @g);
SELECT '22a allowed by a grant, no second question (want grant, 1, 1)' AS chk, c.allowed_by,
       (c.grant_id = @g) AS names_the_grant,
       (SELECT COUNT(*) FROM st_questions WHERE scope_id = @t3) AS questions_in_thread
  FROM st_tool_calls c WHERE c.scope_id = @t3 AND c.tool_call_key = 'tc-22';
SELECT '22b plan of the lookup (want uq_grants_live)' AS chk;
EXPLAIN FORMAT=TRADITIONAL SELECT id FROM st_grants
 WHERE agent_key = 'instance:note' AND grant_key = 'notion.write' AND account = 'jiyoung@example.com'
   AND requested_by IN ('user:minsu', '') AND grant_scope IN (@t3, 0) AND live = 1;
DEALLOCATE PREPARE find_grant;

-- 23. A thread's remembered approvals go with its contents. One for every thread stays, and
--     no longer points at the question that is gone.
DELETE FROM st_events WHERE scope_id = @t3;
DELETE FROM st_messages WHERE scope_id = @t3;
DELETE FROM st_runs WHERE scope_id = @t3;
DELETE FROM st_grants WHERE scope_id = @t3;
UPDATE st_execution_scopes SET deleted_at = UTC_TIMESTAMP(6), state = NULL WHERE id = @t3;
SELECT '23 thread grants gone, the wide one kept without its question (want 0, 0, 1, 1)' AS chk,
       (SELECT COUNT(*) FROM st_grants WHERE scope_id = @t3) AS thread_grants,
       (SELECT COUNT(*) FROM st_tool_calls WHERE scope_id = @t3) AS tool_calls,
       (SELECT COUNT(*) FROM st_grants WHERE scope_id IS NULL AND live = 1) AS wide_live,
       (SELECT COUNT(*) FROM st_grants WHERE scope_id IS NULL AND live = 1 AND question_id IS NULL) AS without_question;

-- 24. The thread row says which run is in progress. A process that writes an event for
--     something outside its own run (a person's message, an answer, an expiry) holds the
--     thread row and reads that column: inside the run in progress, or a wrapping run. It
--     never touches the run's write_seq.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request) VALUES (@t4, 'r-30', 'instance:note', 'queued', 'user:minsu', '{}');
SET @r30 = LAST_INSERT_ID();
START TRANSACTION;
UPDATE st_runs SET status = 'running', lease_owner = 'pod-1', attempt = 1, lease_until = UTC_TIMESTAMP(6) + INTERVAL 15 SECOND WHERE id = @r30 AND status = 'queued';
UPDATE st_execution_scopes SET last_event_seq = LAST_INSERT_ID(last_event_seq + 1), running_run_id = @r30,
       oldest_event_at = COALESCE(oldest_event_at, UTC_TIMESTAMP(6)) WHERE id = @t4;
SET @e = LAST_INSERT_ID();
INSERT INTO st_events (scope_id, seq, run_id, event_type, payload) VALUES (@t4, @e, @r30, 'RUN_STARTED', '{}');
UPDATE st_runs SET first_event_seq = @e WHERE id = @r30;
COMMIT;
-- Another process stores a person's message while r-30 runs.
START TRANSACTION;
SELECT running_run_id INTO @in_run FROM st_execution_scopes WHERE id = @t4 FOR UPDATE;
UPDATE st_execution_scopes SET last_event_seq = LAST_INSERT_ID(last_event_seq + 1) WHERE id = @t4;
SET @e = LAST_INSERT_ID();
INSERT INTO st_events (scope_id, seq, run_id, event_type, payload) VALUES (@t4, @e, @in_run, IF(@in_run IS NULL, 'RUN_STARTED', 'CUSTOM'), '{}');
COMMIT;
SELECT '24a a run is in progress: the message goes inside it (want 1, CUSTOM, write_seq 0)' AS chk, (@in_run = @r30) AS saw_the_run,
       (SELECT event_type FROM st_events WHERE scope_id = @t4 AND seq = @e) AS written,
       (SELECT write_seq FROM st_runs WHERE id = @r30) AS run_write_seq;
-- The run ends: its last event and the cleared column are one transaction.
START TRANSACTION;
UPDATE st_runs SET write_seq = write_seq + 1 WHERE id = @r30 AND attempt = 1 AND write_seq = 0 AND status = 'running';
UPDATE st_execution_scopes SET last_event_seq = LAST_INSERT_ID(last_event_seq + 1), running_run_id = NULL WHERE id = @t4;
SET @e = LAST_INSERT_ID();
INSERT INTO st_events (scope_id, seq, run_id, event_type, payload) VALUES (@t4, @e, @r30, 'RUN_FINISHED', '{}');
UPDATE st_runs SET status = 'succeeded', lease_owner = NULL, lease_until = NULL, last_event_seq = @e, finished_at = UTC_TIMESTAMP(6) WHERE id = @r30;
COMMIT;
-- The same writer after the run has ended: no run in progress, so it wraps.
START TRANSACTION;
SELECT running_run_id INTO @in_run FROM st_execution_scopes WHERE id = @t4 FOR UPDATE;
UPDATE st_execution_scopes SET last_event_seq = LAST_INSERT_ID(last_event_seq + 2) WHERE id = @t4;
SET @e = LAST_INSERT_ID();
INSERT INTO st_events (scope_id, seq, run_id, event_type, payload) VALUES (@t4, @e - 1, NULL, 'RUN_STARTED', '{}'), (@t4, @e, NULL, 'RUN_FINISHED', '{}');
COMMIT;
SELECT '24b the log in order (want RUN_STARTED,CUSTOM,RUN_FINISHED,RUN_STARTED,RUN_FINISHED)' AS chk,
       GROUP_CONCAT(event_type ORDER BY seq) AS log FROM st_events WHERE scope_id = @t4;

-- 25. "Anyone who asks" is a column of its own. '' as the requester of a grant always goes
--     with it, so a run nobody asked for matches only a grant for anyone.
SELECT '25a EXPECT ERROR 3819 next: a grant for nobody in particular that is not for anyone' AS chk;
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, any_requester, scope_id, granted_by)
VALUES ('instance:note', 'calendar.write', '', '', 0, @t4, 'user:jiyoung');
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, scope_id, granted_by)
VALUES ('instance:note', 'calendar.write', '', 'user:minsu', @t4, 'user:jiyoung');
PREPARE find_grant FROM @find_grant;
SET @k3 = 'calendar.write', @no_account = '', @nobody = '';
EXECUTE find_grant USING @ag, @k3, @no_account, @nobody, @t4;
SELECT '25b a run nobody asked for does not match user:minsu''s grant (want 0)' AS chk, @hits AS hits;
EXECUTE find_grant USING @ag, @k3, @no_account, @who, @t4;
SELECT '25c user:minsu''s run matches it (want 1)' AS chk, @hits AS hits;
INSERT INTO st_grants (agent_key, grant_key, account, requested_by, any_requester, scope_id, granted_by)
VALUES ('instance:note', 'calendar.write', '', '', 1, @t4, 'user:jiyoung');
EXECUTE find_grant USING @ag, @k3, @no_account, @nobody, @t4;
SELECT '25d with a grant for anyone, the run nobody asked for matches (want 1)' AS chk, @hits AS hits;
DEALLOCATE PREPARE find_grant;

-- 26. A call whose result is unknown. The one retry is counted on the call. The question
--     "run it again?" has a key and a kind of its own, and a call has at most one.
UPDATE st_execution_scopes SET last_message_seq = LAST_INSERT_ID(last_message_seq + 1) WHERE id = @t4;
SET @m5 = LAST_INSERT_ID();
INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, body) VALUES (@t4, @m5, 'a-30', @r30, 'assistant', '{"content":""}');
INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, name, arguments, runs_on, account, status, allowed_by) VALUES
  (@t4, @m5, 0, 'tc-30', @r30, 'search', '{}', 'server', NULL, 'unknown', 'gate'),
  (@t4, @m5, 1, 'tc-31', @r30, 'notion__create_page', '{}', 'toolset', 'jiyoung@example.com', 'unknown', 'approval');
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, gates_call, tool_call_key, body, status, answered_by)
VALUES ('tc-31', @t4, @r30, 'instance:note', 'approval', 1, 'tc-31', '{}', 'answered', 'user:jiyoung');
UPDATE st_tool_calls SET status = 'running', retries = retries + 1 WHERE scope_id = @t4 AND tool_call_key = 'tc-30' AND status = 'unknown' AND retries = 0;
SELECT '26a an idempotent call is started again (want 1)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_tool_calls SET status = 'unknown' WHERE scope_id = @t4 AND tool_call_key = 'tc-30';
UPDATE st_tool_calls SET status = 'running', retries = retries + 1 WHERE scope_id = @t4 AND tool_call_key = 'tc-30' AND status = 'unknown' AND retries = 0;
SELECT '26b and not a second time, whichever process finds it (want 0, retries 1)' AS chk, ROW_COUNT() AS rows_changed,
       (SELECT retries FROM st_tool_calls WHERE scope_id = @t4 AND tool_call_key = 'tc-30') AS retries;
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, gates_call, tool_call_key, body)
VALUES ('tc-31:retry', @t4, @r30, 'instance:note', 'retry', 1, 'tc-31', '{"message":"결과를 알 수 없습니다. 다시 실행할까요?"}');
UPDATE st_tool_calls SET status = 'awaiting_approval' WHERE scope_id = @t4 AND tool_call_key = 'tc-31' AND status = 'unknown' AND retries = 0;
SELECT '26c the approved call gets a retry question next to its approval (want 2 questions, awaiting_approval)' AS chk,
       (SELECT COUNT(*) FROM st_questions WHERE scope_id = @t4 AND tool_call_key = 'tc-31') AS questions,
       (SELECT status FROM st_tool_calls WHERE scope_id = @t4 AND tool_call_key = 'tc-31') AS call_status;
SELECT '26d EXPECT ERROR 1062 next: a second retry question for the same call' AS chk;
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, gates_call, tool_call_key, body)
VALUES ('tc-31:retry', @t4, @r30, 'instance:note', 'retry', 1, 'tc-31', '{}');
UPDATE st_questions SET status = 'expired' WHERE scope_id = @t4 AND question_key = 'tc-31:retry' AND status = 'pending';
UPDATE st_tool_calls SET status = 'expired' WHERE scope_id = @t4 AND tool_call_key = 'tc-31' AND status = 'awaiting_approval';
SELECT '26e nobody answered in time (want expired)' AS chk, status FROM st_tool_calls WHERE scope_id = @t4 AND tool_call_key = 'tc-31';
SELECT '26f plan for the questions of one call (want ix_questions_tool_call)' AS chk;
EXPLAIN FORMAT=TRADITIONAL SELECT id FROM st_questions WHERE scope_id = @t4 AND tool_call_key = 'tc-31';

-- 27. A run chosen to carry a stopped step on waits for nothing, so two runs never wait for
--     each other.
INSERT INTO st_execution_scopes (scope_key) VALUES ('t-5');
INSERT INTO st_threads (id, thread_key) SELECT id, scope_key FROM st_execution_scopes WHERE scope_key IN ('t-5');
SET @t5 = (SELECT id FROM st_execution_scopes WHERE scope_key = 't-5');
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request) VALUES (@t5, 's-1', 'instance:search', 'interrupted', 'user:kim', '{}');
SET @s1 = LAST_INSERT_ID();
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, gates_call, tool_call_key, body) VALUES ('tc-40', @t5, @s1, 'instance:search', 'approval', 1, 'tc-40', '{}');
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request, starts_after_run_id) VALUES (@t5, 'w-1', 'instance:summary', 'queued', 'user:kim', '{}', @s1);
SET @w1 = LAST_INSERT_ID();
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request, starts_after_run_id) VALUES (@t5, 's-2', 'instance:search', 'queued', 'user:kim', '{}', @w1);
SET @s2 = LAST_INSERT_ID();
-- The approval is answered. search's queued run for user:kim carries s-1 on.
START TRANSACTION;
UPDATE st_questions SET status = 'answered', answered_by = 'user:kim', answered_at = UTC_TIMESTAMP(6) WHERE scope_id = @t5 AND question_key = 'tc-40' AND status = 'pending';
UPDATE st_runs SET continues_run_id = @s1, starts_after_run_id = NULL WHERE id = @s2;
UPDATE st_runs SET starts_after_run_id = @s2 WHERE starts_after_run_id = @s1 AND status = 'queued';
COMMIT;
PREPARE may_start FROM @may_start;
EXECUTE may_start USING @s2;
SET @s2_may = @n;
EXECUTE may_start USING @w1;
SELECT '27 the carrying run may start and the other waits for it (want 1, 0)' AS chk, @s2_may AS carrying_run, @n AS waiting_run;
DEALLOCATE PREPARE may_start;

-- 28. Pruning goes by the thread's oldest event. It needs no run, so the events of a
--     wrapping run are pruned too, and st_events keeps its primary key as its only index.
UPDATE st_events SET created_at = UTC_TIMESTAMP(6) - INTERVAL 25 HOUR WHERE scope_id = @t4 AND seq <= 3;
UPDATE st_execution_scopes SET oldest_event_at = UTC_TIMESTAMP(6) - INTERVAL 25 HOUR WHERE id = @t4;
SELECT '28a plan for finding threads to prune (want ix_scopes_oldest_event)' AS chk;
EXPLAIN FORMAT=TRADITIONAL SELECT id FROM st_execution_scopes WHERE oldest_event_at < UTC_TIMESTAMP(6) - INTERVAL 24 HOUR;
START TRANSACTION;
SELECT last_pruned_event_seq, running_run_id INTO @pruned, @in_run FROM st_execution_scopes WHERE id = @t4 FOR UPDATE;
SET @upto = (SELECT MAX(seq) FROM st_events WHERE scope_id = @t4 AND seq > @pruned AND created_at < UTC_TIMESTAMP(6) - INTERVAL 24 HOUR);
DELETE FROM st_events WHERE scope_id = @t4 AND seq > @pruned AND seq <= @upto;
UPDATE st_execution_scopes SET last_pruned_event_seq = @upto,
       oldest_event_at = (SELECT MIN(created_at) FROM st_events WHERE scope_id = @t4) WHERE id = @t4;
COMMIT;
SELECT '28b three old events pruned, two kept, the marker moved (want 3, 2, 1)' AS chk, @upto AS pruned_through,
       (SELECT COUNT(*) FROM st_events WHERE scope_id = @t4) AS events_left,
       (SELECT oldest_event_at > UTC_TIMESTAMP(6) - INTERVAL 1 HOUR FROM st_execution_scopes WHERE id = @t4) AS marker_is_recent;

-- 29. A takeover counts as a failed attempt unless the lease was handed over, and uses the
--     mark up; a start clears both. The engine's limit is on failed_attempts, not attempt.
INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request) VALUES
  (@t5, 'h-1', 'instance:hh', 'user:kim', 'queued', '{}');
SET @h1 = LAST_INSERT_ID();
UPDATE st_runs SET status = 'running', lease_owner = 'pod-1', attempt = attempt + 1,
       failed_attempts = 0, lease_handed_over = 0,
       lease_until = UTC_TIMESTAMP(6) + INTERVAL 15 SECOND, started_at = UTC_TIMESTAMP(6)
 WHERE id = @h1 AND status = 'queued';
-- pod-1 hands the run over at shutdown; pod-2 takes it over at once.
UPDATE st_runs SET lease_until = UTC_TIMESTAMP(6), lease_handed_over = 1
 WHERE id = @h1 AND status = 'running' AND lease_owner = 'pod-1' AND attempt = 1;
UPDATE st_runs SET attempt = attempt + 1,
       failed_attempts = failed_attempts + 1 - lease_handed_over, lease_handed_over = 0,
       lease_owner = 'pod-2', lease_until = UTC_TIMESTAMP(6) + INTERVAL 15 SECOND
 WHERE id = @h1 AND status = 'running' AND lease_until <= UTC_TIMESTAMP(6);
SELECT '29a a handed-over run taken over (want 2, 0, 0)' AS chk, attempt, failed_attempts, lease_handed_over
  FROM st_runs WHERE id = @h1;
-- pod-2's lease lapses; pod-3 takes the run over.
UPDATE st_runs SET lease_until = UTC_TIMESTAMP(6) - INTERVAL 1 SECOND WHERE id = @h1;
UPDATE st_runs SET attempt = attempt + 1,
       failed_attempts = failed_attempts + 1 - lease_handed_over, lease_handed_over = 0,
       lease_owner = 'pod-3', lease_until = UTC_TIMESTAMP(6) + INTERVAL 15 SECOND
 WHERE id = @h1 AND status = 'running' AND lease_until <= UTC_TIMESTAMP(6);
SELECT '29b a lapsed lease taken over (want 3, 1, 0)' AS chk, attempt, failed_attempts, lease_handed_over
  FROM st_runs WHERE id = @h1;

-- 30. A standalone root and a named conversation can have identical public identifiers.
INSERT INTO st_execution_scopes (scope_key, standalone_admission) VALUES (' t-1', UNHEX(SHA2('original', 256)));
SET @private = LAST_INSERT_ID();
INSERT INTO st_runs (scope_id, run_key, agent_key, request) VALUES (@private, 't-1', 'instance:aa', '{}');
SELECT '30a only the named scope is a conversation (want 0, 1)' AS chk,
       (SELECT COUNT(*) FROM st_threads WHERE id = @private) AS standalone_threads,
       (SELECT COUNT(*) FROM st_threads WHERE id = @t1 AND thread_key = 't-1') AS named_threads;
SELECT '30b EXPECT ERROR 3819 next: a standalone key cannot register a conversation' AS chk;
INSERT INTO st_threads (id, thread_key) VALUES (@private, ' t-1');

-- 31. A parked `delegate_task` call (0008_subagents.sql): the call waits for its sub-agent, its
--     question holds back every run of its agent as any blocking question does (O3), and the
--     sub-agent's result closes both once.
INSERT INTO st_execution_scopes (scope_key) VALUES ('t-31');
INSERT INTO st_threads (id, thread_key) SELECT id, scope_key FROM st_execution_scopes WHERE scope_key = 't-31';
SET @t31 = (SELECT id FROM st_execution_scopes WHERE scope_key = 't-31');
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request, finished_at)
VALUES (@t31, 'r-31', 'instance:lead', 'succeeded', 'user:1', '{}', UTC_TIMESTAMP(6));
SET @r31 = LAST_INSERT_ID();
UPDATE st_execution_scopes SET last_message_seq = LAST_INSERT_ID(last_message_seq + 1) WHERE id = @t31;
SET @m31 = LAST_INSERT_ID();
INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, body) VALUES (@t31, @m31, 'a-31', @r31, 'assistant', '{"content":""}');
INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, name, arguments, status)
VALUES (@t31, @m31, 0, 'tc-31d', @r31, 'delegate_task', '{"agent":"researcher","task":"근거를 찾는다"}', 'awaiting_subagent');
INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, blocking, gates_call, tool_call_key, body, expires_at)
VALUES ('tc-31d', @t31, @r31, 'instance:lead', 'subagent', 1, 0, 'tc-31d', '{"message":""}', UTC_TIMESTAMP(6) + INTERVAL 30 MINUTE);
-- The agent's next run (a person's new message), and another agent's run.
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request)
VALUES (@t31, 'r-32', 'instance:lead', 'queued', 'user:1', '{}');
INSERT INTO st_runs (scope_id, run_key, agent_key, status, requested_by, request)
VALUES (@t31, 'r-33', 'instance:other', 'queued', 'user:1', '{}');
SET @lead = 'instance:lead';
SET @other = 'instance:other';
SET @waits = 'SELECT EXISTS (SELECT 1 FROM st_questions WHERE scope_id = ? AND status = ''pending''
  AND agent_key = ? AND blocking = 1) INTO @n';
PREPARE waits FROM @waits;
EXECUTE waits USING @t31, @lead;
SELECT '31a the agent''s next run is held back (want awaiting_subagent, subagent, 1)' AS chk,
       (SELECT status FROM st_tool_calls WHERE scope_id = @t31 AND tool_call_key = 'tc-31d') AS call_status,
       (SELECT kind FROM st_questions WHERE scope_id = @t31 AND question_key = 'tc-31d') AS kind, @n AS held;
EXECUTE waits USING @t31, @other;
SELECT '31b another agent''s run is not (want 0)' AS chk, @n AS held;
UPDATE st_questions SET status = 'answered', answer = '{"kind":{"reply":null}}', answered_by = 'researcher', answered_at = UTC_TIMESTAMP(6)
 WHERE scope_id = @t31 AND question_key = 'tc-31d' AND status = 'pending';
UPDATE st_tool_calls SET status = 'succeeded', finished_at = UTC_TIMESTAMP(6)
 WHERE scope_id = @t31 AND tool_call_key = 'tc-31d' AND status = 'awaiting_subagent';
SELECT '31c the result closes the call (want 1)' AS chk, ROW_COUNT() AS rows_changed;
UPDATE st_questions SET status = 'answered' WHERE scope_id = @t31 AND question_key = 'tc-31d' AND status = 'pending';
SELECT '31d a second delivery finds it closed (want 0)' AS chk, ROW_COUNT() AS rows_changed;
EXECUTE waits USING @t31, @lead;
SELECT '31e the agent''s run may start (want 0)' AS chk, @n AS held;
DEALLOCATE PREPARE waits;

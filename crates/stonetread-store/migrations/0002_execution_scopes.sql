-- Upgrade named conversations into execution scopes, preserving every numeric key and cursor.
-- Drain workers before changing the schema. Each DDL is atomic in InnoDB; the guard
-- makes a retry after a disconnect resume at the first unfinished change.

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_threads' AND column_name='last_message_seq'),
  'RENAME TABLE st_threads TO st_execution_scopes', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_execution_scopes' AND column_name='thread_key'),
  'ALTER TABLE st_execution_scopes
  CHANGE COLUMN thread_key scope_key VARCHAR(129) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  ADD COLUMN standalone_admission BINARY(32) NULL AFTER scope_key,
  RENAME INDEX uq_threads_key TO uq_scopes_key,
  RENAME INDEX ix_threads_oldest_event TO ix_scopes_oldest_event,
  ADD UNIQUE KEY uq_scopes_id_key (id, scope_key)', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

CREATE TABLE IF NOT EXISTS st_threads (
  id         BIGINT UNSIGNED NOT NULL,
  thread_key VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  PRIMARY KEY (id),
  UNIQUE KEY uq_threads_key (thread_key),
  CONSTRAINT ck_threads_key CHECK (LOCATE(' ', thread_key) = 0),
  CONSTRAINT fk_threads_scope FOREIGN KEY (id, thread_key)
    REFERENCES st_execution_scopes (id, scope_key) ON DELETE CASCADE
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_0900_bin;

INSERT INTO st_threads (id, thread_key)
SELECT s.id, s.scope_key FROM st_execution_scopes s
LEFT JOIN st_threads t ON t.id = s.id WHERE t.id IS NULL AND LEFT(s.scope_key, 1) <> ' ';

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_runs' AND column_name='thread_id'),
  'ALTER TABLE st_runs
  DROP FOREIGN KEY fk_runs_thread,
  RENAME COLUMN thread_id TO scope_id,
  CHANGE running_thread_id running_scope_id BIGINT UNSIGNED GENERATED ALWAYS AS (IF(status = ''running'', scope_id, NULL)) VIRTUAL,
  CHANGE queued_thread_id queued_scope_id BIGINT UNSIGNED GENERATED ALWAYS AS (IF(status = ''queued'', scope_id, NULL)) VIRTUAL,
  RENAME INDEX ix_runs_thread TO ix_runs_scope,
  ADD CONSTRAINT fk_runs_scope FOREIGN KEY (scope_id) REFERENCES st_execution_scopes(id) ON DELETE CASCADE', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_tool_calls' AND column_name='thread_id'),
  'ALTER TABLE st_tool_calls
  DROP FOREIGN KEY fk_tool_calls_message,
  RENAME COLUMN thread_id TO scope_id', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_messages' AND column_name='thread_id'),
  'ALTER TABLE st_messages
  DROP FOREIGN KEY fk_messages_thread,
  RENAME COLUMN thread_id TO scope_id,
  ADD CONSTRAINT fk_messages_scope FOREIGN KEY (scope_id) REFERENCES st_execution_scopes(id) ON DELETE CASCADE', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_questions' AND column_name='thread_id'),
  'ALTER TABLE st_questions
  DROP FOREIGN KEY fk_questions_thread,
  RENAME COLUMN thread_id TO scope_id,
  RENAME INDEX ix_questions_thread TO ix_questions_scope,
  ADD CONSTRAINT fk_questions_scope FOREIGN KEY (scope_id) REFERENCES st_execution_scopes(id) ON DELETE CASCADE', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_grants' AND column_name='thread_id'),
  'ALTER TABLE st_grants
  DROP FOREIGN KEY fk_grants_thread,
  RENAME COLUMN thread_id TO scope_id,
  CHANGE thread_scope grant_scope BIGINT UNSIGNED GENERATED ALWAYS AS (IFNULL(scope_id, 0)) VIRTUAL,
  RENAME INDEX ix_grants_thread TO ix_grants_scope,
  ADD CONSTRAINT fk_grants_scope FOREIGN KEY (scope_id) REFERENCES st_execution_scopes(id) ON DELETE CASCADE', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_events' AND column_name='thread_id'),
  'ALTER TABLE st_events
  DROP FOREIGN KEY fk_events_thread,
  RENAME COLUMN thread_id TO scope_id,
  ADD CONSTRAINT fk_events_scope FOREIGN KEY (scope_id) REFERENCES st_execution_scopes(id) ON DELETE CASCADE', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_compactions' AND column_name='thread_id'),
  'ALTER TABLE st_compactions
  DROP FOREIGN KEY fk_compactions_thread,
  RENAME COLUMN thread_id TO scope_id,
  ADD CONSTRAINT fk_compactions_scope FOREIGN KEY (scope_id) REFERENCES st_execution_scopes(id) ON DELETE CASCADE', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(NOT EXISTS (SELECT 1 FROM information_schema.referential_constraints WHERE constraint_schema=DATABASE() AND constraint_name='fk_tool_calls_message'),
  'ALTER TABLE st_tool_calls ADD CONSTRAINT fk_tool_calls_message FOREIGN KEY (scope_id, message_seq) REFERENCES st_messages(scope_id, seq) ON DELETE CASCADE', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

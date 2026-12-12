-- Each plan is updated under the scope lock. At most one step may be queued per plan.
CREATE TABLE IF NOT EXISTS st_dispatches (
    scope_id BIGINT UNSIGNED NOT NULL,
    message_key VARBINARY(128) NOT NULL,
    data JSON NOT NULL,
    PRIMARY KEY (scope_id, message_key),
    CONSTRAINT fk_dispatch_scope FOREIGN KEY (scope_id)
        REFERENCES st_execution_scopes(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

-- Replace the old key and add the new one as a single atomic DDL. Ordinary queue
-- entries keep their original key; dispatch entries are isolated by message.
SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_runs' AND column_name='dispatch_key'),
  'DO 0', 'ALTER TABLE st_runs
  DROP INDEX uq_runs_one_queued,
  ADD COLUMN dispatch_key VARBINARY(128) GENERATED ALWAYS AS (JSON_UNQUOTE(JSON_EXTRACT(request, ''$.dispatch_id''))) VIRTUAL,
  ADD COLUMN queued_dispatch VARBINARY(128) GENERATED ALWAYS AS (IF(status = ''queued'', dispatch_key, NULL)) VIRTUAL,
  ADD COLUMN ordinary_queue BIGINT UNSIGNED GENERATED ALWAYS AS (IF(dispatch_key IS NULL, queued_scope_id, NULL)) VIRTUAL,
  ADD UNIQUE KEY uq_runs_one_queued (ordinary_queue, agent_key, requested_by),
  ADD UNIQUE KEY uq_dispatch_queued (scope_id, queued_dispatch)');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

-- A `delegate_task` call waits for its sub-agent's run (docs/design/subagents.md): the call is
-- 'awaiting_subagent' and the question that waits with it is 'subagent'. Both values go at the
-- end of their ENUM, so existing rows keep their stored numbers. A sub-agent's scope names the
-- scope of the run that delegated to it, which a purge of that scope follows (D2). Running this
-- again changes nothing.
ALTER TABLE st_tool_calls MODIFY COLUMN status
  ENUM('pending', 'awaiting_approval', 'awaiting_client', 'approved', 'running', 'succeeded',
       'failed', 'rejected', 'denied', 'cancelled', 'expired', 'unknown', 'awaiting_subagent')
  NOT NULL DEFAULT 'pending';
ALTER TABLE st_questions MODIFY COLUMN kind
  ENUM('approval', 'input', 'client_tool', 'retry', 'subagent') NOT NULL;

SET @st_ddl = IF(NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_execution_scopes' AND column_name='parent_scope_id'),
  'ALTER TABLE st_execution_scopes
  ADD COLUMN parent_scope_id BIGINT UNSIGNED NULL,
  ADD KEY ix_scopes_parent (parent_scope_id),
  ADD CONSTRAINT fk_scopes_parent FOREIGN KEY (parent_scope_id) REFERENCES st_execution_scopes (id)', 'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

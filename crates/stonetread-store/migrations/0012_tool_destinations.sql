-- A fixed destination and an authenticated connection have independent lifetimes.
-- Stop writers before upgrading. Each ALTER is atomic on supported MySQL versions.
SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns
  WHERE table_schema=DATABASE() AND table_name='st_tool_calls' AND column_name='tool_target'),
  'DO 0', 'ALTER TABLE st_tool_calls
    ADD COLUMN account_owner VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NULL,
    ADD COLUMN tool_target VARCHAR(255) CHARACTER SET ascii COLLATE ascii_bin NULL');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

-- The old local destination occupied the account column. The original API
-- rejected these IDs on toolsets. Preserve the exact key on calls and questions.
UPDATE st_tool_calls SET tool_target=account, account=NULL
  WHERE runs_on='server' AND tool_target IS NULL AND LEFT(account,9)='local:v1:';
UPDATE st_questions q JOIN st_tool_calls c
    ON c.scope_id=q.scope_id AND c.tool_call_key=q.tool_call_key
  SET q.body=JSON_SET(JSON_REMOVE(q.body, '$.account'), '$.target', c.tool_target)
  WHERE c.tool_target IS NOT NULL AND q.body->>'$.account'=c.tool_target;

-- Restore the owner from the original approval. Calls with no approval still
-- have a run snapshot. A mismatch with that declaration must fail on recheck.
UPDATE st_tool_calls c JOIN st_questions q
    ON q.scope_id=c.scope_id AND q.tool_call_key=c.tool_call_key AND q.run_id=c.run_id
  SET c.account_owner=q.body->>'$.account_owner.id'
  WHERE c.runs_on='toolset' AND c.account_owner IS NULL AND q.gates_call=1
    AND q.body->>'$.account_owner.id' IS NOT NULL
    AND (q.body->>'$.account' <=> c.account);

-- A NULL owner marks an unconverted grant. An empty one means a verified
-- ownerless destination. A crash between these statements is recoverable.
SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns
  WHERE table_schema=DATABASE() AND table_name='st_grants' AND column_name='tool_target'),
  'DO 0', 'ALTER TABLE st_grants
    ADD COLUMN account_owner VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NULL,
    ADD COLUMN tool_target VARCHAR(255) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT '''',
    DROP INDEX uq_grants_live,
    ADD UNIQUE INDEX uq_grants_live
      (agent_key, grant_key, account, account_owner, tool_target, requested_by, grant_scope, live)');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

-- Use only retained, answered approvals with the original call. In
-- particular an old manual account string is not proof of a local target.
UPDATE st_grants g JOIN st_questions q ON q.id=g.question_id
  JOIN st_tool_calls c ON c.scope_id=q.scope_id AND c.tool_call_key=q.tool_call_key
  SET g.account_owner=COALESCE(c.account_owner,''), g.account=COALESCE(c.account,''),
      g.tool_target=COALESCE(c.tool_target,'')
  WHERE g.account_owner IS NULL AND q.kind='approval' AND q.status='answered'
    AND q.agent_key=g.agent_key AND q.answered_by=g.granted_by
    AND q.run_id=c.run_id AND q.gates_call=1
    AND g.account=COALESCE(c.tool_target,c.account,'')
    AND (q.body->>'$.account' <=> c.account)
    AND (q.body->>'$.account_owner.id' <=> c.account_owner)
    AND (q.body->>'$.target' <=> c.tool_target);

-- Never infer the connection owner from the approver or requester. Keep the
-- audit row but require fresh consent for manual grants and lost provenance.
UPDATE st_grants
  SET revoked_by=IF(revoked_at IS NULL, 'system:destination-upgrade', revoked_by),
      revoked_at=COALESCE(revoked_at, UTC_TIMESTAMP(6)), account_owner=''
  WHERE account_owner IS NULL;
SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns
  WHERE table_schema=DATABASE() AND table_name='st_grants' AND column_name='account_owner' AND is_nullable='YES'),
  'ALTER TABLE st_grants MODIFY COLUMN account_owner VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT ''''',
  'DO 0');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

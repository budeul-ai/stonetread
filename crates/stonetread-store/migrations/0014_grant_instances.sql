-- Unassigned grants keep the empty identity, which never matches a named
-- assignee. The atomic ALTER can be retried after a lost commit response.
SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns
  WHERE table_schema=DATABASE() AND table_name='st_grants' AND column_name='agent_instance'),
  'DO 0', 'ALTER TABLE st_grants
    ADD COLUMN agent_instance VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT '''',
    DROP INDEX uq_grants_live,
    ADD UNIQUE INDEX uq_grants_live
      (agent_key, agent_instance, grant_key, account, account_owner, tool_target, requested_by, grant_scope, live)');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

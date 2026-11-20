-- Only safe derived context may be fed back to a model. Retain the old material
-- for audit; old workers must be drained before this migration starts.

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_runs' AND column_name='summary_usable'),
  'DO 0', 'ALTER TABLE st_runs ADD COLUMN summary_usable BOOLEAN NOT NULL DEFAULT TRUE');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='st_compactions' AND column_name='context_usable'),
  'DO 0', 'ALTER TABLE st_compactions ADD COLUMN context_usable BOOLEAN NOT NULL DEFAULT TRUE');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

-- An exact lower boundary is not available for every carried run. Mark conservatively.
UPDATE st_runs r SET summary_usable=FALSE
WHERE r.summary IS NOT NULL AND EXISTS (
  SELECT 1 FROM st_messages m WHERE m.scope_id=r.scope_id AND m.seq<=r.input_through_seq
    AND m.role='user' AND m.visible=TRUE AND
      (m.in_context=FALSE OR (m.for_agent_key<>'' AND m.for_agent_key<>r.agent_key)
       OR JSON_EXTRACT(m.body,'$.incomplete')=TRUE)
);

-- Retire the private RecentRuns copies of those summaries from later model inputs.
UPDATE st_runs r JOIN st_threads src ON src.id=r.scope_id
JOIN st_messages m ON m.for_agent_key=r.agent_key AND m.message_key=CONCAT(
    'rs-',LEFT(SHA2(CONCAT(src.thread_key,CHAR(0),r.run_key),256),40))
SET m.in_context=FALSE, m.body=JSON_SET(m.body,'$.in_context',CAST('false' AS JSON))
WHERE r.summary_usable=FALSE AND m.visible=FALSE;

-- A later compaction can inherit an earlier summary, so invalidate the entire subsequent
-- chain after the first cut which cannot be proven safe from persisted step boundaries.
UPDATE st_compactions target JOIN (
  SELECT c.scope_id,c.agent_key,MIN(c.through_seq) AS first_unverified FROM st_compactions c
  WHERE NOT EXISTS (
    SELECT 1 FROM st_model_calls mc WHERE mc.run_id=c.run_id AND mc.purpose='step'
      AND mc.created_at<=c.created_at AND mc.input_through_seq>=c.through_seq
  ) OR EXISTS (
    SELECT 1 FROM st_messages m WHERE m.scope_id=c.scope_id AND m.seq<=c.through_seq
      AND m.role='user' AND (m.in_context=FALSE OR JSON_EXTRACT(m.body,'$.incomplete')=TRUE
        OR (m.for_agent_key<>'' AND m.for_agent_key<>c.agent_key))
  ) GROUP BY c.scope_id,c.agent_key
) unsafe ON target.scope_id=unsafe.scope_id AND target.agent_key=unsafe.agent_key
SET target.context_usable=FALSE WHERE target.through_seq>=unsafe.first_unverified;

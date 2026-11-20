-- A model step asks only for this agent's answered non-blocking questions it has yet to read.
SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.statistics WHERE table_schema=DATABASE() AND table_name='st_questions' AND index_name='ix_questions_unread'),
  'DO 0', 'CREATE INDEX ix_questions_unread ON st_questions(scope_id, agent_key, status, blocking, read_by_run_id, id)');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

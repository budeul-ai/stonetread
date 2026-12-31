-- Approval and gate-input routing. Retain one source of truth in the immutable
-- body, including old questions. An owner takes precedence over the requester.
-- The index and virtual column are committed together or not at all.
SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.statistics
  WHERE table_schema=DATABASE() AND table_name='st_questions' AND index_name='ix_questions_responder'),
  'DO 0',
  'ALTER TABLE st_questions
   ADD COLUMN responder_key VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin
     GENERATED ALWAYS AS (COALESCE(JSON_UNQUOTE(JSON_EXTRACT(body,''$.account_owner.id'')),
                                    JSON_UNQUOTE(JSON_EXTRACT(body,''$.requested_by.id'')))) VIRTUAL,
   ADD INDEX ix_questions_responder (responder_key, status, created_at, id)');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

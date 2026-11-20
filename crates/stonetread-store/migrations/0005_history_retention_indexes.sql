-- Indexes for bounded operator-requested history retention.

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.statistics WHERE table_schema=DATABASE() AND table_name='st_model_calls' AND index_name='ix_model_calls_retention'),
    'DO 0', 'ALTER TABLE st_model_calls ADD INDEX ix_model_calls_retention (finished_at, id)');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

SET @st_ddl = IF(EXISTS (SELECT 1 FROM information_schema.statistics WHERE table_schema=DATABASE() AND table_name='st_tool_calls' AND index_name='ix_tool_calls_grant'),
    'DO 0', 'ALTER TABLE st_tool_calls ADD INDEX ix_tool_calls_grant (grant_id)');
PREPARE st_upgrade FROM @st_ddl;
EXECUTE st_upgrade;
DEALLOCATE PREPARE st_upgrade;

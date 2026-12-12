-- The revision is the compare-and-swap fence for one independently scheduled task tree.
CREATE TABLE IF NOT EXISTS st_agent_teams (
    root_key VARBINARY(128) NOT NULL PRIMARY KEY,
    scope_id BIGINT UNSIGNED NOT NULL,
    thread_key VARBINARY(128) NOT NULL,
    revision BIGINT UNSIGNED NOT NULL,
    active BOOLEAN NOT NULL,
    state JSON NOT NULL,
    KEY ix_teams_active (active, root_key),
    KEY ix_teams_scope (scope_id, root_key),
    KEY ix_teams_thread (thread_key, root_key),
    CONSTRAINT fk_team_scope FOREIGN KEY (scope_id) REFERENCES st_execution_scopes(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

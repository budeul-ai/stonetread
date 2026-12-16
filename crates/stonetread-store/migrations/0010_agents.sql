-- Retired keys still identify historical grants and queued runs.
CREATE TABLE IF NOT EXISTS st_agents (
    agent_key VARBINARY(128) NOT NULL PRIMARY KEY,
    revision BIGINT UNSIGNED NOT NULL,
    spec JSON,
    updated_at DATETIME(6) NOT NULL,
    deleted_at DATETIME(6)
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

CREATE TABLE IF NOT EXISTS st_agent_revisions (
    agent_key VARBINARY(128) NOT NULL,
    revision BIGINT UNSIGNED NOT NULL,
    spec JSON,
    changed_by VARBINARY(128) NOT NULL,
    changed_at DATETIME(6) NOT NULL,
    PRIMARY KEY (agent_key, revision),
    CONSTRAINT fk_definition_history FOREIGN KEY (agent_key) REFERENCES st_agents(agent_key)
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

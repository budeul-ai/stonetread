-- A route identifies a queue, handler and schema version. Finished rows retain
-- a receipt, never the input. A lease changes even if a purged ID is reused.
CREATE TABLE IF NOT EXISTS st_jobs (
    id CHAR(64) NOT NULL PRIMARY KEY,
    route CHAR(64) NOT NULL,
    fingerprint BINARY(32) NOT NULL,
    payload MEDIUMBLOB,
    depth TINYINT UNSIGNED NOT NULL,
    max_attempts SMALLINT UNSIGNED NOT NULL,
    timeout_ms INT UNSIGNED NOT NULL,
    attempt SMALLINT UNSIGNED NOT NULL DEFAULT 0,
    state VARCHAR(12) NOT NULL,
    failure VARCHAR(128),
    lease VARCHAR(128),
    due_at DATETIME(6),
    finished_at DATETIME(6),
    KEY ix_jobs_ready (route, due_at, id),
    KEY ix_jobs_retention (route, finished_at)
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

-- A request and its accepted input retain their execution targets across retries and workers.
CREATE TABLE IF NOT EXISTS st_response_receipts (
    scope_id BIGINT UNSIGNED NOT NULL,
    receipt_key VARBINARY(160) NOT NULL,
    receipt JSON NOT NULL,
    PRIMARY KEY (scope_id, receipt_key),
    CONSTRAINT fk_response_receipts_scope FOREIGN KEY (scope_id)
        REFERENCES st_execution_scopes(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

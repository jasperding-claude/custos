-- 非空即冻结连接。任务结束也不解除，直到验证成功或用户选定。
ALTER TABLE connections ADD COLUMN rotation_task INTEGER REFERENCES tasks(id);
CREATE UNIQUE INDEX rotating ON connections(rotation_task) WHERE rotation_task IS NOT NULL;
CREATE TABLE staged_secrets (
    connection_id INTEGER NOT NULL REFERENCES connections(id),
    field TEXT NOT NULL,
    key_version INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL,
    PRIMARY KEY(connection_id,field)
);
ALTER TABLE tasks ADD COLUMN credential_test TEXT;
ALTER TABLE tasks ADD COLUMN draft_source INTEGER;
PRAGMA user_version = 9;

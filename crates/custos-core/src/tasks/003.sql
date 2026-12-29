CREATE TABLE connections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    plugin TEXT NOT NULL,
    config TEXT NOT NULL,
    version INTEGER NOT NULL
);
CREATE TABLE connection_secrets (
    connection_id INTEGER NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    field TEXT NOT NULL,
    key_version INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL,
    PRIMARY KEY(connection_id, field)
);
CREATE TABLE master_keys (
    version INTEGER PRIMARY KEY,
    account TEXT NOT NULL,
    verifier BLOB
);
INSERT INTO master_keys VALUES (1, lower(hex(randomblob(16))), NULL);
ALTER TABLE tasks ADD COLUMN connection_id INTEGER;
ALTER TABLE tasks ADD COLUMN connection_name TEXT;
ALTER TABLE tasks ADD COLUMN transient INTEGER NOT NULL DEFAULT 0;
ALTER TABLE presets ADD COLUMN connection_id INTEGER REFERENCES connections(id);
CREATE INDEX tasks_connection ON tasks(connection_id,state);
CREATE INDEX presets_connection ON presets(connection_id);
PRAGMA user_version = 3;

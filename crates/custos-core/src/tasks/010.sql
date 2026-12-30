ALTER TABLE connections ADD COLUMN metrics_enabled INTEGER NOT NULL DEFAULT 1;
PRAGMA user_version = 10;

ALTER TABLE tasks ADD COLUMN backup_before INTEGER;
CREATE INDEX tasks_backup_before ON tasks(backup_before) WHERE backup_before IS NOT NULL;
ALTER TABLE backups ADD COLUMN tested_at INTEGER;
PRAGMA user_version = 7;

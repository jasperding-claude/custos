-- 危险动作执行前的自动备份。备份任务与备份编号相同，未成功时不得执行。
ALTER TABLE tasks ADD COLUMN backup_before INTEGER;
CREATE INDEX tasks_backup_before ON tasks(backup_before) WHERE backup_before IS NOT NULL;
-- 最近一次实际恢复验证成功的时间，区别于只核对校验值的 verified_at。
ALTER TABLE backups ADD COLUMN tested_at INTEGER;
PRAGMA user_version = 7;

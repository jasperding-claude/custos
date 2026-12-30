-- 在创建工作目录之前提交意图。登记事务同时移除意图、插入备份并结束任务。
CREATE TABLE backup_roots(path TEXT PRIMARY KEY, marker TEXT NOT NULL);
CREATE TABLE backup_work(
    task_id INTEGER PRIMARY KEY REFERENCES tasks(id),
    root TEXT NOT NULL REFERENCES backup_roots(path),
    slug TEXT NOT NULL UNIQUE
);
CREATE TABLE backups(
    id INTEGER PRIMARY KEY REFERENCES tasks(id),
    root TEXT NOT NULL REFERENCES backup_roots(path),
    slug TEXT NOT NULL UNIQUE,
    connection_id INTEGER,
    connection_name TEXT NOT NULL,
    plugin TEXT NOT NULL,
    action TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    size INTEGER NOT NULL,
    files TEXT NOT NULL,
    summary TEXT NOT NULL,
    verified_at INTEGER NOT NULL,
    verified INTEGER NOT NULL DEFAULT 1,
    deleting INTEGER NOT NULL DEFAULT 0,
    locked INTEGER NOT NULL DEFAULT 0,
    note TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX backups_connection ON backups(connection_id,id);
CREATE INDEX backups_latest ON backups(connection_id,action,created_at);
-- 已结束任务可以引用已删除备份，故此列不设外键。
ALTER TABLE tasks ADD COLUMN backup_id INTEGER;
CREATE INDEX tasks_backup ON tasks(backup_id,state);
PRAGMA user_version = 6;

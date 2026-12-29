-- 历史任务风险未知，不允许作为预览或已确认任务。
ALTER TABLE tasks ADD COLUMN risk TEXT CHECK(risk IN ('safe','caution','dangerous'));
ALTER TABLE tasks ADD COLUMN connection_version INTEGER;
ALTER TABLE tasks ADD COLUMN preview_used_by INTEGER REFERENCES tasks(id);
ALTER TABLE tasks ADD COLUMN connection_test INTEGER NOT NULL DEFAULT 0;

-- 独立于审计保留期，即使服务连续运行超过保留天数也能识别异常退出。
CREATE TABLE service_session (id INTEGER PRIMARY KEY CHECK(id=1));

CREATE TABLE audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at INTEGER NOT NULL,
    source TEXT NOT NULL DEFAULT 'local',
    event TEXT NOT NULL,
    plugin TEXT,
    action TEXT,
    connection_id INTEGER,
    connection_name TEXT,
    task_id INTEGER,
    risk TEXT,
    result TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX audit_connection ON audit(connection_id,id);
CREATE INDEX audit_action ON audit(action,id);
CREATE INDEX audit_event ON audit(event,id);
CREATE INDEX audit_time ON audit(created_at);
CREATE TRIGGER audit_no_update BEFORE UPDATE ON audit BEGIN
    SELECT RAISE(ABORT,'immutable audit');
END;
-- SQLite 默认不对 REPLACE 隐含的删除执行 DELETE 触发器。
CREATE TRIGGER audit_no_replace BEFORE INSERT ON audit
WHEN EXISTS (SELECT 1 FROM audit WHERE id=NEW.id) BEGIN
    SELECT RAISE(ABORT,'immutable audit');
END;
CREATE TRIGGER audit_no_delete BEFORE DELETE ON audit BEGIN
    SELECT RAISE(ABORT,'immutable audit');
END;

CREATE TRIGGER audit_create AFTER INSERT ON tasks
WHEN NEW.risk IN ('caution','dangerous') OR NEW.connection_test BEGIN
    INSERT INTO audit(created_at,event,plugin,action,connection_id,connection_name,task_id,risk,result,detail)
    VALUES(NEW.created_at,CASE WHEN NEW.connection_test THEN 'connection.test' ELSE 'task.created' END,
        NEW.plugin,NEW.action,NEW.connection_id,NEW.connection_name,NEW.id,NEW.risk,NEW.state,'queued');
    SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'missing audit') END;
END;
CREATE TRIGGER audit_finish AFTER UPDATE OF state ON tasks
WHEN NEW.state IN ('succeeded','failed','cancelled','interrupted')
    AND (NEW.risk IN ('caution','dangerous') OR NEW.connection_test OR NEW.risk IS NULL) BEGIN
    INSERT INTO audit(created_at,event,plugin,action,connection_id,connection_name,task_id,risk,result,detail)
    VALUES(NEW.ended_at,CASE WHEN NEW.state='cancelled' THEN 'task.cancelled' ELSE 'task.finished' END,
        NEW.plugin,NEW.action,NEW.connection_id,NEW.connection_name,NEW.id,NEW.risk,NEW.state,
        CASE WHEN NEW.error_code IS NULL THEN NEW.state ELSE 'error ' || NEW.error_code END);
    SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'missing audit') END;
END;
PRAGMA user_version = 4;

CREATE TABLE schedules(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    plugin TEXT NOT NULL,
    action TEXT NOT NULL,
    connection_id INTEGER,
    -- 连接删除后仍可显示原名称。
    connection_name TEXT,
    input TEXT NOT NULL,
    cron TEXT NOT NULL,
    zone TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    catch_up INTEGER NOT NULL,
    keep_count INTEGER,
    keep_days INTEGER,
    -- 仅在已启用且没有问题时有值。
    next_at INTEGER,
    problem TEXT,
    failures INTEGER NOT NULL DEFAULT 0,
    version INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX schedules_due ON schedules(next_at) WHERE next_at IS NOT NULL;
-- 计划删除后历史仍保留，因此不设外键。
CREATE TABLE schedule_runs(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    schedule_id INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('scheduled','catch_up','manual')),
    outcome TEXT NOT NULL CHECK(outcome IN ('started','skipped','missed','blocked')),
    scheduled_at INTEGER NOT NULL,
    -- 合并记录错过的多次时，为其中最后一次。
    until_at INTEGER,
    created_at INTEGER NOT NULL,
    task_id INTEGER,
    detail TEXT
);
CREATE INDEX schedule_runs_list ON schedule_runs(schedule_id,id);
-- 系统时间回拨后，同一时刻也不会再次触发。错过的除外：时间误调到未来时会记为错过，改回后仍应执行。
CREATE UNIQUE INDEX schedule_runs_once ON schedule_runs(schedule_id,scheduled_at)
    WHERE kind<>'manual' AND outcome<>'missed';
ALTER TABLE tasks ADD COLUMN schedule_id INTEGER;
ALTER TABLE tasks ADD COLUMN source TEXT NOT NULL DEFAULT 'local';
CREATE INDEX tasks_schedule ON tasks(schedule_id,state) WHERE schedule_id IS NOT NULL;

DROP TRIGGER audit_create;
CREATE TRIGGER audit_create AFTER INSERT ON tasks
WHEN NEW.risk IN ('caution','dangerous') OR NEW.connection_test BEGIN
    INSERT INTO audit(created_at,source,event,plugin,action,connection_id,connection_name,task_id,risk,result,detail)
    VALUES(NEW.created_at,NEW.source,CASE WHEN NEW.connection_test THEN 'connection.test' ELSE 'task.created' END,
        NEW.plugin,NEW.action,NEW.connection_id,NEW.connection_name,NEW.id,NEW.risk,NEW.state,'queued');
    SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'missing audit') END;
END;
DROP TRIGGER audit_finish;
CREATE TRIGGER audit_finish AFTER UPDATE OF state ON tasks
WHEN NEW.state IN ('succeeded','failed','cancelled','interrupted')
    AND (NEW.risk IN ('caution','dangerous') OR NEW.connection_test OR NEW.risk IS NULL) BEGIN
    INSERT INTO audit(created_at,source,event,plugin,action,connection_id,connection_name,task_id,risk,result,detail)
    VALUES(NEW.ended_at,NEW.source,CASE WHEN NEW.state='cancelled' THEN 'task.cancelled' ELSE 'task.finished' END,
        NEW.plugin,NEW.action,NEW.connection_id,NEW.connection_name,NEW.id,NEW.risk,NEW.state,
        CASE WHEN NEW.error_code IS NULL THEN NEW.state ELSE 'error ' || NEW.error_code END);
    SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'missing audit') END;
END;
PRAGMA user_version = 8;

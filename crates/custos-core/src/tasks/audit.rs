//! 审计只接受元数据。任务事件由 004.sql 的触发器从任务快照生成。
use super::*;
use sqlx::{QueryBuilder, Row, SqliteConnection};

pub const DEFAULT_AUDIT_DAYS: u32 = 365;
pub(super) const DAY: Duration = Duration::from_secs(86400);

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditFilter {
    pub before: Option<i64>,
    pub limit: Option<u32>,
    pub connection_id: Option<i64>,
    pub action: Option<String>,
    pub event: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

#[derive(Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub created_at: i64,
    pub source: String,
    pub event: String,
    pub plugin: Option<String>,
    pub action: Option<String>,
    pub connection_id: Option<i64>,
    pub connection_name: Option<String>,
    pub task_id: Option<i64>,
    pub risk: Option<String>,
    pub result: String,
    pub detail: String,
}

impl TaskEngine {
    /// 时间范围两端均包含，按编号倒序。
    pub async fn audit(&self, filter: &AuditFilter) -> Result<Vec<AuditEntry>> {
        let mut q = QueryBuilder::new("SELECT * FROM audit WHERE id < ");
        q.push_bind(filter.before.unwrap_or(i64::MAX));
        if let Some(id) = filter.connection_id {
            q.push(" AND connection_id=").push_bind(id);
        }
        if let Some(action) = &filter.action {
            q.push(" AND action=").push_bind(action);
        }
        if let Some(event) = &filter.event {
            q.push(" AND event=").push_bind(event);
        }
        if let Some(from) = filter.from {
            q.push(" AND created_at>=").push_bind(from);
        }
        if let Some(to) = filter.to {
            q.push(" AND created_at<=").push_bind(to);
        }
        q.push(" ORDER BY id DESC LIMIT ")
            .push_bind(filter.limit.unwrap_or(50).min(500));
        q.build()
            .fetch_all(&self.readers)
            .await?
            .into_iter()
            .map(|r| {
                Ok(AuditEntry {
                    id: r.try_get("id")?,
                    created_at: r.try_get("created_at")?,
                    source: r.try_get("source")?,
                    event: r.try_get("event")?,
                    plugin: r.try_get("plugin")?,
                    action: r.try_get("action")?,
                    connection_id: r.try_get("connection_id")?,
                    connection_name: r.try_get("connection_name")?,
                    task_id: r.try_get("task_id")?,
                    risk: r.try_get("risk")?,
                    result: r.try_get("result")?,
                    detail: r.try_get("detail")?,
                })
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) struct Record<'a> {
    /// 缺省为本机用户。
    pub source: Option<&'a str>,
    pub plugin: Option<&'a str>,
    pub action: Option<&'a str>,
    pub connection_id: Option<i64>,
    pub connection_name: Option<&'a str>,
}

impl Record<'_> {
    pub async fn write(&self, db: &mut SqliteConnection, event: &str, detail: &str) -> Result<()> {
        sqlx::query("INSERT INTO audit(source,created_at,event,plugin,action,connection_id,connection_name,result,detail)
            VALUES(?,CAST(unixepoch('subsec')*1000 AS INTEGER),?,?,?,?,?,'succeeded',?) RETURNING id")
            .bind(self.source.unwrap_or("local")).bind(event).bind(self.plugin).bind(self.action).bind(self.connection_id).bind(self.connection_name)
            .bind(detail).fetch_one(db).await?;
        Ok(())
    }
}

impl Store {
    pub async fn cleanup(&mut self, days: u32) -> Result<()> {
        let cutoff = (self.clock)().0.saturating_sub(i64::from(days) * 86400000);
        let mut tx = self.db.begin().await?;
        let expired: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM audit WHERE created_at < ?)")
                .bind(cutoff)
                .fetch_one(&mut *tx)
                .await?;
        if !expired {
            tx.commit().await?;
            return Ok(());
        }
        // SQLite 的 DDL 也在事务内。其他连接始终看到保护触发器，失败或崩溃会恢复原状。
        let guard: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='audit_no_delete'",
        )
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query("DROP TRIGGER audit_no_delete")
            .execute(&mut *tx)
            .await?;
        let count = sqlx::query("DELETE FROM audit WHERE created_at < ?")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        sqlx::query(&guard).execute(&mut *tx).await?;
        if count > 0 {
            Record::default()
                .write(&mut tx, "audit.cleanup", &format!("deleted {count}"))
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn stopped(&mut self) -> Result<()> {
        let mut tx = self.db.begin().await?;
        Record::default()
            .write(&mut tx, "service.stopped", "shutdown")
            .await?;
        sqlx::query("DELETE FROM service_session")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    // 取消请求和最终结果分开记录。插件可能已经完成，也可能取消超时。
    pub async fn cancel_requested(&mut self, id: i64) -> Result<()> {
        sqlx::query("INSERT INTO audit(created_at,event,plugin,action,connection_id,connection_name,task_id,risk,result,detail)
            SELECT CAST(unixepoch('subsec')*1000 AS INTEGER),'task.cancel_requested',plugin,action,
                connection_id,connection_name,id,risk,state,'cancel requested'
            FROM tasks WHERE id=? AND (risk IN ('caution','dangerous') OR risk IS NULL)")
            .bind(id).execute(&mut self.db).await?;
        Ok(())
    }
}

//! 备份编号复用创建任务编号，运行中的引用由任务表和下载流持有。
use super::*;
use custos_protocol::Artifact;
use serde_json::json;
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::{path::PathBuf, sync::Weak};
mod files;
mod jobs;
use files::Location;
pub(super) use files::Root;
use jobs::Job;
pub(super) use jobs::{CORE, Commit, check_reference, completed, reference};

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| TaskError::BackupIo)?
}

#[derive(Clone, Serialize)]
pub struct Backup {
    pub id: i64,
    pub connection_id: Option<i64>,
    pub connection_name: String,
    pub current_connection_name: Option<String>,
    pub plugin: String,
    pub action: String,
    pub created_at: i64,
    pub size: i64,
    pub files: Vec<Artifact>,
    pub summary: Value,
    pub verified_at: i64,
    pub verified: bool,
    /// 最近一次实际恢复验证成功的时间。
    pub tested_at: Option<i64>,
    pub status: &'static str,
    pub locked: bool,
    pub note: String,
    pub version: i64,
    pub source: &'static str,
    /// 产生它的计划。计划删除后只剩编号。
    pub schedule_id: Option<i64>,
    pub schedule_name: Option<String>,
    /// 按保留天数计算。另有份数规则或锁定时可能保留更久。
    pub retain_until: Option<i64>,
    pub encrypted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<PathBuf>,
    #[serde(skip)]
    location: Location,
    #[serde(skip)]
    lease: Option<Arc<()>>,
}
const SELECT: &str = "SELECT b.*,r.marker,c.name AS current_name,EXISTS(SELECT 1 FROM tasks WHERE backup_before=b.id) AS automatic,t.schedule_id,s.name AS schedule_name,s.keep_days FROM backups b JOIN backup_roots r ON r.path=b.root LEFT JOIN connections c ON b.connection_id=c.id LEFT JOIN tasks t ON t.id=b.id LEFT JOIN schedules s ON s.id=t.schedule_id";
fn location(r: &SqliteRow) -> Result<Location> {
    Ok(Location {
        root: Root {
            path: r.try_get("root")?,
            marker: r.try_get("marker")?,
        },
        slug: r.try_get("slug")?,
    })
}
impl Backup {
    fn read(r: SqliteRow) -> Result<Self> {
        let verified = r.try_get("verified")?;
        Ok(Self {
            id: r.try_get("id")?,
            connection_id: r.try_get("connection_id")?,
            connection_name: r.try_get("connection_name")?,
            current_connection_name: r.try_get("current_name")?,
            plugin: r.try_get("plugin")?,
            action: r.try_get("action")?,
            created_at: r.try_get("created_at")?,
            size: r.try_get("size")?,
            files: serde_json::from_str(r.try_get("files")?)?,
            summary: serde_json::from_str(r.try_get("summary")?)?,
            verified_at: r.try_get("verified_at")?,
            verified,
            tested_at: r.try_get("tested_at")?,
            status: if r.try_get("deleting")? {
                "deleting"
            } else if verified {
                "available"
            } else {
                "corrupt"
            },
            locked: r.try_get("locked")?,
            note: r.try_get("note")?,
            version: r.try_get("version")?,
            source: if r.try_get::<Option<i64>, _>("schedule_id")?.is_some() {
                "schedule"
            } else if r.try_get("automatic")? {
                "before_change"
            } else {
                "manual"
            },
            schedule_id: r.try_get("schedule_id")?,
            schedule_name: r.try_get("schedule_name")?,
            retain_until: r
                .try_get::<Option<i64>, _>("keep_days")?
                .map(|d| r.try_get("created_at").map(|c: i64| c + d * 86_400_000))
                .transpose()?,
            encrypted: false,
            directory: None,
            location: location(&r)?,
            lease: None,
        })
    }
    /// 先标记，再删文件，最后删记录。中断后由下次启动或下次清理继续。
    pub(super) async fn remove(self, requests: &mpsc::Sender<Request>, edit: Edit) -> Result<()> {
        let id = self.id;
        let send = async |change| {
            let (tx, rx) = oneshot::channel();
            requests
                .send(Request::Backup(id, change, tx))
                .await
                .map_err(|_| TaskError::Closed)?;
            rx.await.map_err(|_| TaskError::Closed)?
        };
        let root = self.location.root;
        blocking(move || root.check()).await?;
        let b: Backup = send(edit).await?;
        let _lease = b.lease;
        blocking(move || b.location.delete(&b.files)).await?;
        send(Edit::Removed).await.map(drop)
    }
    pub(super) async fn get(db: &mut SqliteConnection, id: i64) -> Result<Self> {
        Self::read(
            sqlx::query(&format!("{SELECT} WHERE b.id=?"))
                .bind(id)
                .fetch_optional(db)
                .await?
                .ok_or(TaskError::BackupNotFound)?,
        )
    }
    // 盘符可能在运行期间消失或重新挂载，每次读取重新判断，不覆盖上次校验结论。
    fn refresh(&mut self) {
        if self.location.root.check().is_err() {
            self.status = "unavailable";
            return;
        }
        if self.status == "deleting" {
            return;
        }
        let check = || {
            self.location.check()?;
            files::paths(&self.files)?;
            for file in &self.files {
                files::open(&self.location.dir(), file, false)?;
            }
            Ok(())
        };
        self.status = match check() {
            Ok(()) => self.status,
            Err(TaskError::BackupMissing) => "missing",
            Err(TaskError::BackupInvalid) => "corrupt",
            Err(_) => "unavailable",
        };
    }
    async fn audit(&self, db: &mut SqliteConnection, event: &str) -> Result<()> {
        audit::Record {
            plugin: Some(&self.plugin),
            action: Some(&self.action),
            connection_id: self.connection_id,
            connection_name: Some(&self.connection_name),
            source: (event == "backup.expired").then_some("schedule"),
        }
        .write(
            db,
            event,
            &format!(
                "backup {} version {} locked {}",
                self.id, self.version, self.locked
            ),
        )
        .await
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupPatch {
    pub version: i64,
    pub note: Option<String>,
    pub locked: Option<bool>,
}
pub(super) enum Edit {
    Patch(BackupPatch),
    Download,
    Delete(String),
    /// 按计划的保留规则清理。
    Expire,
    Removed,
}
pub struct Download {
    pub file: std::fs::File,
    pub metadata: Artifact,
    pub lease: Arc<()>,
}
impl TaskEngine {
    pub async fn backups(
        &self,
        connection: Option<i64>,
        status: Option<String>,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<Backup>> {
        let mut cursor = before.unwrap_or(i64::MAX);
        let mut result = Vec::new();
        let limit = limit.min(101) as usize;
        while result.len() < limit {
            let rows=sqlx::query(&format!("{SELECT} WHERE b.id<?1 AND (?2 IS NULL OR b.connection_id=?2) ORDER BY b.id DESC LIMIT ?3"))
                .bind(cursor).bind(connection).bind(limit as i64).fetch_all(&self.readers).await?;
            let Some(last) = rows.last() else { break };
            cursor = last.try_get("id")?;
            let page = blocking(move || {
                let mut page = Vec::new();
                for r in rows {
                    let mut b = Backup::read(r)?;
                    b.refresh();
                    page.push(b);
                }
                Ok(page)
            })
            .await?;
            result.extend(
                page.into_iter()
                    .filter(|b| status.as_deref().is_none_or(|s| b.status == s)),
            );
        }
        result.truncate(limit);
        Ok(result)
    }
    pub async fn backup(&self, id: i64) -> Result<Backup> {
        let mut b = Backup::get(&mut *self.readers.acquire().await?, id).await?;
        blocking(move || {
            b.refresh();
            b.directory = Some(b.location.dir());
            Ok(b)
        })
        .await
    }
    async fn backup_edit(&self, id: i64, change: Edit) -> Result<Backup> {
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Backup(id, change, tx), rx).await?
    }
    pub async fn patch_backup(&self, id: i64, patch: BackupPatch) -> Result<Backup> {
        let mut b = self.backup_edit(id, Edit::Patch(patch)).await?;
        blocking(move || {
            b.refresh();
            Ok(b)
        })
        .await
    }
    pub async fn delete_backup(&self, id: i64, name: String) -> Result<()> {
        let b = Backup::get(&mut *self.readers.acquire().await?, id).await?;
        b.remove(&self.requests, Edit::Delete(name)).await
    }
    pub async fn download(&self, id: i64, n: usize) -> Result<Download> {
        let b = self.backup_edit(id, Edit::Download).await?;
        blocking(move || {
            b.location.check()?;
            files::paths(&b.files)?;
            let metadata = b.files.get(n).ok_or(TaskError::BackupNotFound)?.clone();
            let file = files::open(&b.location.dir(), &metadata, false)?;
            Ok(Download {
                file,
                metadata,
                lease: b.lease.ok_or(TaskError::Storage)?,
            })
        })
        .await
    }
}

impl Store {
    pub(super) async fn backup_edit(&mut self, id: i64, change: Edit) -> Result<Backup> {
        let mut tx = self.db.begin().await?;
        let mut b = Backup::get(&mut tx, id).await?;
        let removed = matches!(change, Edit::Removed);
        match change {
            Edit::Removed => {
                if b.status != "deleting" {
                    return Err(TaskError::BackupBusy);
                }
                sqlx::query("DELETE FROM backups WHERE id=? AND deleting")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                b.audit(&mut tx, "backup.deleted").await?;
            }
            change @ (Edit::Delete(_) | Edit::Expire) => {
                if b.locked {
                    return Err(TaskError::BackupLocked);
                }
                if let Edit::Delete(name) = &change
                    && b.current_connection_name
                        .as_ref()
                        .unwrap_or(&b.connection_name)
                        != name
                {
                    return Err(TaskError::ConfirmationRequired("name"));
                }
                if self.downloads.get(&id).and_then(Weak::upgrade).is_some() ||
                  sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM tasks WHERE (backup_id=?1 OR backup_before=?1) AND state IN ('queued','running'))").bind(id).fetch_one(&mut *tx).await?{
                    return Err(TaskError::BackupBusy)
                }
                sqlx::query("UPDATE backups SET deleting=1 WHERE id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                let event = match change {
                    Edit::Expire => "backup.expired",
                    _ => "backup.delete_requested",
                };
                b.audit(&mut tx, event).await?;
                let lease = Arc::new(());
                self.downloads.insert(id, Arc::downgrade(&lease));
                b.lease = Some(lease);
            }
            Edit::Download => {
                if b.status != "available" {
                    return Err(TaskError::BackupUnavailable);
                }
                self.downloads.retain(|_, v| v.strong_count() > 0);
                let lease = self
                    .downloads
                    .get(&id)
                    .and_then(Weak::upgrade)
                    .unwrap_or_default();
                self.downloads.insert(id, Arc::downgrade(&lease));
                b.lease = Some(lease);
            }
            Edit::Patch(p) => {
                if b.status == "deleting" {
                    return Err(TaskError::BackupBusy);
                }
                if p.version != b.version {
                    return Err(TaskError::BackupConflict);
                }
                if (p.note.is_none() && p.locked.is_none())
                    || p.note.as_ref().is_some_and(|s| s.chars().count() > 4096)
                {
                    return Err(TaskError::InvalidInput {
                        path: "/note".into(),
                        rule: "note (max 4096) or locked".into(),
                    });
                }
                sqlx::query("UPDATE backups SET note=COALESCE(?,note),locked=COALESCE(?,locked),version=version+1 WHERE id=? AND version=?")
                    .bind(p.note).bind(p.locked).bind(id).bind(p.version).execute(&mut *tx).await?;
                b = Backup::get(&mut tx, id).await?;
                b.audit(&mut tx, "backup.updated").await?;
            }
        }
        tx.commit().await?;
        if removed {
            self.downloads.remove(&id);
        }
        Ok(b)
    }

    pub(super) async fn init_backups(&mut self, path: PathBuf, internal: bool) -> Result<Root> {
        let path = blocking(move || {
            let absolute = std::path::absolute(path)?;
            if absolute.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                return Err(TaskError::BackupRoot);
            }
            let path = absolute.canonicalize().unwrap_or(absolute);
            path.into_os_string()
                .into_string()
                .map_err(|_| TaskError::BackupRoot)
        })
        .await?;
        let marker: Option<String> =
            sqlx::query_scalar("SELECT marker FROM backup_roots WHERE path=?")
                .bind(&path)
                .fetch_optional(&mut self.db)
                .await?;
        let known = marker.is_some();
        let marker = match marker {
            Some(v) => v,
            None => {
                sqlx::query_scalar("SELECT lower(hex(randomblob(16)))")
                    .fetch_one(&mut self.db)
                    .await?
            }
        };
        let root = blocking(move || {
            let mut root = Root { path, marker };
            root.init(known, internal)?;
            Ok(root)
        })
        .await?;
        if !known {
            sqlx::query("INSERT INTO backup_roots VALUES(?,?)")
                .bind(&root.path)
                .bind(&root.marker)
                .execute(&mut self.db)
                .await?;
        }
        for row in sqlx::query(
            "SELECT w.*,r.marker FROM backup_work w JOIN backup_roots r ON r.path=w.root",
        )
        .fetch_all(&mut self.db)
        .await?
        {
            let loc = location(&row)?;
            if blocking(move || loc.discard()).await.is_ok() {
                sqlx::query("DELETE FROM backup_work WHERE task_id=?")
                    .bind(row.try_get::<i64, _>("task_id")?)
                    .execute(&mut self.db)
                    .await?;
            }
        }
        let deleting: Vec<i64> = sqlx::query_scalar("SELECT id FROM backups WHERE deleting")
            .fetch_all(&mut self.db)
            .await?;
        for id in deleting {
            let b = Backup::get(&mut self.db, id).await?;
            if blocking(move || b.location.delete(&b.files)).await.is_ok() {
                self.backup_edit(id, Edit::Removed).await?;
            }
        }
        Ok(root)
    }
}

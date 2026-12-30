use super::*;

/// 以已有备份为输入的动作。
fn reads(a: &custos_protocol::Action) -> bool {
    matches!(
        a.implements.as_deref(),
        Some("backup.restore/v1" | "backup.verify/v1")
    )
}
/// 自动备份已成功且仍可用时返回其编号与摘要。
pub(in crate::tasks) async fn completed(
    db: &mut SqliteConnection,
    id: i64,
) -> Result<custos_protocol::BackupBefore> {
    let b = Backup::get(db, id).await?;
    check(&b, &b.plugin)?;
    Ok(custos_protocol::BackupBefore {
        id,
        summary: b.summary,
    })
}
// 清单的插件编号不能以 @ 开头。校验任务只走队列，不启动插件或解密凭据。
pub(in crate::tasks) const CORE: &str = "@core";
pub(in crate::tasks) fn reference(
    host: &PluginHost,
    plugin: &str,
    action: &str,
    input: &Value,
) -> Result<Option<i64>> {
    let client = host.clients.get(plugin).ok_or(TaskError::Unknown)?;
    let restore = client
        .plugin
        .manifest
        .actions
        .iter()
        .any(|a| reads(a) && (a.id == action || a.preview.as_deref() == Some(action)));
    if !restore {
        return Ok(None);
    }
    let field = host
        .input_schema(plugin, action)
        .and_then(crate::load::backup_field)
        .ok_or(TaskError::BackupInvalid)?;
    let id = input[field]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| TaskError::InvalidInput {
            path: format!("/{field}"),
            rule: "custos-backup".into(),
        })?;
    Ok(Some(id))
}
pub(in crate::tasks) async fn check_reference(
    db: &mut SqliteConnection,
    id: i64,
    plugin: &str,
) -> Result<()> {
    let b = Backup::get(db, id).await?;
    check(&b, plugin)
}
fn check(b: &Backup, plugin: &str) -> Result<()> {
    if b.status == "deleting" || (plugin != CORE && (b.plugin != plugin || !b.verified)) {
        return Err(TaskError::BackupUnavailable);
    }
    Ok(())
}
impl TaskEngine {
    /// 从预览结果中取得执行前须完成的备份。预览是否有效由写入任务的事务核对。
    pub(in crate::tasks) async fn backup_before(
        &self,
        plugin: &str,
        preview: i64,
        connection: Option<i64>,
    ) -> Result<(Option<Box<Submission>>, bool)> {
        let output = match self.get(preview).await {
            Ok(t) => t.result.unwrap_or_default(),
            Err(TaskError::NotFound) => return Ok((None, false)),
            Err(e) => return Err(e),
        };
        let Some(before) = output.get("backup_before") else {
            return Ok((None, false));
        };
        if before.is_null() {
            return Ok((None, true));
        }
        let action = before["action"].as_str().unwrap_or_default();
        let title = self
            .host
            .clients
            .get(plugin)
            .and_then(|c| {
                let actions = &c.plugin.manifest.actions;
                actions.iter().find(|a| {
                    a.id == action
                        && a.implements.as_deref() == Some("backup.create/v1")
                        && a.connection == connection.is_some()
                        && a.risk != Risk::Dangerous
                })
            })
            .ok_or(TaskError::BackupBefore)?
            .title
            .clone();
        let (version, params) = self
            .validate(plugin, action, before["input"].clone())
            .await
            .map_err(|e| match e {
                TaskError::InvalidInput { .. } => TaskError::BackupBefore,
                e => e,
            })?;
        let submission = Submission {
            schedule: None,
            automatic: false,
            before: None,
            skipped: false,
            plugin: plugin.into(),
            version,
            action: params.action,
            input: params.input,
            connection_id: connection,
            backup_id: None,
            credential: Default::default(),
            risk: Risk::Caution,
            title,
            preview: None,
            test: false,
            confirm: None,
        };
        Ok((Some(Box::new(submission)), false))
    }

    pub async fn verify_backup(&self, id: i64) -> Result<Task> {
        let submission = Submission {
            schedule: None,
            automatic: false,
            before: None,
            skipped: false,
            plugin: CORE.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            action: "backup.verify".into(),
            backup_id: Some(id),
            input: json!({"backup_id":id}),
            connection_id: None,
            credential: Default::default(),
            risk: Risk::Safe,
            title: "校验备份".into(),
            preview: None,
            test: false,
            confirm: None,
        };
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Create(Box::new(submission), tx), rx)
            .await?
    }
}

pub(in crate::tasks) enum Commit {
    Publish {
        size: i64,
        files: String,
        summary: String,
        name: String,
    },
    Verified(i64, bool),
    /// 已由插件实际恢复并核对。
    Tested(i64),
    Discard,
}
impl Commit {
    pub(in crate::tasks) async fn apply(
        &self,
        db: &mut SqliteConnection,
        id: i64,
        now: i64,
    ) -> Result<()> {
        match self {
            Self::Verified(backup, ok) => {
                sqlx::query("UPDATE backups SET verified=?,verified_at=? WHERE id=? RETURNING id")
                    .bind(ok)
                    .bind(now)
                    .bind(backup)
                    .fetch_one(db)
                    .await?;
                return Ok(());
            }
            Self::Tested(backup) => {
                sqlx::query(
                    "UPDATE backups SET verified=1,verified_at=?1,tested_at=?1 WHERE id=?2 RETURNING id",
                )
                .bind(now)
                .bind(backup)
                .fetch_one(db)
                .await?;
                return Ok(());
            }
            Self::Publish {
                size,
                files,
                summary,
                name,
            } => {
                sqlx::query("INSERT INTO backups(id,root,slug,connection_id,connection_name,plugin,action,created_at,size,files,summary,verified_at)
                SELECT t.id,w.root,w.slug,t.connection_id,?,t.plugin,t.action,?,?,?,?,?
                FROM tasks t JOIN backup_work w ON w.task_id=t.id WHERE t.id=? RETURNING id")
                    .bind(name).bind(now).bind(size).bind(files).bind(summary).bind(now).bind(id).fetch_one(&mut *db).await?;
            }
            Self::Discard => (),
        }
        sqlx::query("DELETE FROM backup_work WHERE task_id=?")
            .bind(id)
            .execute(db)
            .await?;
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Job {
    id: i64,
    cancel: watch::Receiver<bool>,
    closing: watch::Receiver<bool>,
    updates: mpsc::Sender<Update>,
}
impl Job {
    pub(super) fn check(&self) -> Result<()> {
        if *self.cancel.borrow() || *self.closing.borrow() || self.updates.is_closed() {
            return Err(TaskError::BackupStopped);
        }
        Ok(())
    }
    pub(super) fn progress(&self, percent: u8) -> Result<()> {
        self.check()?;
        let event = Event::Progress(custos_protocol::ProgressParams {
            task_id: self.id.to_string(),
            percent: Some(percent),
            message: "正在校验备份文件".into(),
        });
        self.updates
            .blocking_send(Update::Batch(self.id, vec![event]))
            .map_err(|_| TaskError::Closed)
    }
    async fn invoke(&self, host: &PluginHost, plugin: &str, params: InvokeParams) -> End {
        let (events, rx) = mpsc::channel(64);
        let outcome = match host.enqueue(plugin, params, events, None).await {
            Err(e) => Err(e),
            Ok((reply, mut guard)) => {
                guard.0 = None;
                // 取消可能发生在预检结束和 Invoke 入队之间。
                if *self.cancel.borrow() {
                    let _ = host.cancel(plugin, &self.id.to_string()).await;
                }
                relay(self.id, rx, reply, &self.updates).await
            }
        };
        End::resolve(outcome, *self.cancel.borrow(), *self.closing.borrow())
    }

    async fn create(
        &self,
        host: &PluginHost,
        plugin: &str,
        mut params: InvokeParams,
        loc: &Location,
        last: u64,
        name: String,
    ) -> Result<End> {
        let location = loc.clone();
        let dir = blocking(move || location.prepare(last)).await?;
        self.check()?;
        params.workspace = Some(dir.to_str().ok_or(TaskError::BackupIo)?.into());
        let mut end = self.invoke(host, plugin, params).await;
        if end.state != "succeeded" {
            let path = dir.clone();
            if end.state == "failed"
                && blocking(move || Ok(custos_platform::backup::available(&path)?))
                    .await
                    .is_ok_and(|n| n == 0)
            {
                return Err(TaskError::DiskFull);
            }
            return Ok(end);
        }
        let job = self.clone();
        let location = loc.clone();
        blocking(move || {
            let output = end.output.as_mut().ok_or(TaskError::BackupInvalid)?;
            let mut files: Vec<Artifact> = serde_json::from_value(output["artifacts"].clone())
                .map_err(|_| TaskError::BackupInvalid)?;
            for a in &mut files {
                a.summary = Value::Null;
                a.sha256.make_ascii_lowercase();
            }
            let size = files::total(&files)?;
            location.publish(&files, &job)?;
            end.backup = Some(Commit::Publish {
                size,
                files: serde_json::to_string(&files)?,
                summary: output["summary"].to_string(),
                name,
            });
            output["backup_id"] = job.id.into();
            Ok(end)
        })
        .await
    }

    async fn read(
        &self,
        host: &PluginHost,
        plugin: &str,
        mut params: InvokeParams,
        b: Backup,
    ) -> Result<End> {
        let id = b.id;
        let job = self.clone();
        let restore = plugin != CORE;
        let tests = host.clients.get(plugin).is_some_and(|c| {
            c.plugin.manifest.actions.iter().any(|a| {
                a.id == params.action && a.implements.as_deref() == Some("backup.verify/v1")
            })
        });
        let checked = blocking(move || {
            b.location.verify(&b.files, &job)?;
            let dir = b.location.dir();
            let mut artifacts = b.files;
            if restore {
                let per_file = b.summary.to_string().len() + dir.as_os_str().len();
                if per_file.saturating_mul(artifacts.len()) > 4 * 1024 * 1024 {
                    return Err(TaskError::BackupIo);
                }
                for a in &mut artifacts {
                    a.path = files::at(&dir, &a.path)
                        .to_str()
                        .ok_or(TaskError::BackupIo)?
                        .into();
                    a.summary = b.summary.clone();
                }
            }
            params.artifacts = artifacts;
            Ok(params)
        })
        .await;
        let mut end = match checked {
            Ok(_) if plugin == CORE => End {
                output: Some(json!({"backup_id":id,"verified":true})),
                ..End::plain("succeeded")
            },
            Ok(params) => {
                self.check()?;
                self.invoke(host, plugin, params).await
            }
            Err(TaskError::BackupInvalid) => {
                let mut e = failure(TaskError::BackupInvalid);
                e.backup = Some(Commit::Verified(id, false));
                return Ok(e);
            }
            Err(e) => return Err(e),
        };
        end.backup = Some(if tests && end.state == "succeeded" {
            Commit::Tested(id)
        } else {
            Commit::Verified(id, true)
        });
        Ok(end)
    }
}

fn failure(e: TaskError) -> End {
    if e == TaskError::BackupStopped {
        return End::plain("cancelled");
    }
    let code = match e {
        TaskError::Space { .. } => "insufficient_space",
        TaskError::DiskFull => "disk_full",
        TaskError::BackupInvalid => "backup_invalid",
        TaskError::BackupUnavailable => "backup_unavailable",
        TaskError::BackupMissing => "backup_missing",
        _ => "backup_error",
    };
    End {
        error: Some((code.into(), e.to_string())),
        ..End::plain("failed")
    }
}

impl Store {
    /// 记录工作目录并返回同类备份上次的大小。提交结果不明而重试时沿用已有记录。
    async fn plan_backup(
        &mut self,
        id: i64,
        root: &str,
        connection: Option<i64>,
        plugin: &str,
        action: &str,
    ) -> Result<(String, u64)> {
        let mut tx = self.db.begin().await?;
        let last: Option<i64> = sqlx::query_scalar(
            "SELECT size FROM backups WHERE connection_id IS ? AND plugin=? AND action=?
             ORDER BY created_at DESC,id DESC LIMIT 1",
        )
        .bind(connection)
        .bind(plugin)
        .bind(action)
        .fetch_optional(&mut *tx)
        .await?;
        let slug = sqlx::query_scalar(
            "INSERT INTO backup_work VALUES(?,?,lower(hex(randomblob(16))))
             ON CONFLICT(task_id) DO UPDATE SET root=excluded.root RETURNING slug",
        )
        .bind(id)
        .bind(root)
        .fetch_one(&mut *tx)
        .await?;
        // 显式等待提交完成，不能把 RETURNING 的第一行当成持久化成功。
        tx.commit().await?;
        Ok((slug, last.unwrap_or_default() as u64))
    }
}

impl Runner {
    pub(in crate::tasks) fn file_task(&self, t: &Task) -> bool {
        let s = &t.summary;
        s.plugin == CORE
            || t.backup_id.is_some()
            || self.host.clients.get(&s.plugin).is_some_and(|c| {
                c.plugin.manifest.actions.iter().any(|a| {
                    a.id == s.action && a.implements.as_deref() == Some("backup.create/v1")
                        || reads(a) && (a.id == s.action || a.preview.as_deref() == Some(&s.action))
                })
            })
    }
    pub(in crate::tasks) async fn start_files(
        &mut self,
        t: Task,
        data: Option<Box<Credentials>>,
        updates: mpsc::Sender<Update>,
    ) -> Result<()> {
        let TaskSummary {
            id,
            plugin,
            action,
            connection_id,
            ..
        } = t.summary;
        if plugin != CORE && reference(&self.host, &plugin, &action, &t.input) != Ok(t.backup_id) {
            return self.finish(id, failure(TaskError::BackupInvalid)).await;
        }
        let job = Job {
            id,
            updates: updates.clone(),
            cancel: self
                .active
                .get(&id)
                .ok_or(TaskError::Storage)?
                .cancel
                .subscribe(),
            closing: self.closing.clone(),
        };
        let host = self.host.clone();
        let params = InvokeParams {
            task_id: id.to_string(),
            action,
            input: t.input,
            connection: data.as_deref().map_or(Value::Null, crate::redact::wire),
            workspace: None,
            artifacts: vec![],
            backup_before: self.before(id),
        };
        if let Some(backup) = t.backup_id {
            let b = match Backup::get(&mut self.store.db, backup).await.and_then(|b| {
                check(&b, &plugin)?;
                Ok(b)
            }) {
                Ok(b) => b,
                Err(e) => return self.finish(id, failure(e)).await,
            };
            tokio::spawn(async move {
                let end = job
                    .read(&host, &plugin, params, b)
                    .await
                    .unwrap_or_else(failure);
                let _ = updates.send(Update::Backup(id, Box::new(end))).await;
            });
        } else {
            let root = self.root.clone();
            let path = root.path.clone();
            let (from, name) = (plugin.clone(), params.action.clone());
            let (slug, last) = self
                .persist(async move |db| {
                    db.plan_backup(id, &path, connection_id, &from, &name).await
                })
                .await?;
            let loc = Location { root, slug };
            let name = data.map_or_else(|| plugin.clone(), |c| c.name);
            tokio::spawn(async move {
                let mut end = job
                    .create(&host, &plugin, params, &loc, last, name)
                    .await
                    .unwrap_or_else(failure);
                if end.state != "succeeded" && blocking(move || loc.discard()).await.is_ok() {
                    end.backup = Some(Commit::Discard);
                }
                let _ = updates.send(Update::Backup(id, Box::new(end))).await;
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    type Test = std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>;

    fn artifact(path: &str) -> Artifact {
        Artifact {
            path: path.into(),
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            summary: Value::Null,
        }
    }
    #[test]
    fn paths_and_space() -> Test {
        for path in [
            "/x", "../x", "x/../a", "a//file", "a/./b", "C:file", "C:/a", "a\\b", "con.txt",
            "file:ads", "a\n.txt", "file.",
        ] {
            assert!(files::paths(&[artifact(path)]).is_err(), "{path}");
        }
        for pair in [
            ["a", "a"],
            ["Shop", "SHOP"],
            ["A/one", "a/two"],
            ["é", "e\u{301}"],
            ["ß", "ss"],
        ] {
            assert!(files::paths(&pair.map(artifact)).is_err());
        }
        files::paths(&[artifact("库/表.sql"), artifact("库/二.sql")])?;
        let gib = 1 << 30;
        for (last, required) in [(0, gib), (gib + 1, gib + gib / 2 + 2)] {
            let available = required - 1;
            assert_eq!(
                files::space(last, available),
                Err(TaskError::Space {
                    required,
                    available
                })
            );
            files::space(last, required)?;
        }
        assert_eq!(
            TaskError::from(std::io::Error::from(std::io::ErrorKind::StorageFull)),
            TaskError::DiskFull
        );
        Ok(())
    }

    #[tokio::test]
    async fn root_setup_survives_interruption_and_rejects_user_directories() -> Test {
        let tmp = tempfile::tempdir()?;
        let open = async |name: &str, root: &str| {
            let (mut store, pool) = Store::open(&tmp.path().join(name)).await?;
            let result = store
                .init_backups(tmp.path().join(root), root == "inside")
                .await;
            pool.close().await;
            store.db.close().await?;
            result
        };
        let dir = |name: &str| tmp.path().join(name);
        let blank = "";
        // 标识写入后、数据库登记前中断；标识只写了一半；换用新数据库。
        for (root, content) in [
            ("full", "ab".repeat(16)),
            ("half", "ab".into()),
            ("none", blank.into()),
        ] {
            fs::create_dir(dir(root))?;
            fs::write(dir(root).join(".custos"), content)?;
            let first = open("a.db", root).await?;
            assert_eq!(open("a.db", root).await?.marker, first.marker);
            fs::write(dir(root).join("backup-old"), "keep")?;
            assert_eq!(open("b.db", root).await?.marker, first.marker);
            assert_eq!(fs::read(dir(root).join("backup-old"))?, b"keep");
        }
        fs::create_dir(dir("finder"))?;
        fs::write(dir("finder").join(".DS_Store"), "")?;
        open("a.db", "finder").await?;
        fs::create_dir(dir("user"))?;
        fs::write(dir("user").join("photo.jpg"), "")?;
        assert!(matches!(
            open("a.db", "user").await,
            Err(TaskError::BackupRoot)
        ));
        assert_eq!(fs::read_dir(dir("user"))?.count(), 1);
        // 数据目录内的备份目录被删除后重建；外部目录可能只是没有挂载，不能重建。
        // 上级目录为符号链接时同样如此，macOS 的临时目录即是。
        #[cfg(unix)]
        {
            fs::create_dir(dir("real"))?;
            std::os::unix::fs::symlink(dir("real"), dir("link"))?;
        }
        #[cfg(not(unix))]
        fs::create_dir(dir("link"))?;
        for (root, rebuilt) in [
            ("inside", true),
            ("outside", false),
            ("link/outside", false),
        ] {
            let first = open("a.db", root).await?;
            fs::remove_dir_all(dir(root))?;
            assert_eq!(open("a.db", root).await?.marker, first.marker);
            assert_eq!(dir(root).exists(), rebuilt);
        }
        Ok(())
    }

    #[tokio::test]
    async fn recover_publication_deletion_and_v5_database() -> Test {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("tasks.db");
        let root_path = tmp.path().join("backups");
        let mut old = SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await?;
        for script in [
            include_str!("../001.sql"),
            include_str!("../002.sql"),
            include_str!("../003.sql"),
            include_str!("../004.sql"),
            include_str!("../005.sql"),
            "INSERT INTO tasks(plugin,plugin_version,action,input,state,created_at) VALUES('old','1','x','{}','succeeded',1)",
        ] {
            sqlx::raw_sql(script).execute(&mut old).await?;
        }
        old.close().await?;
        let (mut store, pool) = Store::open(&path).await?;
        let root = store.init_backups(root_path.clone(), false).await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("PRAGMA user_version")
                .fetch_one(&pool)
                .await?,
            10
        );
        let unknown = root_path.join(".partial-unknown");
        tokio::task::spawn_blocking(move || fs::create_dir(unknown)).await??;
        let (updates, _stream) = mpsc::channel(32);
        let (_signal, open) = watch::channel(false);
        // 2 工作目录中断，3 改名后终态事务失败，4 已提交，5、6 在删除各阶段中断。
        for id in 2..=6 {
            sqlx::query("INSERT INTO tasks(id,plugin,plugin_version,action,input,state,created_at) VALUES(?,'example','1','create','{}','running',1)").bind(id).execute(&mut store.db).await?;
            let slug = format!("test-{id}");
            sqlx::query("INSERT INTO backup_work VALUES(?,?,?)")
                .bind(id)
                .bind(&root.path)
                .bind(&slug)
                .execute(&mut store.db)
                .await?;
            let loc = Location {
                root: root.clone(),
                slug,
            };
            let job = Job {
                id,
                updates: updates.clone(),
                cancel: open.clone(),
                closing: open.clone(),
            };
            let files = vec![artifact("nested/file")];
            let encoded = serde_json::to_string(&files)?;
            blocking(move || {
                let dir = loc.prepare(0)?;
                fs::create_dir(dir.join("nested"))?;
                fs::write(dir.join("nested").join("file"), "abc")?;
                if id != 2 {
                    loc.publish(&files, &job)?;
                }
                Ok(())
            })
            .await?;
            if id == 2 {
                continue;
            }
            let end = End {
                backup: Some(Commit::Publish {
                    size: 3,
                    files: encoded,
                    summary: "{}".into(),
                    name: "original".into(),
                }),
                ..End::plain("succeeded")
            };
            if id == 3 {
                sqlx::query("CREATE TRIGGER fail BEFORE INSERT ON events WHEN NEW.task_id=3 BEGIN SELECT RAISE(ABORT,'full'); END").execute(&mut store.db).await?;
                assert!(store.finish(id, "running", &end).await.is_err());
                sqlx::query("DROP TRIGGER fail")
                    .execute(&mut store.db)
                    .await?;
                assert!(matches!(
                    Backup::get(&mut store.db, id).await,
                    Err(TaskError::BackupNotFound)
                ));
                continue;
            }
            assert!(store.finish(id, "running", &end).await?);
            if id == 4 {
                assert!(check_reference(&mut store.db, id, "other").await.is_err());
                let download = store.backup_edit(id, Edit::Download).await?;
                assert!(matches!(
                    store.backup_edit(id, Edit::Delete("original".into())).await,
                    Err(TaskError::BackupBusy)
                ));
                drop(download);
                continue;
            }
            let b = store
                .backup_edit(id, Edit::Delete("original".into()))
                .await?;
            if id == 6 {
                blocking(move || b.location.delete(&b.files)).await?;
            } else {
                // 登记的文件被换成链接，仍能删除且不影响链接目标。
                #[cfg(unix)]
                {
                    let file = b.location.dir().join("nested").join("file");
                    fs::remove_file(&file)?;
                    std::os::unix::fs::symlink(&path, file)?;
                }
            }
        }
        pool.close().await;
        store.db.close().await?;
        let (mut store, pool) = Store::open(&path).await?;
        store.recover().await?;
        store.init_backups(root_path.clone(), false).await?;
        let states: Vec<String> = sqlx::query_scalar("SELECT state FROM tasks ORDER BY id")
            .fetch_all(&pool)
            .await?;
        assert_eq!(
            states,
            [
                "succeeded",
                "interrupted",
                "interrupted",
                "succeeded",
                "succeeded",
                "succeeded"
            ]
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT id FROM backups")
                .fetch_all(&pool)
                .await?,
            [4]
        );
        assert!(fs::metadata(&path)?.len() > 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM backup_work")
                .fetch_one(&pool)
                .await?,
            0
        );
        let mut b = Backup::get(&mut store.db, 4).await?;
        blocking(move || {
            b.refresh();
            assert_eq!(b.status, "available");
            assert_eq!(fs::read_dir(&root_path)?.count(), 3);
            assert!(root_path.join(".partial-unknown").exists());
            Ok(())
        })
        .await?;
        pool.close().await;
        store.db.close().await?;
        Ok(())
    }
}

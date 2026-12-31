use super::*;
use sqlx::{
    ConnectOptions, Connection, Row, SqliteConnection,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow},
};

pub(super) struct Store {
    pub downloads: HashMap<i64, std::sync::Weak<()>>,
    pub db: SqliteConnection,
    pub clock: Clock,
    pub signal: watch::Sender<Status>,
}

impl Store {
    pub async fn open(path: &Path) -> Result<(Self, SqlitePool)> {
        let path = path.to_owned();
        let opts = tokio::task::spawn_blocking(move || {
            custos_platform::prepare_database(&path)?;
            Ok::<_, std::io::Error>(
                SqliteConnectOptions::new()
                    .filename(path)
                    .journal_mode(SqliteJournalMode::Wal)
                    .synchronous(sqlx::sqlite::SqliteSynchronous::Full)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(5))
                    .disable_statement_logging(),
            )
        })
        .await
        .map_err(|_| TaskError::Storage)?
        .map_err(|_| TaskError::Storage)?;
        let mut db = opts.connect().await?;
        let mut tx = db.begin().await?;
        // 每个迁移脚本执行后将 user_version 加一。
        let applied: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut *tx)
            .await?;
        let migrations = [
            include_str!("001.sql"),
            include_str!("002.sql"),
            include_str!("003.sql"),
            include_str!("004.sql"),
            include_str!("005.sql"),
            include_str!("006.sql"),
            include_str!("007.sql"),
            include_str!("008.sql"),
            include_str!("009.sql"),
            include_str!("010.sql"),
        ];
        // 数据库由更新的版本创建时拒绝打开，避免破坏数据。
        let pending = usize::try_from(applied)
            .ok()
            .and_then(|n| migrations.get(n..))
            .ok_or(TaskError::Storage)?;
        for script in pending {
            sqlx::raw_sql(script).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        sqlx::query(
            "CREATE TEMP TABLE preview_times(id INTEGER PRIMARY KEY,tick INTEGER NOT NULL)",
        )
        .execute(&mut db)
        .await?;
        sqlx::query("CREATE INDEX preview_expiry ON preview_times(tick)")
            .execute(&mut db)
            .await?;
        let readers = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts.read_only(true))
            .await?;
        Ok((
            Self {
                downloads: HashMap::new(),
                db,
                clock: system_clock(),
                signal: watch::channel(Status::Active).0,
            },
            readers,
        ))
    }

    pub async fn recover(&mut self) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let previous = sqlx::query("INSERT OR IGNORE INTO service_session VALUES(1)")
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 0;
        audit::Record::default()
            .write(
                &mut tx,
                "service.started",
                if previous {
                    "previous_unclean_shutdown"
                } else {
                    "startup"
                },
            )
            .await?;
        let lost = sqlx::query_scalar(
            "UPDATE tasks SET state='interrupted',ended_at=CAST(unixepoch('subsec')*1000 AS INTEGER),
             error_code='unsaved_connection_lost',error_message='服务重启，未保存的连接已丢失'
             WHERE transient=1 AND state IN ('queued','running') RETURNING id",
        ).fetch_all(&mut *tx).await?;
        for id in lost {
            state_event(&mut tx, id, "interrupted").await?;
        }
        let ids = sqlx::query_scalar(
            "UPDATE tasks SET state='interrupted', ended_at=CAST(unixepoch('subsec')*1000 AS INTEGER)
             WHERE state='running' OR (state='queued' AND (credential_test IS NOT NULL OR id IN (SELECT rotation_task FROM connections))) RETURNING id",
        ).fetch_all(&mut *tx).await?;
        for id in ids {
            state_event(&mut tx, id, "interrupted").await?;
            Self::tally(&mut tx, id, "interrupted").await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn insert(&mut self, s: &Submission) -> Result<Task> {
        let mut tx = self.db.begin().await?;
        let before = match &s.before {
            Some(b) => Some(Self::place(&mut tx, self.clock.clone(), b, None).await?),
            None => None,
        };
        let task =
            Self::place(&mut tx, self.clock.clone(), s, before.map(|t| t.summary.id)).await?;
        tx.commit().await?;
        self.signal.send_replace(Status::Active);
        Ok(task)
    }

    /// 在调用方的事务中核对并写入任务。装箱以固定生命周期，否则后台任务无法推断为 Send。
    pub(super) fn place<'a>(
        tx: &'a mut SqliteConnection,
        clock: Clock,
        s: &'a Submission,
        before: Option<i64>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Task>> + Send + 'a>> {
        Box::pin(Self::place_task(tx, clock, s, before))
    }

    async fn place_task(
        tx: &mut SqliteConnection,
        clock: Clock,
        s: &Submission,
        before: Option<i64>,
    ) -> Result<Task> {
        if let Some(id) = s.backup_id {
            backups::check_reference(tx, id, &s.plugin).await?;
        }
        let (name, version) = connections::reference(tx, &s.plugin, s.connection_id)
            .await?
            .unzip();
        let preview = s.check(tx, name.as_deref(), version, &clock).await?;
        let (test, source) = s.credential.check(tx, s.connection_id, version).await?;
        let risk = match s.risk {
            Risk::Safe => "safe",
            Risk::Caution => "caution",
            Risk::Dangerous => "dangerous",
        };
        let draft = match &s.credential {
            Credential::Draft(c, _) => Some(c.name.as_str()),
            _ => None,
        };
        let row = sqlx::query(
            "INSERT INTO tasks(plugin,plugin_version,action,input,connection_id,connection_name,transient,state,created_at,risk,connection_version,connection_test,backup_id,backup_before,schedule_id,source,credential_test,draft_source)
             VALUES(?,?,?,?,?,?,?,'queued',?,?,?,?,?,?,?,?,?,?) RETURNING *")
            .bind(&s.plugin).bind(&s.version).bind(&s.action).bind(s.input.to_string())
            .bind(s.connection_id).bind(name.as_deref().or(draft))
            .bind(draft.is_some()).bind(clock().0).bind(risk).bind(version).bind(s.test).bind(s.backup_id).bind(before)
            .bind(s.schedule).bind(if s.automatic { "schedule" } else { "local" }).bind(test).bind(source)
            .fetch_one(&mut *tx).await?;
        let task = detail(row)?;
        if let Credential::Stage { values, key, .. } = &s.credential {
            connections::stage(tx, &task, values, key).await?;
        }
        if let Some(id) = preview {
            sqlx::query("UPDATE tasks SET preview_used_by=? WHERE id=? AND preview_used_by IS NULL RETURNING id")
                .bind(task.summary.id).bind(id).fetch_one(&mut *tx).await?;
        }
        if before.is_some() || s.skipped {
            let id = task.summary.id;
            let (event, detail) = match before {
                Some(b) => ("backup.before", format!("task {id} waits for backup {b}")),
                None => ("backup.skipped", format!("task {id} runs without backup")),
            };
            audit::Record {
                plugin: Some(&s.plugin),
                action: Some(&s.action),
                connection_id: s.connection_id,
                connection_name: name.as_deref(),
                source: None,
            }
            .write(tx, event, &detail)
            .await?;
        }
        state_event(tx, task.summary.id, "queued").await?;
        Ok(task)
    }

    pub async fn dequeue(&mut self, skip_encrypted: bool) -> Result<Option<Task>> {
        let mut tx = self.db.begin().await?;
        let row = sqlx::query(
            "UPDATE tasks SET state='running',started_at=CAST(unixepoch('subsec')*1000 AS INTEGER)
            WHERE id=(SELECT id FROM tasks WHERE state='queued'
              AND (NOT ? OR NOT EXISTS (SELECT 1 FROM connection_secrets WHERE connection_id=tasks.connection_id))
              AND NOT EXISTS (SELECT 1 FROM tasks b WHERE b.id=tasks.backup_before AND b.state IN ('queued','running'))
              ORDER BY id LIMIT 1) AND state='queued' RETURNING *",
        )
            .bind(skip_encrypted)
            .fetch_optional(&mut *tx).await?;
        let task = row.map(detail).transpose()?;
        if let Some(t) = &task {
            state_event(&mut tx, t.summary.id, "running").await?;
        }
        tx.commit().await?;
        if task.is_some() {
            self.signal.send_replace(Status::Active);
        }
        Ok(task)
    }

    pub async fn finish(&mut self, id: i64, from: &str, end: &End) -> Result<bool> {
        let mut tx = self.db.begin().await?;
        let (code, message) = end
            .error
            .as_ref()
            .map(|(c, m)| (c.as_str(), m.as_str()))
            .unzip();
        let (now, tick) = (self.clock)();
        let changed = sqlx::query(
            "UPDATE tasks SET state=?,result=?,error_code=?,error_message=?,
             ended_at=?
             WHERE id=? AND state=?",
        )
        .bind(end.state)
        .bind(end.output.as_ref().map(|v| v.to_string()))
        .bind(code)
        .bind(message)
        .bind(now)
        .bind(id)
        .bind(from)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if changed {
            if let Some(commit) = &end.backup {
                commit.apply(&mut tx, id, now).await?;
            }
            Self::tally(&mut tx, id, end.state).await?;
            if end.state == "succeeded" {
                if let Some(connection) =
                    sqlx::query_scalar("SELECT id FROM connections WHERE rotation_task=?")
                        .bind(id)
                        .fetch_optional(&mut *tx)
                        .await?
                {
                    connections::choose(&mut tx, connection, true).await?;
                }
                sqlx::query("DELETE FROM preview_times WHERE tick<?")
                    .bind(tick - confirm::TTL)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "INSERT INTO preview_times SELECT id,? FROM tasks WHERE id=? AND risk='safe'",
                )
                .bind(tick)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            state_event(&mut tx, id, end.state).await?;
        }
        tx.commit().await?;
        if changed {
            self.signal.send_replace(Status::Active);
        }
        Ok(changed)
    }

    pub async fn batch(&mut self, id: i64, events: &[Event]) -> Result<()> {
        let mut tx = self.db.begin().await?;
        for event in events {
            let (kind, data) = match event {
                Event::Log(v) => ("log", serde_json::to_string(v)?),
                Event::Progress(v) => ("progress", serde_json::to_string(v)?),
            };
            append(&mut tx, id, kind, data).await?;
        }
        tx.commit().await?;
        self.signal.send_replace(Status::Active);
        Ok(())
    }
}

async fn state_event(db: &mut SqliteConnection, id: i64, state: &str) -> Result<()> {
    append(
        db,
        id,
        "state",
        serde_json::json!({"state":state}).to_string(),
    )
    .await
}

async fn append(db: &mut SqliteConnection, id: i64, kind: &str, data: String) -> Result<()> {
    sqlx::query(
        "INSERT INTO events(task_id,kind,payload,created_at)
         VALUES(?,?,?,CAST(unixepoch('subsec')*1000 AS INTEGER))",
    )
    .bind(id)
    .bind(kind)
    .bind(data)
    .execute(db)
    .await?;
    Ok(())
}

fn summary(r: &SqliteRow) -> Result<TaskSummary> {
    Ok(TaskSummary {
        schedule_id: r.try_get("schedule_id")?,
        connection_id: r.try_get("connection_id")?,
        connection_name: r.try_get("connection_name")?,
        id: r.try_get("id")?,
        plugin: r.try_get("plugin")?,
        plugin_version: r.try_get("plugin_version")?,
        action: r.try_get("action")?,
        state: r.try_get("state")?,
        created_at: r.try_get("created_at")?,
        started_at: r.try_get("started_at")?,
        ended_at: r.try_get("ended_at")?,
    })
}

fn detail(r: SqliteRow) -> Result<Task> {
    Ok(Task {
        backup_id: r.try_get("backup_id")?,
        backup_before: r.try_get("backup_before")?,
        risk: r.try_get("risk")?,
        credential_test: r.try_get("credential_test")?,
        connection_version: r.try_get("connection_version")?,
        summary: summary(&r)?,
        input: serde_json::from_str(r.try_get("input")?)?,
        result: r
            .try_get::<Option<&str>, _>("result")?
            .map(serde_json::from_str)
            .transpose()?,
        error_code: r.try_get("error_code")?,
        error_message: r.try_get("error_message")?,
    })
}

impl TaskEngine {
    pub async fn get(&self, id: i64) -> Result<Task> {
        detail(
            sqlx::query("SELECT * FROM tasks WHERE id=?")
                .bind(id)
                .fetch_optional(&self.readers)
                .await?
                .ok_or(TaskError::NotFound)?,
        )
    }

    /// 按创建顺序倒序，下一页传上一页末项的 id。
    pub async fn list(&self, before: Option<i64>, limit: u32) -> Result<Vec<TaskSummary>> {
        self.list_for(None, before, limit).await
    }

    /// 只列出使用指定连接的任务。
    pub async fn list_for(
        &self,
        connection: Option<i64>,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<TaskSummary>> {
        sqlx::query(
            "SELECT id,schedule_id,connection_id,connection_name,plugin,plugin_version,action,state,created_at,started_at,ended_at
             FROM tasks WHERE id < ?1 AND (?2 IS NULL OR connection_id=?2) ORDER BY id DESC LIMIT ?3",
        )
        .bind(before.unwrap_or(i64::MAX))
        .bind(connection)
        .bind(limit.min(500))
        .fetch_all(&self.readers)
        .await?
        .iter()
        .map(summary)
        .collect()
    }

    /// 状态栏统计全部任务，不受列表分页限制。
    pub async fn active_counts(&self) -> Result<(i64, i64)> {
        Ok(sqlx::query_as(
            "SELECT (SELECT count(*) FROM tasks WHERE state='running'),
                    (SELECT count(*) FROM tasks WHERE state='queued')",
        )
        .fetch_one(&self.readers)
        .await?)
    }

    pub async fn max_event_id(&self) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT COALESCE(MAX(id),0) FROM events")
            .fetch_one(&self.readers)
            .await?)
    }

    pub async fn events(&self, id: i64, after: i64, limit: u32) -> Result<Vec<TaskEvent>> {
        page(&self.readers, Some(id), after, limit).await
    }
}

pub(super) async fn page(
    pool: &SqlitePool,
    task: Option<i64>,
    after: i64,
    limit: u32,
) -> Result<Vec<TaskEvent>> {
    let query = match task {
        Some(id) => {
            sqlx::query("SELECT * FROM events WHERE task_id=? AND id>? ORDER BY id LIMIT ?")
                .bind(id)
        }
        None => sqlx::query("SELECT * FROM events WHERE id>? ORDER BY id LIMIT ?"),
    };
    query
        .bind(after)
        .bind(limit.min(500))
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|r| {
            Ok(TaskEvent {
                id: r.try_get("id")?,
                task_id: r.try_get("task_id")?,
                kind: r.try_get("kind")?,
                payload: serde_json::from_str(r.try_get("payload")?)?,
                created_at: r.try_get("created_at")?,
            })
        })
        .collect()
}

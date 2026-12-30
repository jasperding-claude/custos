use super::*;
use crate::load::ConnectionSchema;
use custos_platform::MasterKey;
use custos_protocol::{Connection as Credentials, Secret, Secrets};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::BTreeMap;

pub type SecretPatch = BTreeMap<String, Option<Secret>>;

#[derive(Serialize)]
pub struct SavedConnection {
    pub metrics_enabled: bool,
    pub environment: String,
    pub id: i64,
    pub name: String,
    pub plugin: String,
    pub version: i64,
    pub config: Value,
    pub secrets: Vec<String>,
    /// 改密任务未结束或结果待确认时有值。
    pub rotation_task: Option<i64>,
    pub rotation_active: bool,
    /// 最近一次测试。连接修改后，旧的测试结果不再有效。
    pub last_test: Option<LastTest>,
}

#[derive(Serialize, serde::Deserialize)]
pub struct LastTest {
    pub task_id: i64,
    pub state: String,
    pub at: i64,
    pub current: bool,
}

pub struct ConnectionInput {
    pub metrics_enabled: Option<bool>,
    /// 仅测试未保存的连接时可省略。
    pub environment: Option<String>,
    pub name: String,
    pub config: Value,
    pub secrets: SecretPatch,
}

impl ConnectionInput {
    fn environment(&self) -> Result<&'static str> {
        match self.environment.as_deref() {
            Some("production") => Ok("production"),
            Some("test") => Ok("test"),
            _ => Err(invalid("/environment", "production | test")),
        }
    }
}

pub(super) enum Edit {
    Save {
        metrics_enabled: Option<bool>,
        environment: &'static str,
        plugin: String,
        version: Option<i64>,
        data: Box<Credentials>,
        key: Option<Arc<MasterKey>>,
        fields: Vec<String>,
    },
    Resolve {
        id: i64,
        version: i64,
        staged: bool,
    },
    Delete {
        i: i64,
        version: i64,
    },
}

fn invalid(path: &str, rule: &str) -> TaskError {
    TaskError::InvalidInput {
        path: path.into(),
        rule: rule.into(),
    }
}

impl ConnectionSchema {
    fn validate(&self, data: &Credentials) -> Result<()> {
        let mut merged = data.config.clone();
        let config = merged
            .as_object_mut()
            .ok_or_else(|| invalid("/config", "object"))?;
        if let Some(k) = self.sensitive.iter().find(|k| config.contains_key(*k)) {
            return Err(invalid(&format!("/config/{k}"), "writeOnly"));
        }
        if let Some(path) = crate::invalid_number(&data.config) {
            return Err(invalid(&format!("/config{path}"), crate::NUMBER_RANGE));
        }
        for (k, v) in &data.secrets {
            if !self.sensitive.contains(k) {
                return Err(TaskError::ConnectionInvalid);
            }
            config.insert(k.clone(), Value::String(v.expose().clone()));
        }
        // 只保留规则和清单中的字段名，不把实例或未知属性名拼进错误。
        let result = self.validator.validate(&merged).map_err(|e| {
            let mut path = e.instance_path().to_string();
            if path.is_empty()
                && let jsonschema::error::ValidationErrorKind::Required {
                    property: Value::String(k),
                } = e.kind()
            {
                path = format!("/{k}");
            }
            let field = self.raw["properties"]
                .as_object()
                .and_then(|props| props.keys().find(|k| path == format!("/{k}")));
            let path = match field {
                Some(k) if self.sensitive.contains(k) => format!("/secrets/{k}"),
                Some(k) => format!("/config/{k}"),
                None => String::new(),
            };
            invalid(&path, e.kind().keyword())
        });
        for k in data.secrets.keys() {
            if let Value::String(s) = merged[k].take() {
                drop(Secret::new(s));
            }
        }
        result
    }

    fn apply(
        &self,
        id: Option<i64>,
        input: ConnectionInput,
        mut secrets: Secrets,
    ) -> Result<Credentials> {
        let name = input.name.trim();
        if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
            return Err(invalid("/name", "name"));
        }
        for (k, v) in input.secrets {
            if !self.sensitive.contains(&k) {
                return Err(invalid("/secrets", "writeOnly"));
            }
            match v {
                Some(s) => {
                    secrets.insert(k, s);
                }
                None if id.is_some() => {
                    secrets.remove(&k);
                }
                None => return Err(invalid("/secrets", "string")),
            }
        }
        let data = Credentials {
            id,
            name: name.to_owned(),
            config: input.config,
            secrets,
            staged: None,
        };
        self.validate(&data)?;
        Ok(data)
    }
}

fn schema<'a>(host: &'a PluginHost, plugin: &str) -> Result<&'a ConnectionSchema> {
    host.clients
        .get(plugin)
        .ok_or(TaskError::Unknown)?
        .plugin
        .connection
        .as_ref()
        .ok_or(TaskError::ConnectionInvalid)
}

pub(crate) fn needed(host: &PluginHost, plugin: &str, action: &str) -> bool {
    host.clients
        .get(plugin)
        .and_then(|c| c.plugin.manifest.actions.iter().find(|a| a.id == action))
        .is_some_and(|a| a.connection)
}

pub(super) async fn reference(
    db: &mut SqliteConnection,
    plugin: &str,
    id: Option<i64>,
) -> Result<Option<(String, i64)>> {
    let Some(id) = id else { return Ok(None) };
    let (owner, name, version): (String, String, i64) =
        sqlx::query_as("SELECT plugin,name,version FROM connections WHERE id=?")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or(TaskError::ConnectionMissing)?;
    if owner != plugin {
        return Err(TaskError::ConnectionInvalid);
    }
    Ok(Some((name, version)))
}

fn summary(row: SqliteRow) -> Result<SavedConnection> {
    Ok(SavedConnection {
        metrics_enabled: row.try_get("metrics_enabled")?,
        environment: row.try_get("environment")?,
        id: row.try_get("id")?,
        plugin: row.try_get("plugin")?,
        name: row.try_get("name")?,
        version: row.try_get("version")?,
        config: serde_json::from_str(row.try_get("config")?)?,
        secrets: serde_json::from_str(row.try_get("fields")?)?,
        rotation_task: row.try_get("rotation_task")?,
        rotation_active: row.try_get("rotation_active")?,
        last_test: row
            .try_get::<Option<&str>, _>("last_test")?
            .map(serde_json::from_str)
            .transpose()?,
    })
}

const SELECT: &str = "SELECT c.*,
    EXISTS(SELECT 1 FROM tasks WHERE id=c.rotation_task AND state IN ('queued','running')) rotation_active,
    (SELECT json_group_array(field ORDER BY field) FROM connection_secrets WHERE connection_id=c.id) fields,
    (SELECT json_object('task_id',t.id,'state',t.state,'at',COALESCE(t.ended_at,t.created_at),
        'current',json(CASE WHEN t.connection_version=c.version THEN 'true' ELSE 'false' END))
     FROM tasks t WHERE t.connection_id=c.id AND t.connection_test ORDER BY t.id DESC LIMIT 1) last_test
    FROM connections c";

pub(super) struct Snapshot {
    pub(super) data: SavedConnection,
    encrypted: Vec<SqliteRow>,
    staged: Vec<SqliteRow>,
}

impl Snapshot {
    pub fn requires_key(&self) -> bool {
        !self.encrypted.is_empty() || !self.staged.is_empty()
    }
    pub async fn read(db: &mut SqliteConnection, id: i64) -> Result<Self> {
        let mut tx = db.begin().await?;
        let data = summary(
            sqlx::query(&format!("{SELECT} WHERE c.id=?"))
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(TaskError::ConnectionMissing)?,
        )?;
        let encrypted = sqlx::query("SELECT * FROM connection_secrets WHERE connection_id=?")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        let staged = if data.rotation_task.is_some() {
            sqlx::query("SELECT * FROM staged_secrets WHERE connection_id=?")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?
        } else {
            vec![]
        };
        tx.commit().await?;
        Ok(Self {
            data,
            encrypted,
            staged,
        })
    }
    async fn decrypt(&self, keys: &Arc<crypto::Keys>) -> Result<Secrets> {
        self.decrypt_fields(keys, &self.encrypted).await
    }

    async fn decrypt_fields(
        &self,
        keys: &Arc<crypto::Keys>,
        rows: &[SqliteRow],
    ) -> Result<Secrets> {
        let mut secrets = Secrets::new();
        if !rows.is_empty() {
            let key = keys.get().await?;
            for r in rows {
                let field: &str = r.try_get("field")?;
                let value = crypto::decrypt(
                    &key,
                    self.data.id,
                    field,
                    r.try_get("key_version")?,
                    r.try_get("nonce")?,
                    r.try_get("ciphertext")?,
                )?;
                secrets.insert(field.to_owned(), value);
            }
        }
        Ok(secrets)
    }

    pub async fn resolve(
        self,
        host: &PluginHost,
        plugin: &str,
        keys: &Arc<crypto::Keys>,
        task: Option<&Task>,
    ) -> Result<Credentials> {
        if self.data.plugin != plugin {
            return Err(TaskError::ConnectionInvalid);
        }
        let spec = schema(host, plugin)?;
        let mut staged = None;
        let mut snapshot = self;
        if let Some(rotation) = snapshot.data.rotation_task {
            let t = task.ok_or(TaskError::Pending)?;
            if t.summary.id == rotation {
                if snapshot.staged.is_empty() {
                    return Err(TaskError::Cipher);
                }
                staged = Some(snapshot.decrypt_fields(keys, &snapshot.staged).await?);
            } else {
                match t.credential_test.as_deref() {
                    Some("current") => (),
                    Some("staged") => {
                        // 不解密另一份被替换的密码，避免其中一份损坏时无法试用另一份。
                        if snapshot.staged.is_empty() {
                            return Err(TaskError::Cipher);
                        }
                        let fields = snapshot
                            .staged
                            .iter()
                            .map(|r| r.try_get::<&str, _>("field"))
                            .collect::<std::result::Result<Vec<_>, _>>()?;
                        snapshot.encrypted.retain(|r| {
                            !r.try_get::<&str, _>("field")
                                .is_ok_and(|f| fields.contains(&f))
                        });
                        snapshot.encrypted.append(&mut snapshot.staged);
                    }
                    _ => return Err(TaskError::Pending),
                }
            }
        }
        let secrets = snapshot.decrypt(keys).await?;
        let data = Credentials {
            id: Some(snapshot.data.id),
            name: snapshot.data.name,
            config: snapshot.data.config,
            secrets,
            staged,
        };
        spec.validate(&data)?;
        Ok(data)
    }
}

impl TaskEngine {
    pub async fn connections(&self) -> Result<Vec<SavedConnection>> {
        sqlx::query(&format!("{SELECT} ORDER BY c.id"))
            .fetch_all(&self.readers)
            .await?
            .into_iter()
            .map(summary)
            .collect()
    }
    pub async fn connection(&self, id: i64) -> Result<SavedConnection> {
        summary(
            sqlx::query(&format!("{SELECT} WHERE c.id=?"))
                .bind(id)
                .fetch_optional(&self.readers)
                .await?
                .ok_or(TaskError::ConnectionMissing)?,
        )
    }
    pub async fn create_connection(
        &self,
        plugin: &str,
        input: ConnectionInput,
    ) -> Result<SavedConnection> {
        let environment = input.environment()?;
        let metrics = input.metrics_enabled;
        let data = schema(&self.host, plugin)?.apply(None, input, Secrets::new())?;
        let fields = data.secrets.keys().cloned().collect();
        self.save(plugin.into(), None, data, fields, environment, metrics)
            .await
    }
    pub async fn update_connection(
        &self,
        id: i64,
        version: i64,
        input: ConnectionInput,
    ) -> Result<SavedConnection> {
        let environment = input.environment()?;
        let metrics = input.metrics_enabled;
        let old = Snapshot::read(&mut *self.readers.acquire().await?, id).await?;
        if old.data.rotation_task.is_some() {
            return Err(TaskError::Pending);
        }
        if old.data.version != version {
            return Err(TaskError::ConnectionConflict);
        }
        let spec = schema(&self.host, &old.data.plugin)?;
        let secrets = old.decrypt(&self.keys).await?;
        let fields = input.secrets.keys().cloned().collect();
        let data = spec.apply(Some(id), input, secrets)?;
        self.save(
            old.data.plugin,
            Some(version),
            data,
            fields,
            environment,
            metrics,
        )
        .await
    }
    async fn save(
        &self,
        plugin: String,
        version: Option<i64>,
        data: Credentials,
        fields: Vec<String>,
        environment: &'static str,
        metrics_enabled: Option<bool>,
    ) -> Result<SavedConnection> {
        let key = if data.secrets.is_empty() {
            None
        } else {
            Some(self.keys.get().await?)
        };
        self.edit(Edit::Save {
            metrics_enabled,
            environment,
            plugin,
            version,
            data: Box::new(data),
            key,
            fields,
        })
        .await
    }
    pub async fn delete_connection(&self, id: i64, version: i64) -> Result<()> {
        self.edit(Edit::Delete { i: id, version }).await.map(drop)
    }
    async fn edit(&self, change: Edit) -> Result<SavedConnection> {
        let target = match &change {
            Edit::Save { data, .. } => data.id,
            Edit::Delete { i, .. } => Some(*i),
            Edit::Resolve { id, .. } => Some(*id),
        };
        let _lease = if let Some(id) = target {
            Some(self.pause_collection(id).await?)
        } else {
            None
        };
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Connection(change, tx), rx).await?
    }
    pub async fn test_saved(&self, id: i64) -> Result<Task> {
        let c = self.connection(id).await?;
        self.test(&c.plugin, Some(id), Credential::Normal).await
    }
    pub async fn test_unsaved(&self, plugin: &str, input: ConnectionInput) -> Result<Task> {
        self.test_draft(plugin, input, None).await
    }

    pub async fn test_draft(
        &self,
        plugin: &str,
        input: ConnectionInput,
        id: Option<i64>,
    ) -> Result<Task> {
        if input.environment.is_some() {
            input.environment()?;
        }
        let spec = schema(&self.host, plugin)?;
        let mut source = None;
        let secrets = if let Some(id) = id {
            let mut old = Snapshot::read(&mut *self.readers.acquire().await?, id).await?;
            if old.data.rotation_task.is_some() {
                return Err(TaskError::Pending);
            }
            source = Some((id, old.data.version));
            if old.data.plugin != plugin {
                return Err(TaskError::ConnectionInvalid);
            }
            let mut inherited = Vec::new();
            for row in old.encrypted {
                if !input.secrets.contains_key(row.try_get::<&str, _>("field")?) {
                    inherited.push(row)
                }
            }
            old.encrypted = inherited;
            old.decrypt(&self.keys).await?
        } else {
            Secrets::new()
        };
        let mut data = spec.apply(id, input, secrets)?;
        data.id = None;
        self.test(plugin, None, Credential::Draft(Box::new(data), source))
            .await
    }
    async fn test(&self, plugin: &str, id: Option<i64>, data: Credential) -> Result<Task> {
        let action = &self
            .host
            .clients
            .get(plugin)
            .ok_or(TaskError::Unknown)?
            .plugin
            .manifest
            .connection
            .as_ref()
            .ok_or(TaskError::ConnectionInvalid)?
            .test;
        self.queue(plugin, action, serde_json::json!({}), id, data, None)
            .await
    }
}

impl Store {
    pub async fn edit(&mut self, change: Edit) -> Result<SavedConnection> {
        let mut tx = self.db.begin().await?;
        let (target, event) = match &change {
            Edit::Resolve { id, version, .. } => (Some((*id, *version)), "credential.resolved"),
            Edit::Delete { i, version } => (Some((*i, *version)), "connection.deleted"),
            Edit::Save {
                version: Some(version),
                data,
                ..
            } => (
                Some((data.id.ok_or(TaskError::ConnectionMissing)?, *version)),
                "connection.updated",
            ),
            Edit::Save { version: None, .. } => (None, "connection.created"),
        };
        let existing = if let Some((i, version)) = target {
            let c = summary(
                sqlx::query(&format!("{SELECT} WHERE c.id=?"))
                    .bind(i)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or(TaskError::ConnectionMissing)?,
            )?;
            if c.version != version {
                return Err(TaskError::ConnectionConflict);
            }
            if c.rotation_task.is_some() && !matches!(change, Edit::Resolve { .. }) {
                return Err(TaskError::Pending);
            }
            Some(c)
        } else {
            None
        };
        let (result, fields) = match change {
            Edit::Resolve { id, staged, .. } => {
                idle(&mut tx, id).await?;
                let side = if staged { "staged" } else { "current" };
                let rotation = existing
                    .and_then(|c| c.rotation_task)
                    .ok_or(TaskError::ConnectionConflict)?;
                let state: Option<String> = sqlx::query_scalar(
                    "SELECT state FROM tasks WHERE connection_id=? AND id>? AND credential_test=?
                     ORDER BY id DESC LIMIT 1",
                )
                .bind(id)
                .bind(rotation)
                .bind(side)
                .fetch_optional(&mut *tx)
                .await?;
                if state.as_deref() != Some("succeeded") {
                    return Err(TaskError::Untested);
                }
                choose(&mut tx, id, staged).await?;
                (
                    summary(
                        sqlx::query(&format!("{SELECT} WHERE c.id=?"))
                            .bind(id)
                            .fetch_one(&mut *tx)
                            .await?,
                    )?,
                    vec![],
                )
            }
            Edit::Delete { i, .. } => {
                let tasks = sqlx::query_scalar(
                    "SELECT id FROM tasks WHERE connection_id=? AND state IN ('queued','running')",
                )
                .bind(i)
                .fetch_all(&mut *tx)
                .await?;
                let presets = sqlx::query_scalar("SELECT id FROM presets WHERE connection_id=?")
                    .bind(i)
                    .fetch_all(&mut *tx)
                    .await?;
                if !tasks.is_empty() || !presets.is_empty() {
                    return Err(TaskError::Referenced { tasks, presets });
                }
                // 使用它的计划停止执行，等待用户重新选择。
                sqlx::query(
                    "UPDATE schedules SET connection_name=(SELECT name FROM connections WHERE id=?1),
                     problem=CASE WHEN enabled THEN 'connection_missing' ELSE problem END,next_at=NULL WHERE connection_id=?1",
                )
                .bind(i)
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM connections WHERE id=?")
                    .bind(i)
                    .execute(&mut *tx)
                    .await?;
                (existing.ok_or(TaskError::Storage)?, Vec::new())
            }
            Edit::Save {
                metrics_enabled,
                environment,
                plugin,
                data,
                key,
                fields,
                ..
            } => {
                let taken: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM connections WHERE name=? AND id IS NOT ?)",
                )
                .bind(&data.name)
                .bind(data.id)
                .fetch_one(&mut *tx)
                .await?;
                if taken {
                    return Err(TaskError::ConnectionExists);
                }
                let id = if let Some(c) = existing {
                    sqlx::query(
                        "UPDATE connections SET name=?,config=?,environment=?,metrics_enabled=COALESCE(?,metrics_enabled),version=version+1 WHERE id=?",
                    )
                    .bind(data.name)
                    .bind(data.config.to_string())
                    .bind(environment)
                    .bind(metrics_enabled)
                    .bind(c.id)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query("DELETE FROM connection_secrets WHERE connection_id=?")
                        .bind(c.id)
                        .execute(&mut *tx)
                        .await?;
                    c.id
                } else {
                    sqlx::query(
                        "INSERT INTO connections(name,plugin,config,environment,version,metrics_enabled) VALUES(?,?,?,?,1,?)",
                    )
                    .bind(data.name)
                    .bind(plugin)
                    .bind(data.config.to_string())
                    .bind(environment)
                    .bind(metrics_enabled.unwrap_or(true))
                    .execute(&mut *tx)
                    .await?
                    .last_insert_rowid()
                };
                if let Some(key) = key {
                    let account: String =
                        sqlx::query_scalar("SELECT account FROM master_keys WHERE version=1")
                            .fetch_one(&mut *tx)
                            .await?;
                    sqlx::query(
                        "UPDATE master_keys SET verifier=? WHERE version=1 AND verifier IS NULL",
                    )
                    .bind(crypto::verifier(&key, &account))
                    .execute(&mut *tx)
                    .await?;
                    for (field, value) in data.secrets {
                        let (nonce, bytes) = crypto::encrypt(&key, id, &field, &value)?;
                        sqlx::query(
                            "INSERT INTO connection_secrets(connection_id,field,key_version,nonce,ciphertext)
                             VALUES(?,?,?,?,?)",
                        )
                        .bind(id)
                        .bind(field)
                        .bind(crypto::VERSION)
                        .bind(nonce.to_vec())
                        .bind(bytes)
                        .execute(&mut *tx)
                        .await?;
                    }
                }
                (
                    summary(
                        sqlx::query(&format!("{SELECT} WHERE c.id=?"))
                            .bind(id)
                            .fetch_one(&mut *tx)
                            .await?,
                    )?,
                    fields,
                )
            }
        };
        let record = audit::Record {
            plugin: Some(&result.plugin),
            connection_id: Some(result.id),
            connection_name: Some(&result.name),
            action: None,
            source: None,
        };
        record
            .write(&mut tx, event, &format!("version {}", result.version))
            .await?;
        for field in fields {
            record.write(&mut tx, "secret.changed", &field).await?;
        }
        tx.commit().await?;
        Ok(result)
    }
}

#[derive(Default)]
pub(super) enum Credential {
    #[default]
    Normal,
    Draft(Box<Credentials>, Option<(i64, i64)>),

    Stage {
        version: i64,
        values: Secrets,
        key: Arc<MasterKey>,
        _lease: tokio::sync::OwnedRwLockWriteGuard<()>,
    },
    Probe(i64, bool),
}

async fn idle(db: &mut SqliteConnection, id: i64) -> Result<()> {
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE (connection_id=?1 OR draft_source=?1)
         AND state IN ('queued','running'))",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    if busy {
        return Err(TaskError::ConnectionBusy);
    }
    Ok(())
}

impl Credential {
    // 和入队共用写事务，不能仅凭接口入口读取的快照判断。
    pub(super) async fn check(
        &self,
        db: &mut SqliteConnection,
        id: Option<i64>,
        version: Option<i64>,
    ) -> Result<(Option<&'static str>, Option<i64>)> {
        let source = if let Self::Draft(_, s) = self {
            *s
        } else {
            None
        };
        if let Some(i) = id.or(source.map(|s| s.0)) {
            let (rotation, current): (Option<i64>, i64) =
                sqlx::query_as("SELECT rotation_task,version FROM connections WHERE id=?")
                    .bind(i)
                    .fetch_optional(&mut *db)
                    .await?
                    .ok_or(TaskError::ConnectionMissing)?;
            if source.is_some_and(|s| s.1 != current) {
                return Err(TaskError::ConnectionConflict);
            }
            if let Self::Probe(expected, staged) = self {
                if rotation != Some(*expected) {
                    return Err(TaskError::ConnectionConflict);
                }
                idle(db, i).await?;
                return Ok((Some(if *staged { "staged" } else { "current" }), None));
            }
            if rotation.is_some() {
                return Err(TaskError::Pending);
            }
            if let Self::Stage { version: v, .. } = self {
                if Some(*v) != version {
                    return Err(TaskError::ConnectionConflict);
                }
                idle(db, i).await?;
            }
        }
        Ok((None, source.map(|s| s.0)))
    }
}

impl TaskEngine {
    pub async fn rotate(
        &self,
        id: i64,
        values: Secrets,
        input: Value,
        confirm: Option<Confirmation>,
    ) -> Result<Task> {
        let old = Snapshot::read(&mut *self.readers.acquire().await?, id).await?;
        if old.data.rotation_task.is_some() {
            return Err(TaskError::Pending);
        }
        let plugin = &old.data.plugin;
        let spec = schema(&self.host, plugin)?;
        if values.is_empty()
            || values
                .iter()
                .any(|(k, v)| !spec.sensitive.contains(k) || v.expose().is_empty())
        {
            return Err(invalid("/secrets", "writeOnly"));
        }
        let mut secrets = old.decrypt(&self.keys).await?;
        secrets.extend(values.clone());
        spec.validate(&Credentials {
            id: Some(id),
            name: old.data.name,
            config: old.data.config,
            secrets,
            staged: None,
        })?;
        let action = self
            .host
            .clients
            .get(plugin)
            .ok_or(TaskError::Unknown)?
            .plugin
            .manifest
            .actions
            .iter()
            .find(|a| a.implements.as_deref() == Some("credential.rotate/v1"))
            .ok_or(TaskError::Unknown)?;
        let _pause = self.pause_collection(id).await?;
        self.queue(
            plugin,
            &action.id,
            input,
            Some(id),
            Credential::Stage {
                version: old.data.version,
                values,
                key: self.keys.get().await?,
                _lease: self
                    .views
                    .gates
                    .gate(id)?
                    .try_write_owned()
                    .map_err(|_| TaskError::ConnectionBusy)?,
            },
            confirm,
        )
        .await
    }
    pub async fn probe(&self, id: i64, staged: bool) -> Result<Task> {
        let c = self.connection(id).await?;
        self.test(
            &c.plugin,
            Some(id),
            Credential::Probe(
                c.rotation_task.ok_or(TaskError::ConnectionConflict)?,
                staged,
            ),
        )
        .await
    }
    pub async fn resolve_rotation(
        &self,
        id: i64,
        staged: bool,
        version: Option<i64>,
    ) -> Result<SavedConnection> {
        let version = match version {
            Some(v) => v,
            None => self.connection(id).await?.version,
        };
        self.edit(Edit::Resolve {
            id,
            version,
            staged,
        })
        .await
    }
}

pub(super) async fn stage(
    db: &mut SqliteConnection,
    t: &Task,
    values: &Secrets,
    key: &MasterKey,
) -> Result<()> {
    let id = t
        .summary
        .connection_id
        .ok_or(TaskError::ConnectionMissing)?;
    let account: String = sqlx::query_scalar("SELECT account FROM master_keys WHERE version=1")
        .fetch_one(&mut *db)
        .await?;
    sqlx::query("UPDATE master_keys SET verifier=? WHERE version=1 AND verifier IS NULL")
        .bind(crypto::verifier(key, &account))
        .execute(&mut *db)
        .await?;
    for (field, value) in values {
        let (nonce, bytes) = crypto::encrypt(key, id, field, value)?;
        sqlx::query("INSERT INTO staged_secrets VALUES(?,?,?,?,?)")
            .bind(id)
            .bind(field)
            .bind(crypto::VERSION)
            .bind(nonce.to_vec())
            .bind(bytes)
            .execute(&mut *db)
            .await?;
    }
    sqlx::query("UPDATE connections SET rotation_task=? WHERE id=?")
        .bind(t.summary.id)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

pub(super) async fn choose(db: &mut SqliteConnection, id: i64, staged: bool) -> Result<()> {
    let (plugin, name): (String, String) = sqlx::query_as(
        "UPDATE connections SET rotation_task=NULL,version=version+1
         WHERE id=? AND rotation_task IS NOT NULL RETURNING plugin,name",
    )
    .bind(id)
    .fetch_one(&mut *db)
    .await?;
    let record = audit::Record {
        plugin: Some(&plugin),
        connection_id: Some(id),
        connection_name: Some(&name),
        ..Default::default()
    };
    if staged {
        // 两表使用相同的连接编号、字段名和密钥版本，直接移动密文。
        let fields:Vec<String>=sqlx::query_scalar(
            "INSERT OR REPLACE INTO connection_secrets(connection_id,field,key_version,nonce,ciphertext)
             SELECT connection_id,field,key_version,nonce,ciphertext FROM staged_secrets WHERE connection_id=? RETURNING field"
        ).bind(id).fetch_all(&mut *db).await?;
        if fields.is_empty() {
            return Err(TaskError::Cipher);
        }
        for field in fields {
            record.write(db, "secret.changed", &field).await?;
        }
    }
    sqlx::query("DELETE FROM staged_secrets WHERE connection_id=?")
        .bind(id)
        .execute(&mut *db)
        .await?;
    record
        .write(
            db,
            "credential.selected",
            if staged { "staged" } else { "current" },
        )
        .await?;
    Ok(())
}

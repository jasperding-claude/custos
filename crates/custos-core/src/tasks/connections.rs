use super::*;
use crate::load::ConnectionSchema;
use custos_platform::MasterKey;
use custos_protocol::{Connection as Credentials, Secret, Secrets};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::BTreeMap;

pub type SecretPatch = BTreeMap<String, Option<Secret>>;

#[derive(Serialize)]
pub struct SavedConnection {
    pub environment: String,
    pub id: i64,
    pub name: String,
    pub plugin: String,
    pub version: i64,
    pub config: Value,
    pub secrets: Vec<String>,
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
        environment: &'static str,
        plugin: String,
        version: Option<i64>,
        data: Box<Credentials>,
        key: Option<Arc<MasterKey>>,
        fields: Vec<String>,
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
        environment: row.try_get("environment")?,
        id: row.try_get("id")?,
        plugin: row.try_get("plugin")?,
        name: row.try_get("name")?,
        version: row.try_get("version")?,
        config: serde_json::from_str(row.try_get("config")?)?,
        secrets: serde_json::from_str(row.try_get("fields")?)?,
        last_test: row
            .try_get::<Option<&str>, _>("last_test")?
            .map(serde_json::from_str)
            .transpose()?,
    })
}

const SELECT: &str = "SELECT c.*, (SELECT json_group_array(field ORDER BY field) FROM connection_secrets WHERE connection_id=c.id) fields,
    (SELECT json_object('task_id',t.id,'state',t.state,'at',COALESCE(t.ended_at,t.created_at),
        'current',json(CASE WHEN t.connection_version=c.version THEN 'true' ELSE 'false' END))
     FROM tasks t WHERE t.connection_id=c.id AND t.connection_test ORDER BY t.id DESC LIMIT 1) last_test
    FROM connections c";

pub(super) struct Snapshot {
    pub(super) data: SavedConnection,
    encrypted: Vec<SqliteRow>,
}

impl Snapshot {
    pub fn requires_key(&self) -> bool {
        !self.encrypted.is_empty()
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
        tx.commit().await?;
        Ok(Self { data, encrypted })
    }
    async fn decrypt(&self, keys: &Arc<crypto::Keys>) -> Result<Secrets> {
        let mut secrets = Secrets::new();
        if !self.encrypted.is_empty() {
            let key = keys.get().await?;
            for r in &self.encrypted {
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
    ) -> Result<Credentials> {
        if self.data.plugin != plugin {
            return Err(TaskError::ConnectionInvalid);
        }
        let spec = schema(host, plugin)?;
        let secrets = self.decrypt(keys).await?;
        let data = Credentials {
            id: Some(self.data.id),
            name: self.data.name,
            config: self.data.config,
            secrets,
            staged: None,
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
        let data = schema(&self.host, plugin)?.apply(None, input, Secrets::new())?;
        let fields = data.secrets.keys().cloned().collect();
        self.save(plugin.into(), None, data, fields, environment)
            .await
    }
    pub async fn update_connection(
        &self,
        id: i64,
        version: i64,
        input: ConnectionInput,
    ) -> Result<SavedConnection> {
        let environment = input.environment()?;
        let old = Snapshot::read(&mut *self.readers.acquire().await?, id).await?;
        if old.data.version != version {
            return Err(TaskError::ConnectionConflict);
        }
        let spec = schema(&self.host, &old.data.plugin)?;
        let secrets = old.decrypt(&self.keys).await?;
        let fields = input.secrets.keys().cloned().collect();
        let data = spec.apply(Some(id), input, secrets)?;
        self.save(old.data.plugin, Some(version), data, fields, environment)
            .await
    }
    async fn save(
        &self,
        plugin: String,
        version: Option<i64>,
        data: Credentials,
        fields: Vec<String>,
        environment: &'static str,
    ) -> Result<SavedConnection> {
        let key = if data.secrets.is_empty() {
            None
        } else {
            Some(self.keys.get().await?)
        };
        self.edit(Edit::Save {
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
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Connection(change, tx), rx).await?
    }
    pub async fn test_saved(&self, id: i64) -> Result<Task> {
        let c = self.connection(id).await?;
        self.test(&c.plugin, Some(id), None).await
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
        let secrets = if let Some(id) = id {
            let mut old = Snapshot::read(&mut *self.readers.acquire().await?, id).await?;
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
        self.test(plugin, None, Some(data)).await
    }
    async fn test(&self, plugin: &str, id: Option<i64>, data: Option<Credentials>) -> Result<Task> {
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
            Some(c)
        } else {
            None
        };
        let (result, fields) = match change {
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
                        "UPDATE connections SET name=?,config=?,environment=?,version=version+1 WHERE id=?",
                    )
                    .bind(data.name)
                    .bind(data.config.to_string())
                    .bind(environment)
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
                        "INSERT INTO connections(name,plugin,config,environment,version) VALUES(?,?,?,?,1)",
                    )
                    .bind(data.name)
                    .bind(plugin)
                    .bind(data.config.to_string())
                    .bind(environment)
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

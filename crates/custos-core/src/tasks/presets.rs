//! 已存配置：为任意动作保存命名的输入。核心不解释输入的含义，只按动作的 schema 校验。
use super::*;
use sqlx::{Row, sqlite::SqliteRow};

const NOW: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";
const MAX_NAME: usize = 100;

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PresetSummary {
    pub connection_id: Option<i64>,
    pub id: i64,
    pub name: String,
    pub plugin: String,
    pub action: String,
    /// 每次修改递增，用于发现并发修改。
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Serialize)]
pub struct Preset {
    #[serde(flatten)]
    pub summary: PresetSummary,
    pub input: Value,
}

impl std::fmt::Debug for Preset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preset")
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

/// 经单一写入者执行的修改。
pub(super) enum Change {
    Create {
        name: String,
        plugin: String,
        action: String,
        input: String,
        connection_id: Option<i64>,
    },
    Update {
        id: i64,
        version: i64,
        name: String,
        input: String,
        binding: Option<Option<i64>>,
    },
    Delete {
        id: i64,
        version: i64,
    },
}

fn summary(r: &SqliteRow) -> Result<PresetSummary> {
    Ok(PresetSummary {
        connection_id: r.try_get("connection_id")?,
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        plugin: r.try_get("plugin")?,
        action: r.try_get("action")?,
        version: r.try_get("version")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

fn detail(r: &SqliteRow) -> Result<Preset> {
    Ok(Preset {
        summary: summary(r)?,
        input: serde_json::from_str(r.try_get("input")?)?,
    })
}

pub(super) fn clean_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(TaskError::PresetName);
    }
    Ok(name.into())
}

impl Store {
    /// 返回修改后的配置，删除时返回被删除的内容。
    pub async fn change(&mut self, change: Change) -> Result<Preset> {
        let mut tx = self.db.begin().await?;
        // 先区分不存在与版本不符。写入者只有一个，检查与修改之间不会有其他写入。
        if let Change::Update { id, version, .. } | Change::Delete { id, version } = &change {
            let current: i64 = sqlx::query_scalar("SELECT version FROM presets WHERE id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(TaskError::PresetNotFound)?;
            if current != *version {
                return Err(TaskError::PresetConflict);
            }
        }
        let taken =
            match &change {
                Change::Create {
                    name,
                    plugin,
                    action,
                    ..
                } => sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM presets WHERE name=? AND plugin=? AND action=?)",
                )
                .bind(name)
                .bind(plugin)
                .bind(action)
                .fetch_one(&mut *tx)
                .await?,
                Change::Update { id, name, .. } => {
                    sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM presets a JOIN presets b
                     ON a.plugin=b.plugin AND a.action=b.action
                     WHERE b.id=?1 AND a.id<>?1 AND a.name=?2)",
                    )
                    .bind(id)
                    .bind(name)
                    .fetch_one(&mut *tx)
                    .await?
                }
                Change::Delete { .. } => false,
            };
        if taken {
            return Err(TaskError::PresetExists);
        }
        let deleting = matches!(change, Change::Delete { .. });
        let row = match change {
            Change::Create {
                name,
                plugin,
                action,
                input,
                connection_id,
            } => {
                connections::reference(&mut tx, &plugin, connection_id).await?;
                let sql = format!(
                    "INSERT INTO presets(name,plugin,action,input,connection_id,version,created_at,updated_at)
                     VALUES(?,?,?,?,?,1,{NOW},{NOW}) RETURNING *"
                );
                sqlx::query(&sql)
                    .bind(name)
                    .bind(plugin)
                    .bind(action)
                    .bind(input)
                    .bind(connection_id)
                    .fetch_one(&mut *tx)
                    .await?
            }
            Change::Update {
                id,
                name,
                input,
                binding,
                ..
            } => {
                let (plugin, previous): (String, Option<i64>) =
                    sqlx::query_as("SELECT plugin,connection_id FROM presets WHERE id=?")
                        .bind(id)
                        .fetch_one(&mut *tx)
                        .await?;
                let connection_id = binding.unwrap_or(previous);
                connections::reference(&mut tx, &plugin, connection_id).await?;
                let sql = format!(
                    "UPDATE presets SET name=?,input=?,connection_id=?,version=version+1,updated_at={NOW}
                     WHERE id=? RETURNING *"
                );
                sqlx::query(&sql)
                    .bind(name)
                    .bind(input)
                    .bind(connection_id)
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?
            }
            Change::Delete { id, .. } => {
                sqlx::query("DELETE FROM presets WHERE id=? RETURNING *")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?
            }
        };
        let preset = detail(&row)?;
        if deleting {
            let p = &preset.summary;
            let connection = connections::reference(&mut tx, &p.plugin, p.connection_id).await?;
            audit::Record {
                plugin: Some(&p.plugin),
                action: Some(&p.action),
                connection_id: p.connection_id,
                connection_name: connection.as_ref().map(|c| c.0.as_str()),
                source: None,
            }
            .write(&mut tx, "preset.deleted", &format!("preset {}", p.id))
            .await?;
        }
        tx.commit().await?;
        Ok(preset)
    }
}

impl TaskEngine {
    /// 按插件、动作和名称排序。不读取输入内容。
    pub async fn presets(&self) -> Result<Vec<PresetSummary>> {
        sqlx::query(
            "SELECT id,connection_id,name,plugin,action,version,created_at,updated_at FROM presets
             ORDER BY plugin,action,name",
        )
        .fetch_all(&self.readers)
        .await?
        .iter()
        .map(summary)
        .collect()
    }

    pub async fn preset(&self, id: i64) -> Result<Preset> {
        let row = sqlx::query("SELECT * FROM presets WHERE id=?")
            .bind(id)
            .fetch_optional(&self.readers)
            .await?
            .ok_or(TaskError::PresetNotFound)?;
        detail(&row)
    }

    /// 输入以明文持久化，请勿传入敏感值。
    pub async fn create_preset(
        &self,
        name: &str,
        plugin: &str,
        action: &str,
        input: Value,
    ) -> Result<Preset> {
        self.create_bound_preset(name, plugin, action, input, None)
            .await
    }
    pub async fn create_bound_preset(
        &self,
        name: &str,
        plugin: &str,
        action: &str,
        input: Value,
        connection_id: Option<i64>,
    ) -> Result<Preset> {
        let name = clean_name(name)?;
        let (_, params) = self.validate(plugin, action, input).await?;
        if connection_id.is_some() && !connections::needed(&self.host, plugin, action) {
            return Err(TaskError::ConnectionInvalid);
        }
        self.change(Change::Create {
            connection_id,
            name,
            plugin: plugin.into(),
            action: action.into(),
            input: params.input.to_string(),
        })
        .await
    }

    /// `version` 须为调用方读取时的版本，不符时返回 `PresetConflict`。
    pub async fn update_preset(
        &self,
        id: i64,
        version: i64,
        name: &str,
        input: Value,
    ) -> Result<Preset> {
        self.patch_preset(id, version, name, input, None).await
    }

    /// 外层 None 表示未提供字段，内层 None 表示显式解除绑定。
    pub async fn patch_preset(
        &self,
        id: i64,
        version: i64,
        name: &str,
        input: Value,
        binding: Option<Option<i64>>,
    ) -> Result<Preset> {
        let name = clean_name(name)?;
        let current = self.preset(id).await?.summary;
        let (_, params) = self
            .validate(&current.plugin, &current.action, input)
            .await?;
        if binding.flatten().is_some()
            && !connections::needed(&self.host, &current.plugin, &current.action)
        {
            return Err(TaskError::ConnectionInvalid);
        }
        self.change(Change::Update {
            binding,
            id,
            version,
            name,
            input: params.input.to_string(),
        })
        .await
    }

    pub async fn delete_preset(&self, id: i64, version: i64) -> Result<()> {
        self.change(Change::Delete { id, version }).await.map(drop)
    }

    async fn change(&self, change: Change) -> Result<Preset> {
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Preset(Box::new(change), tx), rx)
            .await?
    }
}

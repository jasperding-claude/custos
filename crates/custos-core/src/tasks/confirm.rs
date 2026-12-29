use super::*;
use sqlx::{Row, SqliteConnection};

pub struct Confirmation {
    pub name: Option<String>,
    pub preview_task: Option<i64>,
}

// 保留十进制原文，比较符号、有效数字和指数，避免把大整数转为浮点数。
fn decimal(n: &serde_json::Number) -> Option<(bool, String, i64)> {
    let s = n.as_str();
    let (mantissa, exp) = match s.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i64>().ok()?),
        None => (s, 0),
    };
    let digits = mantissa.trim_start_matches('-').replace('.', "");
    let significant = digits.trim_matches('0');
    if significant.is_empty() {
        return Some((false, String::new(), 0));
    }
    let fractional = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
    let trailing = digits.len() - digits.trim_end_matches('0').len();
    Some((
        s.starts_with('-'),
        significant.to_owned(),
        exp.checked_add(trailing as i64 - fractional as i64)?,
    ))
}

pub(super) fn equivalent(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x == y || decimal(x).is_some_and(|n| Some(n) == decimal(y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| equivalent(v, w)))
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| equivalent(v, w))
        }
        _ => a == b,
    }
}

impl Submission {
    pub(super) async fn check(
        &self,
        db: &mut SqliteConnection,
        name: Option<&str>,
        version: Option<i64>,
        clock: &Clock,
    ) -> Result<Option<i64>> {
        use TaskError::ConfirmationRequired as Missing;
        if self.risk != Risk::Dangerous {
            return Ok(None);
        }
        let confirm = self.confirm.as_ref().ok_or(Missing("confirm"))?;
        if confirm.name.as_deref() != Some(name.unwrap_or(&self.title)) {
            return Err(Missing("name"));
        }
        let id = confirm.preview_task.ok_or(Missing("preview_task"))?;
        let row = sqlx::query(
            "SELECT t.*,p.tick FROM tasks t LEFT JOIN preview_times p ON p.id=t.id WHERE t.id=?",
        )
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Missing("preview_task"))?;
        if row.try_get::<&str, _>("state")? != "succeeded" {
            return Err(Missing("preview_state"));
        }
        if row.try_get::<&str, _>("plugin")? != self.plugin {
            return Err(Missing("preview_plugin"));
        }
        if row.try_get::<&str, _>("plugin_version")? != self.version {
            return Err(Missing("preview_plugin_version"));
        }
        if row.try_get::<Option<&str>, _>("risk")? != Some("safe")
            || Some(row.try_get::<&str, _>("action")?) != self.preview.as_deref()
        {
            return Err(Missing("preview_action"));
        }
        if row.try_get::<Option<i64>, _>("connection_id")? != self.connection_id
            || row.try_get::<bool, _>("transient")?
        {
            return Err(Missing("preview_connection"));
        }
        if row.try_get::<Option<i64>, _>("connection_version")? != version {
            return Err(Missing("preview_connection_version"));
        }
        if !equivalent(&serde_json::from_str(row.try_get("input")?)?, &self.input) {
            return Err(Missing("preview_input"));
        }
        if row.try_get::<Option<i64>, _>("preview_used_by")?.is_some() {
            return Err(Missing("preview_used"));
        }
        // 墙钟向前跳或倒退到完成前均拒绝；单调钟限制实际时长，重启后须重新预览。
        let (now, tick) = clock();
        let valid = |now: i64, then: Option<i64>| {
            then.is_some_and(|t| (0..=TTL).contains(&now.saturating_sub(t)))
        };
        if !valid(now, row.try_get("ended_at")?) || !valid(tick, row.try_get("tick")?) {
            return Err(Missing("preview_expired"));
        }
        Ok(Some(id))
    }
}
pub(super) const TTL: i64 = 600_000;

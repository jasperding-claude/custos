use super::{
    Db, Fault, Result,
    client::{QUERY, text},
    item,
};
use custos_plugin_sdk::Context;
use serde_json::{Value, json};

async fn policy(db: &mut Db) -> Result<String> {
    let mut rules = Vec::new();
    let sql = "SHOW GLOBAL VARIABLES WHERE Variable_name LIKE 'validate_password%'
        OR Variable_name IN ('password_history','password_reuse_interval','password_require_current')";
    for row in db.rows(sql, (), QUERY).await? {
        if let (Some(k), Some(v)) = (text(&row, 0), text(&row, 1)) {
            rules.push(format!("{k}={v}"));
        }
    }
    Ok(if rules.is_empty() {
        "未查到公开策略，以服务端校验为准".into()
    } else {
        rules.join("，")
    })
}

pub async fn run(ctx: &Context, db: &mut Db, name: &str, input: &Value) -> Result {
    let (discard, retain, dual) = check_support(db, name, input).await?;
    let account = db
        .one("SELECT CURRENT_USER()")
        .await?
        .ok_or_else(|| Fault::new("account", "无法读取登录账号"))?;
    let user = ctx
        .connection()
        .and_then(|c| c.config["user"].as_str())
        .ok_or_else(|| Fault::new("invalid_input", "缺少用户名"))?;
    let (accounts, plugin) = account_plugin(db, user, &account).await?;
    let suffix = if retain {
        " RETAIN CURRENT PASSWORD"
    } else {
        ""
    };
    let prefix = "ALTER USER CURRENT_USER() IDENTIFIED BY ";
    const DISCARD: &str = "ALTER USER CURRENT_USER() DISCARD OLD PASSWORD";
    let rules = policy(db).await?;
    if name.ends_with("_preview") {
        let sessions = db
            .rows(
                "SELECT CONCAT(ID,' · ',HOST) FROM information_schema.PROCESSLIST
             WHERE BINARY USER=? AND ID<>CONNECTION_ID() ORDER BY ID",
                (user,),
                QUERY,
            )
            .await?
            .iter()
            .filter_map(|r| text(r, 0))
            .collect::<Vec<_>>();
        let status = if db.number >= (8, 0, 22) {
            "SHOW REPLICA STATUS"
        } else {
            "SHOW SLAVE STATUS"
        };
        let replication = match db.rows(status, (), QUERY).await {
            Ok(rows) if !rows.is_empty() => {
                "当前实例配置了上游复制，请在主库修改。变更可能同步到下游从库。"
            }
            Err(e) if e.denied() => "无权查询复制状态。若启用复制，变更可能同步到从库。",
            Err(e) => return Err(e),
            _ => "如启用复制，变更可能同步到从库。",
        };
        let impact = if discard {
            "将清除副密码。请先确认此连接与业务程序都已切换至主密码，否则重连将失败。"
        } else if retain {
            "保留当前密码作为副密码，原有副密码会失效。切换后请清除旧密码。"
        } else {
            "旧密码失效后，仍使用它的程序重连将失败，业务可能中断。"
        };
        let command = if discard {
            format!("{DISCARD};")
        } else {
            format!("{prefix}'<新密码>'{suffix};")
        };
        return Ok(json!({"command":command,"items":[
            item("目标",format!("{account} · {plugin}")),
            item("同名账号",accounts.join("、")),
            item("同名会话及来源",if sessions.is_empty(){"未发现其他可见会话".to_string()}else{sessions.join("、")}),
            item("影响",format!("现有会话不会主动断开。{impact}请同步更新其他来源的应用和连接。")),
            item("复制",replication),
            item("传输",if db.encrypted{"TLS 加密"}else{"未加密，密码会在网络中明文传输，请确认网络可信"}),
            item("双密码",if dual{"支持（需相应权限）"}else{"不支持"}),
            item("密码策略",rules),
            item("日志风险","请确认服务端未开启 log-raw，审计和代理未记录原始语句。")
        ]}));
    }
    if discard {
        db.alter(DISCARD, &rules).await?;
        return Ok(json!({"items":[item("已清除旧密码",account)]}));
    }
    let password = ctx
        .connection()
        .and_then(|c| c.staged.as_ref())
        .and_then(|s| s.get("password"))
        .map(|v| v.expose().as_str())
        .filter(|p| !p.is_empty() && !p.contains('\0'))
        .ok_or_else(|| Fault::new("invalid_input", "缺少有效的暂存密码"))?;
    db.rows("SET SESSION sql_mode='NO_BACKSLASH_ESCAPES'", (), QUERY)
        .await?;
    let statement = |current: Option<&str>| {
        let mut sql = custos_protocol::Secret::new(prefix.to_owned());
        literal(sql.expose_mut(), password);
        if let Some(value) = current {
            sql.expose_mut().push_str(" REPLACE ");
            literal(sql.expose_mut(), value);
        }
        sql.expose_mut().push_str(suffix);
        sql
    };
    match db.alter(statement(None).expose(), &rules).await {
        Err(e) if e.reason == "current_required" => {
            let current = ctx
                .connection()
                .and_then(|c| c.secrets.get("password"))
                .map_or("", |v| v.expose().as_str());
            db.alter(statement(Some(current)).expose(), &rules).await?;
        }
        result => result?,
    }
    db.verify_password(password, &account).await?;
    Ok(
        json!({"items":[item("新密码已重新登录验证",account),item("保留旧密码",if retain{"是"}else{"否"})]}),
    )
}

fn literal(sql: &mut String, value: &str) {
    sql.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            sql.push(ch);
        }
        sql.push(ch);
    }
    sql.push('\'');
}

async fn account_plugin(
    db: &mut Db,
    user: &str,
    account: &str,
) -> Result<(Vec<String>, &'static str)> {
    let mut accounts = vec![];
    let mut auth = None;
    match db
        .rows(
            "SELECT CONCAT(User,'@',Host),plugin FROM mysql.user WHERE BINARY User=? ORDER BY Host",
            (user,),
            QUERY,
        )
        .await
    {
        Ok(rows) => {
            for row in rows {
                if let Some(id) = text(&row, 0) {
                    if id == account {
                        auth = text(&row, 1)
                    }
                    accounts.push(id);
                }
            }
        }
        Err(e) if e.denied() => {
            accounts.push("无权查看".to_owned());
            let rows = db
                .rows("SHOW CREATE USER CURRENT_USER()", (), QUERY)
                .await?;
            auth = rows.first().and_then(|r| text(r, 0)).and_then(|ddl| {
                let (_, tail) = ddl.rsplit_once(" IDENTIFIED WITH ")?;
                Some(
                    tail.split_ascii_whitespace()
                        .next()?
                        .trim_matches(['\'', '`'])
                        .to_owned(),
                )
            });
        }
        Err(e) => return Err(e),
    }
    let plugin = match auth.as_deref() {
        Some("mysql_native_password") => "mysql_native_password",
        Some("caching_sha2_password") => "caching_sha2_password",
        _ => {
            return Err(Fault::new(
                "account",
                "无法核实当前账号或认证方式不受支持，已停止",
            ));
        }
    };

    Ok((accounts, plugin))
}

async fn check_support(db: &mut Db, name: &str, input: &Value) -> Result<(bool, bool, bool)> {
    if db.maria || db.number < (5, 7, 6) {
        return Err(Fault::new("unsupported", "仅支持 MySQL 5.7.6 及以上版本"));
    }
    let dual = db.number >= (8, 0, 14);
    let discard = name.starts_with("discard_");
    let retain = input["retain"] == true;
    if (discard || retain) && !dual {
        return Err(Fault::new(
            "unsupported",
            "双密码需要 MySQL 8.0.14 或更高版本",
        ));
    }
    if db.one("SELECT @@GLOBAL.read_only").await?.as_deref() != Some("0") {
        return Err(Fault::new(
            "read_only",
            "实例只读，请在可写主库修改，勿在只读从库执行",
        ));
    }

    Ok((discard, retain, dual))
}

use super::{
    Result,
    client::{Db, Fault, QUERY, Tls, count, named, text},
    duration, item,
};
use custos_protocol::LogLevel;
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::time::{Duration, Instant};

/// 库较多或表较多的实例统计较慢，单独放宽时限。
const SIZES: Duration = Duration::from_secs(30);
const MAX_DATABASES: usize = 20;

fn encryption(db: &Db, cipher: Option<String>) -> String {
    let cipher = cipher.unwrap_or_default();
    match (db.encrypted, db.mode) {
        (false, Tls::Preferred) => {
            "未加密：服务端不支持 TLS，已退回明文，数据可能被窃听或篡改".into()
        }
        (false, _) => "未加密：数据可能被窃听或篡改".into(),
        (true, Tls::Verify) => format!("已加密，证书和主机名校验通过（{cipher}）"),
        (true, _) => format!("已加密，但未校验服务端身份（{cipher}）"),
    }
}

async fn cipher(db: &mut Db) -> Result<Option<String>> {
    let rows = db
        .rows(
            "SHOW SESSION STATUS WHERE Variable_name IN ('Ssl_version','Ssl_cipher')",
            (),
            QUERY,
        )
        .await?;
    let parts: Vec<_> = rows
        .iter()
        .rev()
        .filter_map(|r| text(r, 1))
        .filter(|s| !s.is_empty())
        .collect();
    Ok((!parts.is_empty()).then(|| parts.join(" ")))
}

pub async fn test(db: &mut Db) -> Result {
    let who = db
        .rows(
            "SELECT CURRENT_USER(), USER(), @@version_comment",
            (),
            QUERY,
        )
        .await?;
    let who = who
        .first()
        .ok_or_else(|| Fault::new("protocol", "服务端没有返回账号信息"))?;
    let cipher = cipher(db).await?;
    // 服务端声称的状态须与客户端一致，否则不能告诉用户已加密。
    if db.encrypted && cipher.is_none() {
        return Err(Fault::new("tls_failed", "无法确认连接已加密"));
    }
    let mut times = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        db.one("SELECT 1").await?;
        times.push(start.elapsed());
    }
    times.sort();
    let latency = times.get(1).copied().unwrap_or_default().as_secs_f64() * 1000.;
    Ok(json!({"items":[
        item("结果", "连接成功"),
        item("版本", format!("{}（{}）", db.version, text(who, 2).unwrap_or_default().trim_matches(['(', ')']))),
        item("登录账号", text(who, 1)),
        item("匹配的权限账号", text(who, 0)),
        item("加密", encryption(db, cipher)),
        item("登录用时", format!("{} 毫秒", db.login.as_millis())),
        item("查询延迟", format!("{latency:.1} 毫秒")),
    ]}))
}

fn size(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if n < 1024. {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{n:.1} {unit}")
            };
        }
        n /= 1024.;
    }
    format!("{n:.1} TiB")
}

pub async fn overview(db: &mut Db, live: bool) -> Result {
    let mut metrics = Vec::new();
    let mut items = vec![item("版本", db.version.clone())];
    let parts = collect(live, db, &mut metrics).await;
    for (label, need, result) in parts {
        match result {
            Ok(list) => items.extend(list),
            Err(e) => {
                let mut why = e.message;
                if e.reason == "permission_denied" && !need.is_empty() {
                    why = format!("{why}，需要 {need} 权限");
                }
                db.log(LogLevel::Warn, format!("{label}：{why}")).await;
                items.push(item(label, format!("无法获取：{why}")));
            }
        }
    }
    Ok(json!({"items":items,"metrics":metrics}))
}

trait Sections {
    async fn query(
        &mut self,
        part: usize,
        reopen: bool,
        metrics: &mut Vec<Value>,
    ) -> Result<Vec<Value>>;
}
impl Sections for Db {
    async fn query(
        &mut self,
        part: usize,
        reopen: bool,
        metrics: &mut Vec<Value>,
    ) -> Result<Vec<Value>> {
        if reopen {
            self.reopen().await?;
        }
        match part {
            0 => status(self, metrics).await,
            1 => replication(self).await,
            _ => databases(self).await,
        }
    }
}

// 任务逐项收集，单项超时后换连接继续。实时视图由缓存层负责统计和断线重连。
async fn collect(
    live: bool,
    db: &mut impl Sections,
    metrics: &mut Vec<Value>,
) -> Vec<(&'static str, &'static str, Result<Vec<Value>>)> {
    let mut parts = Vec::new();
    let mut reopen = false;
    for (part, (label, need)) in [
        ("运行状态", ""),
        ("复制状态", "REPLICATION CLIENT"),
        ("数据库", ""),
    ]
    .into_iter()
    .enumerate()
    .take(if live { 2 } else { 3 })
    {
        let result = db.query(part, reopen, metrics).await;
        reopen = !live
            && result
                .as_ref()
                .is_err_and(|e| matches!(e.reason, "timeout" | "connect_timeout" | "disconnected"));
        parts.push((label, need, result));
    }
    parts
}

#[tokio::test]
async fn timeout_does_not_skip_remaining_parts() {
    struct Slow;
    impl Sections for Slow {
        async fn query(
            &mut self,
            part: usize,
            reopen: bool,
            _: &mut Vec<Value>,
        ) -> Result<Vec<Value>> {
            assert_eq!(reopen, part == 1);
            if part == 0 {
                Err(Fault::timeout())
            } else {
                Ok(vec![json!(part)])
            }
        }
    }
    let parts = collect(false, &mut Slow, &mut Vec::new()).await;
    assert!(parts[0].2.is_err());
    assert_eq!(parts[1].2.as_ref().ok(), Some(&vec![json!(1)]));
    assert_eq!(parts[2].2.as_ref().ok(), Some(&vec![json!(2)]));
}

async fn status(db: &mut Db, metrics: &mut Vec<Value>) -> Result<Vec<Value>> {
    let mut map = HashMap::new();
    for sql in [
        "SHOW GLOBAL STATUS WHERE Variable_name IN ('Uptime','Threads_connected','Threads_running',\
         'Max_used_connections','Innodb_buffer_pool_reads','Innodb_buffer_pool_read_requests')",
        "SHOW GLOBAL VARIABLES WHERE Variable_name IN ('max_connections','innodb_buffer_pool_size',\
         'read_only','character_set_server')",
    ] {
        for r in db.rows(sql, (), QUERY).await? {
            if let (Some(k), Some(v)) = (text(&r, 0), text(&r, 1)) {
                map.insert(k.to_lowercase(), v);
            }
        }
    }
    let number = |k: &str| map.get(k).and_then(|v| v.parse::<u64>().ok());
    let shown = |k: &str| map.get(k).map_or("未知", String::as_str);
    let connected = number("threads_connected").zip(number("max_connections"));
    if let Some((n, max)) = connected {
        metrics.push(json!({"title":"连接数","value":n,"unit":format!("/ {max}"),"tone":if n*5>max*4{"warn"}else{"ok"}}));
    }
    if let Some(n) = number("threads_running") {
        metrics.push(json!({"title":"正在执行","value":n,"unit":"个"}));
    }
    Ok(vec![
        item("运行时长", number("uptime").map_or("未知".into(), duration)),
        item(
            "连接数",
            connected.map_or("未知".into(), |(n, max)| {
                format!(
                    "{n} / {max}（{:.0}%），历史最高 {}",
                    n as f64 * 100. / max.max(1) as f64,
                    shown("max_used_connections")
                )
            }),
        ),
        item("正在执行的线程", shown("threads_running")),
        item(
            "缓冲池大小",
            number("innodb_buffer_pool_size").map_or("未知".into(), size),
        ),
        item(
            "缓冲池命中率",
            hit_rate(
                number("innodb_buffer_pool_reads"),
                number("innodb_buffer_pool_read_requests"),
            ),
        ),
        item(
            "只读",
            if matches!(shown("read_only"), "ON" | "1") {
                "是"
            } else {
                "否"
            },
        ),
        item("默认字符集", shown("character_set_server")),
    ])
}

fn hit_rate(reads: Option<u64>, requests: Option<u64>) -> String {
    match reads.zip(requests) {
        Some((reads, requests)) if requests > 0 => format!(
            "{:.2}%（自启动以来）",
            (1. - reads as f64 / requests as f64).max(0.) * 100.
        ),
        Some(_) => "暂无数据".into(),
        None => "未知".into(),
    }
}

async fn replication(db: &mut Db) -> Result<Vec<Value>> {
    // 8.0.22 起改名，8.4 移除了旧语句。
    let modern = !db.maria && db.number >= (8, 0, 22);
    let sql = if modern {
        "SHOW REPLICA STATUS"
    } else {
        "SHOW SLAVE STATUS"
    };
    let rows = db.rows(sql, (), QUERY).await?;
    if rows.is_empty() {
        return Ok(vec![item("复制状态", "未配置为从库")]);
    }
    Ok(rows
        .iter()
        .map(|r| {
            let get = |a: &str, b: &str| named(r, &[a, b]).unwrap_or_default();
            let channel = named(r, &["Channel_Name"]).filter(|c| !c.is_empty());
            let label = channel.map_or("复制状态".into(), |c| format!("复制状态（{c}）"));
            let delay = named(r, &["Seconds_Behind_Source", "Seconds_Behind_Master"])
                .and_then(|s| s.parse().ok())
                .map_or("未知".into(), duration);
            let mut value = format!(
                "主库 {}，接收线程 {}，执行线程 {}，延迟 {delay}",
                get("Source_Host", "Master_Host"),
                get("Replica_IO_Running", "Slave_IO_Running"),
                get("Replica_SQL_Running", "Slave_SQL_Running"),
            );
            // 错误原文可能含数据，只给出编号。
            for key in ["Last_IO_Errno", "Last_SQL_Errno"] {
                if let Some(n) = named(r, &[key]).filter(|n| n != "0") {
                    value += &format!("，{key} {n}");
                }
            }
            item(&label, value)
        })
        .collect())
}

pub async fn databases(db: &mut Db) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT s.schema_name, COALESCE(SUM(t.data_length+t.index_length),0) bytes, COUNT(t.table_name)
         FROM information_schema.schemata s
         LEFT JOIN information_schema.tables t
           ON t.table_schema=s.schema_name AND t.table_type='BASE TABLE'
         WHERE s.schema_name NOT IN ('mysql','sys','information_schema','performance_schema')
         GROUP BY s.schema_name ORDER BY bytes DESC, s.schema_name LIMIT {}",
        MAX_DATABASES + 1
    );
    let rows = db.rows(&sql, (), SIZES).await?;
    if rows.is_empty() {
        return Ok(vec![item("数据库", "没有该账号可见的业务库")]);
    }
    let mut items: Vec<_> = rows
        .iter()
        .take(MAX_DATABASES)
        .map(|r| {
            item(
                &format!("数据库 {}", text(r, 0).unwrap_or_default()),
                format!(
                    "约 {}，{} 张表",
                    size(count(r, 1).unwrap_or(0)),
                    count(r, 2).unwrap_or(0)
                ),
            )
        })
        .collect();
    let mut note = "数据库大小为统计信息的估算值，只包含该账号有权限的库".to_owned();
    if rows.len() > MAX_DATABASES {
        note += &format!("，只列出最大的 {MAX_DATABASES} 个");
    }
    items.push(item("说明", note));
    Ok(items)
}

#[test]
fn readable_values() {
    assert_eq!(size(0), "0 B");
    assert_eq!(size(1536), "1.5 KiB");
    assert_eq!(size(5 << 40), "5.0 TiB");
    assert_eq!(hit_rate(Some(1), Some(100)), "99.00%（自启动以来）");
    assert_eq!(hit_rate(Some(0), Some(0)), "暂无数据");
}

//! 备份与导出。调用官方 mysqldump，边传输边压缩和计算校验值。
use super::{Result, item};
use crate::{
    client::{Db, Fault, QUERY, count, named, text},
    grants::Grants,
    scan::{Event, Scanner},
    tools::{self, Tool},
};
use custos_plugin_sdk::Context;
use custos_protocol::LogLevel;
use mysql_async::{Params, Value as Field};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Write},
    path::PathBuf,
    process::ExitStatus,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Child,
    sync::mpsc,
    time::{Duration, Instant, timeout},
};

const CATALOG: Duration = Duration::from_secs(60);
const CHUNK: usize = 256 * 1024;
/// 长时间没有任何数据，通常是网络已断开而对端没有通知。
const STALL: Duration = Duration::from_secs(2 * 3600);
/// 协议限制单条消息为 4 MiB，表过多时不在摘要中逐个列出。
const SUMMARY: usize = 1536 * 1024;

#[derive(Default)]
struct Database {
    charset: String,
    collation: String,
    tables: BTreeMap<String, Table>,
    views: u64,
    triggers: u64,
    routines: u64,
    events: u64,
}

#[derive(Default)]
struct Table {
    engine: String,
    estimate: u64,
    bytes: u64,
    seen: bool,
    rows: Option<u64>,
}

struct Plan {
    databases: BTreeMap<String, Database>,
    /// 导出时为所选的表，备份时为空。
    tables: Vec<String>,
    structure: bool,
    data: bool,
    lock: bool,
    /// 视图、触发器等的所有者账号，恢复时须存在。
    definers: BTreeSet<String>,
    binlog: Option<Value>,
    notes: Vec<String>,
}

pub fn invalid(message: impl Into<String>) -> Fault {
    Fault::new("invalid_input", message)
}

pub fn denied(message: impl Into<String>) -> Fault {
    Fault::new("permission_denied", message)
}

fn list(input: &Value) -> Vec<String> {
    let items = input.as_array().into_iter().flatten();
    let mut names: Vec<_> = items.filter_map(Value::as_str).map(str::to_owned).collect();
    names.sort();
    names.dedup();
    names
}

pub fn sample(names: &[String]) -> String {
    let shown = names
        .iter()
        .take(10)
        .cloned()
        .collect::<Vec<_>>()
        .join("、");
    match names.len() {
        n if n > 10 => format!("{shown} 等 {n} 个"),
        _ => shown,
    }
}

pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB"] {
        if value < 1024.0 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.2} GiB")
}

pub const SYSTEM: [&str; 4] = ["information_schema", "performance_schema", "sys", "ndbinfo"];

impl Plan {
    /// 核对对象存在、权限足够，并记录备份前的状态。
    async fn new(db: &mut Db, name: &str, input: &Value) -> Result<Self> {
        let all: Vec<_> = db
            .rows("SHOW DATABASES", (), QUERY)
            .await?
            .iter()
            .filter_map(|r| text(r, 0))
            .collect();
        let export = name == "export";
        let content = input["content"].as_str().unwrap_or("all");
        let grants = Grants::load(db).await?;
        let mut wanted = if export {
            vec![input["database"].as_str().unwrap_or_default().to_owned()]
        } else {
            list(&input["databases"])
        };
        if let Some(bad) = wanted
            .iter()
            .find(|n| SYSTEM.iter().any(|s| s.eq_ignore_ascii_case(n)))
        {
            return Err(invalid(format!("{bad} 由服务端自动生成，不能备份")));
        }
        if let Some(missing) = wanted.iter().find(|n| !all.contains(n)) {
            return Err(invalid(format!(
                "数据库 {missing} 不存在，或当前账号看不到它"
            )));
        }
        if wanted.is_empty() {
            // 看不到的库不会出现在列表中，不能当作已备份全部。
            if !grants.global("SHOW DATABASES") && !grants.global("SELECT") {
                return Err(denied(
                    "当前账号没有 SHOW DATABASES 权限，无法确认是否列出了全部数据库。请授权，或明确选择要备份的库",
                ));
            }
            wanted = all
                .iter()
                .filter(|n| *n != "mysql" && !SYSTEM.contains(&n.to_lowercase().as_str()))
                .cloned()
                .collect();
        }
        if !export && input["include_mysql"] == true && !wanted.iter().any(|n| n == "mysql") {
            wanted.push("mysql".into());
        }
        if wanted.is_empty() {
            return Err(invalid("没有可以备份的业务数据库"));
        }
        let mut plan = Self {
            databases: wanted
                .into_iter()
                .map(|n| (n, Database::default()))
                .collect(),
            tables: if export {
                list(&input["tables"])
            } else {
                vec![]
            },
            structure: content != "data",
            data: content != "structure",
            lock: false,
            definers: BTreeSet::new(),
            binlog: None,
            notes: vec![],
        };
        plan.catalog(db).await?;
        plan.permissions(&grants)?;
        if !export {
            plan.routines(db).await?;
        }
        plan.engines(db, input, &grants).await?;
        // 仅供参考：读取时尚未开始备份的事务。
        let sql = if db.number >= (8, 2, 0) {
            "SHOW BINARY LOG STATUS"
        } else {
            "SHOW MASTER STATUS"
        };
        match db.rows(sql, (), QUERY).await {
            Ok(rows) => {
                plan.binlog = rows.first().and_then(|r| {
                    Some(json!({"file":named(r,&["File"])?,"position":named(r,&["Position"])?}))
                });
            }
            Err(e) if e.denied() || e.reason == "server_error" => (),
            Err(e) => return Err(e),
        }
        Ok(plan)
    }

    fn names(&self) -> (String, Params) {
        let marks = vec!["?"; self.databases.len()].join(",");
        let values = self.databases.keys();
        (
            marks,
            Params::Positional(values.map(|n| Field::from(n.as_str())).collect()),
        )
    }

    async fn catalog(&mut self, db: &mut Db) -> Result<()> {
        let (marks, params) = self.names();
        let rows = db
            .rows(
                &format!("SELECT schema_name,default_character_set_name,default_collation_name FROM information_schema.schemata WHERE schema_name IN ({marks})"),
                params.clone(),
                CATALOG,
            )
            .await?;
        for r in &rows {
            if let Some(d) = text(r, 0).and_then(|n| self.databases.get_mut(&n)) {
                d.charset = text(r, 1).unwrap_or_default();
                d.collation = text(r, 2).unwrap_or_default();
            }
        }
        let rows = db
            .rows(
                &format!("SELECT table_schema,table_name,table_type,engine,table_rows,data_length FROM information_schema.tables WHERE table_schema IN ({marks})"),
                params.clone(),
                CATALOG,
            )
            .await?;
        let mut selected = self.tables.clone();
        for r in &rows {
            let (Some(schema), Some(table)) = (text(r, 0), text(r, 1)) else {
                continue;
            };
            if !self.tables.is_empty() {
                let Some(i) = selected.iter().position(|t| *t == table) else {
                    continue;
                };
                selected.swap_remove(i);
            }
            let Some(d) = self.databases.get_mut(&schema) else {
                continue;
            };
            if text(r, 2).as_deref() != Some("BASE TABLE") {
                d.views += 1;
                continue;
            }
            d.tables.insert(
                table,
                Table {
                    engine: text(r, 3).unwrap_or_default(),
                    estimate: count(r, 4).unwrap_or(0),
                    bytes: count(r, 5).unwrap_or(0),
                    ..Table::default()
                },
            );
        }
        if !selected.is_empty() {
            return Err(invalid(format!(
                "表 {} 不存在，或当前账号看不到",
                sample(&selected)
            )));
        }
        for (kind, column) in [
            ("views", "table_schema"),
            ("triggers", "trigger_schema"),
            ("routines", "routine_schema"),
            ("events", "event_schema"),
        ] {
            let rows = db
                .rows(
                    &format!("SELECT DISTINCT definer FROM information_schema.{kind} WHERE {column} IN ({marks})"),
                    params.clone(),
                    CATALOG,
                )
                .await?;
            self.definers.extend(rows.iter().filter_map(|r| text(r, 0)));
        }
        if !self.tables.is_empty() {
            return Ok(());
        }
        for (kind, column) in [
            ("triggers", "trigger_schema"),
            ("routines", "routine_schema"),
            ("events", "event_schema"),
        ] {
            let rows = db
                .rows(
                    &format!("SELECT {column},COUNT(*) FROM information_schema.{kind} WHERE {column} IN ({marks}) GROUP BY {column}"),
                    params.clone(),
                    CATALOG,
                )
                .await?;
            for r in &rows {
                if let Some(d) = text(r, 0).and_then(|n| self.databases.get_mut(&n)) {
                    let n = count(r, 1).unwrap_or(0);
                    match kind {
                        "triggers" => d.triggers = n,
                        "routines" => d.routines = n,
                        _ => d.events = n,
                    }
                }
            }
        }
        Ok(())
    }

    /// 缺少这些权限时 mysqldump 会略过对象却仍然成功，必须事先拒绝。
    fn permissions(&self, grants: &Grants) -> Result<()> {
        for name in self.databases.keys() {
            let mut missing = vec![];
            if self.tables.is_empty() {
                for p in ["SELECT", "SHOW VIEW", "TRIGGER", "EVENT"] {
                    if !grants.database(name, p) {
                        missing.push(p);
                    }
                }
                if !grants.routines(name) {
                    missing.push("EXECUTE");
                }
            } else {
                let mut needed = vec!["SELECT"];
                if self.structure {
                    needed.push("TRIGGER");
                }
                missing.extend(
                    needed
                        .into_iter()
                        .filter(|p| self.tables.iter().any(|t| !grants.table(name, t, p))),
                );
            }
            if !missing.is_empty() {
                return Err(denied(format!(
                    "当前账号在数据库 {name} 上缺少 {} 权限，备份会不完整，因此没有执行",
                    missing.join("、")
                )));
            }
        }
        Ok(())
    }

    async fn routines(&self, db: &mut Db) -> Result<()> {
        let (marks, params) = self.names();
        let rows = db
            .rows(
                &format!("SELECT CONCAT(routine_schema,'.',routine_name) FROM information_schema.routines WHERE routine_schema IN ({marks}) AND routine_definition IS NULL LIMIT 11"),
                params,
                CATALOG,
            )
            .await?;
        let names: Vec<_> = rows.iter().filter_map(|r| text(r, 0)).collect();
        if names.is_empty() {
            return Ok(());
        }
        let need = if db.number >= (8, 0, 20) {
            "全局 SHOW_ROUTINE 或 SELECT"
        } else if db.number.0 >= 8 {
            "全局 SELECT"
        } else {
            "对 mysql.proc 表的 SELECT"
        };
        Err(denied(format!(
            "当前账号无法读取存储过程或函数 {} 的内容，需要{need}权限",
            sample(&names)
        )))
    }

    async fn engines(&mut self, db: &mut Db, input: &Value, grants: &Grants) -> Result<()> {
        if !self.data {
            return Ok(());
        }
        let rows = db
            .rows(
                "SELECT engine FROM information_schema.engines WHERE transactions='YES'",
                (),
                QUERY,
            )
            .await?;
        let safe: Vec<_> = rows.iter().filter_map(|r| text(r, 0)).collect();
        let mut others = vec![];
        for (name, d) in &self.databases {
            // 系统库的统计与日志表使用其他引擎，不影响业务数据。
            for (table, t) in d.tables.iter().filter(|_| name != "mysql") {
                if !safe.iter().any(|e| e.eq_ignore_ascii_case(&t.engine)) {
                    others.push(format!("{name}.{table}（{}）", t.engine));
                }
            }
        }
        if others.is_empty() {
            return Ok(());
        }
        match input["non_transactional"].as_str().unwrap_or("stop") {
            "continue" => self.notes.push(format!(
                "以下表不支持事务，备份期间若有写入，可能与其他表不一致：{}",
                sample(&others)
            )),
            "lock" => {
                if !grants.global("RELOAD") && !grants.global("FLUSH_TABLES") {
                    return Err(denied("锁住整个实例需要 RELOAD 权限"));
                }
                self.lock = true;
                self.notes
                    .push("备份期间整个实例被锁定，所有写入都在等待".into());
            }
            _ => {
                return Err(Fault::new(
                    "non_transactional",
                    format!(
                        "以下表不支持事务，无法保证一致：{}。请将“遇到非事务表时”改为 continue（继续）或 lock（锁住整个实例）后重试",
                        sample(&others)
                    ),
                ));
            }
        }
        Ok(())
    }

    /// 见 [`Tool::misreads`]。无法修正时，只允许全部为 ASCII 的名称和条件。
    async fn encoding(&self, db: &mut Db, tool: &Tool, input: &Value) -> Result<()> {
        // Windows 版的工具按系统代码页读取命令行参数，其他字符会变成问号。
        if cfg!(windows)
            && let Some(name) = self.arguments().into_iter().find(|a| !a.is_ascii())
        {
            return Err(Fault::new(
                "tool_incompatible",
                format!(
                    "Windows 上的 mysqldump 不能处理中文等非 ASCII 的库名和表名（{name}），因此没有执行。请在 macOS 或 Linux 上运行 Custos 来备份"
                ),
            ));
        }
        if !tool.misreads(db.number) {
            return Ok(());
        }
        let mut found = !input["where"].as_str().unwrap_or_default().is_ascii()
            || self.databases.keys().any(|n| !n.is_ascii());
        for (kind, name) in [
            ("tables", "table_name"),
            ("columns", "column_name"),
            ("triggers", "trigger_name"),
            ("routines", "routine_name"),
            ("events", "event_name"),
        ] {
            if found {
                break;
            }
            let schema = match kind {
                "tables" | "columns" => "table_schema",
                "triggers" => "trigger_schema",
                "routines" => "routine_schema",
                _ => "event_schema",
            };
            let (marks, params) = self.names();
            let rows = db
                .rows(
                    &format!("SELECT 1 FROM information_schema.{kind} WHERE {schema} IN ({marks}) AND {name} REGEXP '[^ -~]' LIMIT 1"),
                    params,
                    CATALOG,
                )
                .await?;
            found = !rows.is_empty();
        }
        if found {
            return Err(Fault::new(
                "tool_incompatible",
                format!(
                    "{} 连接 MySQL {} 时不能正确处理中文等非 ASCII 的名称和筛选条件，可能漏掉数据，因此没有执行。请安装 8.4 或 5.7 版本的客户端工具",
                    tool.label(),
                    db.version
                ),
            ));
        }
        Ok(())
    }

    fn options(&self, db: &Db, tool: &Tool, input: &Value) -> Vec<(&'static str, String)> {
        let on = || "1".to_owned();
        let mut o = vec![
            ("quick", on()),
            ("hex-blob", on()),
            ("no-tablespaces", on()),
            ("set-gtid-purged", "OFF".into()),
            ("max-allowed-packet", "1G".into()),
            (
                if self.lock {
                    "lock-all-tables"
                } else {
                    "single-transaction"
                },
                on(),
            ),
        ];
        if self.tables.is_empty() {
            o.extend([("routines", on()), ("events", on())]);
        }
        o.push(("triggers", if self.structure { "1" } else { "0" }.into()));
        if !self.structure {
            o.push(("no-create-info", on()));
        }
        if !self.data {
            o.push(("no-data", on()));
        }
        if db.number.0 < 8 {
            o.push(("loose-column-statistics", "0".into()));
            if tool.initial() {
                o.push(("init-command", "SET NAMES utf8mb4".into()));
            }
        }
        if let Some(w) = input["where"].as_str().filter(|w| !w.trim().is_empty()) {
            o.push(("where", w.into()));
        }
        o
    }

    /// 库名和表名放在 `--` 之后，不会被当作选项。
    fn arguments(&self) -> Vec<&str> {
        let mut args = vec![];
        // 单个库的输出不含库名，恢复时可以换用其他库名。
        if self.databases.len() > 1 {
            args.push("--databases");
        }
        args.push("--");
        args.extend(self.databases.keys().map(String::as_str));
        args.extend(self.tables.iter().map(String::as_str));
        args
    }

    fn summary(&self, db: &Db, tool: &Tool, started: u64, input: &Value) -> Value {
        let databases = |full: bool| -> Vec<Value> {
            let each = self.databases.iter().map(|(name, d)| {
                let mut v = json!({
                    "name":name,"charset":d.charset,"collation":d.collation,"table_count":d.tables.len(),
                    "views":d.views,"triggers":d.triggers,"routines":d.routines,"events":d.events,
                });
                if full {
                    v["tables"] = d
                        .tables
                        .iter()
                        .map(|(n, t)| json!({"name":n,"estimate":t.estimate,"rows":t.rows}))
                        .collect();
                }
                v
            });
            each.collect()
        };
        let mut list = databases(true);
        let omitted = json!(list).to_string().len() > SUMMARY;
        if omitted {
            list = databases(false);
        }
        let mut s = json!({
            "kind":if self.tables.is_empty() {"backup"} else {"export"},
            "databases":list,"tables_omitted":omitted,
            "server_version":db.version,"tool":tool.label(),"charset":"utf8mb4",
            "started_at":started,"binlog_before":self.binlog,"definers":self.definers,"notes":self.notes,
        });
        if !self.tables.is_empty() {
            s["content"] = input["content"].as_str().unwrap_or("all").into();
            s["filtered"] = input["where"]
                .as_str()
                .is_some_and(|w| !w.trim().is_empty())
                .into();
        }
        s
    }
}

enum Part {
    Data(Vec<u8>),
    Finish,
}

struct Written {
    size: u64,
    sha256: String,
}

struct Output {
    file: File,
    digest: ring::digest::Context,
    size: u64,
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(buf)?;
        self.digest.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// 在阻塞线程中压缩并写入。没有收到结束标记时放弃。
fn write(path: PathBuf, mut parts: mpsc::Receiver<Part>) -> std::io::Result<Written> {
    let output = Output {
        file: File::options().write(true).create_new(true).open(path)?,
        digest: ring::digest::Context::new(&ring::digest::SHA256),
        size: 0,
    };
    let output = std::io::BufWriter::with_capacity(CHUNK, output);
    let mut gzip = flate2::write::GzEncoder::new(output, flate2::Compression::new(4));
    loop {
        match parts.blocking_recv() {
            Some(Part::Data(data)) => gzip.write_all(&data)?,
            Some(Part::Finish) => break,
            None => return Err(ErrorKind::Interrupted.into()),
        }
    }
    let output = gzip.finish()?.into_inner().map_err(|e| e.into_error())?;
    output.file.sync_all()?;
    let digest = output.digest.finish();
    Ok(Written {
        size: output.size,
        sha256: digest.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
    })
}

/// 收集标准错误。始终读完，避免管道写满后阻塞工具。
pub async fn errors(mut from: impl AsyncRead + Unpin) -> Vec<u8> {
    let mut kept = vec![];
    let mut buf = [0; 8192];
    while let Ok(n @ 1..) = from.read(&mut buf).await {
        let room = 65536usize.saturating_sub(kept.len());
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
    kept
}

/// 区分警告与错误。无法识别的内容一律视为错误。
fn diagnose(raw: &[u8]) -> (Vec<String>, Vec<String>) {
    String::from_utf8_lossy(raw)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.chars().take(500).collect::<String>())
        .partition(|l| {
            let l = l.strip_prefix("mysqldump: ").unwrap_or(l).to_lowercase();
            ["[warning]", "warning:", "-- warning:"]
                .iter()
                .any(|p| l.starts_with(p))
        })
}

fn explain(errors: &[String]) -> Fault {
    let text = errors
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join("；");
    let has = |codes: &[&str]| {
        codes.iter().any(|c| {
            [
                format!("Error {c}:"),
                format!("error: {c}:"),
                format!("({c})"),
            ]
            .iter()
            .any(|p| text.contains(p))
        })
    };
    let (reason, hint) = if has(&["1412", "1146"]) || text.contains("Error in field count") {
        (
            "changed",
            "备份期间有表被修改结构、清空或删除，请避开此类操作后重试",
        )
    } else if has(&["2059"]) {
        (
            "tool_incompatible",
            "工具不支持该账号的认证方式。9.0 起的工具不支持 mysql_native_password，可安装 8.4 版本",
        )
    } else if has(&["1044", "1045", "1142", "1227", "1370"]) {
        ("permission_denied", "权限不足")
    } else if has(&["1356", "1449"]) {
        (
            "invalid_view",
            "有视图引用了不存在的表、列或账号，请修复或删除后重试",
        )
    } else if has(&["2013", "2006", "1053", "1317", "1927"]) {
        ("disconnected", "连接中断")
    } else if has(&["2026"]) {
        ("tls_failed", "工具无法建立加密连接，请检查证书与 TLS 版本")
    } else {
        ("dump_failed", "备份工具报告错误")
    };
    Fault::new(reason, format!("{hint}。工具输出：{text}"))
}

struct Progress<'a> {
    ctx: &'a Context,
    plan: &'a mut Plan,
    database: String,
    table: Option<String>,
    /// 估算的总字节数、已完成的表所占部分、当前表已输出的部分。
    total: u64,
    done: u64,
    current: u64,
    bytes: u64,
    began: Instant,
    reported: Instant,
    tables: usize,
    finished: usize,
}

impl Progress<'_> {
    fn entry(&mut self) -> Option<&mut Table> {
        let table = self.table.as_ref()?;
        self.plan
            .databases
            .get_mut(&self.database)?
            .tables
            .get_mut(table)
    }

    async fn finish_table(&mut self) {
        let Some(bytes) = self.entry().map(|t| t.bytes) else {
            self.table = None;
            return;
        };
        self.done += bytes;
        self.finished += 1;
        let rows = self.entry().and_then(|t| t.rows);
        let rows = rows.map_or(String::new(), |n| format!("，{n} 行"));
        let table = self.table.take().unwrap_or_default();
        let message = format!(
            "{}.{table} 已完成（{}/{}）{rows}，输出 {}",
            self.database,
            self.finished,
            self.tables,
            size(std::mem::take(&mut self.current))
        );
        self.ctx.log(LogLevel::Info, message).await;
    }

    async fn event(&mut self, event: Event) {
        match event {
            Event::Database(name) => {
                self.finish_table().await;
                self.database = name;
            }
            Event::Table(name) => {
                // 结构与数据各有一次标记。
                if self.table.as_ref() != Some(&name) {
                    self.finish_table().await;
                    self.table = Some(name);
                    if let Some(t) = self.entry() {
                        t.seen = true;
                    }
                }
            }
            Event::Data(rows) => {
                if let Some(t) = self.entry() {
                    t.rows = Some(rows);
                }
            }
        }
    }

    async fn report(&mut self, bytes: usize) {
        self.bytes += bytes as u64;
        self.current += bytes as u64;
        if self.reported.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.reported = Instant::now();
        let limit = self.entry().map_or(0, |t| t.bytes);
        let done = self.done + self.current.min(limit);
        // 数据大小是服务端的估算值，结束前不显示 100%。
        let percent = (done as f64 / self.total.max(1) as f64 * 100.0).min(99.0) as u8;
        let speed = self.bytes as f64 / self.began.elapsed().as_secs_f64();
        let message = format!(
            "{}/{} 张表，已输出 {}，{}/秒（进度为估算）",
            self.finished,
            self.tables,
            size(self.bytes),
            size(speed as u64)
        );
        self.ctx.progress(Some(percent), message).await;
    }
}

/// 读取工具输出并交给写入线程，直到进程结束。
async fn pump(
    progress: &mut Progress<'_>,
    child: &mut Child,
    parts: mpsc::Sender<Part>,
    options: tools::Options,
) -> Result<()> {
    let lost = || Fault::new("dump_failed", "无法读取备份工具的输出");
    let mut stdout = child.stdout.take().ok_or_else(lost)?;
    let stderr = child.stderr.take().ok_or_else(lost)?;
    let mut options = Some(options);
    let mut scanner = Scanner::new();
    let output = async {
        let mut events = vec![];
        let mut idle = Duration::ZERO;
        loop {
            let mut data = Vec::with_capacity(CHUNK);
            let n = match timeout(Duration::from_secs(60), stdout.read_buf(&mut data)).await {
                Ok(n) => n.map_err(|_| lost())?,
                Err(_) => {
                    idle += Duration::from_secs(60);
                    if idle >= STALL {
                        return Err(Fault::new("disconnected", "长时间没有收到数据，已停止"));
                    }
                    let minutes = idle.as_secs() / 60;
                    progress
                        .ctx
                        .log(
                            LogLevel::Warn,
                            format!(
                                "已 {minutes} 分钟没有收到数据，可能在等待表上的锁，或网络已中断"
                            ),
                        )
                        .await;
                    continue;
                }
            };
            // 有输出说明已读完选项并登录，密码文件不再需要。
            options.take();
            idle = Duration::ZERO;
            if n == 0 {
                break;
            }
            scanner.feed(&data, &mut events);
            for event in events.drain(..) {
                progress.event(event).await;
            }
            progress.report(n).await;
            // 写入线程出错时已关闭接收端，由调用方取得原因。
            parts
                .send(Part::Data(data))
                .await
                .map_err(|_| Fault::new("write_failed", "无法写入备份文件"))?;
        }
        Ok(())
    };
    // 输出失败时立即返回，由调用方终止进程，不再等待标准错误结束。
    let ((), raw) = tokio::try_join!(output, async { Ok(errors(stderr).await) })?;
    let status = child.wait().await.map_err(|_| lost())?;
    progress.finish_table().await;
    let (warnings, errors) = diagnose(&raw);
    for w in warnings {
        progress.ctx.log(LogLevel::Warn, w).await;
    }
    verify(status, &errors, scanner.completed, progress.plan)?;
    parts
        .send(Part::Finish)
        .await
        .map_err(|_| Fault::new("write_failed", "无法写入备份文件"))
}

/// 任何一项不符都不能算作备份成功。
fn verify(status: ExitStatus, errors: &[String], completed: bool, plan: &Plan) -> Result<()> {
    if !errors.is_empty() {
        return Err(explain(errors));
    }
    if !status.success() {
        return Err(Fault::new(
            "dump_failed",
            format!("备份工具异常退出（{status}）"),
        ));
    }
    if !completed {
        return Err(Fault::new("incomplete", "输出缺少结尾标记，备份不完整"));
    }
    let mut missing = vec![];
    for (name, d) in plan.databases.iter().filter(|(n, _)| *n != "mysql") {
        for (table, t) in &d.tables {
            // 注释中的换行会被替换，此类名称无法核对。
            if (!t.seen || (plan.data && t.rows.is_none())) && !table.contains(['\n', '\r']) {
                missing.push(format!("{name}.{table}"));
            }
        }
    }
    if !missing.is_empty() {
        return Err(Fault::new(
            "incomplete",
            format!(
                "备份中缺少表 {}，可能在备份期间被删除或改名",
                sample(&missing)
            ),
        ));
    }
    Ok(())
}

pub fn cancelled() -> Fault {
    Fault::new("cancelled", "Cancelled")
}

pub async fn run(ctx: &Context, name: &str, input: &Value) -> Result {
    let dir = ctx
        .workspace()
        .ok_or_else(|| invalid("缺少备份目录"))?
        .to_owned();
    let prepare = async {
        let mut db = Db::open(ctx).await?;
        let tool = tools::select(ctx, &db).await?;
        let plan = Plan::new(&mut db, name, input).await?;
        plan.encoding(&mut db, &tool, input).await?;
        let options =
            tools::options(ctx, &db, "mysqldump", plan.options(&db, &tool, input)).await?;
        db.close().await;
        Ok::<_, Fault>((db, tool, plan, options))
    };
    let (db, tool, mut plan, options) = tokio::select! {
        biased;
        _ = ctx.cancelled() => return Err(cancelled()),
        r = prepare => r?,
    };
    if (tool.version.0, tool.version.1) < (db.number.0, db.number.1) {
        plan.notes
            .push("工具版本低于服务端，建议安装相同或更新的版本".into());
    }
    for note in &plan.notes {
        ctx.log(LogLevel::Warn, note.clone()).await;
    }
    ctx.log(
        LogLevel::Info,
        format!("使用 {}（{}）", tool.path.display(), tool.label()),
    )
    .await;
    // 文件名供下载时识别，仅使用安全字符，前缀避免系统保留名。
    let only = plan.databases.keys().next().filter(|n| {
        plan.databases.len() == 1
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    });
    let file = only.map_or("mysql.sql.gz".into(), |n| format!("mysql-{n}.sql.gz"));
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let began = Instant::now();
    let mut child = tools::command(&tool.path, options.path())
        .args(plan.arguments())
        .spawn()
        .map_err(|_| Fault::new("tool_missing", "无法启动备份工具"))?;
    let (parts, receiver) = mpsc::channel(4);
    let path = dir.join(&file);
    let writer = tokio::task::spawn_blocking(move || write(path, receiver));
    let tables = plan.databases.values().map(|d| d.tables.len()).sum();
    let mut progress = Progress {
        ctx,
        database: plan.databases.keys().next().cloned().unwrap_or_default(),
        table: None,
        total: plan
            .databases
            .values()
            .flat_map(|d| d.tables.values())
            .map(|t| t.bytes)
            .sum(),
        done: 0,
        current: 0,
        bytes: 0,
        began,
        reported: began,
        tables,
        finished: 0,
        plan: &mut plan,
    };
    let result = tokio::select! {
        biased;
        _ = ctx.cancelled() => Err(cancelled()),
        r = pump(&mut progress, &mut child, parts, options) => r,
    };
    let raw = progress.bytes;
    if result.is_err() {
        // 返回前确认进程已结束，不留下仍在读取数据库的工具。
        let _ = child.kill().await;
    }
    // 发送端已关闭，写入线程一定会结束。它的错误是根本原因，优先报告。
    let written = writer
        .await
        .map_err(|_| Fault::new("internal", "写入线程异常退出"))?;
    let written = match (result, written) {
        (Ok(()), Ok(w)) => w,
        (Err(e), Err(io)) if io.kind() == ErrorKind::Interrupted || e.reason == "cancelled" => {
            return Err(e);
        }
        (_, Err(e)) => {
            return Err(match e.kind() {
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
                    Fault::new("disk_full", "备份磁盘空间已耗尽")
                }
                _ => Fault::new("write_failed", "无法写入备份文件，请检查磁盘和权限"),
            });
        }
        (Err(e), Ok(_)) => return Err(e),
    };
    let rows: u64 = plan
        .databases
        .values()
        .flat_map(|d| d.tables.values())
        .filter_map(|t| t.rows)
        .sum();
    let names: Vec<_> = plan.databases.keys().cloned().collect();
    let mut items = vec![
        item("数据库", sample(&names)),
        item(
            "内容",
            if plan.data {
                format!("{tables} 张表，{rows} 行")
            } else {
                format!("{tables} 张表，仅结构")
            },
        ),
        item(
            "备份大小",
            format!("{}（压缩前 {}）", size(written.size), size(raw)),
        ),
        item("用时", super::duration(began.elapsed().as_secs())),
        item("工具", tool.label()),
    ];
    items.extend(plan.notes.iter().map(|n| item("注意", n.as_str())));
    Ok(json!({
        "items":items,
        "artifacts":[{"path":file,"size":written.size,"sha256":written.sha256}],
        "summary":plan.summary(&db,&tool,started,input),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics() {
        let raw = "mysqldump: [Warning] Using a password on the command line interface can be insecure.\n\
            -- Warning: column statistics not supported by the server.\nWARNING: x\n\
            mysqldump: Error 1412: Table definition has changed, please retry transaction when dumping table `a` at row: 0\nmysqldump: Got error: 9: odd\n";
        let (warnings, errors) = diagnose(raw.as_bytes());
        assert_eq!((warnings.len(), errors.len()), (3, 2));
        assert_eq!(explain(&errors[..1]).reason, "changed");
        assert_eq!(explain(&errors[1..]).reason, "dump_failed");
        let e = ["mysqldump: Got error: 2059: Authentication plugin".into()];
        assert_eq!(explain(&e).reason, "tool_incompatible");
        let e = ["mysqldump: Couldn't execute 'show events': Access denied (1044)".into()];
        assert_eq!(explain(&e).reason, "permission_denied");
    }

    #[test]
    fn sizes() {
        assert_eq!(size(10), "10 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(3 << 30), "3.00 GiB");
    }
}

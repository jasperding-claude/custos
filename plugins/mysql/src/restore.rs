//! 恢复、导入与恢复验证。
use super::{Result, duration, item};
use crate::{
    client::{Db, Fault, QUERY, count, numbers, text},
    dump::{SYSTEM, cancelled, denied, invalid, sample, size},
    feed::{self, Failure, Job},
    filter::{Contents, Filter, Rules, quoted},
    grants::Grants,
    tools::{self, Tool},
};
use custos_plugin_sdk::Context;
use custos_protocol::LogLevel;
use mysql_async::{Params, Value as Field};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicU64},
};
use tokio::time::{Duration, Instant};

const CATALOG: Duration = Duration::from_secs(60);
/// 逐表计数的单表时限。
const COUNT: Duration = Duration::from_secs(4 * 3600);
const ACCOUNTS: &str = "mysql";

/// 目标服务端上某个库的现状。
#[derive(Default)]
struct State {
    exists: bool,
    tables: BTreeSet<String>,
    bytes: u64,
    /// 存储过程、函数与事件的数量。
    others: u64,
}

impl State {
    fn empty(&self) -> bool {
        self.tables.is_empty() && self.others == 0
    }

    async fn read(db: &mut Db, names: &BTreeSet<String>) -> Result<BTreeMap<String, Self>> {
        let mut all: BTreeMap<_, _> = names.iter().map(|n| (n.clone(), Self::default())).collect();
        if names.is_empty() {
            return Ok(all);
        }
        let marks = vec!["?"; names.len()].join(",");
        let params = || Params::Positional(names.iter().map(|n| Field::from(n.as_str())).collect());
        let rows = db
            .rows(
                &format!("SELECT schema_name FROM information_schema.schemata WHERE schema_name IN ({marks})"),
                params(),
                CATALOG,
            )
            .await?;
        // 库名是否区分大小写取决于服务端，以服务端的匹配结果为准。
        let find =
            |all: &mut BTreeMap<String, Self>, name: Option<String>, f: &dyn Fn(&mut Self)| {
                let Some(name) = name else { return };
                if let Some(s) = all.get_mut(&name) {
                    f(s);
                } else {
                    all.iter_mut()
                        .filter(|(n, _)| n.to_lowercase() == name.to_lowercase())
                        .for_each(|(_, s)| f(s));
                }
            };
        for r in &rows {
            find(&mut all, text(r, 0), &|s| s.exists = true);
        }
        let rows = db
            .rows(
                &format!("SELECT table_schema,table_name,IFNULL(data_length,0)+IFNULL(index_length,0) FROM information_schema.tables WHERE table_schema IN ({marks})"),
                params(),
                CATALOG,
            )
            .await?;
        for r in &rows {
            let table = text(r, 1).unwrap_or_default();
            find(&mut all, text(r, 0), &|s| {
                s.tables.insert(table.clone());
                s.bytes += count(r, 2).unwrap_or(0);
            });
        }
        for (kind, column) in [("routines", "routine_schema"), ("events", "event_schema")] {
            let rows = db
                .rows(
                    &format!("SELECT {column},COUNT(*) FROM information_schema.{kind} WHERE {column} IN ({marks}) GROUP BY {column}"),
                    params(),
                    CATALOG,
                )
                .await?;
            for r in &rows {
                find(&mut all, text(r, 0), &|s| {
                    s.others += count(r, 1).unwrap_or(0)
                });
            }
        }
        Ok(all)
    }
}

/// 创建备份时记录的内容。
struct Source {
    path: PathBuf,
    summary: Value,
    /// 不含存放账号的系统库。
    databases: Vec<Value>,
    /// 输出不含库名，可以恢复到其他库。
    single: bool,
    skipped: bool,
    label: String,
}

impl Source {
    fn new(ctx: &Context) -> Result<Self> {
        let [a] = ctx.artifacts() else {
            return Err(invalid("备份应只含一个文件"));
        };
        let all = a.summary["databases"].as_array().cloned();
        let all = all.ok_or_else(|| invalid("备份缺少摘要，无法恢复"))?;
        let databases: Vec<_> = all
            .iter()
            .filter(|d| d["name"] != ACCOUNTS)
            .cloned()
            .collect();
        if databases.is_empty() || databases.iter().any(|d| !d["name"].is_string()) {
            return Err(invalid(
                "该备份只含 mysql 系统库。其中是账号与授权，覆盖后可能无法登录，请下载后人工处理",
            ));
        }
        let export = a.summary["kind"] == "export";
        let names: Vec<_> = databases.iter().map(name).map(str::to_owned).collect();
        let created = a.summary["started_at"].as_u64().unwrap_or(0) / 1000;
        let kind = match (export, a.summary["content"].as_str()) {
            (false, _) => "备份",
            (true, Some("structure")) => "导出（仅结构）",
            (true, Some("data")) => "导出（仅数据）",
            _ if a.summary["filtered"] == true => "导出（带筛选条件）",
            _ => "导出",
        };
        Ok(Self {
            path: PathBuf::from(&a.path),
            single: all.len() == 1,
            skipped: all.len() != databases.len(),
            label: format!(
                "{kind}：{}，{}，{}前",
                sample(&names),
                size(a.size),
                age(created)
            ),
            summary: a.summary.clone(),
            databases,
        })
    }

    fn is(&self, content: &str) -> bool {
        self.summary["content"] == content
    }

    fn filtered(&self) -> bool {
        self.summary["filtered"] == true
    }

    fn tables(database: &Value) -> impl Iterator<Item = &Value> {
        database["tables"].as_array().into_iter().flatten()
    }
}

fn name(database: &Value) -> &str {
    database["name"].as_str().unwrap_or_default()
}

fn age(seconds: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    duration(now.saturating_sub(seconds))
}

/// 用户填写的目标库名。
fn target(input: &Value) -> Result<Option<String>> {
    let Some(name) = input["database"].as_str().filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    if SYSTEM
        .iter()
        .chain([&ACCOUNTS])
        .any(|s| s.eq_ignore_ascii_case(name))
    {
        return Err(invalid(format!("{name} 是系统库，不能作为目标")));
    }
    if name.ends_with(' ') || name.contains(['/', '\\', '.']) || name.chars().any(char::is_control)
    {
        return Err(invalid("库名不能以空格结尾，也不能含 / \\ . 或控制字符"));
    }
    Ok(Some(name.to_owned()))
}

/// 覆盖已有内容前，须有包含全部目标库的自动备份，或由用户明确跳过。
fn guard(ctx: &Context, input: &Value, states: &BTreeMap<String, State>) -> Result<()> {
    let needed = occupied(states);
    if needed.is_empty() || input["skip_backup"] == true {
        return Ok(());
    }
    let saved: HashSet<_> = ctx
        .backup_before()
        .and_then(|b| b.summary["databases"].as_array())
        .into_iter()
        .flatten()
        .map(name)
        .collect();
    let missing: Vec<_> = needed
        .into_iter()
        .filter(|n| !saved.contains(n.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(Fault::new(
        "changed",
        format!(
            "数据库 {} 在预览之后发生了变化，尚未备份其现有内容，因此没有执行。请重新预览",
            sample(&missing)
        ),
    ))
}

fn occupied(states: &BTreeMap<String, State>) -> Vec<String> {
    let used = states.iter().filter(|(_, s)| !s.empty());
    used.map(|(n, _)| n.clone()).collect()
}

/// 执行前自动备份的编号，需要还原时使用。
fn saved(ctx: &Context) -> Option<Value> {
    ctx.backup_before()
        .map(|b| item("执行前的自动备份", format!("编号 {}", b.id)))
}

/// 供核心在执行前创建自动备份。值为空表示用户选择跳过。
fn before(output: &mut Value, input: &Value, states: &BTreeMap<String, State>) {
    let names = occupied(states);
    if names.is_empty() {
        return;
    }
    let note = if input["skip_backup"] == true {
        output["backup_before"] = Value::Null;
        item("自动备份", "已选择跳过，现有内容被覆盖后无法找回")
    } else {
        // 目标中的非事务表不应阻止恢复，备份结果中会注明。
        output["backup_before"] =
            json!({"action":"backup","input":{"databases":names,"non_transactional":"continue"}});
        item(
            "自动备份",
            format!("执行前先备份 {}，失败则不继续", sample(&names)),
        )
    };
    if let Some(items) = output["items"].as_array_mut() {
        items.push(note);
    }
}

async fn privileges(db: &mut Db, databases: &[(String, bool)]) -> Result<()> {
    let grants = Grants::load(db).await?;
    for (name, extra) in databases {
        let mut needed = vec!["CREATE", "DROP", "ALTER", "INSERT", "SELECT", "LOCK TABLES"];
        if *extra {
            needed.extend([
                "CREATE VIEW",
                "TRIGGER",
                "EVENT",
                "CREATE ROUTINE",
                "ALTER ROUTINE",
            ]);
        }
        needed.retain(|p| !grants.database(name, p));
        if !needed.is_empty() {
            return Err(denied(format!(
                "当前账号在数据库 {name} 上缺少 {} 权限",
                needed.join("、")
            )));
        }
    }
    Ok(())
}

struct Plan {
    source: Source,
    /// 备份中的库名到目标库名。
    map: BTreeMap<String, String>,
    states: BTreeMap<String, State>,
}

impl Plan {
    async fn new(ctx: &Context, db: &mut Db, input: &Value) -> Result<Self> {
        let source = Source::new(ctx)?;
        let target = target(input)?;
        if target.is_some() && !source.single {
            return Err(invalid(
                "该备份含多个数据库，只能恢复到原来的库名，请将目标数据库留空",
            ));
        }
        let map: BTreeMap<_, _> = source
            .databases
            .iter()
            .map(|d| {
                (
                    name(d).to_owned(),
                    target.clone().unwrap_or(name(d).to_owned()),
                )
            })
            .collect();
        let states = State::read(db, &map.values().cloned().collect()).await?;
        for d in &source.databases {
            let state = &states[&map[name(d)]];
            let missing: Vec<_> = Source::tables(d)
                .map(name)
                .filter(|t| !state.tables.contains(*t))
                .map(str::to_owned)
                .collect();
            if source.is("data") && !missing.is_empty() {
                return Err(invalid(format!(
                    "该导出只含数据，目标库中没有表 {}",
                    sample(&missing)
                )));
            }
            let replaced = Source::tables(d).any(|t| state.tables.contains(name(t)));
            if replaced && !source.is("data") && (source.is("structure") || source.filtered()) {
                return Err(invalid(
                    "该导出只含结构或部分数据，恢复到已有的表会丢失其余数据。请填写一个新的目标数据库",
                ));
            }
        }
        let wanted: Vec<_> = source
            .databases
            .iter()
            .map(|d| (map[name(d)].clone(), source.summary["kind"] != "export"))
            .collect();
        privileges(db, &wanted).await?;
        Ok(Self {
            source,
            map,
            states,
        })
    }

    fn renamed(&self) -> bool {
        self.map.iter().any(|(a, b)| a != b)
    }

    fn rules(&self, input: &Value) -> Rules {
        Rules {
            databases: self.map.clone(),
            single: self.source.single,
            own: input["definer"] == "current",
            // 原库的事件仍在运行，副本中的不应再执行一遍。
            pause_events: self.renamed(),
            skip: ACCOUNTS,
        }
    }
}

/// 备份来自更高版本时的提示。
fn newer(db: &Db, source: &Source) -> Option<String> {
    let version = source.summary["server_version"].as_str()?;
    let (a, b) = (numbers(version), db.number);
    ((a.0, a.1) > (b.0, b.1)).then(|| {
        format!(
            "备份来自 MySQL {version}，高于目标的 {}，可能因不支持的语法或字符集而中途失败",
            db.version
        )
    })
}

/// 列出目标端不存在的所有者账号。
async fn definers(db: &mut Db, source: &Source) -> Result<Option<String>> {
    let wanted: Vec<_> = source.summary["definers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if wanted.is_empty() {
        return Ok(None);
    }
    match db
        .rows("SELECT CONCAT(user,'@',host) FROM mysql.user", (), QUERY)
        .await
    {
        Ok(rows) => {
            let known: HashSet<_> = rows.iter().filter_map(|r| text(r, 0)).collect();
            let missing: Vec<_> = wanted.into_iter().filter(|d| !known.contains(d)).collect();
            Ok((!missing.is_empty()).then(|| {
                format!(
                    "账号 {} 在目标端不存在，由其定义的视图、触发器等将无法使用。可将“所有者”改为 current",
                    sample(&missing)
                )
            }))
        }
        Err(e) if e.denied() => Ok(Some(format!(
            "无权查看目标端的账号，请确认 {} 存在",
            sample(&wanted)
        ))),
        Err(e) => Err(e),
    }
}

pub async fn preview(ctx: &Context, db: &mut Db, input: &Value) -> Result {
    let tool = tools::select(ctx, db).await?;
    tool.client()?;
    let plan = Plan::new(ctx, db, input).await?;
    let mut items = vec![item("来源", plan.source.label.as_str())];
    for d in &plan.source.databases {
        let to = &plan.map[name(d)];
        let state = &plan.states[to];
        let text = match (state.exists, state.empty()) {
            (false, _) => "不存在，将新建".into(),
            (true, true) => "已存在，没有内容".into(),
            _ => format!(
                "已存在，{} 张表和视图，{}",
                state.tables.len(),
                size(state.bytes)
            ),
        };
        items.push(item(&format!("目标 {to}"), text));
        if state.empty() {
            continue;
        }
        if plan.source.summary["tables_omitted"] == true {
            items.push(item("将被覆盖", "备份中的全部表，数量过多，不逐个列出"));
            continue;
        }
        let (replaced, added): (Vec<_>, Vec<_>) = Source::tables(d)
            .map(|t| name(t).to_owned())
            .partition(|t| state.tables.contains(t));
        if plan.source.is("data") {
            items.push(item("将写入", sample(&replaced)));
        } else if !replaced.is_empty() {
            items.push(item("将被覆盖", sample(&replaced)));
        }
        if !added.is_empty() {
            items.push(item("将新建", sample(&added)));
        }
        let kept = state.tables.len().saturating_sub(replaced.len());
        if kept > 0 {
            items.push(item(
                "其余内容",
                format!("{kept} 张表或视图不在备份的表中，不会被删除"),
            ));
        }
    }
    if plan.source.skipped {
        items.push(item("注意", "mysql 系统库含账号与授权，不会恢复"));
    }
    if plan.renamed()
        && plan
            .source
            .databases
            .iter()
            .any(|d| d["events"].as_u64() > Some(0))
    {
        items.push(item("注意", "恢复到其他库名时，事件以停用状态创建"));
    }
    items.extend(newer(db, &plan.source).map(|n| item("注意", n)));
    if input["definer"] != "current" {
        items.extend(definers(db, &plan.source).await?.map(|n| item("注意", n)));
    }
    let file = plan
        .source
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let place = match (&plan.source.single, plan.map.values().next()) {
        (true, Some(to)) => format!(" {to}"),
        _ => String::new(),
    };
    let mut output = json!({"items":items,"command":format!("gunzip < {file} | mysql{place}")});
    before(&mut output, input, &plan.states);
    Ok(output)
}

async fn create(db: &mut Db, name: &str, source: Option<&Value>) -> Result<()> {
    let mut sql = format!("CREATE DATABASE {}", quoted(name));
    // 名称来自摘要，只接受标识符中的安全字符。
    let safe = |key: &str| {
        source
            .and_then(|d| d[key].as_str())
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    };
    if let Some(c) = safe("charset") {
        sql += &format!(" CHARACTER SET {c}");
    }
    if let Some(c) = safe("collation") {
        sql += &format!(" COLLATE {c}");
    }
    db.rows(&sql, (), QUERY).await.map(drop)
}

async fn open(path: PathBuf) -> Result<fs::File> {
    tokio::task::spawn_blocking(move || feed::open(&path))
        .await
        .ok()
        .and_then(|r| r.ok())
        .ok_or_else(|| Fault::new("read_failed", "无法读取备份文件"))
}

/// 中途失败时说明目标的状态。
async fn incomplete(ctx: &Context, f: Failure, action: &str, targets: &[String]) -> Fault {
    let state = if f.touched {
        format!(
            "{action}没有完成，数据库 {} 已处于不完整状态",
            sample(targets)
        )
    } else {
        "没有写入任何内容".into()
    };
    // 取消时没有错误信息，因此另记日志。
    ctx.log(LogLevel::Error, state.clone()).await;
    if f.fault.reason == "cancelled" {
        return f.fault;
    }
    Fault::new(f.fault.reason, format!("{}。{state}", f.fault.message))
}

pub async fn restore(ctx: &Context, input: &Value) -> Result {
    let began = Instant::now();
    let prepare = async {
        let mut db = Db::open(ctx).await?;
        let tool = tools::select(ctx, &db).await?;
        let plan = Plan::new(ctx, &mut db, input).await?;
        guard(ctx, input, &plan.states)?;
        let file = open(plan.source.path.clone()).await?;
        Ok::<_, Fault>((db, tool, plan, file))
    };
    let (mut db, tool, plan, file) = tokio::select! {
        biased;
        _ = ctx.cancelled() => return Err(cancelled()),
        r = prepare => r?,
    };
    let targets: Vec<_> = plan.states.keys().cloned().collect();
    // 多库备份自带建库语句。
    if plan.source.single {
        let to = &targets[0];
        if !plan.states[to].exists {
            create(&mut db, to, plan.source.databases.first()).await?;
        }
    }
    db.close().await;
    let job = Job {
        file,
        filter: Some(Filter::new(plan.rules(input))),
        database: plan.source.single.then(|| targets[0].clone()),
        action: "恢复",
    };
    if let Err(f) = feed::run(ctx, &db, &tool, job).await {
        return Err(incomplete(ctx, f, "恢复", &targets).await);
    }
    let mut items = vec![
        item("来源", plan.source.label.as_str()),
        item("目标", sample(&targets)),
        item("用时", duration(began.elapsed().as_secs())),
    ];
    items.extend(saved(ctx));
    // 已经恢复完成，核对时的错误不改变结果。
    match check(ctx, &plan).await {
        Ok(notes) => items.extend(notes.into_iter().map(|n| item("注意", n))),
        Err(e) => items.push(item("注意", format!("未能核对结果：{}", e.message))),
    }
    Ok(json!({"items":items}))
}

/// 核对表是否齐全；恢复到其他库名时，找出仍引用原库的对象。
async fn check(ctx: &Context, plan: &Plan) -> Result<Vec<String>> {
    let mut db = Db::open(ctx).await?;
    let states = State::read(&mut db, &plan.states.keys().cloned().collect()).await?;
    let mut notes = vec![];
    for d in &plan.source.databases {
        let to = &plan.map[name(d)];
        let missing: Vec<_> = Source::tables(d)
            .map(name)
            .filter(|t| !states[to].tables.contains(*t))
            .map(str::to_owned)
            .collect();
        if !missing.is_empty() {
            notes.push(format!("{to} 中没有找到表 {}", sample(&missing)));
        }
        if to != name(d) {
            let found = references(&mut db, to, name(d)).await?;
            if !found.is_empty() {
                notes.push(format!(
                    "{to} 中的 {} 仍引用原库 {}，使用时会读写原库，请人工修改",
                    sample(&found),
                    name(d)
                ));
            }
        }
    }
    db.close().await;
    Ok(notes)
}

async fn references(db: &mut Db, database: &str, original: &str) -> Result<Vec<String>> {
    let mut found = vec![];
    for (kind, schema, name, body) in [
        ("views", "table_schema", "table_name", "view_definition"),
        (
            "triggers",
            "trigger_schema",
            "trigger_name",
            "action_statement",
        ),
        (
            "routines",
            "routine_schema",
            "routine_name",
            "routine_definition",
        ),
        ("events", "event_schema", "event_name", "event_definition"),
    ] {
        let rows = db
            .rows(
                &format!("SELECT {name} FROM information_schema.{kind} WHERE {schema}=? AND (INSTR({body},?)>0 OR INSTR({body},?)>0) LIMIT 20"),
                (database, format!("{}.", quoted(original)), format!("{original}.")),
                CATALOG,
            )
            .await?;
        found.extend(rows.iter().filter_map(|r| text(r, 0)));
    }
    Ok(found)
}

/// 本进程正在使用的临时库，清理时跳过。
static ACTIVE: Mutex<Vec<String>> = Mutex::new(Vec::new());
struct Active(String);
impl Active {
    fn new(id: &str) -> Self {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(id.into());
        Self(id.into())
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|x| *x != self.0);
    }
}

const PREFIX: &str = "custos_verify_";

/// 创建临时库前先记录，崩溃后据此识别并删除自己创建的库。
struct Record {
    path: PathBuf,
    names: Vec<String>,
}

impl Record {
    fn directory(ctx: &Context) -> PathBuf {
        ctx.data_dir().join("verify")
    }

    fn endpoint(ctx: &Context) -> Value {
        let c = ctx.connection().map(|c| &c.config);
        c.map_or(Value::Null, |c| json!({"host":c["host"],"port":c["port"]}))
    }

    async fn new(ctx: &Context, id: &str, n: usize) -> Result<Self> {
        let names: Vec<_> = (0..n).map(|i| format!("{PREFIX}{id}_{i}")).collect();
        let dir = Self::directory(ctx);
        let path = dir.join(format!("{id}.json"));
        let data = json!({"endpoint":Self::endpoint(ctx),"names":names}).to_string();
        let target = path.clone();
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            fs::create_dir_all(dir)?;
            let mut f = fs::File::create_new(target)?;
            f.write_all(data.as_bytes())?;
            f.sync_all()
        })
        .await
        .ok()
        .and_then(|r: std::io::Result<()>| r.ok())
        .ok_or_else(|| Fault::new("internal", "无法记录临时库，请检查磁盘空间和权限"))?;
        Ok(Self { path, names })
    }

    async fn remove(self, db: &mut Db) -> Result<()> {
        for name in &self.names {
            // 只有名称符合自身格式才删除，记录文件损坏也不会误删。
            if !name.starts_with(PREFIX)
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(Fault::new("internal", "临时库记录已损坏"));
            }
            db.rows(
                &format!("DROP DATABASE IF EXISTS {}", quoted(name)),
                (),
                CATALOG,
            )
            .await?;
        }
        let _ = tokio::fs::remove_file(self.path).await;
        Ok(())
    }

    /// 删除同一服务端上以前遗留的临时库。
    async fn leftovers(ctx: &Context, db: &mut Db) -> Result<()> {
        let (dir, endpoint) = (Self::directory(ctx), Self::endpoint(ctx));
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let old = tokio::task::spawn_blocking(move || {
            let mut old = vec![];
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let id = path.file_stem().unwrap_or_default().to_string_lossy();
                if active.iter().any(|a| *a == id) {
                    continue;
                }
                let data = fs::read(&path).unwrap_or_default();
                let Ok(v) = serde_json::from_slice::<Value>(&data) else {
                    // 写入中断，此时尚未创建临时库。
                    let _ = fs::remove_file(path);
                    continue;
                };
                if v["endpoint"] == endpoint {
                    let names = v["names"].as_array().into_iter().flatten();
                    let names = names.filter_map(Value::as_str).map(str::to_owned).collect();
                    old.push(Record { path, names });
                }
            }
            old
        })
        .await
        .unwrap_or_default();
        for r in old {
            let names = sample(&r.names);
            r.remove(db).await?;
            ctx.log(
                LogLevel::Warn,
                format!("已删除上次中断遗留的临时库 {names}"),
            )
            .await;
        }
        let rows = db
            .rows("SHOW DATABASES LIKE 'custos\\_verify\\_%'", (), QUERY)
            .await?;
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let others: Vec<_> = rows
            .iter()
            .filter_map(|r| text(r, 0))
            .filter(|n| !active.iter().any(|a| n.contains(a.as_str())))
            .collect();
        if !others.is_empty() {
            ctx.log(
                LogLevel::Warn,
                format!(
                    "发现其他临时库 {}，不是由本机创建，请确认后人工删除",
                    sample(&others)
                ),
            )
            .await;
        }
        Ok(())
    }
}

pub async fn verify(ctx: &Context) -> Result {
    let began = Instant::now();
    let source = Source::new(ctx)?;
    if source.is("data") {
        return Err(invalid("该导出只含数据，没有表结构，无法单独恢复验证"));
    }
    let mut bytes = [0; 8];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| Fault::new("internal", "无法生成临时库名"))?;
    let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let _active = Active::new(&id);
    let prepare = async {
        let mut db = Db::open(ctx).await?;
        let tool = tools::select(ctx, &db).await?;
        tool.client()?;
        Record::leftovers(ctx, &mut db).await?;
        let file = open(source.path.clone()).await?;
        if let Some(n) = newer(&db, &source) {
            ctx.log(LogLevel::Warn, n).await;
        }
        privileges(&mut db, &[(format!("{PREFIX}{id}_0"), true)]).await?;
        Ok::<_, Fault>((db, tool, file))
    };
    let (mut db, tool, file) = tokio::select! {
        biased;
        _ = ctx.cancelled() => return Err(cancelled()),
        r = prepare => r?,
    };
    let record = Record::new(ctx, &id, source.databases.len()).await?;
    let map: BTreeMap<_, _> = source
        .databases
        .iter()
        .zip(&record.names)
        .map(|(d, n)| (name(d).to_owned(), n.clone()))
        .collect();
    let result = trial(ctx, &mut db, &tool, &source, &map, file).await;
    db.close().await;
    // 无论结果如何都删除临时库，取消后也要等它完成。
    let removed = async {
        let mut db = Db::open(ctx).await?;
        record.remove(&mut db).await?;
        db.close().await;
        Ok::<_, Fault>(())
    }
    .await;
    if let Err(e) = &removed {
        ctx.log(
            LogLevel::Error,
            format!(
                "临时库 {PREFIX}{id}_* 未能删除：{}。下次执行恢复验证时会再次清理",
                e.message
            ),
        )
        .await;
    }
    let mut items = result?;
    items.push(item("用时", duration(began.elapsed().as_secs())));
    items.push(item(
        "临时库",
        if removed.is_ok() {
            "已删除"
        } else {
            "未能删除，见日志"
        },
    ));
    Ok(json!({"items":items}))
}

async fn trial(
    ctx: &Context,
    db: &mut Db,
    tool: &Tool,
    source: &Source,
    map: &BTreeMap<String, String>,
    file: fs::File,
) -> Result<Vec<Value>> {
    for d in &source.databases {
        create(db, &map[name(d)], Some(d)).await?;
    }
    let job = Job {
        file,
        filter: Some(Filter::new(Rules {
            databases: map.clone(),
            single: source.single,
            // 所有者账号可能不在此服务端，不影响数据是否可用。
            own: true,
            pause_events: true,
            skip: ACCOUNTS,
        })),
        database: map.values().next().filter(|_| source.single).cloned(),
        action: "恢复验证",
    };
    feed::run(ctx, db, tool, job).await.map_err(|f| f.fault)?;
    let work = compare(ctx, source, map);
    tokio::select! {
        biased;
        _ = ctx.cancelled() => Err(cancelled()),
        r = work => r,
    }
}

/// 对象数量与各表行数须与备份时一致。
async fn compare(
    ctx: &Context,
    source: &Source,
    map: &BTreeMap<String, String>,
) -> Result<Vec<Value>> {
    let mut db = Db::open(ctx).await?;
    let mut problems = vec![];
    let (mut tables, mut rows) = (0u64, 0u64);
    let export = source.summary["kind"] == "export";
    for d in &source.databases {
        let (original, temporary) = (name(d), &map[name(d)]);
        let mut counts = vec![(
            "表",
            "tables WHERE table_type='BASE TABLE' AND table_schema",
            "table_count",
        )];
        if !export {
            counts.extend([
                (
                    "视图",
                    "tables WHERE table_type<>'BASE TABLE' AND table_schema",
                    "views",
                ),
                ("触发器", "triggers WHERE trigger_schema", "triggers"),
                (
                    "存储过程和函数",
                    "routines WHERE routine_schema",
                    "routines",
                ),
                ("事件", "events WHERE event_schema", "events"),
            ]);
        }
        for (label, from, key) in counts {
            let found = db
                .rows(
                    &format!("SELECT COUNT(*) FROM information_schema.{from}=?"),
                    (temporary.as_str(),),
                    CATALOG,
                )
                .await?;
            let found = found.first().and_then(|r| count(r, 0)).unwrap_or(0);
            let expected = d[key].as_u64().unwrap_or(0);
            if found != expected {
                problems.push(format!(
                    "{original} 的{label}应为 {expected}，恢复后为 {found}"
                ));
            }
        }
        let total = Source::tables(d).count();
        for (i, t) in Source::tables(d).enumerate() {
            tables += 1;
            let Some(expected) = t["rows"].as_u64() else {
                continue;
            };
            let sql = format!(
                "SELECT COUNT(*) FROM {}.{}",
                quoted(temporary),
                quoted(name(t))
            );
            match db.rows(&sql, (), COUNT).await {
                Ok(r) => {
                    let found = r.first().and_then(|r| count(r, 0)).unwrap_or(0);
                    rows += found;
                    if found != expected {
                        problems.push(format!(
                            "{original}.{} 应为 {expected} 行，恢复后为 {found} 行",
                            name(t)
                        ));
                    }
                }
                Err(e) if e.reason == "server_error" => {
                    problems.push(format!("{original}.{} 无法读取", name(t)));
                }
                Err(e) => return Err(e),
            }
            ctx.progress(Some(99), format!("核对 {original}：{}/{total}", i + 1))
                .await;
        }
    }
    db.close().await;
    if !problems.is_empty() {
        return Err(Fault::new(
            "mismatch",
            format!("恢复出的内容与备份时不一致：{}", sample(&problems)),
        ));
    }
    let mut items = vec![
        item("结论", "可以恢复"),
        item("来源", source.label.as_str()),
        item("已核对", format!("{tables} 张表，{rows} 行，与备份时一致")),
    ];
    if source.summary["tables_omitted"] == true {
        items[2] = item("已核对", "表过多，只核对了对象数量，未逐表核对行数");
    }
    if source.is("structure") {
        items[2] = item("已核对", format!("{tables} 张表，仅结构"));
    }
    if source.skipped {
        items.push(item("注意", "未包含 mysql 系统库"));
    }
    Ok(items)
}

/// 检查文件的时限，超过时只依据已检查的部分。
const INSPECT: Duration = Duration::from_secs(90);

struct Import {
    file: fs::File,
    path: PathBuf,
    contents: Contents,
    database: Option<String>,
    states: BTreeMap<String, State>,
}

impl Import {
    async fn new(ctx: &Context, db: &mut Db, input: &Value) -> Result<Self> {
        let path = PathBuf::from(input["path"].as_str().unwrap_or_default().trim());
        if !path.is_absolute() {
            return Err(invalid("请填写运行 Custos 服务的机器上的绝对路径"));
        }
        // 预览会显示开头几行，限制扩展名以免用来查看其他文件。
        let lower = path.to_string_lossy().to_lowercase();
        if ![".sql", ".sql.gz"].iter().any(|e| lower.ends_with(e)) {
            return Err(invalid("只能导入扩展名为 .sql 或 .sql.gz 的文件"));
        }
        let database = target(input)?;
        ctx.progress(None, "正在检查文件").await;
        let opened = path.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = Stop(stop.clone());
        let (file, contents) = tokio::task::spawn_blocking(move || inspect(&opened, &stop))
            .await
            .map_err(|_| Fault::new("internal", "检查文件失败"))??;
        drop(stopped);
        if contents.size == 0 {
            return Err(invalid("文件是空的"));
        }
        if let Some(s) = contents.databases.iter().find(|d| {
            SYSTEM
                .iter()
                .chain([&ACCOUNTS])
                .any(|s| s.eq_ignore_ascii_case(d))
        }) {
            return Err(invalid(format!(
                "文件会写入系统库 {s}，可能影响账号或服务端运行，请人工处理"
            )));
        }
        if contents.unqualified && database.is_none() {
            return Err(invalid("文件中有未指明数据库的语句，请填写目标数据库"));
        }
        let mut names = contents.databases.clone();
        names.extend(database.clone());
        let states = State::read(db, &names).await?;
        Ok(Self {
            file,
            path,
            contents,
            database,
            states,
        })
    }
}

/// 离开作用域时通知阻塞线程停止。
struct Stop(Arc<std::sync::atomic::AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn inspect(
    path: &std::path::Path,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<(fs::File, Contents)> {
    use std::io::{Read, Seek};
    let failed = |_| {
        Fault::new(
            "read_failed",
            "无法读取文件。请确认它是普通文件，且运行 Custos 服务的账号有读取权限",
        )
    };
    let mut file = feed::open(path).map_err(failed)?;
    let copy = file.try_clone().map_err(failed)?;
    let mut input = feed::decode(copy, Arc::new(AtomicU64::new(0))).map_err(failed)?;
    let mut contents = Contents::default();
    let mut buf = vec![0; 256 * 1024];
    let deadline = std::time::Instant::now() + INSPECT;
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        let n = input
            .read(&mut buf)
            .map_err(|_| Fault::new("damaged", "文件内容损坏，无法读取或解压"))?;
        if n == 0 {
            contents.end_line();
            contents.complete = true;
            break;
        }
        contents.feed(&buf[..n]);
        if std::time::Instant::now() > deadline {
            break;
        }
    }
    drop(input);
    file.rewind().map_err(failed)?;
    Ok((file, contents))
}

pub async fn import_preview(ctx: &Context, db: &mut Db, input: &Value) -> Result {
    tools::select(ctx, db).await?.client()?;
    let i = Import::new(ctx, db, input).await?;
    let c = &i.contents;
    let on_disk = i.file.metadata().map_or(0, |m| m.len());
    let mut items = vec![
        item("文件", i.path.display().to_string()),
        item(
            "大小",
            if c.complete {
                format!("{}（解压后 {}）", size(on_disk), size(c.size))
            } else {
                size(on_disk)
            },
        ),
    ];
    for (name, s) in &i.states {
        let text = match (s.exists, s.empty()) {
            (false, _) => "不存在".into(),
            (true, true) => "已存在，没有内容".into(),
            _ => format!("已存在，{} 张表和视图，{}", s.tables.len(), size(s.bytes)),
        };
        items.push(item(&format!("涉及 {name}"), text));
    }
    if i.database.as_ref().is_some_and(|d| !i.states[d].exists) {
        items.push(item("目标数据库", "将新建"));
    }
    if !c.drops.is_empty() {
        let names: Vec<_> = c.drops.iter().cloned().collect();
        items.push(item(
            "危险",
            format!("文件会删除整个数据库 {}", sample(&names)),
        ));
    }
    if !c.complete {
        items.push(item(
            "注意",
            format!(
                "文件较大，只检查了前 {}，其余内容可能涉及更多数据库",
                size(c.size)
            ),
        ));
    }
    items.push(item(
        "注意",
        "只能识别常见写法，存储过程等可能修改未列出的数据库。请只导入可信的文件",
    ));
    items.push(item("开头内容", c.head.join("\n")));
    let place = i
        .database
        .as_ref()
        .map_or(String::new(), |d| format!(" {d}"));
    let mut output =
        json!({"items":items,"command":format!("mysql{place} < {}", i.path.display())});
    before(&mut output, input, &i.states);
    Ok(output)
}

pub async fn import(ctx: &Context, input: &Value) -> Result {
    let began = Instant::now();
    let prepare = async {
        let mut db = Db::open(ctx).await?;
        let tool = tools::select(ctx, &db).await?;
        let i = Import::new(ctx, &mut db, input).await?;
        guard(ctx, input, &i.states)?;
        Ok::<_, Fault>((db, tool, i))
    };
    let (mut db, tool, i) = tokio::select! {
        biased;
        _ = ctx.cancelled() => return Err(cancelled()),
        r = prepare => r?,
    };
    if let Some(d) = i.database.as_ref().filter(|d| !i.states[*d].exists) {
        create(&mut db, d, None).await?;
    }
    db.close().await;
    let targets: Vec<_> = i.states.keys().cloned().collect();
    let job = Job {
        file: i.file,
        filter: None,
        database: i.database,
        action: "导入",
    };
    if let Err(f) = feed::run(ctx, &db, &tool, job).await {
        return Err(incomplete(ctx, f, "导入", &targets).await);
    }
    let mut items = vec![
        item("文件", i.path.display().to_string()),
        item(
            "涉及的数据库",
            if targets.is_empty() {
                "未识别到".into()
            } else {
                sample(&targets)
            },
        ),
        item("已执行", size(i.contents.size)),
        item("用时", duration(began.elapsed().as_secs())),
    ];
    items.extend(saved(ctx));
    Ok(json!({"items":items}))
}

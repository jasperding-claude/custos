use super::{
    Result,
    client::{Db, Fault, QUERY, count, text},
    duration, item, table,
};
use custos_protocol::LogLevel;
use mysql_async::{Params, Row, Value as Sql};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant, sleep};

const MAX_LOCKS: usize = 200;
/// 多个会话排队等同一行时，关系数按平方增长。
const MAX_PAIRS: usize = 1000;

/// 在服务端截断语句，避免传输和展示完整内容。
fn statement(column: &str) -> String {
    format!("LEFT({column},200), CHAR_LENGTH({column})>200")
}

fn shown(row: &Row, index: usize) -> (Option<String>, bool) {
    let cut = count(row, index + 1) == Some(1);
    (
        text(row, index).map(|s| if cut { s + " …" } else { s }),
        cut,
    )
}

pub async fn list(db: &mut Db, input: &Value, own: &[u32]) -> Result {
    let limit = input["limit"].as_u64().unwrap_or(100).clamp(1, 500);
    let (locks, warnings) = waits(db, true).await;
    let ids: std::collections::BTreeSet<_> = locks
        .iter()
        .flat_map(|r| [r["waiting_id"].as_u64(), r["blocking_id"].as_u64()])
        .flatten()
        .collect();
    let mut sql = format!(
        "SELECT id,user,host,db,command,time,state,{} FROM information_schema.processlist
         WHERE id<>CONNECTION_ID()",
        statement("info")
    );
    let mut params: Vec<Sql> = Vec::new();
    for id in own {
        sql += " AND id<>?";
        params.push((*id).into());
    }
    // 关联双方单独读取，既不占普通行名额，也不受普通行筛选影响。
    let mut related = Vec::new();
    if !ids.is_empty() {
        let placeholders = vec!["?"; ids.len()].join(",");
        params.extend(ids.into_iter().map(Sql::from));
        related = db
            .rows(
                &format!("{sql} AND id IN ({placeholders}) ORDER BY id"),
                Params::Positional(params.clone()),
                QUERY,
            )
            .await?;
        sql += &format!(" AND id NOT IN ({placeholders})");
    }
    for (key, column) in [("user", "user"), ("database", "db")] {
        if let Some(v) = input[key].as_str().filter(|v| !v.is_empty()) {
            sql += &format!(" AND {column}=?");
            params.push(v.into());
        }
    }
    if let Some(n) = input["min_seconds"].as_u64().filter(|n| *n > 0) {
        sql += " AND time>=?";
        params.push(n.into());
    }
    if input["include_idle"] == false {
        sql += " AND command<>'Sleep'";
    }
    sql += " ORDER BY command='Sleep', time DESC, id LIMIT ?";
    params.push((limit + 1).into());
    let params = Params::Positional(params);
    let mut rows = db.rows(&sql, params, QUERY).await?;
    let mut notes = vec![
        "语句只显示前 200 个字符，可能含业务数据，请注意保密".to_owned(),
        "时长为当前状态的持续时间，不是连接的总时长".to_owned(),
    ];
    if rows.len() as u64 > limit {
        rows.truncate(limit as usize);
        notes.push(format!("普通会话较多，只显示 {limit} 条，请增加筛选条件"));
    }
    if !locks.is_empty() {
        notes.push("阻塞关联会话始终列在前面，不受查询条件和条数限制".into());
    }
    related.append(&mut rows);
    let rows = related;
    if !process_privilege(db).await {
        notes.push("该账号可能没有 PROCESS 权限，此时只能看到自己的会话".into());
    }
    db.log(LogLevel::Info, format!("显示 {} 个会话", rows.len()))
        .await;

    let partial = !warnings.is_empty();
    notes.extend(warnings);
    let rows = rows
        .iter()
        .map(|r| {
            let (statement, truncated) = shown(r, 7);
            json!({
                "id": count(r, 0), "user": text(r, 1), "host": text(r, 2), "db": text(r, 3),
                "command": text(r, 4), "seconds": count(r, 5), "state": text(r, 6),
                "statement": statement, "truncated": truncated,
                "actions": kill_action(count(r, 0), text(r, 1), text(r, 2))
            })
        })
        .collect();
    let rows = hierarchy(rows, &locks);
    // 与概况使用相同的全局计数，避免受账号可见范围、过滤和截断影响。
    let mut total = json!("未知");
    let mut active = json!("未知");
    match db
        .rows(
            "SHOW GLOBAL STATUS WHERE Variable_name IN ('Threads_connected','Threads_running')",
            (),
            QUERY,
        )
        .await
    {
        Ok(values) => {
            for r in values {
                if let Some(n) = text(&r, 1).and_then(|s| s.parse::<u64>().ok()) {
                    match text(&r, 0).as_deref() {
                        Some("Threads_connected") => total = json!(n),
                        Some("Threads_running") => active = json!(n),
                        _ => (),
                    }
                }
            }
        }
        Err(e) => notes.push(format!("全局会话数无法获取，{}", e.message)),
    }
    let waiting = locks
        .iter()
        .filter_map(|r| r["waiting_id"].as_u64())
        .collect::<std::collections::HashSet<_>>()
        .len();
    let mut result = table(
        &[
            ("id", "编号"),
            ("user", "账号"),
            ("host", "来源"),
            ("db", "数据库"),
            ("command", "类型"),
            ("seconds", "时长"),
            ("state", "状态"),
            ("statement", "语句"),
        ],
        rows,
        notes,
    );
    result["metrics"] = json!([
        {"title":"会话","value":total,"unit":"个"},
        {"title":"正在执行","value":active,"unit":"个"},
        lock_metric(waiting,"个",partial)
    ]);
    Ok(result)
}

// 按可见的阻塞边拓扑排序。多阻塞方取最大深度，环中无根时从剩余第一行断环。
fn hierarchy(mut rows: Vec<Value>, locks: &[Value]) -> Vec<Value> {
    use std::collections::{BTreeSet, HashMap};
    let index: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((r["id"].as_u64()?, i)))
        .collect();
    let mut children = vec![Vec::new(); rows.len()];
    let mut indegree = vec![0usize; rows.len()];
    let mut pending = BTreeSet::new();
    for lock in locks {
        let pos = |key: &str| lock[key].as_u64().and_then(|id| index.get(&id)).copied();
        let parent = pos("blocking_id");
        if let Some(j) = parent {
            pending.insert(j);
        }
        if let Some(i) = pos("waiting_id") {
            pending.insert(i);
            rows[i]["tone"] = json!("warn");
            rows[i]["tones"] = json!({"state":"warn"});
            rows[i]["state"] = json!(format!("等待 #{}", lock["blocking_id"]));
            if let Some(j) = parent {
                children[j].push(i);
                indegree[i] += 1;
            }
        }
    }
    // 就绪队列只包含关联会话，优先输出已就绪的子节点，普通会话保持原序。
    let mut ready: BTreeSet<_> = pending
        .iter()
        .copied()
        .filter(|&i| indegree[i] == 0)
        .map(|i| (true, i))
        .collect();
    let mut levels = vec![0usize; rows.len()];
    let mut order = Vec::with_capacity(rows.len());
    while let Some(&first) = pending.first() {
        let i = ready.pop_first().map_or(first, |(_, i)| i);
        pending.remove(&i);
        order.push(i);
        for &child in &children[i] {
            if pending.contains(&child) {
                levels[child] = levels[child].max(levels[i] + 1);
                indegree[child] -= 1;
                if indegree[child] == 0 {
                    ready.insert((false, child));
                }
            }
        }
    }
    let mut out = Vec::with_capacity(rows.len());
    for i in order.into_iter().chain(0..rows.len()) {
        if rows[i].is_null() {
            continue;
        }
        let level = levels[i];
        let mut row = rows[i].take();
        row["level"] = json!(level);
        if !children[i].is_empty() && row["tone"].is_null() {
            row["tone"] = json!("bad");
            row["tones"] = json!({"state":"bad"});
            row["state"] = json!("阻塞中");
        }
        if row["command"] != "Sleep" || !row["tone"].is_null() {
            let seconds = row["seconds"].as_u64().unwrap_or_default();
            if seconds >= 60 {
                row["tones"]["seconds"] = json!(if seconds >= 600 { "bad" } else { "warn" });
            }
        }
        out.push(row);
    }
    out
}

/// 供界面从结果行直接进入终止会话，并填好需要核对的三项。
fn kill_action(id: Option<u64>, user: Option<String>, host: Option<String>) -> Value {
    match (id, user, host) {
        (Some(id), Some(user), Some(host)) if !system(&user) && !host.is_empty() => {
            json!([{"id":"kill_session","input":{"session_id":id,"user":user,"host":host}}])
        }
        _ => json!([]),
    }
}

fn system(user: &str) -> bool {
    matches!(user, "system user" | "event_scheduler")
}

/// 无法判断时按没有处理，提示中写明“可能”。通过角色授予的权限不在此表中。
async fn process_privilege(db: &mut Db) -> bool {
    if let Some(v) = db.process {
        return v;
    }
    let sql = "SELECT COUNT(*) FROM information_schema.user_privileges
        WHERE privilege_type = 'PROCESS'
        AND grantee=CONCAT('''',REPLACE(CURRENT_USER(),'@','''@'''),'''')";
    let value = matches!(db.rows(sql, (), QUERY).await, Ok(rows) if rows.first().and_then(|r| count(r, 0)) > Some(0));
    db.process = Some(value);
    value
}

async fn waits(db: &mut Db, pairs: bool) -> (Vec<Value>, Vec<String>) {
    let mut rows = Vec::new();
    let mut notes = Vec::new();
    let modern = !db.maria && db.number >= (8, 0, 0);
    for (kind, sql, probe, need) in [
        (
            "行锁",
            row_locks(modern, pairs),
            "SELECT 1 FROM information_schema.innodb_trx WHERE trx_state='LOCK WAIT' LIMIT 1",
            if modern {
                "PROCESS 权限和 performance_schema 的 SELECT 权限"
            } else {
                "PROCESS 权限"
            },
        ),
        (
            "元数据锁",
            metadata_locks(pairs),
            "SELECT 1 FROM performance_schema.threads WHERE processlist_state='Waiting for table metadata lock' LIMIT 1",
            "performance_schema 的 SELECT 权限",
        ),
    ] {
        if kind == "元数据锁" {
            match instrumented(db).await {
                Ok(true) => (),
                Ok(false) => {
                    notes.push(
                        "元数据锁：不支持，服务端未启用相应的 performance_schema 监测".into(),
                    );
                    continue;
                }
                Err(e) => {
                    notes.push(explain(kind, e, need));
                    continue;
                }
            }
        }
        match db.rows(probe, (), QUERY).await {
            Ok(found) if found.is_empty() => continue,
            Ok(_) => (),
            Err(e) => {
                notes.push(explain(kind, e, need));
                continue;
            }
        }
        match db.rows(&sql, (), QUERY).await {
            Ok(found) if found.is_empty() => notes.push(format!(
                "{kind}：检测到等待，但未取得阻塞关系，等待可能已结束"
            )),
            Ok(found) if pairs => {
                if found.len() > MAX_PAIRS {
                    notes.push(format!(
                        "{kind}：等待关系很多，只列出最早的 {MAX_PAIRS} 组，请优先处理最前面的阻塞会话"
                    ));
                }
                rows.extend(
                    found
                        .iter()
                        .take(MAX_PAIRS)
                        .map(|r| json!({"waiting_id":count(r,0),"blocking_id":count(r,1)})),
                );
            }
            Ok(found) => {
                if found.len() > MAX_LOCKS {
                    notes.push(format!("{kind}：等待较多，只显示 {MAX_LOCKS} 条"));
                }
                rows.extend(found.iter().take(MAX_LOCKS).map(|r| {
                    let (statement, truncated) = shown(r, 9);
                    json!({
                        "id":json!([kind,count(r,0),count(r,5),text(r,4)]).to_string(),
                        "tone":"warn","tones":{"blocking_id":"bad","seconds":"warn"},
                        "kind": kind, "waiting_id": count(r, 0), "waiting_user": text(r, 1),
                        "waiting_host": text(r, 2), "seconds": count(r, 3), "object": text(r, 4),
                        "blocking_id": count(r, 5), "blocking_user": text(r, 6),
                        "blocking_host": text(r, 7), "blocking_seconds": count(r, 8),
                        "statement": statement, "truncated": truncated,
                        "actions": kill_action(count(r, 5), text(r, 6), text(r, 7))
                    })
                }));
                if kind == "元数据锁" && !found.is_empty() {
                    notes.push(
                        "元数据锁列出同一对象的所有持有者，其中部分未必是真正的阻塞方".into(),
                    );
                }
            }
            Err(e) => notes.push(explain(kind, e, need)),
        }
    }
    for note in &notes {
        db.log(LogLevel::Warn, note.clone()).await;
    }
    (rows, notes)
}

pub async fn locks(db: &mut Db) -> Result {
    let (rows, mut notes) = waits(db, false).await;
    let partial = !notes.is_empty();
    if !partial || !rows.is_empty() {
        db.log(LogLevel::Info, format!("发现 {} 组等待关系", rows.len()))
            .await;
    }
    if rows.is_empty() && !partial {
        notes.insert(0, "当前没有发现锁等待".into());
    }
    let n = rows.len();
    let mut result = table(
        &[
            ("kind", "类型"),
            ("waiting_id", "等待的会话"),
            ("waiting_user", "账号"),
            ("seconds", "已等待"),
            ("object", "对象"),
            ("blocking_id", "阻塞它的会话"),
            ("blocking_user", "阻塞方账号"),
            ("blocking_host", "阻塞方来源"),
            ("blocking_seconds", "阻塞方事务时长"),
            ("statement", "等待的语句"),
        ],
        rows,
        notes,
    );
    result["metrics"] = json!([lock_metric(n, "组", partial)]);
    Ok(result)
}

// 监测未启用或缺少权限时，不能把不完整的空结果标成正常。
fn lock_metric(n: usize, unit: &str, partial: bool) -> Value {
    if n == 0 && partial {
        return json!({"title":"锁等待","value":"未知","tone":"warn"});
    }
    json!({"title":"锁等待","value":n,"unit":unit,"tone":if n>0{"warn"}else{"ok"}})
}

fn explain(kind: &str, e: Fault, need: &str) -> String {
    if e.denied() {
        format!("{kind}：无法获取，需要 {need}")
    } else {
        format!("{kind}：无法获取，{}", e.message)
    }
}

/// 8.0 将锁信息移到 performance_schema。MariaDB 与 5.7 相同。
fn row_locks(modern: bool, pairs: bool) -> String {
    let source = if modern {
        "performance_schema.data_lock_waits w
         JOIN information_schema.innodb_trx r ON r.trx_id=w.requesting_engine_transaction_id
         JOIN information_schema.innodb_trx b ON b.trx_id=w.blocking_engine_transaction_id"
    } else {
        "information_schema.innodb_lock_waits w
         JOIN information_schema.innodb_trx r ON r.trx_id=w.requesting_trx_id
         JOIN information_schema.innodb_trx b ON b.trx_id=w.blocking_trx_id"
    };
    if pairs {
        return format!(
            "SELECT r.trx_mysql_thread_id, b.trx_mysql_thread_id FROM {source}
             GROUP BY r.trx_mysql_thread_id, b.trx_mysql_thread_id
             ORDER BY MIN(b.trx_started) LIMIT {}",
            MAX_PAIRS + 1
        );
    }
    let details = if modern {
        "JOIN performance_schema.data_locks l ON l.engine_lock_id=w.requesting_engine_lock_id"
    } else {
        "JOIN information_schema.innodb_locks l ON l.lock_id=w.requested_lock_id"
    };
    let object = if modern {
        "CONCAT(l.object_schema,'.',l.object_name)"
    } else {
        "REPLACE(l.lock_table,'`','')"
    };
    format!(
        "SELECT DISTINCT r.trx_mysql_thread_id, rp.user, rp.host,
           TIMESTAMPDIFF(SECOND,r.trx_wait_started,NOW()), {object},
           b.trx_mysql_thread_id, bp.user, bp.host,
           TIMESTAMPDIFF(SECOND,b.trx_started,NOW()), {}
         FROM {source} {details}
         LEFT JOIN information_schema.processlist rp ON rp.id=r.trx_mysql_thread_id
         LEFT JOIN information_schema.processlist bp ON bp.id=b.trx_mysql_thread_id
         ORDER BY 4 DESC LIMIT {}",
        statement("r.trx_query"),
        MAX_LOCKS + 1
    )
}

fn metadata_locks(pairs: bool) -> String {
    let source = "FROM performance_schema.metadata_locks w
         JOIN performance_schema.metadata_locks g
           ON g.object_type=w.object_type AND g.object_schema=w.object_schema
           AND g.object_name=w.object_name AND g.lock_status='GRANTED'
           AND g.owner_thread_id<>w.owner_thread_id
         JOIN performance_schema.threads wt ON wt.thread_id=w.owner_thread_id
         JOIN performance_schema.threads gt ON gt.thread_id=g.owner_thread_id
         WHERE w.lock_status='PENDING' AND w.object_type='TABLE'";
    if pairs {
        return format!(
            "SELECT DISTINCT wt.processlist_id, gt.processlist_id {source} LIMIT {}",
            MAX_PAIRS + 1
        );
    }
    format!(
        "SELECT DISTINCT wt.processlist_id, wt.processlist_user, wt.processlist_host,
           wt.processlist_time, CONCAT(w.object_schema,'.',w.object_name),
           gt.processlist_id, gt.processlist_user, gt.processlist_host, gt.processlist_time, {}
         {source} ORDER BY 4 DESC LIMIT {}",
        statement("wt.processlist_info"),
        MAX_LOCKS + 1
    )
}

/// 5.7 默认不监测元数据锁，此时查询结果为空，不能说成没有等待。
async fn instrumented(db: &mut Db) -> Result<bool> {
    if let Some(v) = &db.mdl {
        return v.clone();
    }
    let sql = "SELECT COUNT(*) FROM performance_schema.setup_instruments
        WHERE name='wait/lock/metadata/sql/mdl' AND enabled='YES' AND @@performance_schema=1";
    let result = db
        .rows(sql, (), QUERY)
        .await
        .map(|rows| rows.first().and_then(|r| count(r, 0)) == Some(1));
    if result.is_ok() || result.as_ref().is_err_and(|e| e.denied()) {
        db.mdl = Some(result.clone());
    }
    result
}

/// 编号可能在重启后重复，因此同时核对账号和来源。
async fn find(db: &mut Db, id: u64) -> Result<Option<Value>> {
    let sql = format!(
        "SELECT id,user,host,db,command,time,state,{} FROM information_schema.processlist WHERE id=?",
        statement("info")
    );
    let rows = db.rows(&sql, (id,), QUERY).await?;
    Ok(rows.first().map(|r| {
        json!({
            "id": id, "user": text(r, 1), "host": text(r, 2), "db": text(r, 3),
            "command": text(r, 4), "seconds": count(r, 5), "state": text(r, 6),
            "statement": shown(r, 7).0
        })
    }))
}

fn same(session: &Value, input: &Value) -> bool {
    session["user"] == input["user"] && session["host"] == input["host"]
}

pub async fn check(db: &mut Db, input: &Value) -> Result {
    let id = input["session_id"]
        .as_u64()
        .ok_or_else(|| Fault::new("invalid_input", "会话编号不正确"))?;
    let Some(session) = find(db, id).await? else {
        let mut message = "该会话已不存在，可能已经结束".to_owned();
        if !process_privilege(db).await {
            message += "；该账号也可能没有 PROCESS 权限，看不到其他账号的会话";
        }
        return Err(Fault::new("session_missing", message));
    };
    if db.session().map(u64::from) == Some(id) {
        return Err(Fault::new(
            "session_protected",
            "不能终止本次操作自身的会话",
        ));
    }
    if session["user"].as_str().is_some_and(system) || session["command"] == "Daemon" {
        return Err(Fault::new("session_protected", "不能终止服务端的系统线程"));
    }
    if !same(&session, input) {
        return Err(Fault::new(
            "session_changed",
            "该编号对应的会话与填写的账号或来源不一致，请重新查看当前会话",
        ));
    }
    Ok(session)
}

pub async fn preview(db: &mut Db, input: &Value) -> Result {
    let s = check(db, input).await?;
    let mut items = vec![
        item("会话编号", s["id"].clone()),
        item("账号", s["user"].clone()),
        item("来源", s["host"].clone()),
        item("数据库", s["db"].as_str().unwrap_or("未选择")),
        item("类型", s["command"].clone()),
        item(
            "当前状态已持续",
            s["seconds"].as_u64().map_or("未知".into(), duration),
        ),
        item("语句", s["statement"].as_str().unwrap_or("无")),
        item("未提交的事务", transaction(db, &s["id"]).await),
    ];
    if s["command"]
        .as_str()
        .is_some_and(|c| c.starts_with("Binlog Dump"))
    {
        items.push(item("注意", "这是从库的复制连接，终止后从库会自动重连"));
    }
    items.push(item(
        "影响",
        "连接将被断开，未提交的事务会回滚。改动较多时回滚可能持续很久，期间锁不会释放",
    ));
    Ok(json!({"items":items,"command":format!("KILL CONNECTION {};",s["id"])}))
}

async fn transaction(db: &mut Db, id: &Value) -> String {
    let sql = "SELECT trx_rows_modified, TIMESTAMPDIFF(SECOND,trx_started,NOW())
        FROM information_schema.innodb_trx WHERE trx_mysql_thread_id=?";
    match db.rows(sql, (id.as_u64(),), QUERY).await {
        Ok(rows) => rows.first().map_or("无".into(), |r| {
            format!(
                "有，已修改约 {} 行，已持续 {}",
                count(r, 0).unwrap_or(0),
                duration(count(r, 1).unwrap_or(0))
            )
        }),
        Err(e) if e.denied() => "无法获取，需要 PROCESS 权限".into(),
        Err(e) => format!("无法获取，{}", e.message),
    }
}

/// `session` 来自刚完成的 `check`。
pub async fn kill(mut db: Db, session: Value) -> Result {
    let id = session["id"]
        .as_u64()
        .ok_or_else(|| Fault::new("invalid_input", "会话编号不正确"))?;
    db.log(LogLevel::Warn, format!("终止会话 {id}")).await;
    // KILL 不支持参数绑定，编号已是整数。
    match db.rows(&format!("KILL CONNECTION {id};"), (), QUERY).await {
        Ok(_) => (),
        Err(e) if e.reason == "session_missing" => {
            db.close().await;
            return Err(Fault::new("session_missing", "该会话在执行前已经结束"));
        }
        // 指令可能已经生效，不能说成没有执行。
        Err(e) if matches!(e.reason, "timeout" | "disconnected") => {
            return Err(Fault::new(
                "unknown_result",
                "已发出终止指令，但没有收到结果。请在当前会话中确认",
            ));
        }
        Err(e) => return Err(e),
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let state = loop {
        match find(&mut db, id).await {
            Ok(Some(s)) if same(&s, &session) => {
                if Instant::now() >= deadline {
                    break "已发出终止指令，会话仍在清理，可能正在回滚";
                }
            }
            Ok(_) => break "已终止",
            Err(_) => break "已发出终止指令，但无法确认会话是否已经结束",
        }
        sleep(Duration::from_millis(100)).await;
    };
    db.log(LogLevel::Info, state).await;
    db.close().await;
    Ok(json!({"items":[
        item("结果", state),
        item("会话编号", id),
        item("账号", session["user"].clone()),
        item("来源", session["host"].clone()),
    ]}))
}

#[test]
fn cycles_and_shared_waiters() {
    let rows = (0..=5).map(|i| json!({"id":i,"seconds":i*150})).collect();
    let edges = [(1, 2), (2, 1), (3, 2), (3, 4), (5, 3)]
        .map(|(child, parent)| json!({"waiting_id":child,"blocking_id":parent}));
    let result = hierarchy(rows, &edges);
    assert_eq!(result.len(), 6);
    assert_eq!(result[5]["id"], 0);
    assert_eq!(result[0]["id"], 4);
    assert_eq!(result[0]["tones"]["seconds"], "bad");
    assert_eq!(result[4]["id"], 5);
    assert_eq!(result[4]["level"], 3);
}

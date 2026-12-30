//! 把 SQL 流式送入官方 mysql 客户端执行。
use super::Result;
use crate::{
    client::{Db, Fault, QUERY},
    dump::{self, cancelled, size},
    filter::{Filter, quoted},
    tools::{self, Tool},
};
use custos_plugin_sdk::Context;
use custos_protocol::LogLevel;
use std::{
    fs::File,
    io::{BufReader, ErrorKind, Read},
    path::Path,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin},
    sync::{mpsc, oneshot},
    time::{Duration, Instant},
};

const CHUNK: usize = 256 * 1024;
/// 等待其他会话释放表的秒数。
const LOCK_WAIT: u32 = 300;

/// 统计已读取的字节，用于显示进度。
struct Counted(File, Arc<AtomicU64>);
impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// 按内容识别 gzip，返回解压后的读取器。
pub fn decode(mut file: File, read: Arc<AtomicU64>) -> std::io::Result<Box<dyn Read + Send>> {
    let mut head = [0; 2];
    let mut n = 0;
    while n < 2 {
        match file.read(&mut head[n..])? {
            0 => break,
            k => n += k,
        }
    }
    read.fetch_add(n as u64, Ordering::Relaxed);
    let input = Read::chain(
        std::io::Cursor::new(head[..n].to_vec()),
        Counted(file, read),
    );
    let input = BufReader::with_capacity(CHUNK, input);
    Ok(if head[..n] == [0x1f, 0x8b] {
        Box::new(flate2::bufread::MultiGzDecoder::new(input))
    } else {
        Box::new(input)
    })
}

pub struct Job {
    pub file: File,
    pub filter: Option<Filter>,
    /// 登录后使用的库。
    pub database: Option<String>,
    pub action: &'static str,
}

/// 执行的结果。只要开始发送内容，目标就可能已被修改。
pub struct Failure {
    pub fault: Fault,
    pub touched: bool,
}

/// 读取、解压并处理，在阻塞线程中运行。接收端关闭时停止。
fn produce(job: Job, read: Arc<AtomicU64>, parts: mpsc::Sender<Result<Option<Vec<u8>>>>) {
    let failed = |e: std::io::Error| match e.kind() {
        ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::UnexpectedEof => {
            Fault::new("damaged", "文件内容损坏，无法解压")
        }
        _ => Fault::new("read_failed", "读取文件失败"),
    };
    let mut filter = job.filter;
    let work = || -> Result<()> {
        let mut input = decode(job.file, read).map_err(failed)?;
        let mut buf = vec![0; CHUNK];
        loop {
            let n = match input.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(failed(e)),
            };
            let mut out = vec![];
            match &mut filter {
                Some(f) if n == 0 => f.end(&mut out)?,
                Some(f) => f.feed(&buf[..n], &mut out)?,
                None => out.extend_from_slice(&buf[..n]),
            }
            if !out.is_empty() && parts.blocking_send(Ok(Some(out))).is_err() {
                return Ok(());
            }
            if n == 0 {
                let _ = parts.blocking_send(Ok(None));
                return Ok(());
            }
        }
    };
    if let Err(e) = work() {
        let _ = parts.blocking_send(Err(e));
    }
}

/// 等待期间每分钟提示一次，避免看起来像卡住。
async fn patient<T>(ctx: &Context, work: impl Future<Output = T>) -> T {
    tokio::pin!(work);
    let mut minutes = 0;
    loop {
        tokio::select! {
            r = &mut work => return r,
            _ = tokio::time::sleep(Duration::from_secs(60)) => {
                minutes += 1;
                ctx.log(
                    LogLevel::Warn,
                    format!("当前语句已执行 {minutes} 分钟，可能数据较多，或有其他会话正占用该表，可在“会话”中查看"),
                )
                .await;
            }
        }
    }
}

struct Sender<'a> {
    ctx: &'a Context,
    /// 切换数据库并取得会话编号，占一行。
    first: String,
    action: &'static str,
    total: u64,
    read: Arc<AtomicU64>,
}

impl Sender<'_> {
    /// 客户端提前退出时返回 false，原因见其标准错误。
    async fn run(
        &self,
        mut stdin: ChildStdin,
        connected: oneshot::Receiver<()>,
        mut parts: mpsc::Receiver<Result<Option<Vec<u8>>>>,
        touched: &std::sync::atomic::AtomicBool,
    ) -> Result<bool> {
        // 先取得会话编号，取消时才能确认服务端已停止执行。
        if stdin.write_all(self.first.as_bytes()).await.is_err()
            || stdin.flush().await.is_err()
            || connected.await.is_err()
        {
            return Ok(false);
        }
        let mut sent = 0u64;
        let mut reported = Instant::now();
        while let Some(part) = parts.recv().await {
            let Some(data) = part? else {
                drop(stdin);
                return Ok(true);
            };
            touched.store(true, Ordering::Relaxed);
            if patient(self.ctx, stdin.write_all(&data)).await.is_err() {
                return Ok(false);
            }
            sent += data.len() as u64;
            if reported.elapsed() >= Duration::from_secs(1) {
                reported = Instant::now();
                let done = self.read.load(Ordering::Relaxed);
                let percent = (done as f64 / self.total.max(1) as f64 * 100.0).min(99.0) as u8;
                let message = format!("{}中，已执行 {}", self.action, size(sent));
                self.ctx.progress(Some(percent), message).await;
            }
        }
        Err(Fault::new("internal", "读取线程异常退出"))
    }
}

/// 读取会话编号，之后丢弃查询结果。
async fn drain(from: impl AsyncRead + Unpin, session: &AtomicU64, connected: oneshot::Sender<()>) {
    let mut from = tokio::io::BufReader::new(from);
    let mut line = String::new();
    if from.read_line(&mut line).await.is_ok()
        && let Ok(id) = line.trim().parse()
    {
        session.store(id, Ordering::Relaxed);
        let _ = connected.send(());
    }
    let mut buf = [0; 8192];
    while let Ok(1..) = from.read(&mut buf).await {}
}

/// 错误原文可能含数据，只取编号与行号。
fn explain(raw: &[u8], action: &str) -> Fault {
    let text = String::from_utf8_lossy(raw);
    let found = text.lines().find_map(|l| {
        let rest = l.strip_prefix("ERROR ")?;
        let code: u16 = rest.split([' ', ':']).next()?.parse().ok()?;
        let line = rest
            .split_once(" at line ")
            .and_then(|(_, r)| r.split(':').next()?.trim().parse::<u64>().ok());
        Some((code, line))
    });
    let Some((code, line)) = found else {
        let what = if text.contains("ASCII '\\0'") {
            "内容不是文本形式的 SQL"
        } else {
            "mysql 客户端异常退出，没有给出可识别的原因"
        };
        return Fault::new("restore_failed", what);
    };
    let hint = match code {
        1064 => {
            "SQL 语法错误。文件中的 mysql 客户端命令（如 source、system）不会执行，也会报此错误"
        }
        1062 => "主键或唯一键重复，目标中已有相同的数据",
        1050 => "表已存在，而内容中没有先删除它的语句",
        1146 => "表不存在",
        1046 => "没有指定数据库",
        1049 => "数据库不存在",
        1044 | 1045 | 1142 | 1227 | 1370 | 1419 => {
            "权限不足。若因 DEFINER 引起，可选择由当前账号作为所有者"
        }
        1449 => "DEFINER 账号不存在，可选择由当前账号作为所有者",
        1153 | 2020 => "单条语句超过服务端的 max_allowed_packet，请调大后重试",
        1115 | 1273 => "服务端不支持所用的字符集或排序规则，内容可能来自更高版本",
        1451 | 1452 => "违反外键约束",
        1021 | 1114 | 3 => "服务端磁盘空间或表空间已满",
        1205 | 1213 => "等待锁超时：有其他会话正在使用该表，可在“会话”中查看，待其结束后重试",
        2013 | 2006 | 1053 | 1317 | 1927 => "连接中断",
        2026 => "无法建立加密连接，请检查证书与 TLS 版本",
        2059 => "客户端不支持该账号的认证方式，可安装 8.4 版本的客户端工具",
        _ => "服务端拒绝执行",
    };
    let reason = match code {
        1044 | 1045 | 1142 | 1227 | 1370 | 1419 => "permission_denied",
        2013 | 2006 | 1053 | 1317 | 1927 => "disconnected",
        2026 => "tls_failed",
        2059 => "tool_incompatible",
        _ => "restore_failed",
    };
    // 首行是取会话编号的语句。
    let place = line.map_or(String::new(), |n| {
        format!("，{action}内容第 {} 行", n.saturating_sub(1).max(1))
    });
    Fault::new(reason, format!("{hint}（MySQL 错误 {code}{place}）"))
}

/// 客户端结束后，服务端仍会执行完已收到的语句。终止会话并确认其消失。
async fn end_session(ctx: &Context, id: u64) -> Result<()> {
    let mut db = Db::open(ctx).await?;
    match db.rows(&format!("KILL CONNECTION {id}"), (), QUERY).await {
        Err(e) if e.reason != "session_missing" => return Err(e),
        _ => (),
    }
    let sql = format!("SELECT 1 FROM information_schema.processlist WHERE id={id}");
    for _ in 0..50 {
        if db.rows(&sql, (), QUERY).await?.is_empty() {
            db.close().await;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(Fault::timeout())
}

/// 执行全部内容。失败或取消时，返回前确认客户端与服务端会话都已结束。
pub async fn run(
    ctx: &Context,
    db: &Db,
    tool: &Tool,
    job: Job,
) -> std::result::Result<(), Failure> {
    let clean = |fault| Failure {
        fault,
        touched: false,
    };
    let program = tool.client().map_err(clean)?;
    let extra: Vec<(&'static str, String)> = [
        // 否则内容中的 \!、system、source、tee 等会在本机执行。
        ("binary-mode", "1"),
        ("local-infile", "0"),
        // 默认会删去存储过程等正文中的注释。
        ("comments", "1"),
        ("column-names", "0"),
        ("unbuffered", "1"),
        // 重连会丢失当前库与会话设置。
        ("reconnect", "0"),
        ("max-allowed-packet", "1G"),
        ("init-command", "SET NAMES utf8mb4"),
    ]
    .map(|(k, v)| (k, v.to_owned()))
    .into();
    // 登录时指定的库名会被 5.7 以 latin1 解释，因此在设置字符集之后再切换。
    let first = match &job.database {
        Some(d) => format!("USE {}; ", quoted(d)),
        None => String::new(),
    };
    // 默认会等待一年，其间后来访问该表的查询也全部排队。
    let first =
        format!("{first}SET SESSION lock_wait_timeout={LOCK_WAIT}; SELECT CONNECTION_ID();\n");
    let options = tools::options(ctx, db, "mysql", extra)
        .await
        .map_err(clean)?;
    let total = job.file.metadata().map_or(0, |m| m.len());
    let (action, read) = (job.action, Arc::new(AtomicU64::new(0)));
    let mut child = tools::command(&program, options.path())
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| clean(Fault::new("tool_missing", "无法启动 mysql 客户端")))?;
    let (parts, receiver) = mpsc::channel(4);
    let counter = read.clone();
    let producer = tokio::task::spawn_blocking(move || produce(job, counter, parts));
    let session = AtomicU64::new(0);
    let touched = std::sync::atomic::AtomicBool::new(false);
    let send = Sender {
        ctx,
        first,
        action,
        total,
        read,
    };
    let result = tokio::select! {
        biased;
        _ = ctx.cancelled() => Err(cancelled()),
        r = execute(&mut child, &send, receiver, &session, &touched, options) => r,
    };
    if result.is_err() {
        let _ = child.kill().await;
        let id = session.load(Ordering::Relaxed);
        if id > 0
            && let Err(e) = end_session(ctx, id).await
        {
            ctx.log(
                LogLevel::Error,
                format!(
                    "无法确认服务端会话 {id} 已结束，它可能仍在执行：{}",
                    e.message
                ),
            )
            .await;
        }
    }
    let _ = producer.await;
    result.map_err(|fault| Failure {
        fault,
        touched: touched.load(Ordering::Relaxed),
    })
}

async fn execute(
    child: &mut Child,
    send: &Sender<'_>,
    parts: mpsc::Receiver<Result<Option<Vec<u8>>>>,
    session: &AtomicU64,
    touched: &std::sync::atomic::AtomicBool,
    options: tools::Options,
) -> Result<()> {
    let lost = || Fault::new("restore_failed", "无法与 mysql 客户端通信");
    let stdin = child.stdin.take().ok_or_else(lost)?;
    let stdout = child.stdout.take().ok_or_else(lost)?;
    let stderr = child.stderr.take().ok_or_else(lost)?;
    let (tx, rx) = oneshot::channel();
    let (greeted, connected) = oneshot::channel();
    // 登录成功后密码文件即可删除。
    let forward = async move {
        if rx.await.is_ok() {
            drop(options);
            let _ = greeted.send(());
        }
        Ok(())
    };
    let ((), complete, (), raw) = tokio::try_join!(
        forward,
        send.run(stdin, connected, parts, touched),
        async {
            drain(stdout, session, tx).await;
            Ok(())
        },
        async { Ok(dump::errors(stderr).await) },
    )?;
    let status = patient(send.ctx, child.wait()).await.map_err(|_| lost())?;
    if !status.success() || !complete {
        return Err(explain(&raw, send.action));
    }
    Ok(())
}

/// 打开普通文件，不接受管道、设备和目录。
pub fn open(path: &Path) -> std::io::Result<File> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

#[test]
fn explanations() {
    let e = explain(
        b"mysql: [Warning] x\nERROR 1062 (23000) at line 53: Duplicate entry 'private' for key 'PRIMARY'\n",
        "备份",
    );
    assert!(e.message.contains("1062") && e.message.contains("第 52 行"));
    assert!(!e.message.contains("private"));
    let e = explain(b"ERROR 2013 (HY000) at line 2: Lost connection", "备份");
    assert_eq!(e.reason, "disconnected");
    assert_eq!(explain(b"?", "备份").reason, "restore_failed");
}

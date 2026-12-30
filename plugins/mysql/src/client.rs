//! 连接、查询与错误归类。驱动的报错可能含 SQL 或数据，一律不原样输出。
use super::Result;
use custos_plugin_sdk::Context;
use custos_protocol::{LogLevel, RpcError, code};
use mysql_async::{
    Conn, DriverError, Error, IoError, OptsBuilder, Params, Row, SslOpts, prelude::Queryable,
};
use std::{io::ErrorKind, net::IpAddr};
use tokio::time::{Duration, Instant, timeout};

const CONNECT: Duration = Duration::from_secs(10);
pub const QUERY: Duration = Duration::from_secs(10);
/// 服务端应先于客户端中止查询，这样连接仍然可用。
const GRACE: Duration = Duration::from_secs(2);

/// 账号不存在时，8.0 起的服务端会随机伪装一种认证方式，因此须同时提示检查用户名。
const UNSUPPORTED: &str = "登录失败：用户名可能不正确，或该账号的认证方式不受支持（支持 caching_sha2_password 和 mysql_native_password）";

#[derive(Debug, Clone)]
pub struct Fault {
    /// 稳定的英文标识。
    pub reason: &'static str,
    pub message: String,
}

impl Fault {
    pub fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
    pub fn timeout() -> Self {
        Self::new(
            "timeout",
            "执行超时，已断开连接。服务端可能负载过高或存在锁等待",
        )
    }
    pub fn denied(&self) -> bool {
        self.reason == "permission_denied"
    }
}

impl From<Fault> for RpcError {
    fn from(f: Fault) -> Self {
        let code = match f.reason {
            "auth_failed" | "password_expired" | "account_locked" | "auth_unsupported" => {
                code::AUTH_FAILED
            }
            "dns_failed"
            | "refused"
            | "unreachable"
            | "connect_timeout"
            | "host_denied"
            | "host_blocked"
            | "too_many_connections"
            | "disconnected"
            | "tls_failed"
            | "tls_unsupported"
            | "tls_required"
            | "cert_untrusted"
            | "cert_name"
            | "cert_expired"
            | "ca_invalid" => code::CONNECTION_FAILED,
            "invalid_input" => code::INVALID_PARAMS,
            "tool_missing" | "tool_incompatible" => code::TOOL_MISSING,
            "cancelled" => code::CANCELLED,
            _ => code::EXECUTION_FAILED,
        };
        RpcError {
            code,
            message: f.message,
            data: Some(serde_json::json!({"reason":f.reason})),
        }
    }
}

impl From<Error> for Fault {
    fn from(e: Error) -> Self {
        match e {
            Error::Server(e) => server(e.code, &e.state),
            Error::Io(IoError::Tls(e)) => match e {
                mysql_async::TlsError::Tls(e) => tls(&e),
                mysql_async::TlsError::InvalidDnsName(_) => {
                    Fault::new("cert_name", "主机名格式不正确，无法用于 TLS")
                }
                _ => Fault::new("ca_invalid", "CA 证书文件内容不正确，应为 PEM 格式"),
            },
            Error::Io(IoError::Io(e)) => io(&e),
            Error::Driver(DriverError::NoClientSslFlagFromServer) => Fault::new(
                "tls_unsupported",
                "服务端未启用 TLS。请在服务端启用，或在确认网络可信后调整加密方式",
            ),
            Error::Driver(
                DriverError::UnknownAuthPlugin { .. }
                | DriverError::MysqlOldPasswordDisabled
                | DriverError::CleartextPluginDisabled,
            ) => Fault::new("auth_unsupported", UNSUPPORTED),
            Error::Driver(DriverError::ConnectionClosed) => disconnected(),
            _ => Fault::new("protocol", "服务端的响应无法识别，请确认该端口是 MySQL"),
        }
    }
}

fn disconnected() -> Fault {
    Fault::new("disconnected", "连接被服务端或中间网络断开")
}

fn io(e: &std::io::Error) -> Fault {
    if let Some(e) = e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
        return tls(e);
    }
    match e.kind() {
        ErrorKind::ConnectionRefused => Fault::new(
            "refused",
            "端口拒绝连接。请确认 MySQL 已启动、端口正确，且监听了该地址",
        ),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
            Fault::new("unreachable", "主机不可达，请检查网络和路由")
        }
        ErrorKind::TimedOut => connect_timeout(),
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe => {
            disconnected()
        }
        _ => Fault::new("disconnected", "网络通信失败，请用网络诊断检查该端口"),
    }
}

fn connect_timeout() -> Fault {
    Fault::new(
        "connect_timeout",
        "连接超时。地址可能不正确，或被防火墙拦截",
    )
}

fn tls(e: &rustls::Error) -> Fault {
    use rustls::CertificateError as C;
    match e {
        rustls::Error::InvalidCertificate(
            C::NotValidForName | C::NotValidForNameContext { .. },
        ) => Fault::new(
            "cert_name",
            "服务端证书与主机名不符。请填写证书中的主机名，或更换证书",
        ),
        rustls::Error::InvalidCertificate(C::Expired | C::ExpiredContext { .. }) => {
            Fault::new("cert_expired", "服务端证书已过期")
        }
        rustls::Error::InvalidCertificate(_) => Fault::new(
            "cert_untrusted",
            "服务端证书不可信。使用自签名或内部 CA 时，请填写 CA 证书文件",
        ),
        _ => Fault::new(
            "tls_failed",
            "TLS 协商失败。服务端可能只支持 TLS 1.1 及更早的版本",
        ),
    }
}

/// 只给出错误编号，不附原文，因为原文可能含 SQL 或数据。
fn server(number: u16, state: &str) -> Fault {
    let (reason, text) = match number {
        1045 | 1698 => (
            "auth_failed",
            "登录失败：用户名或密码错误，或该账号不允许从此地址、以当前加密方式登录",
        ),
        1130 => (
            "host_denied",
            "服务端不允许从此地址连接，请检查账号的主机限制",
        ),
        1129 => (
            "host_blocked",
            "此地址因多次连接失败被服务端屏蔽，需在服务端执行 FLUSH HOSTS",
        ),
        1040 | 1203 | 1226 => ("too_many_connections", "连接数或账号的资源用量已达到上限"),
        1820 | 1862 => ("password_expired", "密码已过期，须先修改密码"),
        3118 => ("account_locked", "账号已被锁定"),
        1251 | 1524 | 2059 => ("auth_unsupported", UNSUPPORTED),
        3159 => ("tls_required", "服务端要求加密连接，请调整加密方式"),
        1044 | 1142 | 1143 | 1227 | 1370 => ("permission_denied", "权限不足"),
        1094 => ("session_missing", "该会话已不存在"),
        1095 => (
            "permission_denied",
            "没有终止其他账号会话的权限，需要 CONNECTION_ADMIN 或 SUPER",
        ),
        1007 => ("database_exists", "数据库已存在"),
        1273 | 1115 => (
            "charset_unsupported",
            "服务端不支持备份所用的字符集或排序规则，可能来自更高版本",
        ),
        3024 | 1969 | 1317 => return Fault::timeout(),
        1053 | 1927 => return disconnected(),
        _ => {
            return Fault::new(
                "server_error",
                format!("服务端返回错误 {number}（SQLSTATE {state}）"),
            );
        }
    };
    Fault::new(reason, format!("{text}（MySQL 错误 {number}）"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tls {
    Preferred,
    Required,
    Verify,
    Disabled,
}

pub struct Db {
    pub identity: Option<std::sync::Arc<(String, u32)>>,
    pub process: Option<bool>,
    pub mdl: Option<Result<bool>>,
    pub lost: bool,
    pub reused: bool,
    timed_out: bool,
    ctx: Context,
    opts: OptsBuilder,
    conn: Option<Conn>,
    pub mode: Tls,
    pub encrypted: bool,
    pub login: Duration,
    pub version: String,
    /// MariaDB 的版本号与 MySQL 不可比，另行标记。
    pub number: (u16, u16, u16),
    pub maria: bool,
}

impl Db {
    pub fn matches(&self, ctx: &Context) -> bool {
        Self::same(&self.ctx, ctx)
    }
    pub fn same(left: &Context, ctx: &Context) -> bool {
        let Some((a, b)) = left.connection().zip(ctx.connection()) else {
            return false;
        };
        a.id == b.id
            && a.config == b.config
            && a.staged.is_none()
            && b.staged.is_none()
            && a.secrets.len() == b.secrets.len()
            && a.secrets.iter().all(|(k, v)| {
                b.secrets
                    .get(k)
                    .is_some_and(|other| other.expose() == v.expose())
            })
    }
    pub fn bind(&mut self, ctx: &Context) {
        self.ctx = ctx.clone();
        self.reused = true;
    }
    pub fn timed_out(&self) -> bool {
        self.timed_out
    }

    async fn trace(&self, sql: &str, n: usize, start: Instant) {
        let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        self.log(
            LogLevel::Info,
            format!("{n} 行，{} ms   {sql}", start.elapsed().as_millis()),
        )
        .await;
    }

    pub async fn open(ctx: &Context) -> Result<Self> {
        let c = ctx
            .connection()
            .ok_or_else(|| Fault::new("invalid_input", "缺少连接"))?;
        let text = |k: &str| c.config[k].as_str().filter(|s| !s.is_empty());
        let (host, port) = address(c)?;
        let mode = match text("tls").unwrap_or("preferred") {
            "preferred" => Tls::Preferred,
            "required" => Tls::Required,
            "verify" => Tls::Verify,
            "disabled" => Tls::Disabled,
            _ => return Err(Fault::new("invalid_input", "加密方式不正确")),
        };
        // 先自行解析，以便区分域名错误与网络错误。
        let ips = resolve(host, port).await?;
        let mut opts = OptsBuilder::default()
            .ip_or_hostname(host)
            .tcp_port(port)
            .resolved_ips(Some(ips))
            .user(text("user"))
            .pass(c.secrets.get("password").map(|p| p.expose().as_str()))
            // 不改用本机套接字，否则实际链路与用户填写的不同。
            .prefer_socket(false)
            .stmt_cache_size(0);
        // 不设置 local_infile_handler，驱动会拒绝服务端读取本地文件的请求。
        opts = match mode {
            Tls::Disabled => opts,
            Tls::Verify => {
                let ssl = SslOpts::default();
                opts.ssl_opts(match text("ca_file") {
                    // 指定 CA 时只信任它，不再信任公共 CA。
                    Some(path) => ssl
                        .with_disable_built_in_roots(true)
                        .with_root_certs(vec![ca(path).await?.into()]),
                    None => ssl,
                })
            }
            Tls::Preferred | Tls::Required => {
                opts.ssl_opts(SslOpts::default().with_danger_accept_invalid_certs(true))
            }
        };
        let mut db = Self {
            identity: None,
            process: None,
            mdl: None,
            lost: false,
            reused: false,
            timed_out: false,
            ctx: ctx.clone(),
            opts,
            conn: None,
            mode,
            encrypted: mode != Tls::Disabled,
            login: Duration::ZERO,
            version: String::new(),
            number: (0, 0, 0),
            maria: false,
        };
        db.connect().await?;
        let level = if db.encrypted {
            LogLevel::Info
        } else {
            LogLevel::Warn
        };
        ctx.log(
            level,
            format!(
                "已登录 {host}:{port}，{}，用时 {} 毫秒",
                if db.encrypted {
                    "已加密"
                } else {
                    "未加密"
                },
                db.login.as_millis()
            ),
        )
        .await;
        Ok(db)
    }

    async fn connect(&mut self) -> Result<()> {
        let start = Instant::now();
        let attempt = async |opts: OptsBuilder| {
            timeout(CONNECT, Conn::new(opts))
                .await
                .map_err(|_| connect_timeout())
        };
        let mut result = attempt(self.opts.clone()).await?;
        // 仅当服务端明确声明不支持 TLS 时才退回明文，协商失败不降级。
        if self.mode == Tls::Preferred
            && matches!(
                result,
                Err(Error::Driver(DriverError::NoClientSslFlagFromServer))
            )
        {
            self.opts = self.opts.clone().ssl_opts(None);
            self.encrypted = false;
            result = attempt(self.opts.clone()).await?;
        }
        self.conn = Some(result?);
        self.login = start.elapsed();
        if self.version.is_empty() {
            self.version = self
                .one("SELECT VERSION()")
                .await?
                .ok_or_else(|| Fault::new("protocol", "无法读取服务端版本"))?;
            self.maria = self.version.contains("MariaDB");
            self.number = numbers(&self.version);
        }
        Ok(())
    }

    /// 普通任务的独立分项可以换新连接继续查询。
    pub async fn reopen(&mut self) -> Result<()> {
        *self = Self::open(&self.ctx).await?;
        Ok(())
    }

    pub async fn log(&self, level: LogLevel, message: impl Into<String>) {
        self.ctx.log(level, message).await;
    }

    pub fn session(&self) -> Option<u32> {
        self.conn.as_ref().map(Conn::id)
    }

    /// 执行查询并取回全部行。超时或断线后整次调用不再使用此连接。
    pub async fn rows(
        &mut self,
        sql: &str,
        params: impl Into<Params>,
        limit: Duration,
    ) -> Result<Vec<Row>> {
        if self.lost {
            return Err(disconnected());
        }
        if self.timed_out {
            return Err(Fault::timeout());
        }
        let mut conn = self.conn.take().ok_or_else(disconnected)?;
        let guard = if self.maria {
            format!("SET SESSION max_statement_time={}", limit.as_secs())
        } else {
            format!("SET SESSION max_execution_time={}", limit.as_millis())
        };
        let params = params.into();
        let start = Instant::now();
        let work = async {
            // 不支持该变量的旧版本仍有客户端时限。
            match conn.query_drop(guard).await {
                Err(e) if e.is_fatal() => return Err(e),
                _ => (),
            }
            // 预编译协议不支持部分 SHOW 语句，没有参数时使用文本协议。
            if matches!(params, Params::Empty) {
                conn.query(sql).await
            } else {
                conn.exec(sql, params).await
            }
        };
        let result: Result<Vec<Row>> = match timeout(limit + GRACE, work).await {
            Ok(Ok(rows)) => Ok(rows),
            Ok(Err(e)) => {
                self.lost = e.is_fatal();
                Err(e.into())
            }
            Err(_) => Err(Fault::timeout()),
        };
        self.timed_out = matches!(&result,Err(e) if matches!(e.reason,"timeout"|"connect_timeout"));
        self.lost |= matches!(&result,Err(e) if e.reason=="disconnected");
        if !self.lost && !self.timed_out {
            self.conn = Some(conn);
        }
        self.trace(sql, result.as_ref().map_or(0, Vec::len), start)
            .await;
        result
    }

    pub async fn one(&mut self, sql: &str) -> Result<Option<String>> {
        // connect 会调用此方法，因此不能经由 rows 再次连接。
        let Some(conn) = self.conn.as_mut() else {
            return Err(disconnected());
        };
        let start = Instant::now();
        let row: Option<Row> = timeout(QUERY, conn.query_first(sql))
            .await
            .map_err(|_| Fault::timeout())??;
        self.trace(sql, usize::from(row.is_some()), start).await;
        Ok(row.and_then(|r| text(&r, 0)))
    }

    pub async fn close(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = timeout(Duration::from_secs(1), conn.disconnect()).await;
        }
    }
}

pub fn address(c: &custos_plugin_sdk::Connection) -> Result<(&str, u16)> {
    let host = c.config["host"]
        .as_str()
        .map(|h| h.trim().trim_start_matches('[').trim_end_matches(']'))
        .filter(|h| !h.is_empty())
        .ok_or_else(|| Fault::new("invalid_input", "缺少主机"))?;
    let port = match c.config.get("port") {
        None => 3306,
        Some(p) => p
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .ok_or_else(|| Fault::new("invalid_input", "端口不正确"))?,
    };
    Ok((host, port))
}

async fn resolve(host: &str, port: u16) -> Result<Vec<IpAddr>> {
    let ips: Vec<_> = timeout(CONNECT, tokio::net::lookup_host((host, port)))
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .into_iter()
        .flatten()
        .map(|a| a.ip())
        .collect();
    if ips.is_empty() {
        return Err(Fault::new("dns_failed", "无法解析主机名，请检查拼写和 DNS"));
    }
    Ok(ips)
}

async fn ca(path: &str) -> Result<Vec<u8>> {
    let wrong = |m: &str| Fault::new("ca_invalid", m);
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|_| wrong("无法读取 CA 证书文件。请填写运行 Custos 服务的机器上的绝对路径"))?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err(wrong("CA 证书文件应为不超过 1 MiB 的普通文件"));
    }
    let data = tokio::fs::read(path)
        .await
        .map_err(|_| wrong("没有读取 CA 证书文件的权限"))?;
    if !data
        .windows(27)
        .any(|w| w == b"-----BEGIN CERTIFICATE-----")
    {
        return Err(wrong("CA 证书文件内容不正确，应为 PEM 格式"));
    }
    Ok(data)
}

pub fn numbers(version: &str) -> (u16, u16, u16) {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    (next(), next(), next())
}

/// 取列的文本形式。非 UTF-8 字节替换显示，不使动作失败。
pub fn text(row: &Row, index: usize) -> Option<String> {
    use mysql_async::Value;
    match row.as_ref(index)? {
        Value::NULL => None,
        Value::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::Int(n) => Some(n.to_string()),
        Value::UInt(n) => Some(n.to_string()),
        Value::Float(n) => Some(n.to_string()),
        Value::Double(n) => Some(n.to_string()),
        // 查询中的时间均已转换为秒数。
        _ => None,
    }
}

pub fn count(row: &Row, index: usize) -> Option<u64> {
    let text = text(row, index)?;
    // SUM 返回 DECIMAL。
    text.split('.').next()?.parse().ok()
}

/// 按列名取值，不区分大小写。用于各版本列名不同的 SHOW 语句。
pub fn named(row: &Row, names: &[&str]) -> Option<String> {
    let index = row
        .columns_ref()
        .iter()
        .position(|c| names.iter().any(|n| c.name_str().eq_ignore_ascii_case(n)))?;
    text(row, index)
}

impl Db {
    // 不调用 trace，也不把驱动错误原文带出此处。
    pub async fn alter(&mut self, sql: &str, rules: &str) -> Result<()> {
        let conn = self.conn.as_mut().ok_or_else(disconnected)?;
        let result = timeout(QUERY, conn.query_drop(sql))
            .await
            .map_err(|_| Fault::timeout())?;
        match result {
            Err(Error::Server(e)) => Err(match e.code {
                3892 => Fault::new("current_required", "服务端要求验证当前密码"),
                1819 | 3638 | 3639 | 3879 => Fault::new(
                    "password_policy",
                    format!(
                        "服务端拒绝新密码（MySQL {}），请核对密码强度与历史限制。{rules}",
                        e.code
                    ),
                ),
                1290 => Fault::new("read_only", "服务端限制写入，请确认实例可写并在主库执行"),
                1044 | 1142 | 1143 | 1227 | 1370 => Fault::new(
                    "permission_denied",
                    "修改账号权限不足，双密码操作还需 APPLICATION_PASSWORD_ADMIN 或相应管理权限",
                ),
                _ => server(e.code, &e.state),
            }),
            other => other.map_err(Fault::from),
        }
    }

    pub async fn verify_password(&self, password: &str, account: &str) -> Result<()> {
        // 复用首次协商后的配置和 CA，不复用会话，也不再次降级 TLS。
        let mut conn = timeout(CONNECT, Conn::new(self.opts.clone().pass(Some(password))))
            .await
            .map_err(|_| connect_timeout())?
            .map_err(|e| {
                Fault::new(
                    "verification",
                    format!(
                        "已提交修改，但新密码重新登录失败：{}",
                        Fault::from(e).message
                    ),
                )
            })?;
        let matched: Option<String> = timeout(QUERY, conn.query_first("SELECT CURRENT_USER()"))
            .await
            .map_err(|_| Fault::timeout())??;
        if matched.as_deref() != Some(account) {
            return Err(Fault::new(
                "verification",
                "重新登录匹配的账号发生变化，请人工确认",
            ));
        }
        let _ = timeout(QUERY, conn.disconnect()).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(numbers("8.0.46-0ubuntu0.24.04.6"), (8, 0, 46));
        assert_eq!(numbers("5.7.44-log"), (5, 7, 44));
        assert_eq!(numbers("8.4"), (8, 4, 0));
    }

    #[test]
    fn server_text_is_never_forwarded() {
        let secret = "SELECT 'private'";
        for number in [1045, 1064, 1227, 3024] {
            let e = Error::Server(mysql_async::ServerError {
                code: number,
                message: secret.into(),
                state: "42000".into(),
            });
            let e = RpcError::from(Fault::from(e));
            assert!(!format!("{e:?}").contains("private"));
            assert!(e.data.is_some());
        }
        let e = Fault::from(Error::Driver(DriverError::UnexpectedPacket {
            payload: secret.into(),
        }));
        assert!(!format!("{e:?}").contains("private"));
    }
}

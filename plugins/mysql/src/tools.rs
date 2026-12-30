//! 查找官方客户端工具，并以临时选项文件传递密码。
use super::{Result, item};
use crate::client::{Db, Fault, Tls, address};
use custos_plugin_sdk::Context;
use serde_json::json;
use std::{
    collections::HashSet,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    process::Command,
    time::{Duration, timeout},
};

type Version = (u16, u16, u16);

#[derive(Clone, Debug)]
pub struct Tool {
    pub path: PathBuf,
    pub version: Version,
    pub maria: bool,
}

impl Tool {
    pub fn label(&self) -> String {
        let (a, b, c) = self.version;
        format!("mysqldump {a}.{b}.{c}")
    }

    /// 同一目录中的 mysql 客户端。
    pub fn client(&self) -> Result<PathBuf> {
        self.path
            .parent()
            .map(|d| executable(d, "mysql"))
            .filter(|p| p.is_file())
            .ok_or_else(|| {
                Fault::new(
                    "tool_missing",
                    format!(
                        "{} 所在目录中没有 mysql 客户端，恢复需要它。{}",
                        self.path.display(),
                        install()
                    ),
                )
            })
    }

    /// 8.0 起的工具以新的排序规则登录，5.7 不认识，会改用 latin1 解释收到的语句：
    /// 中文名称找不到，中文条件则静默匹配不到数据。8.4 起可以登录后再行设置。
    pub fn misreads(&self, server: Version) -> bool {
        server.0 < 8 && self.version >= (8, 0, 0) && !self.initial()
    }

    /// 是否支持 `--init-command`。
    pub fn initial(&self) -> bool {
        self.version >= (8, 4, 0)
    }
}

fn executable(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", env::consts::EXE_SUFFIX))
}

/// 从图形界面启动时 PATH 很短，因此另查常见安装位置。
fn directories() -> Vec<PathBuf> {
    let mut dirs = vec![];
    for prefix in ["/opt/homebrew/opt", "/usr/local/opt"] {
        for name in [
            "mysql-client@8.4",
            "mysql-client@8.0",
            "mysql-client",
            "mysql@8.4",
            "mysql@8.0",
            "mysql@5.7",
            "mysql",
        ] {
            dirs.push(Path::new(prefix).join(name).join("bin"));
        }
    }
    dirs.extend(
        [
            "/usr/local/mysql/bin",
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
        ]
        .map(PathBuf::from),
    );
    // 以版本号命名的目录。
    let mut roots = vec![];
    for (variable, tail) in [
        ("HOME", ".local/share/mise/installs/mysql"),
        ("ProgramFiles", "MySQL"),
    ] {
        roots.extend(env::var_os(variable).map(|v| Path::new(&v).join(tail)));
    }
    for root in roots {
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            dirs.extend([entry.path().join("bin"), entry.path()]);
        }
    }
    dirs.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    dirs
}

fn candidates(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|d| d.is_absolute())
        .map(|d| executable(&d, "mysqldump"))
        .filter(|p| p.is_file())
        .filter(|p| p.canonicalize().is_ok_and(|real| seen.insert(real)))
        .collect()
}

fn version(output: &str) -> Option<(Version, bool)> {
    let rest = ["Distrib ", " from ", "Ver "]
        .iter()
        .find_map(|mark| Some(output.split_once(mark)?.1))?;
    let mut parts = rest
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse().ok());
    let mut next = || parts.next().flatten();
    Some(((next()?, next()?, next()?), output.contains("MariaDB")))
}

/// 不读取用户的配置、登录路径和环境变量，避免连接到其他服务端或改变备份内容。
pub fn command(path: &Path, options: &Path) -> Command {
    let mut c = Command::new(path);
    for (key, _) in env::vars_os() {
        let name = key.to_string_lossy().to_uppercase();
        if name.starts_with("MYSQL") || name.starts_with("LIBMYSQL") {
            c.env_remove(key);
        }
    }
    let mut argument = std::ffi::OsString::from("--defaults-file=");
    argument.push(options);
    c.arg(argument)
        .env("MYSQL_TEST_LOGIN_FILE", options.with_extension("none"))
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

/// 返回能运行的工具。连接中指定了目录时只使用该目录。
async fn find(ctx: &Context) -> Result<Vec<Tool>> {
    let chosen = ctx
        .connection()
        .and_then(|c| c.config["tools_dir"].as_str())
        .filter(|d| !d.trim().is_empty())
        .map(|d| PathBuf::from(d.trim()));
    if chosen.as_ref().is_some_and(|d| !d.is_absolute()) {
        return Err(Fault::new("invalid_input", "客户端工具目录须为绝对路径"));
    }
    let explicit = chosen.clone();
    let paths = tokio::task::spawn_blocking(move || {
        candidates(chosen.map_or_else(directories, |d| vec![d.join("bin"), d]))
    })
    .await
    .map_err(|_| Fault::new("internal", "查找工具失败"))?;
    let mut tools = vec![];
    for path in paths {
        let mut c = Command::new(&path);
        c.args(["--no-defaults", "--version"])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        // macOS 首次执行会进行安全扫描。
        if let Ok(Ok(out)) = timeout(Duration::from_secs(20), c.output()).await
            && let Some((version, maria)) = version(&String::from_utf8_lossy(&out.stdout))
        {
            tools.push(Tool {
                path,
                version,
                maria,
            });
        }
    }
    if tools.is_empty() {
        let place = match explicit {
            Some(d) => format!("目录 {} 中没有可用的 mysqldump", d.display()),
            None => "没有找到 mysqldump".into(),
        };
        return Err(Fault::new(
            "tool_missing",
            format!("{place}。{}", install()),
        ));
    }
    Ok(tools)
}

fn install() -> String {
    let how = match env::consts::OS {
        "macos" => "可执行 brew install mysql-client@8.4 安装",
        "windows" => "可用 MySQL Installer 安装客户端程序",
        _ => {
            "可安装 MySQL 官方软件源中的 mysql-community-client，或 Ubuntu 的 mysql-client；Debian 默认提供的是 MariaDB 版本，不适用"
        }
    };
    format!("{how}，也可在连接的“客户端工具目录”中指定已有的位置")
}

/// 选择不低于服务端且最接近的版本。
fn choose(tools: &[Tool], server: Version) -> Option<&Tool> {
    let series = |v: Version| (v.0, v.1);
    let usable = || {
        tools
            .iter()
            .filter(|t| !t.maria && t.version >= (5, 7, 0) && t.version.0 >= server.0)
    };
    usable()
        .filter(|t| series(t.version) >= series(server))
        .min_by_key(|t| {
            (
                t.misreads(server),
                series(t.version),
                std::cmp::Reverse(t.version.2),
            )
        })
        .or_else(|| usable().max_by_key(|t| t.version))
}

pub async fn select(ctx: &Context, db: &Db) -> Result<Tool> {
    if db.maria {
        return Err(Fault::new(
            "unsupported",
            "暂不支持备份 MariaDB，请使用 MariaDB 自带的工具",
        ));
    }
    let tools = find(ctx).await?;
    choose(&tools, db.number).cloned().ok_or_else(|| {
        let found: Vec<_> = tools
            .iter()
            .map(|t| {
                let maria = if t.maria { "（MariaDB）" } else { "" };
                format!("{}{maria}", t.label())
            })
            .collect();
        Fault::new(
            "tool_incompatible",
            format!(
                "已找到 {}，不能用于 MySQL {}。工具不得来自 MariaDB，主版本不得低于服务端。{}",
                found.join("、"),
                db.version,
                install()
            ),
        )
    })
}

pub async fn check(ctx: &Context, db: &Db) -> Result {
    let chosen = select(ctx, db).await?;
    let mut items = vec![
        item("服务端版本", db.version.as_str()),
        item("将使用", chosen.path.display().to_string()),
        item("工具版本", chosen.label()),
    ];
    if (chosen.version.0, chosen.version.1) < (db.number.0, db.number.1) {
        items.push(item("注意", "工具版本低于服务端，建议安装相同或更新的版本"));
    }
    let client = chosen.client().is_ok();
    items.push(item(
        "恢复所需的 mysql 客户端",
        if client { "已找到" } else { "未找到" },
    ));
    for t in find(ctx).await? {
        if t.path != chosen.path {
            let state = if t.maria {
                "MariaDB 版本，不使用"
            } else {
                "未选用"
            };
            items.push(item(
                "其他工具",
                format!("{}，{}，{state}", t.path.display(), t.label()),
            ));
        }
    }
    Ok(json!({"items":items}))
}

/// 选项文件，仅当前用户可读。丢弃时删除；进程崩溃留下的由下次启动清理。
pub struct Options(tempfile::TempPath);

impl Options {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

/// 选项文件只支持少数转义，其他字符按原样读取。
fn quote(value: &str) -> Option<String> {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\0' => return None,
            c => out.push(c),
        }
    }
    out.push('"');
    // 官方工具按 4096 字节读取每一行。
    (out.len() < 4000).then_some(out)
}

/// 系统提供的公共 CA。官方工具不内置 CA。
const BUNDLES: [&str; 4] = [
    "/etc/ssl/cert.pem",
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
];

/// 写入连接信息和 `extra` 中的选项。加密方式与插件实际建立的连接一致，不会降级。
pub async fn options(
    ctx: &Context,
    db: &Db,
    group: &str,
    extra: Vec<(&'static str, String)>,
) -> Result<Options> {
    let c = ctx
        .connection()
        .ok_or_else(|| Fault::new("invalid_input", "缺少连接"))?;
    let (host, port) = address(c)?;
    let config = |key: &str| c.config[key].as_str().unwrap_or_default().to_owned();
    let mut lines = vec![
        ("host", host.to_owned()),
        ("port", port.to_string()),
        ("protocol", "TCP".into()),
        ("user", config("user")),
        ("default-character-set", "utf8mb4".into()),
    ];
    if let Some(p) = c.secrets.get("password") {
        lines.push(("password", p.expose().clone()));
    }
    if !db.encrypted {
        lines.push(("ssl-mode", "DISABLED".into()));
        lines.push(("loose-get-server-public-key", "1".into()));
    } else if db.mode == Tls::Verify {
        let mut ca = config("ca_file");
        if ca.is_empty() {
            ca = BUNDLES
                .iter()
                .find(|p| Path::new(p).is_file())
                .map(|p| (*p).to_owned())
                .ok_or_else(|| {
                    Fault::new(
                        "ca_invalid",
                        "客户端工具需要 CA 证书文件，请在连接中填写服务端证书的 CA",
                    )
                })?;
        }
        lines.push(("ssl-mode", "VERIFY_IDENTITY".into()));
        lines.push(("ssl-ca", ca));
    } else {
        lines.push(("ssl-mode", "REQUIRED".into()));
    }
    let secret = custos_protocol::Secret::new(format!(
        "[client]\n{}[{group}]\n{}",
        render(&lines)?,
        render(&extra)?
    ));
    let dir = directory(ctx);
    tokio::task::spawn_blocking(move || {
        let mut file = tempfile::Builder::new().suffix(".cnf").tempfile_in(dir)?;
        file.write_all(secret.expose().as_bytes())?;
        file.flush()?;
        Ok(Options(file.into_temp_path()))
    })
    .await
    .ok()
    .and_then(|r: std::io::Result<_>| r.ok())
    .ok_or_else(|| Fault::new("internal", "无法写入临时选项文件，请检查磁盘空间和权限"))
}

fn render(entries: &[(&str, String)]) -> Result<String> {
    entries
        .iter()
        .map(|(key, value)| {
            quote(value).map(|v| format!("{key}={v}\n")).ok_or_else(|| {
                let what = if *key == "password" {
                    "密码"
                } else {
                    "参数"
                };
                Fault::new(
                    "invalid_input",
                    format!("{what}过长或含空字符，客户端工具不支持"),
                )
            })
        })
        .collect()
}

fn directory(ctx: &Context) -> PathBuf {
    ctx.data_dir().join("options")
}

/// 每个插件进程首次执行动作时调用一次，清除上次崩溃留下的选项文件。
pub async fn clean(ctx: &Context) {
    let dir = directory(ctx);
    let _ = tokio::task::spawn_blocking(move || {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|e| e == "cnf") {
                let _ = fs::remove_file(entry.path());
            }
        }
        fs::create_dir_all(dir)
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        for (text, expected) in [
            (
                "mysqldump  Ver 8.0.46-0ubuntu0.24.04.6 for Linux",
                ((8, 0, 46), false),
            ),
            (
                "mysqldump  Ver 10.13 Distrib 5.7.44, for macos",
                ((5, 7, 44), false),
            ),
            (
                "mysqldump  Ver 10.19 Distrib 10.11.8-MariaDB, for x",
                ((10, 11, 8), true),
            ),
            (
                "mysqldump from 11.4.2-MariaDB, client 10.19 for x",
                ((11, 4, 2), true),
            ),
        ] {
            assert_eq!(version(text), Some(expected), "{text}");
        }
        assert_eq!(version("not a tool"), None);
    }

    #[test]
    fn selection() {
        let tool = |a, b, maria| Tool {
            path: PathBuf::new(),
            version: (a, b, 1),
            maria,
        };
        let all = [
            tool(9, 5, false),
            tool(8, 4, false),
            tool(5, 7, false),
            tool(8, 0, false),
            tool(10, 11, true),
        ];
        let pick = |tools: &[Tool], server| choose(tools, server).map(|t| t.version);
        assert_eq!(pick(&all, (5, 7, 44)), Some((5, 7, 1)));
        assert_eq!(pick(&all[3..], (5, 7, 44)), Some((8, 0, 1)));
        assert_eq!(
            pick(&[tool(8, 0, false), tool(8, 4, false)], (5, 7, 44)),
            Some((8, 4, 1))
        );
        assert_eq!(pick(&all, (8, 0, 46)), Some((8, 0, 1)));
        assert_eq!(pick(&all, (8, 1, 0)), Some((8, 4, 1)));
        // 同一主版本中较旧的工具仍可使用，更早的主版本不行。
        assert_eq!(pick(&all[2..], (8, 4, 6)), Some((8, 0, 1)));
        assert_eq!(pick(&all[2..3], (8, 0, 46)), None);
        assert_eq!(pick(&all[4..], (8, 0, 46)), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(
            quote("a\"b\\c'#\n 中").as_deref(),
            Some("\"a\\\"b\\\\c'#\\n 中\"")
        );
        assert_eq!(quote("\0"), None);
        assert_eq!(quote(&"数".repeat(2000)), None);
    }
}

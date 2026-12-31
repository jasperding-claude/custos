//! 仅供测试：在临时目录中启动 MySQL 服务端，只监听本机随机端口。
//!
//! 服务端程序依次取自环境变量 `CUSTOS_TEST_MYSQLD`、`PATH`、常见安装位置和 mise 的安装目录，
//! 跳过不能运行的程序，例如没有选定版本的 mise 垫片。
//! 未随程序安装在标准位置时，用 `CUSTOS_TEST_MYSQL_SHARE` 指定消息文件目录。
use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// 首次执行程序时系统可能进行安全扫描，初始化也较慢。
const LIMIT: Duration = Duration::from_secs(120);

/// 查找服务端。找不到时输出跳过的数量，调用方应直接返回。
pub fn find(skipped: usize) -> Option<PathBuf> {
    let explicit = std::env::var_os("CUSTOS_TEST_MYSQLD").map(PathBuf::from);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut installed = vec![];
    if let Some(home) = std::env::var_os("HOME") {
        let root = Path::new(&home).join(".local/share/mise/installs/mysql");
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            installed.push(entry.path().join("bin"));
        }
    }
    let found = explicit.or_else(|| {
        std::env::split_paths(&path)
            .chain(
                [
                    "/usr/sbin",
                    "/usr/local/mysql/bin",
                    "/opt/homebrew/opt/mysql/bin",
                    "/usr/local/opt/mysql/bin",
                    "/opt/homebrew/opt/mysql@8.4/bin",
                    "/usr/local/opt/mysql@8.4/bin",
                ]
                .map(PathBuf::from),
            )
            .chain(installed)
            .map(|dir| dir.join(format!("mysqld{}", std::env::consts::EXE_SUFFIX)))
            .find(|p| p.is_file() && runs(p))
    });
    if found.is_none() {
        // 直接写标准错误，不受测试输出捕获影响。
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED {skipped} MySQL tests: mysqld not found (set CUSTOS_TEST_MYSQLD)"
        );
    }
    found
}

fn runs(program: &Path) -> bool {
    Command::new(program)
        .args(["--no-defaults", "--version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 已初始化但未启动的数据目录，root 没有密码。可用于启动多个实例。
pub struct Template {
    program: PathBuf,
    dir: tempfile::TempDir,
}

/// 自签 CA 及其签发给 127.0.0.1 和 localhost 的服务端证书。
pub struct Certs {
    dir: tempfile::TempDir,
}

pub struct Server {
    child: Child,
    dir: tempfile::TempDir,
    pub port: u16,
}

fn command(program: &Path, data: &Path) -> Command {
    let mut c = Command::new(program);
    // 不自动生成证书，是否支持 TLS 由测试决定。
    c.arg("--no-defaults")
        .arg(format!("--datadir={}", data.display()))
        .arg("--auto-generate-certs=OFF");
    let share = std::env::var_os("CUSTOS_TEST_MYSQL_SHARE").map(PathBuf::from);
    let share = share.or_else(|| {
        let base = program
            .canonicalize()
            .ok()?
            .parent()?
            .parent()?
            .join("share");
        [base.join("mysql"), base]
            .into_iter()
            .find(|d| d.join("english").is_dir())
    });
    if let Some(share) = share {
        c.arg(format!("--lc-messages-dir={}", share.display()));
    }
    // 服务端拒绝默认以 root 运行。
    let root = Command::new("id").arg("-u").output();
    if matches!(root, Ok(o) if o.stdout.trim_ascii() == b"0") {
        c.arg("--user=root");
    }
    // Windows 默认把日志写入文件，而启动完成要从标准错误判断。
    if cfg!(windows) {
        c.arg("--console");
    }
    c.stdin(Stdio::null()).stdout(Stdio::null());
    c
}

impl Template {
    pub fn new(program: PathBuf) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let output = command(&program, &dir.path().join("data"))
            .arg("--initialize-insecure")
            .stderr(Stdio::piped())
            .output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into());
        }
        Ok(Self { program, dir })
    }

    /// 不带证书时服务端不支持 TLS。
    pub fn start(&self, certs: Option<&Certs>, args: &[&str]) -> Result<Server> {
        let mut last = String::new();
        // 选定端口到启动之间可能被其他程序占用。
        for _ in 0..3 {
            match self.attempt(certs, args) {
                Ok(server) => return Ok(server),
                Err(e) => last = e.to_string(),
            }
        }
        Err(last.into())
    }

    fn attempt(&self, certs: Option<&Certs>, args: &[&str]) -> Result<Server> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data");
        copy(&self.dir.path().join("data"), &data)?;
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let mut c = command(&self.program, &data);
        c.arg(format!("--port={port}"))
            .arg(format!("--socket={}", dir.path().join("s").display()))
            .arg(format!("--pid-file={}", dir.path().join("pid").display()))
            .args([
                "--bind-address=127.0.0.1",
                "--secure-file-priv=NULL",
                "--loose-mysqlx=OFF",
                "--innodb-buffer-pool-size=64M",
            ])
            .args(args)
            .stderr(Stdio::piped());
        if let Some(certs) = certs {
            for (option, file) in [("ca", "ca.pem"), ("cert", "cert.pem"), ("key", "key.pem")] {
                c.arg(format!("--ssl-{option}={}", certs.path(file).display()));
            }
        }
        let mut child = c.spawn()?;
        let stderr = child.stderr.take();
        // 先接管进程，之后任何失败都会终止它。
        let mut server = Server { child, dir, port };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stderr
                .map(BufReader::new)
                .into_iter()
                .flat_map(|r| r.split(b'\n').map_while(std::result::Result::ok))
            {
                // 持续读取，避免管道写满后阻塞服务端。
                let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
            }
        });
        let deadline = Instant::now() + LIMIT;
        let mut log = String::new();
        while let Ok(line) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            if line.contains("ready for connections") {
                return Ok(server);
            }
            log += &line;
            log.push('\n');
        }
        server.stop();
        Err(format!("mysqld did not start:\n{log}").into())
    }
}

impl Server {
    pub fn socket(&self) -> PathBuf {
        self.dir.path().join("s")
    }
    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Certs {
    pub fn new() -> Result<Self> {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
        let dir = tempfile::tempdir()?;
        let ca_key = KeyPair::generate()?;
        let mut ca = CertificateParams::new(Vec::new())?;
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        // 名称须与服务端证书不同，否则 OpenSSL 视其为自签证书。
        ca.distinguished_name
            .push(DnType::CommonName, "Custos test CA");
        fs::write(dir.path().join("ca.pem"), ca.self_signed(&ca_key)?.pem())?;
        let key = KeyPair::generate()?;
        let names = vec!["127.0.0.1".into(), "localhost".into()];
        let cert = CertificateParams::new(names)?.signed_by(&key, &Issuer::new(ca, ca_key))?;
        fs::write(dir.path().join("cert.pem"), cert.pem())?;
        fs::write(dir.path().join("key.pem"), key.serialize_pem())?;
        Ok(Self { dir })
    }
    pub fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

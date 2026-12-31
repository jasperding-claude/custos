use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader, Read},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const LIMIT: Duration = Duration::from_secs(120);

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

pub struct Template {
    program: PathBuf,
    dir: tempfile::TempDir,
}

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
    let root = Command::new("id").arg("-u").output();
    if matches!(root, Ok(o) if o.stdout.trim_ascii() == b"0") {
        c.arg("--user=root");
    }
    if cfg!(windows) {
        c.arg("--console");
    }
    c.stdin(Stdio::null()).stdout(Stdio::null());
    c
}

fn wait_for_greeting(port: u16, deadline: Instant) -> Result {
    loop {
        match greeting(port) {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= deadline => {
                return Err(format!("mysqld did not respond: {e}").into());
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn greeting(port: u16) -> std::io::Result<()> {
    let mut socket = TcpStream::connect(("127.0.0.1", port))?;
    socket.set_read_timeout(Some(LIMIT))?;
    socket.read_exact(&mut [0; 5])?;
    socket.shutdown(Shutdown::Write)?;
    std::io::copy(&mut socket, &mut std::io::sink())?;
    Ok(())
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

    pub fn start(&self, certs: Option<&Certs>, args: &[&str]) -> Result<Server> {
        let mut last = String::new();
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
        let mut server = Server { child, dir, port };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stderr
                .map(BufReader::new)
                .into_iter()
                .flat_map(|r| r.split(b'\n').map_while(std::result::Result::ok))
            {
                let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
            }
        });
        let deadline = Instant::now() + LIMIT;
        let mut log = String::new();
        while let Ok(line) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            if line.contains("ready for connections") {
                wait_for_greeting(port, deadline)?;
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

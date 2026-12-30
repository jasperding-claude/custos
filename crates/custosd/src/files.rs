use super::Result;
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub struct Config {
    pub data: PathBuf,
    pub backup_dir: Option<PathBuf>,
    pub plugins: PathBuf,
    pub port: u16,
    pub audit_days: u32,
    pub key_store: custos_platform::KeyStore,
}

impl Config {
    pub fn parse() -> Result<Self> {
        let (mut data, mut plugins, mut port) = (None, None, 0);
        let mut audit_days = custos_core::tasks::DEFAULT_AUDIT_DAYS;
        let mut backup_dir = None;
        let mut key_store = None;
        let mut args = env::args_os().skip(1);
        while let Some(key) = args.next() {
            let value = args.next().ok_or("missing option value")?;
            match key.to_str() {
                Some("--backup-dir") => backup_dir = Some(PathBuf::from(value)),
                Some("--data-dir") => data = Some(PathBuf::from(value)),
                Some("--plugin-dir") => plugins = Some(PathBuf::from(value)),
                Some("--key-store") => {
                    key_store = Some(match value.to_str() {
                        Some("keychain") => true,
                        Some("file") => false,
                        _ => return Err("invalid --key-store (expected keychain or file)".into()),
                    })
                }
                Some("--audit-retention-days") => {
                    audit_days = value
                        .to_str()
                        .ok_or("invalid retention")?
                        .parse::<std::num::NonZeroU32>()?
                        .get()
                }
                Some("--port") => port = value.to_str().ok_or("invalid port")?.parse()?,
                _ => {
                    return Err(
                        "usage: custosd [--data-dir DIR] [--backup-dir DIR] [--plugin-dir DIR] [--port PORT] [--audit-retention-days DAYS] [--key-store keychain|file]".into(),
                    );
                }
            }
        }
        let data = match data {
            Some(p) => p,
            None => custos_platform::default_data_dir()?,
        };
        let plugins = plugins.unwrap_or_else(|| data.join("plugins"));
        use custos_platform::KeyStore;
        Ok(Self {
            key_store: match key_store {
                Some(true) => KeyStore::Keychain,
                Some(false) => KeyStore::File(data.clone()),
                None => KeyStore::default_for(data.clone()),
            },
            backup_dir,
            data,
            plugins,
            audit_days,
            port,
        })
    }

    pub fn lock(&self) -> Result<File> {
        custos_platform::private_dir(&self.data)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.data.join("custosd.lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => {
                io::Error::other("custosd already running in this data directory")
            }
            fs::TryLockError::Error(e) => e,
        })?;
        fs::create_dir_all(&self.plugins)?;
        Ok(lock)
    }

    pub fn token(&self) -> Result<Vec<u8>> {
        let path = self.data.join("token");
        match custos_platform::read_token(&path) {
            Ok(bytes) if bytes.len() == 64 && bytes.iter().all(u8::is_ascii_hexdigit) => Ok(bytes),
            Ok(_) => Err("invalid token format".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut random = [0; 32];
                getrandom::fill(&mut random).map_err(|_| "secure randomness unavailable")?;
                let token = random
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>();
                staged(&self.data, token.as_bytes())?.persist_noclobber(path)?;
                Ok(token.into_bytes())
            }
            Err(e) => Err(e.into()),
        }
    }
}

// tempfile 在 Unix 以 0600 创建，同目录发布避免跨文件系统复制。
fn staged(dir: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

pub struct Runtime {
    path: PathBuf,
    bytes: Vec<u8>,
}
impl Runtime {
    pub fn publish(data: PathBuf, port: u16) -> io::Result<Self> {
        let path = data.join("runtime.json");
        let bytes = serde_json::to_vec(&serde_json::json!({"port":port,"pid":std::process::id()}))?;
        staged(&data, &bytes)?.persist(&path)?;
        Ok(Self { path, bytes })
    }
    pub fn cleanup(self) -> io::Result<()> {
        if fs::read(&self.path).is_ok_and(|b| b == self.bytes) {
            fs::remove_file(self.path)?;
        }
        Ok(())
    }
}

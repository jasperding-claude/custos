use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub fn default_data_dir() -> io::Result<PathBuf> {
    let var = |key| {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    let base = var("LOCALAPPDATA");
    #[cfg(target_os = "macos")]
    let base = var("HOME").map(|p| p.join("Library/Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = var("XDG_DATA_HOME").or_else(|| var("HOME").map(|p| p.join(".local/share")));
    base.map(|p| p.join("custos"))
        .ok_or_else(|| io::Error::other("cannot locate data directory; specify --data-dir"))
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        check_owner(&dir.metadata()?)?;
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(unix)]
fn check_owner(meta: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid 不接收参数，也不访问调用者的内存。
    #[allow(unsafe_code)]
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != uid {
        return Err(io::Error::other("unexpected owner"));
    }
    Ok(())
}

pub fn read_token(path: &Path) -> io::Result<Vec<u8>> {
    use io::Read;
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.read(true).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("invalid token file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        check_owner(&meta)?;
        if meta.mode() & 0o7777 != 0o600 {
            return Err(io::Error::other("token must have mode 0600"));
        }
    }
    let mut bytes = Vec::new();
    file.take(65).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(unix)]
pub struct Signals(tokio::signal::unix::Signal, tokio::signal::unix::Signal);
#[cfg(unix)]
impl Signals {
    pub fn install() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self(
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        ))
    }
    pub async fn recv(&mut self) {
        tokio::select! {
            _ = self.0.recv() => (),
            _ = self.1.recv() => (),
        }
    }
}

#[cfg(windows)]
use tokio::signal::windows as win;
#[cfg(windows)]
pub struct Signals(
    win::CtrlC,
    win::CtrlBreak,
    win::CtrlClose,
    win::CtrlShutdown,
    win::CtrlLogoff,
);
#[cfg(windows)]
impl Signals {
    pub fn install() -> io::Result<Self> {
        Ok(Self(
            win::ctrl_c()?,
            win::ctrl_break()?,
            win::ctrl_close()?,
            win::ctrl_shutdown()?,
            win::ctrl_logoff()?,
        ))
    }
    pub async fn recv(&mut self) {
        tokio::select! {
            _ = self.0.recv() => (),
            _ = self.1.recv() => (),
            _ = self.2.recv() => (),
            _ = self.3.recv() => (),
            _ = self.4.recv() => (),
        }
    }
}

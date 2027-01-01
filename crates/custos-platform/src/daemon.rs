use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub fn default_data_dir() -> io::Result<PathBuf> {
    data_dir(|key| env::var_os(key).map(PathBuf::from))
}

fn data_dir(lookup: impl Fn(&str) -> Option<PathBuf>) -> io::Result<PathBuf> {
    let var = |key| lookup(key).filter(|p| p.is_absolute());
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
    #[allow(
        unsafe_code,
        reason = "Read the effective uid via libc to verify ownership"
    )]
    let uid = unsafe { libc::geteuid() };
    owned_by(meta.uid(), uid)
}

#[cfg(unix)]
fn owned_by(owner: u32, uid: u32) -> io::Result<()> {
    if owner != uid {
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
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.read(true).open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    crate::keys::windows_file::check_owner(&file)?;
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

pub fn private_log(path: &Path) -> io::Result<fs::File> {
    let mut old = path.as_os_str().to_owned();
    old.push(".1");
    match fs::rename(path, &old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => (),
    }
    let mut options = fs::OpenOptions::new();
    options.append(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub fn spawn_detached(
    program: &Path,
    args: &[&std::ffi::OsStr],
    log: fs::File,
) -> io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        #[allow(unsafe_code, reason = "Run only async-signal-safe setsid before exec")]
        unsafe {
            command.pre_exec(|| crate::check(libc::setsid()));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    command.spawn()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn detached_process_has_own_session() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = env::temp_dir().join(format!("custos-detach-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("out.log");
        for _ in 0..2 {
            let log = private_log(&path)?;
            let mut child = spawn_detached(
                Path::new("/bin/sh"),
                &["-c".as_ref(), "echo $$; ps -o pgid= -p $$".as_ref()],
                log,
            )?;
            let id = child.id().to_string();
            assert!(child.wait()?.success());
            let text = fs::read_to_string(&path)?;
            let words: Vec<_> = text.split_whitespace().collect();
            assert_eq!(words, [id.as_str(), id.as_str()]);
            assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        }
        assert!(dir.join("out.log.1").exists());
        fs::remove_dir_all(dir)
    }

    #[test]
    fn data_dir_ignores_relative_paths() -> io::Result<()> {
        let home = |key: &str| (key == "HOME").then(|| PathBuf::from("/home/a"));
        let dir = data_dir(home)?;
        assert!(dir.starts_with("/home/a") && dir.ends_with("custos"));
        let error = data_dir(|_| Some("relative".into())).err();
        assert!(error.is_some_and(|e| e.to_string().contains("--data-dir")));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            data_dir(|key| Some(format!("/{key}").into()))?,
            Path::new("/XDG_DATA_HOME/custos")
        );
        let default = default_data_dir().ok();
        assert!(default.is_none_or(|dir| dir.is_absolute()));
        Ok(())
    }

    #[test]
    fn token_must_be_owned_regular_file() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let error = read_token(dir.path()).err();
        assert!(error.is_some_and(|e| e.to_string() == "invalid token file"));
        assert!(owned_by(0, 1).is_err());
        Ok(())
    }
}

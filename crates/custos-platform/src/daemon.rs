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

/// 新建仅当前用户可读写的日志文件，已有的同名文件改名为 `<名称>.1`。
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

/// 启动与当前进程无关的后台进程：不共享会话和控制终端，调用方退出后继续运行。
/// 标准输出和错误写入 `log`。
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
        // 安全性：setsid 是异步信号安全函数，闭包不分配内存，也不访问共享状态。
        #[allow(unsafe_code)]
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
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
            // 会话首进程的进程组号等于自身进程号。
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
}

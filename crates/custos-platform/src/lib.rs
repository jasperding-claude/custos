//! 操作系统适配。
use std::{io, path::Path, process::Stdio};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};

pub fn platform_key() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// 独占主进程的回收权。丢弃时终止整棵树。
pub struct ProcessTree {
    #[cfg(unix)]
    child: tokio::process::Child,
    #[cfg(windows)]
    child: Box<dyn process_wrap::tokio::ChildWrapper>,
}

impl ProcessTree {
    /// 同步创建进程，调用方应在阻塞线程上执行。
    pub fn spawn(program: &Path) -> io::Result<(Self, ChildStdin, ChildStdout, ChildStderr)> {
        // Windows 标准库会通过 cmd.exe 启动批处理文件。
        #[cfg(windows)]
        if program
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "batch entry unsupported",
            ));
        }
        Self::start(Command::new(program))
    }

    fn start(mut cmd: Command) -> io::Result<(Self, ChildStdin, ChildStdout, ChildStderr)> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        let child = cmd.process_group(0).spawn()?;
        #[cfg(windows)]
        let child = {
            // JobObject 挂起创建，分配成功后才恢复；KillOnDrop 启用关闭即终止。
            use process_wrap::tokio::{CommandWrap, CreationFlags, JobObject, KillOnDrop};
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            CommandWrap::from(cmd)
                .wrap(CreationFlags(CREATE_NO_WINDOW))
                .wrap(KillOnDrop)
                .wrap(JobObject)
                .spawn()?
        };
        let mut tree = Self { child };
        let c = &mut tree.child;
        #[cfg(unix)]
        let pipes = (c.stdin.take(), c.stdout.take(), c.stderr.take());
        #[cfg(windows)]
        let pipes = (c.stdin().take(), c.stdout().take(), c.stderr().take());
        match pipes {
            (Some(i), Some(o), Some(e)) => Ok((tree, i, o, e)),
            _ => Err(io::Error::other("missing child pipes")),
        }
    }

    /// 只等待主进程，后代即使继承了管道也不延迟清理。
    pub async fn wait(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            // 先订阅再检查，覆盖注册前退出和检查期间退出两种情况。
            let mut changes = signal(SignalKind::child())?;
            while let Some(pid) = self.child.id() {
                match exited(pid) {
                    Ok(true) => break,
                    Ok(false) => {
                        changes.recv().await;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            // macOS 对只剩僵尸成员的组可能返回 EPERM。
            if let Err(e) = self.terminate()
                && e.raw_os_error() != Some(libc::EPERM)
            {
                return Err(e);
            }
            self.child.wait().await?;
        }
        #[cfg(windows)]
        {
            self.child.inner_mut().wait().await?;
            self.child.start_kill()?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[allow(unsafe_code)]
    fn terminate(&self) -> io::Result<()> {
        // wait 回收后 id 为 None，此后绝不能再按旧组号发信号。
        if let Some(pid) = self.child.id() {
            // 安全性：组号来自尚未回收的独占子进程，killpg 无指针参数。
            if unsafe { libc::killpg(pid as _, libc::SIGKILL) } != 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::ESRCH) {
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn exited(pid: u32) -> io::Result<bool> {
    // 安全性：提供清零且对齐的 siginfo_t，仅在成功时读取退出信息。
    // WNOWAIT 使组长在清理整个组之前保留 PID。
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(
            libc::P_PID,
            pid as _,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        ) == 0
        {
            return Ok(info.si_pid() != 0);
        }
    }
    Err(io::Error::last_os_error())
}

#[cfg(unix)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

#[cfg(test)]
mod tests;

/// 在阻塞线程中、SQLite 打开前调用。Unix SQLite 以主库模式创建 WAL 和 SHM。
pub fn prepare_database(path: &Path) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        for suffix in ["", "-wal", "-shm"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            match options.create(suffix.is_empty()).open(name) {
                Ok(file) => file.set_permissions(std::fs::Permissions::from_mode(0o600))?,
                Err(e) if !suffix.is_empty() && e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
    }
    #[cfg(not(unix))]
    options.open(path)?;
    Ok(())
}

mod daemon;
pub use daemon::{Signals, default_data_dir, private_dir, private_log, read_token, spawn_detached};

mod keys;
pub use keys::{KeyError, KeyProvider, KeyStore, MasterKey};
pub mod backup;

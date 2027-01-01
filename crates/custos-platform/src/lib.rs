use std::{io, path::Path, process::Stdio};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};

pub fn platform_key() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub struct ProcessTree {
    #[cfg(unix)]
    child: tokio::process::Child,
    #[cfg(windows)]
    child: Box<dyn process_wrap::tokio::ChildWrapper>,
}

impl ProcessTree {
    pub fn spawn(program: &Path) -> io::Result<(Self, ChildStdin, ChildStdout, ChildStderr)> {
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
        let pipes = pipes.0.zip(pipes.1).zip(pipes.2);
        let ((i, o), e) = pipes.ok_or_else(|| io::Error::other("missing child pipes"))?;
        Ok((tree, i, o, e))
    }

    pub async fn wait(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut changes = signal(SignalKind::child())?;
            while let Some(pid) = self.child.id() {
                if exited(pid)? {
                    break;
                }
                changes.recv().await;
            }
            except(self.terminate(), libc::EPERM)?;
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
    #[allow(
        unsafe_code,
        reason = "killpg requires an unreaped process group leader"
    )]
    fn terminate(&self) -> io::Result<()> {
        let Some(pid) = self.child.id() else {
            return Ok(());
        };
        let result = check(unsafe { libc::killpg(pid as _, libc::SIGKILL) });
        except(result, libc::ESRCH)
    }
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "waitid with WNOWAIT retains the leader until group cleanup"
)]
fn exited(pid: u32) -> io::Result<bool> {
    let flags = libc::WEXITED | libc::WNOWAIT | libc::WNOHANG;
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        check(libc::waitid(libc::P_PID, pid as _, &mut info, flags))?;
        Ok(info.si_pid() != 0)
    }
}

#[cfg(unix)]
pub(crate) fn check(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn except(result: io::Result<()>, code: i32) -> io::Result<()> {
    match result {
        Err(e) if e.raw_os_error() == Some(code) => Ok(()),
        result => result,
    }
}

#[cfg(unix)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

#[cfg(test)]
mod tests;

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

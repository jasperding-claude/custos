//! 备份存储的同步操作。调用方在阻塞线程中传入规范绝对路径。
#![allow(unsafe_code)]
pub use os::*;
use std::{
    fs::{self, File},
    io,
    path::Path,
};

#[cfg(unix)]
mod os {
    use super::*;
    use std::{
        ffi::CString,
        os::unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
            io::{AsRawFd, FromRawFd},
        },
    };

    pub fn available(path: &Path) -> io::Result<u64> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mut info = std::mem::MaybeUninit::uninit();
        // 安全性：路径以零结尾，成功后才读取完整结构。
        unsafe {
            if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let info = info.assume_init();
            #[allow(clippy::unnecessary_cast)]
            Ok((info.f_bavail as u64).saturating_mul(info.f_frsize as u64))
        }
    }

    fn parent(path: &Path) -> io::Result<(File, CString)> {
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let mut dir = File::open("/")?;
        let mut parts = Vec::new();
        for part in path
            .parent()
            .ok_or(io::ErrorKind::InvalidInput)?
            .strip_prefix("/")
            .map_err(io::Error::other)?
            .components()
        {
            let std::path::Component::Normal(s) = part else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            parts.push(CString::new(s.as_bytes())?);
        }
        let last = parts.len().saturating_sub(1);
        for (i, part) in parts.iter().enumerate() {
            // 上级目录可能只有进入权限，例如 0711 的 /home，不能要求可读。
            dir = child(&dir, part, true, i < last)?;
        }
        Ok((dir, CString::new(name.as_bytes())?))
    }
    #[cfg(target_os = "linux")]
    const PASS: i32 = libc::O_PATH;
    #[cfg(not(target_os = "linux"))]
    const PASS: i32 = libc::O_RDONLY;

    fn child(dir: &File, name: &CString, directory: bool, pass: bool) -> io::Result<File> {
        let flags = if pass { PASS } else { libc::O_RDONLY }
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | libc::O_NOCTTY
            | if directory { libc::O_DIRECTORY } else { 0 };
        // 安全性：父目录句柄在调用期间有效，新描述符仅转交一次。
        unsafe {
            let fd = libc::openat(dir.as_raw_fd(), name.as_ptr(), flags);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_fd(fd))
        }
    }
    pub fn open(path: &Path, directory: bool, seal: bool) -> io::Result<File> {
        let (dir, name) = parent(path)?;
        let f = child(&dir, &name, directory, false)?;
        let m = f.metadata()?;
        // 安全性：geteuid 不接收指针。
        if m.uid() != unsafe { libc::geteuid() }
            || (!directory && (!m.is_file() || (seal && m.nlink() != 1)))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if seal {
            f.set_permissions(fs::Permissions::from_mode(if directory {
                0o700
            } else {
                0o400
            }))?;
        }
        Ok(f)
    }
    pub fn identity(f: &File) -> io::Result<(u64, u64)> {
        let m = f.metadata()?;
        Ok((m.dev(), m.ino()))
    }
    pub fn readonly(f: &File) -> io::Result<()> {
        f.set_permissions(fs::Permissions::from_mode(0o400))
    }
    pub fn remove(path: &Path, directory: bool) -> io::Result<()> {
        let (dir, name) = parent(path)?;
        // 安全性：目录句柄和名称均在调用期间有效，unlinkat 不跟随末级链接。
        if unsafe {
            libc::unlinkat(
                dir.as_raw_fd(),
                name.as_ptr(),
                if directory { libc::AT_REMOVEDIR } else { 0 },
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        flush_dir(&dir)
    }
    fn unsupported(e: &io::Error) -> bool {
        e.kind() == io::ErrorKind::Unsupported
            || matches!(
                e.raw_os_error(),
                Some(libc::EINVAL | libc::ENOTSUP | libc::ENOTTY)
            )
    }
    // exFAT、SMB 等文件系统不支持目录同步，只能依赖其自身的写入顺序。
    fn flush_dir(dir: &File) -> io::Result<()> {
        match dir.sync_all() {
            Err(e) if unsupported(&e) => Ok(()),
            r => r,
        }
    }
    pub fn sync_dir(path: &Path) -> io::Result<()> {
        flush_dir(&File::open(path)?)
    }
    /// macOS 的完整落盘不被部分文件系统支持，此时退回普通 fsync。
    pub fn sync_file(f: &File) -> io::Result<()> {
        match f.sync_all() {
            Err(e) if unsupported(&e) => {
                // 安全性：描述符在调用期间有效。
                if unsafe { libc::fsync(f.as_raw_fd()) } == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            }
            r => r,
        }
    }
    pub fn publish(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)?;
        sync_dir(to.parent().ok_or(io::ErrorKind::InvalidInput)?)
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
    };

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }
    pub fn available(path: &Path) -> io::Result<u64> {
        let mut bytes = 0;
        // 安全性：路径以零结尾，输出参数在调用期间有效。
        if unsafe { GetDiskFreeSpaceExW(wide(path).as_ptr(), &mut bytes, null_mut(), null_mut()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(bytes)
    }
    fn info(f: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut m = BY_HANDLE_FILE_INFORMATION::default();
        // 安全性：借用已打开的句柄和对应大小的输出结构。
        if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut m) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(m)
    }
    fn handle_matches(file: &File, path: &Path) -> io::Result<bool> {
        let mut name = wide(path);
        let mut actual = vec![0; name.len()];
        // 安全性：返回值不含末尾零，缓冲区不够时返回所需的长度。
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                actual.as_mut_ptr(),
                actual.len() as u32,
                0,
            )
        };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        name.pop();
        Ok(actual.get(..len as usize) == Some(&name[..]))
    }
    fn protect(f: &File, directory: bool) -> io::Result<()> {
        let mut sd = null_mut();
        let mut acl = null_mut();
        let mut present = 0;
        let mut defaulted = 0;
        let sddl = if directory {
            windows_sys::core::w!("D:P(A;OICI;FA;;;OW)")
        } else {
            windows_sys::core::w!("D:P(A;;FRSDWD;;;OW)")
        };
        // 安全性：ACL 借自描述符，在系统复制完成之后释放。
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl,
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let result = if GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted)
                == 0
                || present == 0
                || acl.is_null()
            {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                let err = SetSecurityInfo(
                    f.as_raw_handle(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    acl,
                    null_mut(),
                );
                if err == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(err as i32))
                }
            };
            LocalFree(sd);
            result
        }
    }
    pub fn open(path: &Path, directory: bool, seal: bool) -> io::Result<File> {
        let mut options = File::options();
        options
            .access_mode(
                FILE_GENERIC_READ
                    | WRITE_DAC
                    | if seal && !directory {
                        FILE_GENERIC_WRITE
                    } else {
                        0
                    },
            )
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        let f = options.open(path)?;
        let m = info(&f)?;
        if m.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || directory != f.metadata()?.is_dir()
            || (!directory && (!f.metadata()?.is_file() || (seal && m.nNumberOfLinks != 1)))
            || path.canonicalize()? != path
            || !handle_matches(&f, path)?
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        crate::keys::windows_file::check_owner(&f)?;
        if seal {
            protect(&f, directory)?;
        }
        Ok(f)
    }
    pub fn identity(f: &File) -> io::Result<(u64, u64)> {
        let m = info(f)?;
        Ok((
            m.dwVolumeSerialNumber.into(),
            (u64::from(m.nFileIndexHigh) << 32) | u64::from(m.nFileIndexLow),
        ))
    }
    pub fn readonly(f: &File) -> io::Result<()> {
        protect(f, false)
    }
    pub fn remove(path: &Path, directory: bool) -> io::Result<()> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let _guard = open(parent, true, false)?;
        if directory {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    }
    pub fn sync_file(f: &File) -> io::Result<()> {
        f.sync_all()
    }
    // Win32 无通用目录 fsync，使用同步写穿改名发布。
    pub fn sync_dir(_: &Path) -> io::Result<()> {
        Ok(())
    }
    pub fn publish(from: &Path, to: &Path) -> io::Result<()> {
        // 安全性：两个 UTF-16 缓冲区均以零结尾且在调用期间有效。
        if unsafe {
            MoveFileExW(
                wide(from).as_ptr(),
                wide(to).as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

use custos_protocol::Secret;
use std::{
    io::{self, Write},
    path::PathBuf,
};

pub type MasterKey = Secret<[u8; 32]>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("系统钥匙串不可用、访问被拒绝或超时")]
    Unavailable,
    #[error("无法安全访问主密钥文件")]
    File,
    #[error("主密钥缺失，请恢复原密钥")]
    Missing,
    #[error("主密钥不匹配，请检查密钥来源")]
    Mismatch,
}

pub trait KeyProvider: Send + Sync + 'static {
    fn read(&self, account: &str) -> Result<Option<MasterKey>, KeyError>;
    fn create(&self, account: &str, key: &MasterKey) -> Result<(), KeyError>;
}

pub enum KeyStore {
    File(PathBuf),
    Keychain,
}

impl KeyStore {
    #[cfg(any(windows, target_os = "macos"))]
    pub fn default_for(_: PathBuf) -> Self {
        Self::Keychain
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn default_for(dir: PathBuf) -> Self {
        Self::File(dir)
    }
}

impl KeyProvider for KeyStore {
    fn read(&self, account: &str) -> Result<Option<MasterKey>, KeyError> {
        let Self::File(dir) = self else {
            return native::read(account);
        };
        let bytes = match crate::read_token(&dir.join("master.key")) {
            Ok(v) => Secret::new(v),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(KeyError::File),
        };
        if bytes.expose().len() != 64 {
            return Err(KeyError::File);
        }
        let mut key = MasterKey::new([0; 32]);
        for (slot, pair) in key
            .expose_mut()
            .iter_mut()
            .zip(bytes.expose().as_chunks::<2>().0)
        {
            let digit = |b: u8| (b as char).to_digit(16).ok_or(KeyError::File);
            *slot = (digit(pair[0])? * 16 + digit(pair[1])?) as u8;
        }
        Ok(Some(key))
    }

    fn create(&self, account: &str, key: &MasterKey) -> Result<(), KeyError> {
        let Self::File(dir) = self else {
            return native::create(account, key);
        };
        #[cfg(windows)]
        let mut file = tempfile::Builder::new()
            .make_in(dir, windows_file::create)
            .map_err(|_| KeyError::File)?;
        #[cfg(not(windows))]
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| KeyError::File)?;
        for byte in key.expose() {
            write!(file, "{byte:02x}").map_err(|_| KeyError::File)?;
        }
        file.as_file().sync_all().map_err(|_| KeyError::File)?;
        file.persist_noclobber(dir.join("master.key"))
            .map_err(|_| KeyError::File)?;
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod native {
    use super::*;
    pub fn read(_: &str) -> Result<Option<MasterKey>, KeyError> {
        Err(KeyError::Unavailable)
    }
    pub fn create(_: &str, _: &MasterKey) -> Result<(), KeyError> {
        Err(KeyError::Unavailable)
    }
}

#[cfg(target_os = "macos")]
#[allow(
    unsafe_code,
    reason = "Security framework owns the returned keychain buffer until release"
)]
mod native {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::null_mut;
    const SERVICE: &[u8] = b"dev.custos.master";
    const NOT_FOUND: i32 = -25300;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainFindGenericPassword(
            list: *mut c_void,
            sl: u32,
            service: *const u8,
            al: u32,
            account: *const u8,
            len: *mut u32,
            data: *mut *mut c_void,
            item: *mut *mut c_void,
        ) -> i32;
        fn SecKeychainItemFreeContent(attrs: *mut c_void, data: *mut c_void) -> i32;
        fn SecKeychainAddGenericPassword(
            chain: *mut c_void,
            sl: u32,
            service: *const u8,
            al: u32,
            account: *const u8,
            len: u32,
            data: *const u8,
            item: *mut *mut c_void,
        ) -> i32;
    }
    pub fn read(account: &str) -> Result<Option<MasterKey>, KeyError> {
        let mut len = 0;
        let mut data = null_mut();
        unsafe {
            match SecKeychainFindGenericPassword(
                null_mut(),
                SERVICE.len() as _,
                SERVICE.as_ptr(),
                account.len() as _,
                account.as_ptr(),
                &mut len,
                &mut data,
                null_mut(),
            ) {
                NOT_FOUND => return Ok(None),
                0 if !data.is_null() => (),
                _ => return Err(KeyError::Unavailable),
            }
            let key = (len == 32).then(|| MasterKey::new(*data.cast::<[u8; 32]>()));
            SecKeychainItemFreeContent(null_mut(), data);
            key.map(Some).ok_or(KeyError::Mismatch)
        }
    }
    pub fn create(account: &str, key: &MasterKey) -> Result<(), KeyError> {
        let status = unsafe {
            SecKeychainAddGenericPassword(
                null_mut(),
                SERVICE.len() as _,
                SERVICE.as_ptr(),
                account.len() as _,
                account.as_ptr(),
                32,
                key.expose().as_ptr(),
                null_mut(),
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(KeyError::Unavailable)
        }
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Credential Manager requires native pointers and CredFree"
)]
mod native {
    use super::*;
    use windows_sys::Win32::{
        Foundation::{ERROR_NOT_FOUND, GetLastError},
        Security::Credentials::*,
    };
    fn target(account: &str) -> Vec<u16> {
        format!("Custos/{account}\0").encode_utf16().collect()
    }
    pub fn read(account: &str) -> Result<Option<MasterKey>, KeyError> {
        let mut ptr = std::ptr::null_mut();
        unsafe {
            if CredReadW(target(account).as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) == 0 {
                return if GetLastError() == ERROR_NOT_FOUND {
                    Ok(None)
                } else {
                    Err(KeyError::Unavailable)
                };
            }
            let blob = (*ptr).CredentialBlob;
            let key = ((*ptr).CredentialBlobSize == 32 && !blob.is_null())
                .then(|| MasterKey::new(*blob.cast::<[u8; 32]>()));
            CredFree(ptr.cast());
            key.map(Some).ok_or(KeyError::Mismatch)
        }
    }
    pub fn create(account: &str, key: &MasterKey) -> Result<(), KeyError> {
        let mut name = target(account);
        let entry = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: 32,
            CredentialBlob: key.expose().as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        if unsafe { CredWriteW(&entry, 0) } == 0 {
            Err(KeyError::Unavailable)
        } else {
            Ok(())
        }
    }
}

#[test]
fn private_file_is_exclusive_and_checked() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = KeyStore::File(dir.path().into());
    let path = dir.path().join("master.key");
    assert!(store.read("")?.is_none());
    store.create("", &MasterKey::new([42; 32]))?;
    assert!(store.create("", &MasterKey::new([0; 32])).is_err());
    assert!(store.read("")?.is_some_and(|v| v.expose() == &[42; 32]));
    std::fs::write(&path, [b'X'; 64])?;
    assert!(matches!(store.read(""), Err(KeyError::File)));
    std::fs::write(&path, [b'a'; 63])?;
    assert!(matches!(store.read(""), Err(KeyError::File)));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        std::fs::write(&path, [b'a'; 64])?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
        assert!(matches!(store.read(""), Err(KeyError::File)));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let real = dir.path().join("real");
        std::fs::rename(&path, &real)?;
        symlink(real, &path)?;
        assert!(matches!(store.read(""), Err(KeyError::File)));
    }
    Ok(())
}

#[cfg(all(test, not(any(windows, target_os = "macos"))))]
#[test]
fn keychain_is_never_replaced_by_file() {
    let dir = PathBuf::from("/data");
    assert!(matches!(KeyStore::default_for(dir.clone()), KeyStore::File(d) if d == dir));
    let store = KeyStore::Keychain;
    assert_eq!(store.read("").err(), Some(KeyError::Unavailable));
    let result = store.create("", &MasterKey::new([0; 32]));
    assert_eq!(result, Err(KeyError::Unavailable));
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows owner-only file creation and SID checks require native descriptors"
)]
pub(super) mod windows_file {
    use std::{
        fs::File,
        io,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle},
        },
        path::Path,
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
        Security::{Authorization::*, *},
        Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_SHARE_DELETE},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    pub fn create(path: &Path) -> io::Result<File> {
        let mut descriptor = null_mut();
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                windows_sys::core::w!("D:P(A;;FA;;;OW)"),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            let handle = CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                0,
                null_mut(),
            );
            let result = if handle == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(File::from_raw_handle(handle))
            };
            LocalFree(descriptor);
            result
        }
    }

    pub fn check_owner(file: &File) -> io::Result<()> {
        let mut token = null_mut();
        let mut user = [0usize; 32];
        let mut length = 0;
        let mut owner = null_mut();
        let mut descriptor = null_mut();
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let ok = GetTokenInformation(
                token,
                TokenUser,
                user.as_mut_ptr().cast(),
                size_of_val(&user) as u32,
                &mut length,
            );
            CloseHandle(token);
            if ok == 0 {
                return Err(io::Error::other("cannot query token owner"));
            }
            let status = GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let matches = !owner.is_null()
                && EqualSid(owner, (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid) != 0;
            LocalFree(descriptor);
            if !matches {
                return Err(io::Error::other("unexpected owner"));
            }
        }
        Ok(())
    }
}

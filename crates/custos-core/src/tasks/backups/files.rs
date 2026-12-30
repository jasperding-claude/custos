//! 文件操作只在阻塞线程上执行。根目录和任务目录各自有独立的随机标识。
use super::*;
use TaskError::{BackupInvalid as Invalid, BackupUnavailable as Offline};
use custos_platform::backup as disk;
use icu_normalizer::ComposingNormalizer;
use ring::digest;
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::PathBuf,
};

impl From<io::Error> for TaskError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::DiskFull,
            io::ErrorKind::NotFound => Self::BackupMissing,
            io::ErrorKind::InvalidData => Invalid,
            _ => Self::BackupIo,
        }
    }
}

/// 登记的路径以 `/` 分隔。Windows 的规范路径不转换分隔符，因此逐段拼接；空路径为目录本身。
pub(super) fn at(dir: &Path, relative: &str) -> PathBuf {
    let parts = relative.split('/').filter(|p| !p.is_empty());
    parts.fold(dir.to_owned(), |path, part| path.join(part))
}

/// 规范化可能尚不存在的路径：磁盘未挂载时，也须得到与登记时相同的结果。
pub(super) fn normalize(path: PathBuf) -> PathBuf {
    let mut missing = vec![];
    let mut base = path.as_path();
    loop {
        if let Ok(found) = base.canonicalize() {
            return missing.iter().rev().fold(found, |p, name| p.join(name));
        }
        let (Some(parent), Some(name)) = (base.parent(), base.file_name()) else {
            return path;
        };
        missing.push(name);
        base = parent;
    }
}

fn write_marker(dir: &Path, name: &str, key: &str) -> Result<()> {
    let mut f = File::options()
        .write(true)
        .create_new(true)
        .open(dir.join(name))?;
    f.write_all(key.as_bytes())?;
    disk::sync_file(&f)?;
    disk::sync_dir(dir)?;
    Ok(())
}
fn matches_marker(dir: &Path, name: &str, key: &str) -> Result<()> {
    disk::open(dir, true, false)?;
    let mut data = Vec::new();
    disk::open(&dir.join(name), false, false)?
        .take(65)
        .read_to_end(&mut data)?;
    if data != key.as_bytes() {
        return Err(Offline);
    }
    Ok(())
}

#[derive(Clone)]
pub(in crate::tasks) struct Root {
    pub path: String,
    pub marker: String,
}
impl Root {
    /// `internal` 表示位于服务自己的数据目录内，不会是未挂载的磁盘，缺失时可以重建。
    pub fn init(&mut self, known: bool, internal: bool) -> Result<()> {
        let dir = PathBuf::from(&self.path);
        if known && self.check().is_err() && !(internal && !dir.try_exists()?) {
            return Ok(());
        }
        let mut marked = known && dir.try_exists()?;
        if !known && dir.try_exists()? {
            marked = self.adopt(&dir)?;
        }
        if !marked {
            custos_platform::private_dir(&dir)?;
        }
        let dir = dir.canonicalize()?;
        disk::open(&dir, true, true)?;
        if !marked {
            write_marker(&dir, ".custos", &self.marker)?;
            disk::sync_dir(dir.parent().ok_or(TaskError::BackupRoot)?)?;
        }
        self.path = dir.to_str().ok_or(Offline)?.into();
        self.check()
    }
    /// 数据库中没有记录、但已有标识的目录：可能在首次建立时中断，或数据库已更换。
    /// 只沿用标识，其中的内容一律视为未知，不会被清理。
    fn adopt(&mut self, dir: &Path) -> Result<bool> {
        if dir.symlink_metadata()?.is_symlink() {
            return Err(TaskError::BackupRoot);
        }
        let mut marked = false;
        let mut others = false;
        for entry in fs::read_dir(dir)? {
            match entry?.file_name().to_str() {
                Some(".custos") => marked = true,
                // 由系统自动创建，不代表目录有内容。
                Some(".DS_Store" | "lost+found") => (),
                _ => others = true,
            }
        }
        if !marked {
            return if others {
                Err(TaskError::BackupRoot)
            } else {
                Ok(false)
            };
        }
        let path = dir.canonicalize()?.join(".custos");
        let mut key = String::new();
        let read = disk::open(&path, false, false)?
            .take(65)
            .read_to_string(&mut key);
        if read.is_ok() && key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            self.marker = key;
            return Ok(true);
        }
        if others {
            return Err(TaskError::BackupRoot);
        }
        // 标识只写了一半，目录中没有其他内容，重新写入。
        disk::remove(&path, false)?;
        Ok(false)
    }
    pub fn check(&self) -> Result<()> {
        matches_marker(Path::new(&self.path), ".custos", &self.marker).map_err(|_| Offline)
    }
}

#[derive(Clone)]
pub(super) struct Location {
    pub root: Root,
    pub slug: String,
}
impl Location {
    fn parent(&self, temp: bool) -> PathBuf {
        Path::new(&self.root.path).join(if temp {
            format!(".partial-{}", self.slug)
        } else {
            format!("backup-{}", self.slug)
        })
    }
    pub fn dir(&self) -> PathBuf {
        self.parent(false).join("files")
    }
    pub fn prepare(&self, last: u64) -> Result<PathBuf> {
        self.root.check()?;
        let root = Path::new(&self.root.path);
        space(last, disk::available(root)?)?;
        let tmp = self.parent(true);
        fs::create_dir(&tmp)?;
        disk::open(&tmp, true, true)?;
        write_marker(&tmp, ".owner", &self.slug)?;
        let dir = tmp.join("files");
        fs::create_dir(&dir)?;
        disk::open(&dir, true, true)?;
        Ok(dir)
    }
    // 只递归清理意图表指向、有标识的未登记目录。标识最后移除。
    pub fn discard(&self) -> Result<()> {
        self.root.check()?;
        for temp in [true, false] {
            let p = self.parent(temp);
            if !p.try_exists()? {
                continue;
            }
            disk::open(&p, true, false)?;
            let names = fs::read_dir(&p)?
                .map(|e| Ok(e?.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            if names == [".owner"] {
                // 标识可能只写了一半，或清理在最后一步中断。
                disk::remove(&p.join(".owner"), false)?;
            } else if !names.is_empty() {
                matches_marker(&p, ".owner", &self.slug)?;
                missing_ok(fs::remove_dir_all(p.join("files")))?;
                disk::remove(&p.join(".owner"), false)?;
            }
            disk::remove(&p, true)?;
        }
        disk::sync_dir(Path::new(&self.root.path))?;
        Ok(())
    }
    pub fn publish(&self, files: &[Artifact], job: &Job) -> Result<()> {
        self.root.check()?;
        let tmp = self.parent(true);
        matches_marker(&tmp, ".owner", &self.slug)?;
        let dir = tmp.join("files");
        // Windows 不能移动仍有句柄打开的目录，因此只记下身份。
        let identity = disk::identity(&disk::open(&dir, true, true)?)?;
        let dirs = inventory(&dir, files)?;
        let stamps = hash(&dir, files, true, job)?;
        inventory(&dir, files)?;
        for sub in dirs.iter().rev() {
            disk::open(&at(&dir, sub), true, true)?;
            disk::sync_dir(&at(&dir, sub))?;
        }
        disk::sync_dir(&dir)?;
        disk::sync_dir(&tmp)?;
        job.check()?;
        let dest = self.parent(false);
        if dest.try_exists()? {
            return Err(Invalid);
        }
        disk::publish(&tmp, &dest)?;
        self.check()?;
        if identity != disk::identity(&disk::open(&self.dir(), true, false)?)? {
            return Err(Invalid);
        }
        recheck(&self.dir(), files, &stamps, job)
    }
    pub fn check(&self) -> Result<()> {
        self.root.check()?;
        matches_marker(&self.parent(false), ".owner", &self.slug)
    }
    pub fn verify(&self, files: &[Artifact], job: &Job) -> Result<()> {
        self.check()?;
        let stamps = hash(&self.dir(), files, false, job)?;
        recheck(&self.dir(), files, &stamps, job)
    }
    pub fn delete(&self, files: &[Artifact]) -> Result<()> {
        self.root.check()?;
        let parent = self.parent(false);
        if !parent.try_exists()? {
            return Ok(());
        }
        disk::open(&parent, true, false)?;
        if !parent.join(".owner").try_exists()? {
            return empty_only(&parent);
        }
        self.check()?;
        let dirs = paths(files)?;
        let dir = self.dir();
        for a in files {
            let path = at(&dir, &a.path);
            // 删除登记的路径本身，不跟随链接。被换成目录时属于未知内容，保留。
            if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                missing_ok(disk::remove(&path, false))?;
            }
        }
        for sub in dirs.iter().rev() {
            empty_only(&at(&dir, sub))?;
        }
        empty_only(&dir)?;
        disk::remove(&parent.join(".owner"), false)?;
        empty_only(&parent)
    }
}
fn missing_ok(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}
fn empty_only(path: &Path) -> Result<()> {
    match missing_ok(disk::remove(path, true)) {
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        r => Ok(r?),
    }
}
pub(super) fn space(last: u64, available: u64) -> Result<()> {
    let required = (1 << 30).max(last.saturating_add(last.div_ceil(2)));
    if available < required {
        return Err(TaskError::Space {
            required,
            available,
        });
    }
    Ok(())
}
pub(super) fn paths(files: &[Artifact]) -> Result<BTreeSet<String>> {
    if files.is_empty() {
        return Err(Invalid);
    }
    let mut dirs = BTreeSet::new();
    let mut names = HashMap::new();
    let mut seen = HashSet::new();
    let normal = ComposingNormalizer::new_nfkc();
    for a in files {
        if a.path.len() > 4096
            || a.path.split('/').count() > 64
            || !seen.insert(&a.path)
            || a.sha256.len() != 64
            || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Invalid);
        }
        let mut prefix = String::new();
        for part in a.path.split('/') {
            let key = normal.normalize(part).to_uppercase().to_lowercase();
            let stem = key.split('.').next().unwrap_or_default().trim_end();
            if key.is_empty()
                || key.ends_with([' ', '.'])
                || key.contains(['/', ':', '\\', '<', '>', '"', '|', '?', '*'])
                || key.chars().any(char::is_control)
                || matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
                || (stem.starts_with("com") || stem.starts_with("lpt"))
                    && stem.len() == 4
                    && stem.ends_with(|c: char| c.is_ascii_digit())
            {
                return Err(Invalid);
            }
            if !prefix.is_empty() {
                dirs.insert(prefix.clone());
                prefix.push('/');
            }
            if names
                .insert((prefix.clone(), key), part)
                .is_some_and(|old| old != part)
            {
                return Err(Invalid);
            }
            prefix.push_str(part);
        }
    }
    Ok(dirs)
}

fn inventory(dir: &Path, files: &[Artifact]) -> Result<BTreeSet<String>> {
    let dirs = paths(files)?;
    let mut expected: HashSet<_> = files.iter().map(|a| a.path.as_str()).collect();
    let mut pending = vec![String::new()];
    while let Some(sub) = pending.pop() {
        let p = at(dir, &sub);
        disk::open(&p, true, true)?;
        for entry in fs::read_dir(p)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| Invalid)?;
            let relative = if sub.is_empty() {
                name
            } else {
                format!("{sub}/{name}")
            };
            let kind = entry.file_type()?;
            if kind.is_dir() && dirs.contains(&relative) {
                pending.push(relative)
            } else if !kind.is_file() || !expected.remove(relative.as_str()) {
                return Err(Invalid);
            }
        }
    }
    if !expected.is_empty() {
        return Err(Invalid);
    }
    Ok(dirs)
}
pub(super) fn total(files: &[Artifact]) -> Result<i64> {
    files.iter().try_fold(0i64, |n, a| {
        n.checked_add(i64::try_from(a.size).map_err(|_| Invalid)?)
            .ok_or(Invalid)
    })
}
pub(super) fn open(dir: &Path, a: &Artifact, seal: bool) -> Result<File> {
    let f = disk::open(&at(dir, &a.path), false, seal)?;
    if f.metadata()?.len() != a.size {
        return Err(Invalid);
    }
    Ok(f)
}
// 多文件备份在最后一个文件核对完后，再次确认前面文件的身份与修改时间。
type Stamp = ((u64, u64), std::time::SystemTime);
fn stamp(file: &File) -> Result<Stamp> {
    Ok((disk::identity(file)?, file.metadata()?.modified()?))
}
fn recheck(dir: &Path, files: &[Artifact], stamps: &[Stamp], job: &Job) -> Result<()> {
    for (a, expected) in files.iter().zip(stamps) {
        job.check()?;
        if stamp(&open(dir, a, false)?)? != *expected {
            return Err(Invalid);
        }
    }
    job.progress(100)
}
fn hash(dir: &Path, files: &[Artifact], seal: bool, job: &Job) -> Result<Vec<Stamp>> {
    let mut stamps = Vec::new();
    paths(files)?;
    let size = total(files)? as u128;
    let mut done = 0u128;
    let mut percent = 0;
    let mut buf = vec![0; 256 * 1024];
    job.progress(0)?;
    for a in files {
        let mut f = open(dir, a, seal)?;
        if !seal {
            disk::readonly(&f)?;
        }
        let initial = stamp(&f)?;
        let mut digest = digest::Context::new(&digest::SHA256);
        let mut length = 0;
        loop {
            job.check()?;
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            length += n as u64;
            if length > a.size {
                return Err(Invalid);
            }
            digest.update(&buf[..n]);
            done += n as u128;
            let p = (done * 100 / size.max(1)) as u8;
            if p > percent && p < 100 {
                job.progress(p)?;
                percent = p;
            }
        }
        let sum = digest
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if length != a.size || !sum.eq_ignore_ascii_case(&a.sha256) || initial != stamp(&f)? {
            return Err(Invalid);
        }
        stamps.push(initial);
        if seal {
            disk::sync_file(&f)?;
        }
    }
    Ok(stamps)
}

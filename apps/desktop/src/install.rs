//! 把随 App 分发的插件安装到数据目录。只应在 custosd 未运行时调用。
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// 逐个安装 `source/<id>/<version>`。内容相同的跳过，不触碰其他插件和版本。
pub fn plugins(source: &Path, data: &Path) -> io::Result<()> {
    let target = data.join("plugins");
    fs::create_dir_all(&target)?;
    // 放在插件目录之外，避免未完成的内容被当作插件扫描。
    let staging = data.join(format!(".install-{}", std::process::id()));
    for plugin in directories(source)? {
        for version in directories(&plugin)? {
            let relative = version
                .strip_prefix(source)
                .map_err(|_| io::Error::other("unexpected plugin path"))?;
            let destination = target.join(relative);
            if same(&version, &destination)? {
                continue;
            }
            remove(&staging)?;
            let result = replace(&version, &destination, &staging);
            remove(&staging)?;
            result?;
        }
    }
    Ok(())
}

/// 先完整复制再改名。二进制始终是新文件：macOS 按文件缓存签名，
/// 原地覆盖已执行过的程序会导致新程序被系统终止。
fn replace(source: &Path, destination: &Path, staging: &Path) -> io::Result<()> {
    let (new, old) = (staging.join("new"), staging.join("old"));
    copy(source, &new)?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let replaced = match fs::rename(destination, &old) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    fs::rename(&new, destination).inspect_err(|_| {
        if replaced {
            let _ = fs::rename(&old, destination);
        }
    })
}

fn directories(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = vec![];
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

fn copy(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let to = destination.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy(&entry.path(), &to)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to)?;
        } else {
            return Err(io::Error::other("bundled plugin contains a link"));
        }
    }
    Ok(())
}

/// 文件集合与内容完全一致。
fn same(a: &Path, b: &Path) -> io::Result<bool> {
    let list = |path: &Path| -> io::Result<Option<Vec<_>>> {
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut found = vec![];
        for entry in entries {
            let entry = entry?;
            found.push((entry.file_name(), entry.file_type()?.is_dir()));
        }
        found.sort();
        Ok(Some(found))
    };
    let (Some(left), Some(right)) = (list(a)?, list(b)?) else {
        return Ok(false);
    };
    if left != right {
        return Ok(false);
    }
    for (name, is_dir) in left {
        let (x, y) = (a.join(&name), b.join(&name));
        let equal = if is_dir {
            same(&x, &y)?
        } else {
            fs::metadata(&x)?.len() == fs::metadata(&y)?.len() && fs::read(x)? == fs::read(y)?
        };
        if !equal {
            return Ok(false);
        }
    }
    Ok(true)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_and_replaces() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (source, data) = (root.path().join("bundle"), root.path().join("data"));
        let bundled = source.join("custos.demo/1.0.0");
        fs::create_dir_all(bundled.join("bin"))?;
        fs::write(bundled.join("plugin.toml"), "one")?;
        fs::write(bundled.join("bin/demo"), "binary")?;
        let user = data.join("plugins/custos.demo/2.0.0");
        fs::create_dir_all(&user)?;
        fs::write(user.join("plugin.toml"), "user")?;

        plugins(&source, &data)?;
        let installed = data.join("plugins/custos.demo/1.0.0");
        assert_eq!(fs::read_to_string(installed.join("bin/demo"))?, "binary");
        let modified = || fs::metadata(installed.join("bin/demo"))?.modified();
        let first = modified()?;
        plugins(&source, &data)?;
        assert_eq!(modified()?, first);

        // 内容变化或多出文件时整体替换，不影响用户安装的其他版本。
        fs::write(bundled.join("plugin.toml"), "two")?;
        fs::write(installed.join("stale"), "")?;
        plugins(&source, &data)?;
        assert_eq!(fs::read_to_string(installed.join("plugin.toml"))?, "two");
        assert!(!installed.join("stale").exists());
        assert_eq!(fs::read_to_string(user.join("plugin.toml"))?, "user");
        assert_eq!(directories(&data)?, [data.join("plugins")]);
        Ok(())
    }
}

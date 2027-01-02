use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub fn plugins(source: &Path, data: &Path) -> io::Result<()> {
    let target = data.join("plugins");
    fs::create_dir_all(&target)?;
    let staging = data.join(format!(".install-{}", std::process::id()));
    for name in directories(source)? {
        let plugin = source.join(&name);
        for entry in directories(&plugin)? {
            let version = plugin.join(&entry);
            let destination = target.join(&name).join(entry);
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

fn replace(source: &Path, destination: &Path, staging: &Path) -> io::Result<()> {
    let new = staging.join("new");
    copy(source, &new)?;
    fs::create_dir_all(destination.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    publish(&new, destination, &staging.join("old"))
}

fn publish(new: &Path, destination: &Path, old: &Path) -> io::Result<()> {
    let replaced = match fs::rename(destination, old) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    fs::rename(new, destination).inspect_err(|_| {
        if replaced {
            let _ = fs::rename(old, destination);
        }
    })
}

fn directories(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = vec![];
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.push(PathBuf::from(entry.file_name()));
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

        fs::write(bundled.join("plugin.toml"), "two")?;
        fs::write(installed.join("stale"), "")?;
        plugins(&source, &data)?;
        assert_eq!(fs::read_to_string(installed.join("plugin.toml"))?, "two");
        assert!(!installed.join("stale").exists());
        assert_eq!(fs::read_to_string(user.join("plugin.toml"))?, "user");
        assert_eq!(directories(&data)?, [PathBuf::from("plugins")]);
        Ok(())
    }

    #[test]
    fn failed_publish_preserves_previous_version() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let installed = root.path().join("installed");
        let old = root.path().join("old");
        let missing = root.path().join("missing");
        fs::create_dir(&installed)?;
        fs::write(installed.join("plugin"), "original")?;
        fs::create_dir(&old)?;
        let marker = old.join("marker");
        fs::write(&marker, "occupied")?;
        assert!(publish(&missing, &installed, &old).is_err());
        assert_eq!(fs::read_to_string(&marker)?, "occupied");
        assert_eq!(fs::read_to_string(installed.join("plugin"))?, "original");
        fs::remove_dir_all(&old)?;
        assert!(publish(&missing, &installed, &old).is_err());
        assert!(!old.exists());
        assert_eq!(fs::read_to_string(installed.join("plugin"))?, "original");
        assert!(publish(&missing, &old, &installed).is_err());
        assert!(installed.is_dir());
        Ok(())
    }

    #[test]
    fn compares_contents_and_rejects_non_directory() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let file = root.path().join("file");
        fs::write(&file, "one")?;
        fs::write(other.path().join("file"), "two")?;
        assert!(directories(root.path())?.is_empty());
        assert!(!same(root.path(), other.path())?);
        assert!(same(root.path(), &file).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_link_and_cleans_staging() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let version = source.join("demo/1");
        fs::create_dir_all(&version)?;
        std::os::unix::fs::symlink(root.path(), version.join("link"))?;
        let data = root.path().join("data");
        assert_eq!(
            plugins(&source, &data).unwrap_err().to_string(),
            "bundled plugin contains a link"
        );
        assert_eq!(fs::read_dir(&data)?.count(), 1);
        assert!(!data.join("plugins/demo").exists());
        Ok(())
    }
}

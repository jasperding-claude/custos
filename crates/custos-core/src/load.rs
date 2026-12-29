use custos_protocol::Manifest;
use jsonschema::Validator;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) struct Plugin {
    pub manifest: Manifest,
    pub entry: PathBuf,
    pub schemas: BTreeMap<String, Validator>,
    pub inputs: BTreeMap<String, Value>,
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub plugins: BTreeMap<String, Plugin>,
    pub errors: BTreeMap<PathBuf, String>,
}

impl Catalog {
    pub fn scan(root: &Path) -> io::Result<Self> {
        let mut catalog = Self::default();
        for id in catalog.directories(root)? {
            let versions = match catalog.directories(&id) {
                Ok(v) => v,
                Err(e) => {
                    catalog.errors.insert(id, e.to_string());
                    continue;
                }
            };
            for dir in versions {
                match load(&dir) {
                    Err(e) => {
                        catalog.errors.insert(dir, e.to_string());
                    }
                    Ok(plugin) => {
                        let m = &plugin.manifest;
                        // 同一优先级使用构建元数据稳定消歧。损坏版本保留诊断，不覆盖可用版本。
                        if catalog
                            .plugins
                            .get(&m.id)
                            .is_none_or(|old| old.manifest.version < m.version)
                        {
                            catalog.plugins.insert(m.id.clone(), plugin);
                        }
                    }
                }
            }
        }
        Ok(catalog)
    }

    fn directories(&mut self, root: &Path) -> io::Result<Vec<PathBuf>> {
        let mut dirs = Vec::new();
        for item in fs::read_dir(root)? {
            let item = item?;
            let kind = item.file_type()?;
            if kind.is_dir() {
                dirs.push(item.path())
            } else if kind.is_symlink() {
                self.errors
                    .insert(item.path(), "linked plugin directory".into());
            }
        }
        Ok(dirs)
    }
}

fn file(root: &Path, relative: &str) -> io::Result<PathBuf> {
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|e| io::Error::new(e.kind(), format!("{relative}: {e}")))?;
    if !path.starts_with(root) || !path.is_file() {
        return Err(io::Error::other(format!("invalid plugin file: {relative}")));
    }
    Ok(path)
}

fn load(dir: &Path) -> io::Result<Plugin> {
    let root = dir.canonicalize()?;
    let manifest = Manifest::parse(&fs::read_to_string(file(&root, "plugin.toml")?)?)
        .map_err(io::Error::other)?;
    if !dir.ends_with(Path::new(&manifest.id).join(manifest.version.to_string())) {
        return Err(io::Error::other("directory must match manifest id/version"));
    }
    let key = custos_platform::platform_key();
    let entry = file(
        &root,
        manifest
            .entry
            .get(&key)
            .ok_or_else(|| io::Error::other(format!("missing entry for {key}")))?,
    )?;
    let mut schemas = BTreeMap::new();
    let mut inputs = BTreeMap::new();
    for action in &manifest.actions {
        let schema: Value = serde_json::from_slice(&fs::read(file(&root, &action.input_schema)?)?)?;
        if external_ref(&schema) {
            return Err(io::Error::other(format!(
                "external reference in {}",
                action.input_schema
            )));
        }
        let validator = jsonschema::draft202012::options()
            .build(&schema)
            .map_err(|e| {
                io::Error::other(format!("invalid schema {}: {e}", action.input_schema))
            })?;
        schemas.insert(action.id.clone(), validator);
        inputs.insert(action.id.clone(), schema);
    }
    Ok(Plugin {
        manifest,
        entry,
        schemas,
        inputs,
    })
}

// 编译器可能延迟处理未使用的定义。只允许文档内片段引用。
fn external_ref(v: &Value) -> bool {
    match v {
        Value::Array(a) => a.iter().any(external_ref),
        Value::Object(o) => o.iter().any(|(key, value)| {
            matches!(key.as_str(), "$ref" | "$dynamicRef" | "$recursiveRef")
                && value
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && !s.starts_with('#'))
                || external_ref(value)
        }),
        _ => false,
    }
}

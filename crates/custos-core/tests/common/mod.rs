use custos_core::{PluginHost, Timeouts};
use custos_protocol::InvokeParams;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const ID: &str = "custos.echo";

pub fn install(root: &Path, exe: &Path, id: &str, version: &str) -> Result<PathBuf> {
    let dir = root.join(id).join(version);
    fs::create_dir_all(dir.join("schemas"))?;
    let bin = format!("plugin{}", std::env::consts::EXE_SUFFIX);
    if fs::hard_link(exe, dir.join(&bin)).is_err() {
        fs::copy(exe, dir.join(&bin))?;
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/echo");
    for file in fs::read_dir(source.join("schemas"))? {
        let file = file?;
        fs::copy(file.path(), dir.join("schemas").join(file.file_name()))?;
    }
    let manifest = fs::read_to_string(source.join("plugin.toml"))?
        .replace(ID, id)
        .replace("0.1.0", version)
        .replace("bin/custos-echo.exe", &bin)
        .replace("bin/custos-echo", &bin);
    fs::write(dir.join("plugin.toml"), manifest)?;
    Ok(dir)
}

pub fn params(task: &str, action: &str, input: Value) -> InvokeParams {
    InvokeParams {
        workspace: None,
        artifacts: vec![],
        backup_before: None,
        task_id: task.into(),
        action: action.into(),
        input,
        connection: Value::Null,
    }
}

pub async fn load(root: &Path) -> Result<PluginHost> {
    Ok(PluginHost::load(
        root,
        root,
        Timeouts {
            cancel: Duration::from_millis(250),
            shutdown: Duration::from_millis(250),
            ..Timeouts::default()
        },
    )
    .await?)
}

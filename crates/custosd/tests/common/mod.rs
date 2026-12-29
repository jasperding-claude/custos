use std::{fs, path::Path};
pub fn install(root: &Path, exe: &Path) -> std::io::Result<std::path::PathBuf> {
    let dir = root.join("custos.echo/0.1.0");
    fs::create_dir_all(dir.join("bin"))?;
    fs::create_dir_all(dir.join("schemas"))?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/echo");
    for file in fs::read_dir(source.join("schemas"))? {
        let file = file?;
        fs::copy(file.path(), dir.join("schemas").join(file.file_name()))?;
    }
    fs::write(
        dir.join("plugin.toml"),
        fs::read_to_string(source.join("plugin.toml"))?.replacen(
            "risk = \"safe\"",
            "risk = \"caution\"",
            1,
        ),
    )?;
    let path = dir.join(format!("bin/custos-echo{}", std::env::consts::EXE_SUFFIX));
    fs::copy(exe, &path)?;
    Ok(path)
}

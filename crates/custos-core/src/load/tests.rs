use super::*;
use serde_json::json;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn install(root: &Path, id: &str) -> io::Result<PathBuf> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/echo");
    let dir = root.join(id).join("0.1.0");
    fs::create_dir_all(dir.join("schemas"))?;
    for file in fs::read_dir(source.join("schemas"))? {
        let file = file?;
        fs::copy(file.path(), dir.join("schemas").join(file.file_name()))?;
    }
    fs::write(dir.join("plugin"), "")?;
    let manifest = fs::read_to_string(source.join("plugin.toml"))?
        .replace("custos.echo", id)
        .replace("bin/custos-echo.exe", "plugin")
        .replace("bin/custos-echo", "plugin");
    fs::write(dir.join("plugin.toml"), manifest)?;
    Ok(dir)
}

fn rejected(change: impl Fn(&Path, &str) -> io::Result<String>) -> io::Result<String> {
    let root = tempfile::tempdir()?;
    let dir = install(root.path(), "custos.bad")?;
    let path = dir.join("plugin.toml");
    let manifest = change(&dir, &fs::read_to_string(&path)?)?;
    fs::write(path, manifest)?;
    let mut catalog = Catalog::scan(root.path())?;
    assert!(catalog.plugins.is_empty());
    let first = catalog.errors.pop_first().map(|(_, reason)| reason);
    Ok(first.unwrap_or_default())
}

#[test]
fn unmodified_plugin_is_accepted() -> Test {
    let root = tempfile::tempdir()?;
    install(root.path(), "custos.good")?;
    let catalog = Catalog::scan(root.path())?;
    assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
    assert!(catalog.plugins.contains_key("custos.good"));
    Ok(())
}

#[test]
fn standard_capabilities_require_their_safeguards() -> Test {
    let text = rejected(|dir, manifest| {
        let schemas = dir.join("schemas");
        fs::copy(schemas.join("echo.json"), schemas.join("restore.json"))?;
        Ok(manifest.into())
    })?;
    assert!(text.starts_with("backup.restore/v1 requires"), "{text}");
    let text = rejected(|_, manifest| {
        let old = "\"backup.verify/v1\"\ninput_schema = \"schemas/restore.json\"";
        assert!(manifest.contains(old));
        Ok(manifest.replace(old, &old.replace("restore.json", "echo.json")))
    })?;
    assert!(text.starts_with("backup.verify/v1 requires"), "{text}");
    let rotate = "implements = \"credential.rotate/v1\"\n";
    let text = rejected(|_, manifest| {
        let safe = "title = \"预览凭据测试\"\nrisk = \"safe\"\n";
        assert!(manifest.contains(safe));
        Ok(manifest.replace(safe, &format!("{safe}{rotate}")))
    })?;
    assert!(text.starts_with("credential.rotate/v1 requires"), "{text}");
    Ok(())
}

#[test]
fn connection_schema_problems_name_the_schema() -> Test {
    for (content, expected) in [
        (None, "connection.schema: schemas/connection.json"),
        (Some("{".to_owned()), "connection.schema: invalid JSON"),
        (
            Some(json!({"type":"array"}).to_string()),
            "expected object schema",
        ),
        (
            Some(json!({"type":"object","minProperties":-1}).to_string()),
            "connection.schema/minProperties",
        ),
    ] {
        let reason = rejected(|dir, manifest| {
            let path = dir.join("schemas/connection.json");
            match &content {
                Some(text) => fs::write(path, text)?,
                None => fs::remove_file(path)?,
            }
            Ok(manifest.into())
        })?;
        assert!(reason.contains(expected), "{reason}");
    }
    Ok(())
}

#[test]
fn unreadable_and_linked_directories_are_reported() -> Test {
    let root = tempfile::tempdir()?;
    let gone = root.path().join("gone");
    let mut catalog = Catalog::default();
    catalog.add(gone.clone());
    assert!(catalog.errors.contains_key(&gone));
    #[cfg(unix)]
    {
        let elsewhere = tempfile::tempdir()?;
        install(elsewhere.path(), "custos.linked")?;
        let link = root.path().join("custos.linked");
        std::os::unix::fs::symlink(elsewhere.path().join("custos.linked"), &link)?;
        let catalog = Catalog::scan(root.path())?;
        assert!(catalog.plugins.is_empty());
        assert_eq!(catalog.errors[&link], "linked plugin directory");
    }
    Ok(())
}

#[test]
fn backup_reference_must_be_a_single_integer() {
    let field = json!({"type":"integer","format":"custos-backup"});
    assert_eq!(
        backup_field(&json!({"properties":{"id":field}})),
        Some("id")
    );
    for schema in [
        json!({"properties":{"a":field,"b":field}}),
        json!({"properties":{"a":{"type":"string","format":"custos-backup"}}}),
        json!({"anyOf":[field]}),
        json!({}),
    ] {
        assert_eq!(backup_field(&schema), None);
    }
}

#[test]
fn sensitive_fields_are_top_level_strings() {
    for (name, schema) in [
        ("number", json!({"type":"number","writeOnly":true})),
        (
            "nested",
            json!({"properties":{"child":{"type":"string","writeOnly":true}}}),
        ),
        ("array", json!({"items":{"type":"string","writeOnly":true}})),
    ] {
        let result = ConnectionSchema::compile(json!({"type":"object","properties":{name:schema}}));
        assert!(
            matches!(result,Err(e) if e.to_string().contains(name)&&e.to_string().contains("writeOnly"))
        );
    }
}

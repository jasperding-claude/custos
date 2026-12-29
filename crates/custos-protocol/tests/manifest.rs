use custos_protocol::*;

const SAMPLE: &str = r#"
id = "custos.netdiag"
name = "网络诊断"
version = "0.1.0"
protocol = 0
extra = 1

[entry]
linux-x86_64 = "bin/netdiag"
macos-aarch64 = "bin/netdiag"
windows-x86_64 = "bin/netdiag.exe"

[[actions]]
id = "tcp_check"
title = "端口检测"
risk = "safe"
input_schema = "schemas/tcp_check.json"
result_view = "table"
mobile = true
"#;

#[test]
fn example() -> Result<(), Error> {
    let m = Manifest::parse(SAMPLE)?;
    assert_eq!(m.entry.len(), 3);
    assert!(m.actions[0].mobile);
    assert_eq!(m.actions[0].risk, Risk::Safe);
    assert_eq!(m.actions[0].result_view, ResultView::Table);
    let m = Manifest::parse(&SAMPLE.replace("\"table\"", "\"topology\""))?;
    assert_eq!(m.actions[0].result_view, ResultView::Topology);
    let m = Manifest::parse(&SAMPLE.replace("mobile = true", "implements = 'backup.create/v1'"))?;
    assert!(!m.actions[0].mobile);
    assert_eq!(m.actions[0].implements.as_deref(), Some("backup.create/v1"));
    Ok(())
}

#[test]
fn versions() -> Result<(), Error> {
    let version = "1.2.3-rc.1+build.5";
    let m = Manifest::parse(&SAMPLE.replace("0.1.0", version))?;
    assert_eq!(m.version.to_string(), version);
    for bad in ["../../x", "", "1.0", "01.2.3", "1.2.3-01", "v1.2.3"] {
        reject(&SAMPLE.replace("0.1.0", bad), "version: invalid SemVer 2.0");
    }
    Ok(())
}

fn reject(source: &str, expected: &str) {
    let result = Manifest::parse(source);
    assert!(
        matches!(&result, Err(Error::InvalidManifest(reason)) if reason.starts_with(expected)),
        "expected {expected}, got {result:?}"
    );
}

#[test]
fn invalid_fields() {
    for (ids, reason) in [
        (
            &["", "1a", ".a", "_a", "-a", "A"][..],
            "must start with a lowercase ASCII letter",
        ),
        (&["aB", "a/b", "a b", "a中文"], "only a-z, 0-9"),
        (&["a.", "a.b."], "must not end with '.'"),
    ] {
        for id in ids {
            for (value, field) in [("custos.netdiag", "id"), ("tcp_check", "actions[0].id")] {
                reject(
                    &SAMPLE.replacen(value, id, 1),
                    &format!("{field}: {reason}"),
                );
            }
        }
    }
    reject(
        &SAMPLE.replace("protocol = 0", "protocol = 1"),
        "protocol: unsupported version 1",
    );
    let empty_entry = SAMPLE
        .lines()
        .filter(|line| !line.contains("bin/"))
        .collect::<Vec<_>>()
        .join("\n");
    reject(&empty_entry, "entry: at least one platform is required");
    let duplicate = format!(
        "{SAMPLE}\n[[actions]]{}",
        SAMPLE.rsplit("[[actions]]").next().unwrap_or_default()
    );
    reject(&duplicate, "actions[1].id: duplicate action id 'tcp_check'");
}

#[test]
fn diagnostics() {
    for (field, bad, reason) in [
        ("safe", "other", "line 16: unknown variant"),
        ("table", "other", "line 18: unknown variant"),
        ("protocol = 0", "protocol = 'bad'", "line 5: invalid type"),
        (
            "protocol = 0",
            "protocol = ]",
            "line 5: missing array opening",
        ),
    ] {
        let source = SAMPLE.replace(field, bad);
        reject(&source, reason);
        let line = source
            .lines()
            .find(|line| line.contains(bad))
            .unwrap_or_default();
        assert!(matches!(Manifest::parse(&source), Err(err) if !err.to_string().contains(line)));
    }
    let result = Manifest::parse("secret-123");
    reject("secret-123", "line 1: key with no value");
    assert!(!format!("{result:?}").contains("secret-123"));
}

#[test]
fn paths() {
    for (paths, reason) in [
        (&[""][..], "must not be empty"),
        (&["/x", r"\x", r"\\server\share"], "must be relative"),
        (&["bin/a:b", r"C:\x", "C:x"], "must not contain ':' or NUL"),
        (
            &["..", "a/../b", r"a\..\b", "../x", "a/.."],
            "must not contain '..' components",
        ),
    ] {
        for path in paths {
            for (value, field) in [
                ("bin/netdiag.exe", "entry.windows-x86_64"),
                ("schemas/tcp_check.json", "actions[0].input_schema"),
            ] {
                let bad = SAMPLE.replace(&format!("\"{value}\""), &format!("'{path}'"));
                reject(&bad, &format!("{field}: path {reason}"));
            }
        }
    }
}

#[test]
fn connection_and_preview_references() -> Result<(), Error> {
    let action = format!("{SAMPLE}\nconnection=true");
    reject(&action, "actions[0].connection");
    let valid = format!("{action}\n[connection]\nschema='schemas/c.json'\ntest='tcp_check'");
    reject(
        &valid.replace("test='tcp_check'", "test='gone'"),
        "connection.test",
    );
    reject(&valid.replace("safe", "caution"), "connection.test");
    reject(
        &valid.replace("connection=true", "connection=false"),
        "connection.test",
    );
    reject(
        &valid.replace("schemas/c.json", "../c.json"),
        "connection.schema",
    );
    let preview = format!(
        "{valid}\n[[actions]]\nid='apply'\nconnection=true\ntitle='apply'\nrisk='dangerous'\ninput_schema='schemas/tcp_check.json'\nresult_view='text'\npreview='tcp_check'"
    );
    assert_eq!(
        Manifest::parse(&preview)?.actions[1].preview.as_deref(),
        Some("tcp_check")
    );
    for invalid in [
        preview.replace(
            "id='apply'\nconnection=true",
            "id='apply'\nconnection=false",
        ),
        preview.replace("preview='tcp_check'", ""),
        preview.replace("preview='tcp_check'", "preview='gone'"),
        preview.replace("preview='tcp_check'", "preview='apply'"),
        preview.replace("'schemas/tcp_check.json'", "'other.json'"),
    ] {
        reject(&invalid, "actions[1].preview");
    }
    Ok(())
}

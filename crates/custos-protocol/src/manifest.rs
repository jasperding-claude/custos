use crate::{Error, PROTOCOL_VERSION};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Deserialize)]
#[serde(try_from = "RawManifest")]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: semver::Version,
    pub protocol: u32,
    pub entry: BTreeMap<String, String>,
    pub connection: Option<ConnectionSpec>,
    pub metrics: Option<String>,
    pub views: Vec<View>,
    pub actions: Vec<Action>,
}

#[derive(Deserialize)]
struct RawManifest {
    id: String,
    name: String,
    version: String,
    protocol: u32,
    entry: BTreeMap<String, String>,
    connection: Option<ConnectionSpec>,
    metrics: Option<String>,
    #[serde(default)]
    views: Vec<View>,
    actions: Vec<Action>,
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct View {
    pub id: String,
    pub title: String,
    pub action: String,
    #[serde(default = "default_refresh")]
    pub refresh: u32,
}

fn default_refresh() -> u32 {
    5
}

#[derive(Debug, Deserialize)]
pub struct ConnectionSpec {
    pub schema: String,
    pub test: String,
}

#[derive(Debug, Deserialize)]
pub struct Action {
    #[serde(default)]
    pub connection: bool,
    pub preview: Option<String>,
    pub id: String,
    pub title: String,
    pub risk: Risk,
    pub input_schema: String,
    pub result_view: ResultView,
    #[serde(default)]
    pub mobile: bool,
    pub implements: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Safe,
    Caution,
    Dangerous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultView {
    Table,
    KeyValue,
    Chart,
    Text,
    Topology,
}

fn check_id(field: &str, id: &str) -> Result<(), Error> {
    let reason = if !id.starts_with(|c: char| c.is_ascii_lowercase()) {
        "must start with a lowercase ASCII letter"
    } else if id.ends_with('.') {
        "must not end with '.'"
    } else if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        "only a-z, 0-9, '.', '_' and '-' are allowed"
    } else {
        return Ok(());
    };
    Err(Error::InvalidManifest(format!("{field}: {reason}")))
}

fn check_path(field: &str, path: &str) -> Result<(), Error> {
    let reason = if path.is_empty() {
        "path must not be empty"
    } else if path.starts_with(['/', '\\']) {
        "path must be relative"
    } else if path.contains([':', '\0']) {
        "path must not contain ':' or NUL"
    } else if path.split(['/', '\\']).any(|part| part == "..") {
        "path must not contain '..' components"
    } else {
        return Ok(());
    };
    Err(Error::InvalidManifest(format!("{field}: {reason}")))
}

impl Manifest {
    pub fn parse(source: &str) -> Result<Self, Error> {
        let raw: RawManifest = toml::from_str(source).map_err(|err: toml::de::Error| {
            // Display 包含源文本，只取诊断原因和起始行号。
            let offset = err.span().map_or(0, |span| span.start);
            let line = 1 + source.bytes().take(offset).filter(|&b| b == b'\n').count();
            Error::InvalidManifest(format!("line {line}: {}", err.message()))
        })?;
        raw.try_into()
    }
}

impl TryFrom<RawManifest> for Manifest {
    type Error = Error;
    fn try_from(raw: RawManifest) -> Result<Self, Error> {
        check_id("id", &raw.id)?;
        let version = semver::Version::parse(&raw.version)
            .map_err(|err| Error::InvalidManifest(format!("version: invalid SemVer 2.0: {err}")))?;
        if raw.protocol != PROTOCOL_VERSION {
            return Err(Error::InvalidManifest(format!(
                "protocol: unsupported version {}, expected {PROTOCOL_VERSION}",
                raw.protocol
            )));
        }
        if raw.entry.is_empty() {
            return Err(Error::InvalidManifest(
                "entry: at least one platform is required".into(),
            ));
        }
        for (platform, path) in &raw.entry {
            check_path(&format!("entry.{platform}"), path)?;
        }
        let mut seen = HashSet::new();
        for (index, action) in raw.actions.iter().enumerate() {
            check_id(&format!("actions[{index}].id"), &action.id)?;
            if !seen.insert(&action.id) {
                return Err(Error::InvalidManifest(format!(
                    "actions[{index}].id: duplicate action id '{}'",
                    action.id
                )));
            }
            check_path(
                &format!("actions[{index}].input_schema"),
                &action.input_schema,
            )?;
        }
        if let Some(c) = &raw.connection {
            check_path("connection.schema", &c.schema)?;
            if !raw
                .actions
                .iter()
                .any(|a| a.id == c.test && a.connection && a.risk == Risk::Safe)
            {
                return Err(Error::InvalidManifest(
                    "connection.test: expected an existing safe action with connection = true"
                        .into(),
                ));
            }
        }
        for (i, a) in raw.actions.iter().enumerate() {
            if a.connection && raw.connection.is_none() {
                return Err(Error::InvalidManifest(format!(
                    "actions[{i}].connection: missing [connection]"
                )));
            }
            if a.risk == Risk::Dangerous && a.preview.is_none() {
                return Err(Error::InvalidManifest(format!(
                    "actions[{i}].preview: required for dangerous actions"
                )));
            }
            if let Some(id) = &a.preview
                && !raw.actions.iter().any(|p| {
                    &p.id == id
                        && p.risk == Risk::Safe
                        && p.input_schema == a.input_schema
                        && p.connection == a.connection
                })
            {
                return Err(Error::InvalidManifest(format!(
                    "actions[{i}].preview: expected an existing safe action with the same input_schema and connection"
                )));
            }
        }
        if let Some(id) = &raw.metrics
            && !raw
                .actions
                .iter()
                .any(|a| &a.id == id && a.connection && a.risk == Risk::Safe)
        {
            return Err(Error::InvalidManifest(
                "metrics: expected a safe connection action".into(),
            ));
        }
        let mut ids = HashSet::new();
        for (i, view) in raw.views.iter().enumerate() {
            check_id(&format!("views[{i}].id"), &view.id)?;
            if !ids.insert(&view.id) {
                return Err(Error::InvalidManifest(format!(
                    "views[{i}].id: duplicate view id"
                )));
            }
            if !matches!(view.refresh, 0 | 2 | 5 | 15 | 30) {
                return Err(Error::InvalidManifest(format!(
                    "views[{i}].refresh: expected 0, 2, 5, 15 or 30"
                )));
            }
            if !raw
                .actions
                .iter()
                .any(|a| a.id == view.action && a.risk == Risk::Safe && a.connection)
            {
                return Err(Error::InvalidManifest(format!(
                    "views[{i}].action: expected a safe connection action"
                )));
            }
        }
        Ok(Self {
            metrics: raw.metrics,
            views: raw.views,
            connection: raw.connection,
            id: raw.id,
            name: raw.name,
            version,
            protocol: raw.protocol,
            entry: raw.entry,
            actions: raw.actions,
        })
    }
}

#[test]
fn view_constraints() -> Result<(), Error> {
    let base = include_str!("../../../plugins/echo/plugin.toml");
    for (id, valid) in [
        ("test_connection", true),
        ("echo", false),
        ("crash", false),
        ("missing", false),
    ] {
        assert_eq!(
            Manifest::parse(&format!("metrics=\"{id}\"\n{base}")).is_ok(),
            valid
        );
    }
    let view = r#"
[[views]]
id="live"
title="实时"
action="test_connection"
"#;
    let parse = |suffix: &str| Manifest::parse(&format!("{base}{view}{suffix}"));
    assert_eq!(parse("")?.views[0].refresh, 5);
    assert!(parse(view).is_err());
    for n in [-1, 1, 3, 31, 3600] {
        assert!(parse(&format!("refresh={n}")).is_err());
    }
    for n in [0, 2, 5, 15, 30] {
        assert!(parse(&format!("refresh={n}")).is_ok());
    }
    for action in ["unknown", "echo", "hang"] {
        assert!(
            Manifest::parse(&format!(
                "{base}{}",
                view.replace("test_connection", action)
            ))
            .is_err()
        );
    }
    assert!(Manifest::parse(&format!("{base}{}", view.replace("live", "../bad"))).is_err());
    Ok(())
}

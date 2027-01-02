use super::*;
use std::os::unix::fs::PermissionsExt;

pub(super) async fn failures(env: &mut Env) -> Result {
    let temp = tempfile::tempdir()?;
    let tool = temp.path().join("mysqldump");
    let mut c = env.connection("hard", HARD);
    c["config"]["tools_dir"] = json!(temp.path());
    let count = "SELECT COUNT(*) FROM bank.a";
    let before = env.admin.query_first::<u64, _>(count).await?;
    for (body, reason) in [
        (
            "echo 'Warning: diagnostic' >&2; grep '^password=' \"$file\" >&2; exit 1",
            "dump_failed",
        ),
        ("echo '-- Dump completed'", "incomplete"),
        ("exit 2", "dump_failed"),
        (
            "echo 'Warning: warning' >&2; echo '-- Dumping data for table `alien`'; echo 'UNLOCK TABLES;'",
            "incomplete",
        ),
    ] {
        fs::write(
            &tool,
            format!(
                r#"#!/bin/sh
if [ "$1" = --no-defaults ]; then
  echo 'mysqldump Ver 8.4.1'
  exit
fi
file=${{1#--defaults-file=}}
printf '%s\n' "$@" > "$0.args"
{body}
"#
            ),
        )?;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700))?;
        let work = env.start("backup", json!({"databases":["bank"]}), &c)?;
        let (result, logs) = env.plugin.end()?;
        let err = result.err().ok_or("incomplete dump reported success")?;
        assert_eq!(err["data"]["reason"], reason);
        let args = fs::read_to_string(tool.with_extension("args"))?;
        assert!(args.contains("--defaults-file=") && !args.contains("T019-"));
        assert!(env.options()?.is_empty());
        assert_eq!(env.admin.query_first::<u64, _>(count).await?, before);
        let paths = fs::read_dir(work)?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].file_name(), "mysql-bank.sql.gz");
        assert!(!fs::read(paths[0].path())?.windows(5).any(|w| w == b"T019-"));
        assert!(
            !logs.contains("T019-") && !err.to_string().contains("T019-"),
            "credential in diagnostics"
        );
    }
    Ok(())
}

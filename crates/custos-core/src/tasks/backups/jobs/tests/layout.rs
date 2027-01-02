use super::*;
use crate::tasks::tests::fake;
use crate::{Command, Error};
use std::path::{Path, PathBuf};

struct Fixture {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    root: Root,
    job: Job,
    cancel: watch::Sender<bool>,
    _open: watch::Sender<bool>,
    _stream: mpsc::Receiver<Update>,
}

fn fixture() -> Test<Fixture> {
    let tmp = tempfile::tempdir()?;
    let mut root = Root {
        path: tmp.path().join("root").to_str().ok_or("path")?.into(),
        marker: "ab".repeat(16),
    };
    root.init(false, false)?;
    let (updates, stream) = mpsc::channel(256);
    let (cancel, cancelled) = watch::channel(false);
    let (open, closing) = watch::channel(false);
    Ok(Fixture {
        dir: PathBuf::from(&root.path),
        _tmp: tmp,
        root,
        job: Job {
            id: 9,
            updates,
            cancel: cancelled,
            closing,
        },
        cancel,
        _open: open,
        _stream: stream,
    })
}

impl Fixture {
    fn location(&self, slug: &str) -> Location {
        Location {
            root: self.root.clone(),
            slug: slug.into(),
        }
    }
    fn publish(&self, slug: &str) -> Test<Location> {
        let loc = self.location(slug);
        fs::write(loc.prepare(0)?.join("file"), "abc")?;
        loc.publish(&[artifact("file")], &self.job)?;
        Ok(loc)
    }
}

fn params() -> InvokeParams {
    InvokeParams {
        task_id: "9".into(),
        action: "run".into(),
        input: json!("x"),
        connection: Value::Null,
        workspace: None,
        artifacts: vec![],
        backup_before: None,
    }
}

fn backup(loc: Location, summary: Value) -> Backup {
    Backup {
        id: 3,
        connection_id: None,
        connection_name: "db".into(),
        current_connection_name: None,
        plugin: "test".into(),
        action: "run".into(),
        created_at: 1,
        size: 3,
        files: vec![artifact("file")],
        summary,
        verified_at: 1,
        verified: true,
        tested_at: None,
        status: "available",
        locked: false,
        note: String::new(),
        version: 1,
        source: "manual",
        schedule_id: None,
        schedule_name: None,
        retain_until: None,
        encrypted: false,
        directory: None,
        location: loc,
        lease: None,
    }
}

#[test]
fn file_lists_are_validated() {
    let long = "x".repeat(4097);
    let deep = "a/".repeat(64) + "b";
    for path in [long.as_str(), &deep, "com1.txt", "LPT9"] {
        assert!(files::paths(&[artifact(path)]).is_err(), "{path}");
    }
    assert!(files::paths(&[artifact("com10.txt"), artifact("comma")]).is_ok());
    assert!(files::paths(&[]).is_err());
    for sum in ["short".to_owned(), "z".repeat(64)] {
        let mut a = artifact("file");
        a.sha256 = sum;
        assert!(files::paths(&[a]).is_err());
    }
    assert_eq!(files::normalize(PathBuf::new()), PathBuf::new());
    for (kind, expected) in [
        (std::io::ErrorKind::NotFound, TaskError::BackupMissing),
        (std::io::ErrorKind::InvalidData, TaskError::BackupInvalid),
        (std::io::ErrorKind::Other, TaskError::BackupIo),
    ] {
        assert_eq!(TaskError::from(std::io::Error::from(kind)), expected);
    }
}

#[test]
fn publishing_requires_the_exact_files() -> Test {
    let f = fixture()?;
    type Change = fn(&Path) -> std::io::Result<()>;
    let cases: [(&str, Change); 6] = [
        ("directory", |dir| fs::create_dir(dir.join("file"))),
        ("missing", |_| Ok(())),
        ("extra", |dir| {
            fs::write(dir.join("file"), "abc")?;
            fs::write(dir.join("more"), "")
        }),
        ("size", |dir| fs::write(dir.join("file"), "abcd")),
        ("content", |dir| fs::write(dir.join("file"), "abd")),
        ("taken", |dir| {
            fs::write(dir.join("file"), "abc")?;
            let root = dir.ancestors().nth(2).unwrap_or(dir);
            fs::create_dir(root.join("backup-taken"))
        }),
    ];
    for (name, change) in cases {
        let loc = f.location(name);
        change(&loc.prepare(0)?)?;
        let result = loc.publish(&[artifact("file")], &f.job);
        assert_eq!(result, Err(TaskError::BackupInvalid), "{name}");
        assert!(!loc.dir().exists());
    }
    let loc = f.publish("good")?;
    loc.verify(&[artifact("file")], &f.job)?;
    f.cancel.send_replace(true);
    let stopped = loc.verify(&[artifact("file")], &f.job);
    assert_eq!(stopped, Err(TaskError::BackupStopped));
    assert_eq!(failure(TaskError::BackupStopped).state, "cancelled");
    Ok(())
}

#[test]
fn progress_is_reported_while_hashing_large_files() -> Test {
    let mut f = fixture()?;
    let content = vec![7; 700_000];
    let digest = ring::digest::digest(&ring::digest::SHA256, &content);
    let mut a = artifact("file");
    a.size = content.len() as u64;
    a.sha256 = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let loc = f.location("large");
    fs::write(loc.prepare(0)?.join("file"), &content)?;
    loc.publish(&[a], &f.job)?;
    let mut seen = vec![];
    while let Ok(Update::Batch(9, events)) = f._stream.try_recv() {
        for event in events {
            if let Event::Progress(p) = event {
                seen.extend(p.percent);
            }
        }
    }
    assert!(seen.is_sorted());
    assert_eq!((seen.first(), seen.last()), (Some(&0), Some(&100)));
    assert!(seen.iter().any(|p| (1..100).contains(p)), "{seen:?}");
    Ok(())
}

#[test]
fn files_replaced_after_hashing_are_detected() -> Test {
    let f = fixture()?;
    let files = [artifact("file")];
    let dir = f.publish("swapped")?.dir();
    let stamps = [files::stamp(&files::open(&dir, &files[0], false)?)?];
    files::recheck(&dir, &files, &stamps, &f.job)?;
    let other = dir.join("other");
    fs::write(&other, "abc")?;
    fs::rename(&other, dir.join("file"))?;
    let result = files::recheck(&dir, &files, &stamps, &f.job);
    assert_eq!(result, Err(TaskError::BackupInvalid));
    Ok(())
}

#[test]
fn removal_only_touches_owned_files() -> Test {
    let f = fixture()?;
    for (slug, left) in [("owner", true), ("empty", false)] {
        let loc = f.location(slug);
        let dir = loc.prepare(0)?;
        let parent = dir.parent().ok_or("parent")?;
        fs::remove_dir(&dir)?;
        if !left {
            fs::remove_file(parent.join(".owner"))?;
        }
        loc.discard()?;
        assert!(!parent.exists(), "{slug}");
    }
    let files = [artifact("file")];
    let loc = f.publish("replaced")?;
    let path = loc.dir().join("file");
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    loc.delete(&files)?;
    assert!(path.is_dir());
    loc.delete(&files)?;
    assert!(path.is_dir());

    let loc = f.publish("bare")?;
    let parent = f.dir.join("backup-bare");
    fs::remove_dir_all(loc.dir())?;
    fs::remove_file(parent.join(".owner"))?;
    loc.delete(&files)?;
    assert!(!parent.exists());
    loc.delete(&files)?;
    Ok(())
}

#[test]
fn changed_backups_are_reported() -> Test {
    let f = fixture()?;
    let status = |slug: &str| {
        let loc = f.location(slug);
        let mut b = backup(loc, Value::Null);
        b.refresh();
        b.status
    };
    let loc = f.publish("changed")?;
    assert_eq!(status("changed"), "available");
    let path = loc.dir().join("file");
    fs::remove_file(&path)?;
    assert_eq!(status("changed"), "missing");
    fs::write(&path, "longer")?;
    assert_eq!(status("changed"), "corrupt");
    let owner = f.dir.join("backup-changed").join(".owner");
    fs::remove_file(&owner)?;
    fs::write(&owner, "someone else")?;
    assert_eq!(status("changed"), "unavailable");
    Ok(())
}

#[test]
fn foreign_or_linked_roots_are_rejected() -> Test {
    let f = fixture()?;
    fs::write(f.dir.join(".custos"), "not a marker")?;
    fs::write(f.dir.join("photo.jpg"), "")?;
    let mut root = f.root.clone();
    assert_eq!(root.init(false, false), Err(TaskError::BackupRoot));
    assert!(f.dir.join("photo.jpg").exists());
    #[cfg(unix)]
    {
        let link = f.dir.join("link");
        std::os::unix::fs::symlink(f._tmp.path(), &link)?;
        root.path = link.to_str().ok_or("path")?.into();
        assert_eq!(root.init(false, false), Err(TaskError::BackupRoot));
    }
    Ok(())
}

#[test]
fn failures_have_specific_codes() {
    let space = TaskError::Space {
        required: 2,
        available: 1,
    };
    for (error, code) in [
        (space, "insufficient_space"),
        (TaskError::DiskFull, "disk_full"),
        (TaskError::BackupInvalid, "backup_invalid"),
        (TaskError::BackupUnavailable, "backup_unavailable"),
        (TaskError::BackupMissing, "backup_missing"),
        (TaskError::BackupIo, "backup_error"),
    ] {
        let end = failure(error);
        assert_eq!(end.state, "failed");
        assert_eq!(end.error.map(|e| e.0).as_deref(), Some(code));
    }
    let full = explain(End::plain("failed"), Ok(0));
    assert_eq!(full.err(), Some(TaskError::DiskFull));
    for (state, free) in [
        ("failed", Ok(1)),
        ("failed", Err(TaskError::BackupIo)),
        ("cancelled", Ok(0)),
    ] {
        let end = explain(End::plain(state), free);
        assert_eq!(end.map(|e| e.state), Ok(state));
    }
}

#[tokio::test]
async fn plugin_results_are_checked() -> Test {
    let f = tokio::task::spawn_blocking(fixture).await??;
    let (host, mut inbox) = fake()?;
    let unknown = f.job.invoke(&host, "absent", params()).await;
    assert_eq!(unknown.error.map(|e| e.0).as_deref(), Some("unknown"));

    let loc = f.location("empty");
    let create = f.job.create(&host, "test", params(), &loc, 0, "db".into());
    let answer = async {
        let Some(Command::Invoke(call)) = inbox.recv().await else {
            return false;
        };
        let output = json!({"artifacts":"none"});
        call.reply
            .send(Ok(custos_protocol::InvokeResult { output }))
            .is_ok()
    };
    let (result, answered) = tokio::join!(create, answer);
    assert!(answered);
    assert_eq!(result.err(), Some(TaskError::BackupInvalid));

    let (f, loc) = tokio::task::spawn_blocking(move || {
        let loc = f.publish("large")?;
        Test::Ok((f, loc))
    })
    .await??;
    let b = backup(loc, json!("x".repeat(5 << 20)));
    let result = f.job.read(&host, "test", params(), b).await;
    assert_eq!(result.err(), Some(TaskError::BackupIo));

    f.cancel.send_replace(true);
    let invoke = f.job.invoke(&host, "test", params());
    let answer = async {
        let Some(Command::Invoke(call)) = inbox.recv().await else {
            return false;
        };
        let cancel = inbox.recv().await;
        let _ = call.reply.send(Err(Error::CancelTimeout));
        matches!(cancel, Some(Command::Cancel(task)) if task == "9")
    };
    let (end, cancelled) = tokio::join!(invoke, answer);
    assert!(cancelled);
    assert_eq!(end.error.map(|e| e.0).as_deref(), Some("cancel_timeout"));
    Ok(())
}

#[test]
fn restore_input_must_name_a_backup() -> Test {
    let (mut host, _inbox) = fake()?;
    let client = Arc::get_mut(&mut host).and_then(|h| h.clients.get_mut("test"));
    let plugin = client.and_then(|c| Arc::get_mut(&mut c.plugin));
    let plugin = plugin.ok_or("shared")?;
    plugin.manifest.actions[0].implements = Some("backup.restore/v1".into());
    let field = json!({"type":"integer","format":"custos-backup"});
    let schema = json!({"properties":{"source":field}});
    plugin.inputs.insert("run".into(), schema);
    let find = |input: Value| reference(&host, "test", "run", &input);
    assert_eq!(find(json!({"source":4})), Ok(Some(4)));
    for input in [json!({}), json!({"source":0}), json!({"source":"4"})] {
        assert!(matches!(find(input),Err(TaskError::InvalidInput{path,..}) if path=="/source"));
    }
    Ok(())
}

#[tokio::test]
async fn unreachable_roots_keep_their_records() -> Test {
    let tmp = tempfile::tempdir()?;
    let (mut store, pool) = Store::open(&tmp.path().join("db")).await?;
    sqlx::raw_sql(
        "INSERT INTO tasks(id,plugin,plugin_version,action,input,state,created_at)
           VALUES(1,'p','1','a','{}','succeeded',1),(2,'p','1','a','{}','succeeded',1),(3,'p','1','a','{}','succeeded',1);
         INSERT INTO backup_roots VALUES('/custos-absent','m');
         INSERT INTO backup_work VALUES(1,'/custos-absent','one');
         INSERT INTO backups(id,root,slug,connection_name,plugin,action,created_at,size,files,summary,verified_at,verified,deleting)
           VALUES(2,'/custos-absent','two','db','p','a',1,3,'[]','{}',1,1,1),
                 (3,'/custos-absent','three','db','p','a',1,3,'[]','{}',1,0,0);",
    )
    .execute(&mut store.db)
    .await?;
    store.init_backups(tmp.path().join("root"), false).await?;
    let left: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM backup_work),(SELECT count(*) FROM backups WHERE deleting)",
    )
    .fetch_one(&mut store.db)
    .await?;
    assert_eq!(left, (1, 1));

    let patch = |note, locked| {
        Edit::Patch(BackupPatch {
            version: 1,
            note,
            locked,
        })
    };
    let long = Some("x".repeat(4097));
    for (id, change, expected) in [
        (3, Edit::Removed, TaskError::BackupBusy),
        (3, Edit::Download, TaskError::BackupUnavailable),
        (2, patch(None, Some(true)), TaskError::BackupBusy),
    ] {
        let result = store.backup_edit(id, change).await;
        assert_eq!(result.err(), Some(expected));
    }
    for note in [None, long] {
        let result = store.backup_edit(3, patch(note, None)).await;
        assert!(matches!(result,Err(TaskError::InvalidInput{path,..}) if path=="/note"));
    }
    #[cfg(unix)]
    {
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(tmp.path().join("root"), &link)?;
        let result = store.init_backups(link, false).await;
        assert_eq!(result.err(), Some(TaskError::BackupRoot));
    }
    pool.close().await;
    store.db.close().await?;
    Ok(())
}

#[test]
fn deleting_backup_stays_deleting_after_file_removal() -> Test {
    let f = fixture()?;
    let loc = f.publish("deleting")?;
    fs::remove_file(loc.dir().join("file"))?;
    let mut b = backup(loc, Value::Null);
    b.status = "deleting";
    b.refresh();
    assert_eq!(b.status, "deleting");
    Ok(())
}

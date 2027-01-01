use super::*;
use custos_platform::MasterKey;
use custos_protocol::Secret;
use sqlx::{Row, SqliteConnection};

const OLD: &str = "original-credential";
const NEW: &str = "replacement-credential";

async fn upgrade(path: &Path, key: &MasterKey) -> Test<Store> {
    let mut db = SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true),
    )
    .await?;
    for script in [
        include_str!("../001.sql"),
        include_str!("../002.sql"),
        include_str!("../003.sql"),
        include_str!("../004.sql"),
        include_str!("../005.sql"),
        include_str!("../006.sql"),
        include_str!("../007.sql"),
        include_str!("../008.sql"),
        r#"INSERT INTO connections(name,plugin,config,version) VALUES('db','test','{"host":"local"}',7)"#,
    ] {
        sqlx::raw_sql(script).execute(&mut db).await?;
    }
    let (nonce, cipher) = crypto::encrypt(key, 1, "password", &Secret::new(OLD.to_owned()))?;
    sqlx::query("INSERT INTO connection_secrets VALUES(1,'password',1,?,?)")
        .bind(nonce.to_vec())
        .bind(cipher)
        .execute(&mut db)
        .await?;
    sqlx::query("UPDATE master_keys SET account='test',verifier=?")
        .bind(crypto::verifier(key, "test"))
        .execute(&mut db)
        .await?;
    db.close().await?;
    let (mut store, pool) = Store::open(path).await?;
    pool.close().await;
    store.recover().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&mut store.db)
            .await?,
        10
    );
    check(&mut store, key, OLD, None).await?;
    Ok(store)
}

async fn check(store: &mut Store, key: &MasterKey, current: &str, staged: Option<&str>) -> Test {
    let (version, pending): (i64, Option<i64>) =
        sqlx::query_as("SELECT version,rotation_task FROM connections WHERE id=1")
            .fetch_one(&mut store.db)
            .await?;
    assert_eq!(pending.is_some(), staged.is_some());
    assert_eq!(version, if current == OLD { 7 } else { 8 });
    for (table, expected) in [
        ("connection_secrets", Some(current)),
        ("staged_secrets", staged),
    ] {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE connection_id=1"
        )))
        .fetch_all(&mut store.db)
        .await?;
        assert_eq!(rows.len(), usize::from(expected.is_some()));
        if let Some(value) = expected {
            let row = &rows[0];
            let actual = crypto::decrypt(
                key,
                1,
                "password",
                row.try_get("key_version")?,
                row.try_get("nonce")?,
                row.try_get("ciphertext")?,
            )?;
            assert!(actual.expose() == value);
        }
    }
    Ok(())
}

async fn confirmed(store: &mut Store, key: Arc<MasterKey>) -> Test<Submission> {
    let mut s = submission("test");
    s.connection_id = Some(1);
    s.risk = Risk::Safe;
    s.input = json!({});
    let preview = store.insert(&s).await?.summary.id;
    store
        .finish(preview, "queued", &End::plain("succeeded"))
        .await?;
    s.preview = Some(s.action);
    s.action = "rotate".into();
    s.risk = Risk::Dangerous;
    s.confirm = Some(Confirmation {
        name: Some("db".into()),
        preview_task: Some(preview),
    });
    s.credential = Credential::Stage {
        version: 7,
        key,
        values: [("password".into(), Secret::new(NEW.to_owned()))].into(),
        _lease: Arc::new(tokio::sync::RwLock::new(())).write_owned().await,
    };
    Ok(s)
}

async fn restart(store: Store, path: &Path) -> Test<Store> {
    store.db.close().await?;
    let (mut db, pool) = Store::open(path).await?;
    pool.close().await;
    db.recover().await?;
    assert!(db.dequeue(false).await?.is_none());
    Ok(db)
}

#[tokio::test]
async fn upgrade_and_transaction_boundaries() -> Test {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("db");
    let key = Arc::new(MasterKey::new([77; 32]));
    let mut store = upgrade(&path, &key).await?;
    let s = confirmed(&mut store, key.clone()).await?;
    let mut other = submission("test");
    other.connection_id = Some(1);
    other.risk = Risk::Safe;
    let other = store.insert(&other).await?.summary.id;
    assert!(matches!(
        store.insert(&s).await,
        Err(TaskError::ConnectionBusy)
    ));
    store
        .finish(other, "queued", &End::plain("cancelled"))
        .await?;
    sqlx::raw_sql("CREATE TEMP TRIGGER reject BEFORE UPDATE OF preview_used_by ON tasks BEGIN SELECT RAISE(ABORT,'stop'); END;").execute(&mut store.db).await?;
    assert!(matches!(store.insert(&s).await, Err(TaskError::Storage)));
    check(&mut store, &key, OLD, None).await?;
    sqlx::query("DROP TRIGGER reject")
        .execute(&mut store.db)
        .await?;
    let id = store.insert(&s).await?.summary.id;
    store.dequeue(false).await?;
    sqlx::raw_sql(
        "CREATE TEMP TRIGGER reject BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'stop'); END;",
    )
    .execute(&mut store.db)
    .await?;
    assert!(matches!(
        store.finish(id, "running", &End::plain("succeeded")).await,
        Err(TaskError::Storage)
    ));
    check(&mut store, &key, OLD, Some(NEW)).await?;
    sqlx::query("DROP TRIGGER reject")
        .execute(&mut store.db)
        .await?;
    assert!(
        store
            .finish(id, "running", &End::plain("succeeded"))
            .await?
    );
    let mut store = restart(store, &path).await?;
    check(&mut store, &key, NEW, None).await
}

struct FixedKey;
impl KeyProvider for FixedKey {
    fn read(&self, _: &str) -> std::result::Result<Option<MasterKey>, KeyError> {
        Ok(Some(MasterKey::new([33; 32])))
    }
    fn create(&self, _: &str, _: &MasterKey) -> std::result::Result<(), KeyError> {
        Err(KeyError::Unavailable)
    }
}

async fn dispatch(store: &mut Store) -> Test<Credentials> {
    let task = store.dequeue(false).await?.ok_or("not started")?;
    let keys = Arc::new(crypto::Keys::new(&mut store.db, Arc::new(FixedKey)).await?);
    let (host, _) = connected()?;
    Ok(connections::Snapshot::read(&mut store.db, 1)
        .await?
        .resolve(&host, "test", &keys, Some(&task))
        .await?)
}

#[tokio::test]
async fn interruption_matrix() -> Test {
    for (phase, changed) in [
        ("queued", false),
        ("dispatched", false),
        ("authenticated", false),
        ("sent", false),
        ("sent", true),
        ("altered", true),
        ("verified", true),
        ("reply", true),
    ] {
        for fault in ["crash", "disconnect", "timeout", "cancel"] {
            let tmp = tempfile::tempdir()?;
            let path = tmp.path().join("db");
            let key = Arc::new(MasterKey::new([33; 32]));
            let mut store = upgrade(&path, &key).await?;
            let s = confirmed(&mut store, key.clone()).await?;
            let id = store.insert(&s).await?.summary.id;
            let mut remote = OLD.to_string();
            let from = if phase == "queued" {
                "queued"
            } else {
                let credentials = dispatch(&mut store).await?;
                let replacement = credentials.staged.ok_or("missing staged")?;
                if phase != "dispatched" {
                    assert!(credentials.secrets["password"].expose() == &remote);
                    if changed {
                        remote.clone_from(replacement["password"].expose());
                    }
                    if matches!(phase, "verified" | "reply") {
                        assert!(remote == NEW);
                    }
                }
                "running"
            };
            let end = match fault {
                "disconnect" => Some(End::resolve(Err(Error::Exited), false, false)),
                "timeout" => Some(End::resolve(Err(Error::CancelTimeout), true, false)),
                "cancel" => Some(End::resolve(cancelled(), true, false)),
                _ => None,
            };
            if let Some(end) = end {
                assert!(store.finish(id, from, &end).await?)
            }
            let mut store = restart(store, &path).await?;
            check(&mut store, &key, OLD, Some(NEW)).await?;
            for staged in [false, true] {
                let mut probe = submission("test");
                probe.connection_id = Some(1);
                probe.test = true;
                probe.risk = Risk::Safe;
                probe.credential = Credential::Probe(id, staged);
                let t = store.insert(&probe).await?;
                let credentials = dispatch(&mut store).await?;
                assert!(credentials.staged.is_none());
                let state = if credentials.secrets["password"].expose() == &remote {
                    "succeeded"
                } else {
                    "failed"
                };
                store
                    .finish(t.summary.id, "running", &End::plain(state))
                    .await?;
            }
            let choose = |staged| connections::Edit::Resolve {
                id: 1,
                version: 7,
                staged,
            };
            assert!(matches!(
                store.edit(choose(!changed)).await,
                Err(TaskError::Untested)
            ));
            if fault == "crash" {
                sqlx::raw_sql(
                    "CREATE TEMP TRIGGER reject BEFORE INSERT ON audit
                     WHEN NEW.event='credential.resolved' BEGIN SELECT RAISE(ABORT,'stop'); END;",
                )
                .execute(&mut store.db)
                .await?;
                assert!(matches!(
                    store.edit(choose(changed)).await,
                    Err(TaskError::Storage)
                ));
                store = restart(store, &path).await?;
                check(&mut store, &key, OLD, Some(NEW)).await?;
            }
            store.edit(choose(changed)).await?;
            store = restart(store, &path).await?;
            let row = sqlx::query(
                "SELECT nonce,ciphertext FROM connection_secrets WHERE connection_id=1",
            )
            .fetch_one(&mut store.db)
            .await?;
            let password = crypto::decrypt(
                &key,
                1,
                "password",
                1,
                row.try_get("nonce")?,
                row.try_get("ciphertext")?,
            )?;
            assert!(
                password.expose() == if changed { NEW } else { OLD },
                "{phase} {fault}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn staged_credentials_must_match_their_task() -> Test {
    let tmp = tempfile::tempdir()?;
    let key = Arc::new(MasterKey::new([33; 32]));
    let mut store = upgrade(&tmp.path().join("db"), &key).await?;
    let data = serde_json::from_value(json!({"id":1,"name":"db","config":{},"secrets":{}}))?;
    let draft = Credential::Draft(Box::new(data), Some((1, 99)));
    let conflict = draft.check(&mut store.db, None, None).await;
    assert_eq!(conflict.err(), Some(TaskError::ConnectionConflict));
    let probe = Credential::Probe(5, true);
    let conflict = probe.check(&mut store.db, Some(1), None).await;
    assert_eq!(conflict.err(), Some(TaskError::ConnectionConflict));
    let s = confirmed(&mut store, key.clone()).await?;
    let conflict = s.credential.check(&mut store.db, Some(1), Some(8)).await;
    assert_eq!(conflict.err(), Some(TaskError::ConnectionConflict));

    let id = store.insert(&s).await?.summary.id;
    let mut task = store.dequeue(false).await?.ok_or("not started")?;
    sqlx::query("DELETE FROM staged_secrets")
        .execute(&mut store.db)
        .await?;
    let keys = Arc::new(crypto::Keys::new(&mut store.db, Arc::new(FixedKey)).await?);
    let (host, _) = connected()?;
    let mut resolve = async |task: Option<&Task>| {
        let snapshot = connections::Snapshot::read(&mut store.db, 1).await?;
        let data = snapshot.resolve(&host, "test", &keys, task).await;
        data.map(|d| d.secrets.len())
    };
    assert_eq!(resolve(None).await, Err(TaskError::Pending));
    assert_eq!(resolve(Some(&task)).await, Err(TaskError::Cipher));
    task.summary.id = id + 1;
    assert_eq!(resolve(Some(&task)).await, Err(TaskError::Pending));
    task.credential_test = Some("staged".into());
    assert_eq!(resolve(Some(&task)).await, Err(TaskError::Cipher));
    task.credential_test = Some("current".into());
    assert_eq!(resolve(Some(&task)).await, Ok(1));

    store.finish(id, "running", &End::plain("failed")).await?;
    let mut probe = submission("test");
    probe.connection_id = Some(1);
    probe.test = true;
    probe.risk = Risk::Safe;
    probe.credential = Credential::Probe(id, true);
    let tested = store.insert(&probe).await?.summary.id;
    store.dequeue(false).await?;
    store
        .finish(tested, "running", &End::plain("succeeded"))
        .await?;
    let chosen = store.edit(connections::Edit::Resolve {
        id: 1,
        version: 7,
        staged: true,
    });
    assert_eq!(chosen.await.err(), Some(TaskError::Cipher));

    let (nonce, cipher) = crypto::encrypt(&key, 1, "legacy", &Secret::new("old".to_owned()))?;
    sqlx::query("INSERT INTO connection_secrets VALUES(1,'legacy',1,?,?)")
        .bind(nonce.to_vec())
        .bind(cipher)
        .execute(&mut store.db)
        .await?;
    sqlx::query("UPDATE connections SET rotation_task=NULL")
        .execute(&mut store.db)
        .await?;
    let snapshot = connections::Snapshot::read(&mut store.db, 1).await?;
    let removed = snapshot.resolve(&host, "test", &keys, None).await;
    assert_eq!(removed.err(), Some(TaskError::ConnectionInvalid));
    Ok(())
}

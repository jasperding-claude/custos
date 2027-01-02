use super::*;
use crate::tests::{LIMIT, Server, TOKEN, discovery, reply};
use serde_json::{Value, json};
use std::{fs, process::ExitCode, sync::mpsc};
use tauri::{
    ipc::{CallbackFn, InvokeResponseBody},
    test::{INVOKE_KEY, MockRuntime, get_ipc_response, mock_builder, mock_context, noop_assets},
    webview::InvokeRequest,
};

type Window = tauri::WebviewWindow<MockRuntime>;

fn test_builder() -> tauri::Builder<MockRuntime> {
    mock_builder().enable_macos_default_menu(false)
}

fn context() -> tauri::Context<MockRuntime> {
    let mut context = mock_context(noop_assets());
    *context.config_mut() = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    context
}

fn invoke(window: &Window, cmd: &str, body: Value) -> std::result::Result<Value, Value> {
    let request = InvokeRequest {
        cmd: cmd.into(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: if cfg!(windows) {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        }
        .parse()
        .unwrap(),
        body: tauri::ipc::InvokeBody::Json(body),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.into(),
    };
    let result = get_ipc_response(window, request).map(|b| b.deserialize::<Value>().unwrap());
    assert!(!format!("{result:?}").contains(TOKEN));
    result
}

fn with_window(
    data: PathBuf,
    path: Option<PathBuf>,
    check: impl FnOnce(&Window, mpsc::Receiver<InvokeResponseBody>) + Send + 'static,
) {
    let (tx, rx) = mpsc::channel();
    let builder = test_builder().channel_interceptor(move |_, _, _, body| {
        tx.send(body.clone()).unwrap();
        true
    });
    desktop(
        builder,
        Some(data.clone()),
        Some(data),
        move |_| std::future::ready(path.clone().map(Into::into)),
        move |window| {
            check(&window, rx);
            window.close().unwrap();
        },
    )
    .run(context())
    .unwrap();
}

impl PageLoad<'_> for PageLoadEvent {
    type Payload = Self;
    const EVENT: fn(&Self) -> PageLoadEvent = |event| *event;
}

#[test]
fn startup_and_page_lifetime() {
    let check = |window: Window| {
        let streams = window.state::<Streams>();
        let page = streams.page();
        let loaded = page_load::<_, PageLoadEvent>();
        loaded(window.clone(), PageLoadEvent::Finished);
        assert_eq!(streams.page(), page);
        loaded(window.clone(), PageLoadEvent::Started);
        assert_eq!(streams.page(), page + 1);

        window_event(&window, &tauri::WindowEvent::Focused(true));
        assert_eq!(streams.page(), page + 1);
        window_event(&window, &tauri::WindowEvent::Destroyed);
        assert_eq!(streams.page(), page + 2);
        window.close().unwrap();
    };
    #[cfg(target_os = "macos")]
    let code = {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().to_owned();
        let builder = desktop(
            test_builder(),
            Some(path.clone()),
            Some(path),
            |_| std::future::ready(None),
            check,
        );
        exit_code(builder.run(context()))
    };
    #[cfg(not(target_os = "macos"))]
    let code = run(test_builder(), context(), check);
    assert_eq!(code, ExitCode::SUCCESS);
    assert_eq!(
        exit_code(Err(tauri::Error::AssetNotFound("missing".into()))),
        ExitCode::FAILURE
    );
    assert_eq!(
        start_message(Failure {
            code: "internal",
            message: "failed".into(),
            log: None
        }),
        "failed"
    );
}

#[test]
fn blocks_new_windows() {
    assert!(matches!(
        deny_window::<MockRuntime>("tauri://localhost".parse().unwrap(), ()),
        NewWindowResponse::Deny
    ));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn menu_leaves_close_shortcut_to_tabs() {
    use tauri::menu::{Menu, MenuItem, Submenu, WINDOW_SUBMENU_ID};
    let app = test_builder().build(context()).unwrap();
    let file = Submenu::new(&app, "File", true).unwrap();
    let window = Submenu::with_id(&app, WINDOW_SUBMENU_ID, "Window", true).unwrap();
    for text in ["Minimize", "Zoom", "Close", "Other"] {
        window
            .append(&MenuItem::new(&app, text, true, None::<&str>).unwrap())
            .unwrap();
    }
    let edit = Submenu::new(&app, "Edit", true).unwrap();
    let item = MenuItem::new(&app, "Help", true, None::<&str>).unwrap();
    let menu = Menu::with_items(&app, &[&file, &window, &edit, &item]).unwrap();
    configure_menu(menu.clone()).unwrap();
    assert_eq!(menu.items().unwrap().len(), 3);
    assert!(menu.get(file.id()).is_none());
    assert_eq!(window.items().unwrap().len(), 2);
}

#[test]
fn offline_commands() {
    let root = tempfile::tempdir().unwrap();
    with_window(root.path().into(), None, |window, _| {
        let status = invoke(window, "service_status", json!({})).unwrap();
        assert_eq!(status["running"], false);
        assert_eq!(
            invoke(window, "service_stop", json!({"confirmed":false})).unwrap(),
            status
        );
        for command in ["service_start", "service_restart"] {
            let err = invoke(window, command, json!({"confirmed":true})).unwrap_err();
            assert_eq!(err["code"], "start_failed");
        }
        for path in ["shutdown", "backups/1/files/0", "../info", "events"] {
            let err = invoke(window, "api", json!({"method":"GET","path":path})).unwrap_err();
            assert_eq!(err["code"], "invalid_request");
        }
    });
}

fn serve(responses: impl IntoIterator<Item = String>) -> Server {
    tauri::async_runtime::block_on(Server::new(discovery().into_iter().chain(responses)))
}

#[test]
fn reconnect_and_forward() {
    let mut server = serve([
        reply(200, "ok"),
        reply(201, "created"),
        reply(409, "expired"),
        reply(200, "data: hi\n\n"),
    ]);
    with_window(server.root.path().into(), None, |window, rx| {
        let status = invoke(window, "service_status", json!({})).unwrap();
        assert_eq!(
            status,
            json!({"version":"older","expected":env!("CARGO_PKG_VERSION"),"running":true})
        );
        let result = invoke(window, "api", json!({"method":"GET","path":"plugins"})).unwrap();
        assert_eq!(result, json!({"status":200,"body":"ok"}));
        let result = invoke(
            window,
            "cancellable_api",
            json!({"method":"DELETE","path":"tasks/1","cancellation":"__CHANNEL__:2"}),
        )
        .unwrap();
        assert_eq!(result, json!({"status":201,"body":"created"}));
        let key = rx
            .recv_timeout(LIMIT)
            .unwrap()
            .deserialize::<u32>()
            .unwrap();
        assert!(key > 0);
        let err = invoke(
            window,
            "open_events",
            json!({"last":"9","channel":"__CHANNEL__:3"}),
        )
        .unwrap();
        assert_eq!(err, json!({"status":409,"body":"expired","id":null}));
        let opened = invoke(window, "open_events", json!({"channel":"__CHANNEL__:3"})).unwrap();
        assert_eq!(opened["status"], 200);
        assert_ne!(opened["id"], key);
        let mut data = Vec::new();
        loop {
            let InvokeResponseBody::Raw(chunk) = rx.recv_timeout(LIMIT).unwrap() else {
                panic!()
            };
            if chunk.is_empty() {
                break;
            }
            data.extend(chunk);
        }
        assert_eq!(data, b"data: hi\n\n");
        assert!(
            invoke(window, "close_events", json!({"id":opened["id"]}))
                .unwrap()
                .is_null()
        );
    });
    let health = server.requests.try_recv().unwrap();
    assert!(!health.contains(TOKEN));
    let info = server.requests.try_recv().unwrap();
    assert!(
        server
            .requests
            .try_recv()
            .unwrap()
            .contains("GET /api/plugins")
    );
    assert!(
        server
            .requests
            .try_recv()
            .unwrap()
            .contains("DELETE /api/tasks")
    );
    assert!(info.contains(&format!("Bearer {TOKEN}")));
    assert!(
        server
            .requests
            .try_recv()
            .unwrap()
            .to_lowercase()
            .contains("last-event-id: 9")
    );
}

fn metadata() -> String {
    reply(
        200,
        r#"{"created_at":0,"files":[{"path":"../dir/backup.sql"}]}"#,
    )
}

fn download_args() -> Value {
    json!({"id":7,"index":0,"offset":480,"cancellation":"__CHANNEL__:2"})
}

#[test]
fn download_dialog_and_publish() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.sql");
    fs::write(&path, "old").unwrap();
    let cancelled = serve([metadata()]);
    with_window(cancelled.root.path().into(), None, |window, rx| {
        let err = invoke(window, "download_backup", download_args()).unwrap_err();
        assert_eq!(err, json!({"code":"cancelled","message":"已取消下载"}));
        assert!(rx.try_recv().is_err());
    });
    let hash = Sha256::digest(b"new");
    let file = format!("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"{hash:x}\"\r\n\r\nnew");
    let server = serve([metadata(), reply(409, TOKEN), metadata(), file]);
    let selected = path.clone();
    with_window(
        server.root.path().into(),
        Some(path.clone()),
        move |window, rx| {
            let err = invoke(window, "download_backup", download_args()).unwrap_err();
            assert_eq!(err["code"], "download_failed");
            assert_eq!(fs::read_to_string(&selected).unwrap(), "old");
            assert!(
                invoke(window, "download_backup", download_args())
                    .unwrap()
                    .is_null()
            );
            let first = rx
                .recv_timeout(LIMIT)
                .unwrap()
                .deserialize::<u32>()
                .unwrap();
            let second = rx
                .recv_timeout(LIMIT)
                .unwrap()
                .deserialize::<u32>()
                .unwrap();
            assert_ne!(first, second);
        },
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "new");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn unavailable_channels_abort_work() {
    let server = serve([metadata(), reply(200, "event")]);
    let path = server.root.path().join("output");
    with_window(
        server.root.path().into(),
        Some(path.clone()),
        |window, _| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let rejected =
                    || Channel::new(|_| Err(tauri::Error::AssetNotFound("closed".into())));
                let err = cancellable_api(
                    window.app_handle().clone(),
                    window.state(),
                    rejected(),
                    "GET".into(),
                    "plugins".into(),
                    None,
                )
                .await
                .unwrap_err();
                assert_eq!(err.code, "cancelled");
                let err = download_backup(
                    window.app_handle().clone(),
                    window.state(),
                    rejected(),
                    7,
                    0,
                    0,
                )
                .await
                .unwrap_err();
                assert_eq!(err.code, "cancelled");
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let channel = Channel::new(move |data| {
                    tx.send(data).unwrap();
                    Err(tauri::Error::AssetNotFound("closed".into()))
                });
                let opened = open_events(window.state(), window.state(), None, channel)
                    .await
                    .unwrap();
                assert_eq!(opened.status, 200);
                let data = tokio::time::timeout(LIMIT, rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(data,InvokeResponseBody::Raw(bytes) if !bytes.is_empty()));
                assert!(
                    tokio::time::timeout(LIMIT, rx.recv())
                        .await
                        .unwrap()
                        .is_none()
                );
            });
        },
    );
    assert!(!path.exists());
}

fn wait_for_count(dir: &std::path::Path, count: usize) {
    let deadline = std::time::Instant::now() + LIMIT;
    while fs::read_dir(dir).unwrap().count() != count {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

fn cancel_pending(command: &'static str, args: Value, route: &'static str, download: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected");
    fs::write(&path, "original").unwrap();
    let (sent, received) = mpsc::channel();
    let (closed, disconnected) = mpsc::channel();
    let mut responses = discovery().to_vec();
    let partial = if download {
        responses.push(metadata());
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"{}\"\r\n\r\nn",
            "a".repeat(64)
        )
    } else {
        String::new()
    };
    let pending = crate::tests::Pending {
        partial,
        received: sent,
        closed,
    };
    let server = tauri::async_runtime::block_on(Server::scripted(responses, Some(pending)));
    let folder = dir.path().to_owned();
    with_window(
        server.root.path().into(),
        Some(path.clone()),
        move |window, rx| {
            let handle = window.clone();
            let task = std::thread::spawn(move || invoke(&handle, command, args));
            let id = rx
                .recv_timeout(LIMIT)
                .unwrap()
                .deserialize::<u32>()
                .unwrap();
            let request = received.recv_timeout(LIMIT).unwrap();
            assert!(request.starts_with(route));
            assert!(request.contains(&format!("Bearer {TOKEN}")));
            if download {
                wait_for_count(&folder, 2);
            }
            assert!(
                invoke(window, "close_events", json!({"id":id}))
                    .unwrap()
                    .is_null()
            );
            disconnected.recv_timeout(LIMIT).unwrap();
            let message = if download {
                "已取消下载"
            } else {
                "请求已取消"
            };
            assert_eq!(
                task.join().unwrap().unwrap_err(),
                json!({"code":"cancelled","message":message})
            );
        },
    );
    wait_for_count(dir.path(), 1);
    assert_eq!(fs::read_to_string(path).unwrap(), "original");
}

#[test]
fn cancel_pending_request_over_ipc() {
    cancel_pending(
        "cancellable_api",
        json!({"method":"GET","path":"tasks","cancellation":"__CHANNEL__:1"}),
        "GET /api/tasks ",
        false,
    );
}

#[test]
fn cancel_partial_download_over_ipc() {
    cancel_pending(
        "download_backup",
        download_args(),
        "GET /api/backups/7/files/0 ",
        true,
    );
}

#[test]
fn commands_require_initialized_state_and_valid_arguments() {
    let app = desktop(
        test_builder(),
        None,
        None,
        |_| std::future::ready(None),
        drop,
    )
    .build(context())
    .unwrap();
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    for cmd in [
        "service_status",
        "service_start",
        "service_restart",
        "service_stop",
        "api",
        "open_events",
    ] {
        let err = invoke(&window, cmd, json!({})).unwrap_err();
        assert!(err.as_str().unwrap().contains("state not managed"));
    }
    for cmd in ["cancellable_api", "download_backup"] {
        let err = invoke(&window, cmd, json!({"cancellation":"bad"})).unwrap_err();
        assert!(err.as_str().unwrap().contains("invalid channel value"));
    }
}

#[test]
fn invalid_ipc_arguments() {
    let root = tempfile::tempdir().unwrap();
    with_window(root.path().into(), None, |window, _| {
        for (cmd, body, key) in [
            ("service_stop", json!({}), "confirmed"),
            ("service_restart", json!({"confirmed":1}), "confirmed"),
            (
                "api",
                json!({"method":"GET","path":"tasks","body":1}),
                "body",
            ),
            (
                "cancellable_api",
                json!({"method":"GET","path":"tasks","body":1,"cancellation":"__CHANNEL__:1"}),
                "body",
            ),
            (
                "download_backup",
                json!({"id":7,"index":0,"cancellation":"__CHANNEL__:1"}),
                "offset",
            ),
            (
                "open_events",
                json!({"channel":"bad"}),
                "invalid channel value",
            ),
        ] {
            let err = invoke(window, cmd, body).unwrap_err();
            assert!(err.as_str().unwrap().contains(key), "{cmd} {err}");
        }
    });
}

// 发布版在 Windows 上不显示控制台窗口。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "e2e")]
mod e2e;
// 测试接口可以执行任意页面脚本，在编译期阻止其进入正式版。
#[cfg(all(feature = "e2e", not(debug_assertions)))]
compile_error!("feature `e2e` must not be enabled in release builds");

use custos_desktop::{
    service::{Failure, Response, Result, Service, Status},
    streams::Streams,
};
use futures_util::StreamExt;
use serde::Serialize;
use std::{path::PathBuf, time::Duration};
use tauri::{
    Manager, State, WebviewWindowBuilder,
    ipc::{Channel, Response as Bytes},
    webview::{NewWindowResponse, PageLoadEvent},
};

// 首次执行随包程序时 macOS 的安全扫描可能耗时数秒。
const START_TIMEOUT: Duration = Duration::from_secs(30);

#[tauri::command]
async fn service_status(service: State<'_, Service>) -> Result<Status> {
    Ok(service.status().await)
}

#[tauri::command]
async fn service_start(service: State<'_, Service>) -> Result<Status> {
    service.start().await
}

#[tauri::command]
async fn service_stop(service: State<'_, Service>, confirmed: bool) -> Result<Status> {
    service.stop(confirmed).await
}

#[tauri::command]
async fn service_restart(service: State<'_, Service>, confirmed: bool) -> Result<Status> {
    service.restart(confirmed).await
}

#[tauri::command]
async fn api(
    service: State<'_, Service>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<Response> {
    service.request(&method, &path, body).await
}

#[tauri::command]
async fn cancellable_api(
    app: tauri::AppHandle,
    streams: State<'_, Streams>,
    cancellation: Channel<u32>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<Response> {
    // 仅转发可取消的 HTTP 请求。复用事件流的页面生命周期和关闭入口。
    let page = streams.page();
    let task =
        tokio::spawn(async move { app.state::<Service>().request(&method, &path, body).await });
    if let Some(id) = streams.register(page, task.abort_handle())
        && cancellation.send(id).is_err()
    {
        streams.close(id);
    }
    task.await.map_err(|_| Failure {
        code: "cancelled",
        message: "请求已取消".into(),
        log: None,
    })?
}

#[tauri::command]
async fn download_backup(
    app: tauri::AppHandle,
    streams: State<'_, Streams>,
    cancellation: Channel<u32>,
    id: u64,
    index: usize,
    offset: i32,
) -> Result<()> {
    let page = streams.page();
    let cancelled = || Failure {
        code: "cancelled",
        message: "已取消下载".into(),
        log: None,
    };
    let name = app
        .state::<Service>()
        .download_name(id, index, offset)
        .await?;
    let file = rfd::AsyncFileDialog::new()
        .set_title("保存备份（未加密）")
        .set_file_name(name)
        .save_file()
        .await
        .ok_or_else(cancelled)?;
    let path = file.path().to_owned();
    let task = tokio::spawn(async move { app.state::<Service>().download(id, index, path).await });
    if let Some(key) = streams.register(page, task.abort_handle())
        && cancellation.send(key).is_err()
    {
        streams.close(key);
    }
    task.await.map_err(|_| cancelled())??.publish().await
}

#[derive(Serialize)]
struct Opened {
    status: u16,
    /// 状态码不是 200 时的错误内容。
    body: String,
    id: Option<u32>,
}

/// 数据块按序发往 `channel`，空数据块表示流已结束。
#[tauri::command]
async fn open_events(
    service: State<'_, Service>,
    streams: State<'_, Streams>,
    last: Option<String>,
    channel: Channel<Bytes>,
) -> Result<Opened> {
    let page = streams.page();
    let (status, mut stream) = service.events(last.as_deref()).await?;
    if status != 200 {
        let body = stream.concat().await;
        return Ok(Opened {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
            id: None,
        });
    }
    let task = tokio::spawn(async move {
        while let Some(chunk) = stream.next().await {
            if !chunk.is_empty() && channel.send(Bytes::new(chunk)).is_err() {
                return;
            }
        }
        let _ = channel.send(Bytes::new(vec![]));
    });
    Ok(Opened {
        status,
        body: String::new(),
        id: streams.register(page, task.abort_handle()),
    })
}

#[tauri::command]
fn close_events(streams: State<'_, Streams>, id: u32) {
    streams.close(id);
}

fn directory(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// 随 App 分发的程序所在目录会被执行，因此只有调试版允许改变。
fn development_runtime() -> Option<PathBuf> {
    cfg!(debug_assertions)
        .then(|| directory("CUSTOS_RUNTIME_DIR"))
        .flatten()
}

fn internal(url: &tauri::Url) -> bool {
    // macOS、Linux 使用 tauri://localhost，Windows 使用 http://tauri.localhost。
    matches!(
        (url.scheme(), url.host_str()),
        ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
    )
}

fn main() -> std::process::ExitCode {
    let result = tauri::Builder::default()
        .manage(Streams::default())
        .setup(|app| {
            // Tauri 默认在 macOS 的 File 和 Window 菜单都绑定了 ⌘W。
            // 让 WebView 处理标签关闭，保留系统编辑、退出和窗口缩放等菜单。
            if let Some(menu) = app.menu() {
                use tauri::menu::{MenuItemKind, WINDOW_SUBMENU_ID};
                for item in menu.items()? {
                    if let MenuItemKind::Submenu(sub) = item {
                        if sub.text()? == "File" {
                            menu.remove(&sub)?;
                        } else if sub.id().as_ref() == WINDOW_SUBMENU_ID {
                            // 默认窗口菜单依次为最小化、缩放、分隔符、关闭。
                            for entry in sub.items()?.into_iter().skip(2) {
                                sub.remove(&entry)?;
                            }
                        }
                    }
                }
            }
            // 可指定独立的数据目录，用于验证时不影响日常数据。
            let data = match directory("CUSTOS_DATA_DIR") {
                Some(path) => path,
                None => custos_platform::default_data_dir()?,
            };
            let runtime = match development_runtime() {
                Some(path) => path,
                None => app.path().resource_dir()?.join("runtime"),
            };
            let service = Service::new(data, runtime, START_TIMEOUT)
                .map_err(|Failure { message, .. }| message)?;
            app.manage(service);
            let config = app
                .config()
                .app
                .windows
                .first()
                .ok_or("Missing window configuration")?;
            let window = WebviewWindowBuilder::from_config(app, config)?
                // 界面验证使用临时 WebView 存储，不读写日常标签和筛选。
                .incognito(cfg!(feature = "e2e"))
                .on_navigation(internal)
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .on_page_load(|window, payload| {
                    if payload.event() == PageLoadEvent::Started {
                        window.state::<Streams>().reset();
                    }
                })
                .build()?;
            #[cfg(feature = "e2e")]
            e2e::attach(window);
            #[cfg(not(feature = "e2e"))]
            drop(window);
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                window.state::<Streams>().reset();
            }
        })
        .invoke_handler(tauri::generate_handler![
            service_status,
            service_start,
            service_stop,
            service_restart,
            api,
            cancellable_api,
            download_backup,
            open_events,
            close_events
        ])
        .run(tauri::generate_context!());
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Custos failed to start: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[test]
fn only_internal_navigation() -> std::result::Result<(), Box<dyn std::error::Error>> {
    for ok in ["tauri://localhost/", "http://tauri.localhost/#/tasks"] {
        assert!(internal(&ok.parse()?), "{ok}");
    }
    for bad in [
        "https://example.com/",
        "http://localhost/",
        "http://tauri.localhost.evil.com/",
        "file:///etc/passwd",
        "tauri://evil/",
    ] {
        assert!(!internal(&bad.parse()?), "{bad}");
    }
    Ok(())
}

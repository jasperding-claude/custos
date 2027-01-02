use crate::{
    service::{Failure, Response, Result, Service, Status},
    streams::Streams,
};
use futures_util::StreamExt;
use serde::Serialize;
use std::{path::PathBuf, time::Duration};
use tauri::{
    Manager, Runtime, State, WebviewWindowBuilder,
    ipc::{Channel, Response as Bytes},
    webview::{NewWindowResponse, PageLoadEvent},
};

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
async fn cancellable_api<R: Runtime>(
    app: tauri::AppHandle<R>,
    streams: State<'_, Streams>,
    cancellation: Channel<u32>,
    method: String,
    path: String,
    body: Option<String>,
) -> Result<Response> {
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
async fn download_backup<R: Runtime>(
    app: tauri::AppHandle<R>,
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
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("保存备份（未加密）")
        .set_file_name(name);
    let file = (app.state::<SaveDialog>().0)(dialog)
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
    body: String,
    id: Option<u32>,
}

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

fn development_runtime() -> Option<PathBuf> {
    cfg!(debug_assertions)
        .then(|| directory("CUSTOS_RUNTIME_DIR"))
        .flatten()
}

fn internal(url: &tauri::Url) -> bool {
    matches!(
        (url.scheme(), url.host_str()),
        ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
    )
}

type Selection = std::pin::Pin<Box<dyn Future<Output = Option<rfd::FileHandle>> + Send>>;
struct SaveDialog(Box<dyn Fn(rfd::AsyncFileDialog) -> Selection + Send + Sync>);

fn deny_window<R: Runtime>(_: tauri::Url, _: impl Sized) -> NewWindowResponse<R> {
    NewWindowResponse::Deny
}

trait PageLoad<'a> {
    type Payload;
    const EVENT: fn(&Self::Payload) -> PageLoadEvent;
}

struct WebviewLoad;

impl<'a> PageLoad<'a> for WebviewLoad {
    type Payload = tauri::webview::PageLoadPayload<'a>;
    const EVENT: fn(&Self::Payload) -> PageLoadEvent = Self::Payload::event;
}

fn page_load<R: Runtime, L: for<'a> PageLoad<'a>>()
-> impl for<'a> Fn(tauri::WebviewWindow<R>, <L as PageLoad<'a>>::Payload) {
    |window, payload| {
        if (L::EVENT)(&payload) == PageLoadEvent::Started {
            window.state::<Streams>().reset();
        }
    }
}

fn window_event<R: Runtime>(window: &impl Manager<R>, event: &tauri::WindowEvent) {
    if matches!(event, tauri::WindowEvent::Destroyed) {
        window.state::<Streams>().reset();
    }
}

fn configure_menu<R: Runtime>(menu: tauri::menu::Menu<R>) -> tauri::Result<()> {
    use tauri::menu::{MenuItemKind, WINDOW_SUBMENU_ID};
    for item in menu.items()? {
        if let MenuItemKind::Submenu(sub) = item {
            if sub.text()? == "File" {
                menu.remove(&sub)?;
            } else if sub.id().as_ref() == WINDOW_SUBMENU_ID {
                for entry in sub.items()?.into_iter().skip(2) {
                    sub.remove(&entry)?;
                }
            }
        }
    }
    Ok(())
}

fn desktop<R: Runtime, F: Future<Output = Option<rfd::FileHandle>> + Send + 'static>(
    builder: tauri::Builder<R>,
    data: Option<PathBuf>,
    runtime: Option<PathBuf>,
    save: impl Fn(rfd::AsyncFileDialog) -> F + Send + Sync + 'static,
    attach: impl FnOnce(tauri::WebviewWindow<R>) + Send + 'static,
) -> tauri::Builder<R> {
    builder
        .manage(Streams::default())
        .manage(SaveDialog(Box::new(move |dialog| Box::pin(save(dialog)))))
        .setup(move |app| {
            app.menu().map(configure_menu).transpose()?;
            let data = match data {
                Some(path) => path,
                None => custos_platform::default_data_dir()?,
            };
            let runtime = match runtime {
                Some(path) => path,
                None => app.path().resource_dir()?.join("runtime"),
            };
            let service = Service::new(data, runtime, START_TIMEOUT).map_err(start_message)?;
            app.manage(service);
            let config = app
                .config()
                .app
                .windows
                .first()
                .ok_or("Missing window configuration")?;
            let builder = WebviewWindowBuilder::from_config(app, config)?
                .incognito(cfg!(feature = "e2e"))
                .on_navigation(internal)
                .on_new_window(deny_window)
                .on_page_load(page_load::<R, WebviewLoad>());
            let window = builder.build()?;
            attach(window);
            Ok(())
        })
        .on_window_event(window_event)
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
}

fn start_message(Failure { message, .. }: Failure) -> String {
    message
}

pub fn run<R: Runtime>(
    builder: tauri::Builder<R>,
    context: tauri::Context<R>,
    attach: impl FnOnce(tauri::WebviewWindow<R>) + Send + 'static,
) -> std::process::ExitCode {
    let result = desktop(
        builder,
        directory("CUSTOS_DATA_DIR"),
        development_runtime(),
        rfd::AsyncFileDialog::save_file,
        attach,
    )
    .run(context);
    exit_code(result)
}

fn exit_code(result: tauri::Result<()>) -> std::process::ExitCode {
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

#[cfg(test)]
mod tests;

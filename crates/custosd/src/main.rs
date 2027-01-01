mod api;
mod files;

use custos_core::{PluginHost, tasks::TaskEngine};
use custos_platform::Signals;
use std::{env, io, process::ExitCode, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::watch, time::timeout};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn main() -> ExitCode {
    if env::args_os().skip(1).eq(["--version"]) {
        println!("custosd {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_target(false)
        .with_max_level(tracing::Level::INFO)
        .init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error=%e,"daemon failed");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let config = files::Config::parse(env::args_os().skip(1))?;
    let _lock = config.lock()?;
    let token = config.token()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(config, token));
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

struct Listener {
    tcp: TcpListener,
    _streams: watch::Sender<()>,
}

impl axum::serve::Listener for Listener {
    type Io = tokio::net::TcpStream;
    type Addr = std::net::SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        axum::serve::Listener::accept(&mut self.tcp).await
    }
    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

async fn overdue(mut stopping: watch::Receiver<bool>) {
    let _ = stopping.wait_for(|stop| *stop).await;
    tokio::time::sleep(Duration::from_secs(13)).await;
    tracing::error!("daemon shutdown timed out");
}

async fn serve(config: files::Config, token: Vec<u8>) -> Result<()> {
    let mut signals = Signals::install()?;
    let (stop, mut stopped) = watch::channel(false);
    let deadline = stopped.clone();
    let trigger = stop.clone();
    tokio::spawn(async move {
        let interrupted = async {
            signals.recv().await;
            if !trigger.send_replace(true) {
                signals.recv().await;
            }
        };
        tokio::select! {
            () = overdue(deadline) => (),
            () = interrupted => (),
        }
        std::process::exit(1)
    });
    let host = Arc::new(PluginHost::load(&config.plugins, &config.data, Default::default()).await?);
    let (streams, closed) = watch::channel(());
    let listener = Listener {
        tcp: TcpListener::bind(("127.0.0.1", config.port)).await?,
        _streams: streams,
    };
    let port = axum::serve::Listener::local_addr(&listener)?.port();
    let engine = Arc::new(
        TaskEngine::open_with_backups(
            &config.data.join("tasks.db"),
            host.clone(),
            None,
            Arc::new(config.key_store),
            config.audit_days,
            config.backup_dir,
        )
        .await?,
    );
    let app = api::router(
        host,
        engine.clone(),
        config.plugins,
        port,
        token,
        stop.clone(),
        closed,
    );
    let runtime =
        tokio::task::spawn_blocking(move || files::Runtime::publish(config.data, port)).await?;
    let mut closing = stopped.clone();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = closing.changed().await;
    });
    let mut server = std::pin::pin!(std::future::IntoFuture::into_future(server));
    let mut served = None;
    if runtime.is_ok() {
        tracing::info!(port, "listening on loopback");
        tokio::select! {
            _=stopped.changed()=>(),
            _=engine.wait_stopped()=>(),
            result=&mut server=>served=Some(result),
        }
    }
    stop.send_replace(true);
    if served.is_none() {
        served = timeout(Duration::from_secs(1), &mut server).await.ok();
    }
    let shutdown = timeout(Duration::from_secs(10), engine.shutdown()).await;
    tokio::task::spawn_blocking(move || runtime?.cleanup()).await??;
    let shutdown = shutdown.map_err(|_| "task engine shutdown timed out")?;
    shutdown.map_err(|_| "task engine stopped unexpectedly: storage failure")?;
    served.transpose()?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;
#[cfg(test)]
mod tests;

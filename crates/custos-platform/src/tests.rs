use super::*;
use std::{env, net::TcpStream, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

#[test]
fn helper() -> Result {
    let Ok(addr) = env::var("CUSTOS_TEST_ADDRESS") else {
        return Ok(());
    };
    if env::var_os("CUSTOS_GRANDCHILD").is_some() {
        // 只有孙进程持有这个连接。对端 EOF 证明进程已被终止。
        let _socket = TcpStream::connect(addr)?;
        std::thread::park_timeout(Duration::from_secs(30));
    } else {
        let mut child = std::process::Command::new(env::current_exe()?)
            .args(["--exact", "tests::helper"])
            .env("CUSTOS_GRANDCHILD", "1")
            .stdin(Stdio::null())
            .spawn()?;
        let mut byte = [0];
        std::io::Read::read_exact(&mut std::io::stdin(), &mut byte)?;
        if byte[0] == 1 {
            std::process::exit(42)
        }
        child.wait()?;
    }
    Ok(())
}

async fn check(crash: bool) -> Result {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut cmd = Command::new(env::current_exe()?);
    cmd.args(["--exact", "tests::helper"])
        .env("CUSTOS_TEST_ADDRESS", listener.local_addr()?.to_string());
    let (mut tree, mut input, _out, _err) =
        tokio::task::spawn_blocking(move || ProcessTree::start(cmd)).await??;
    let (mut socket, _) = listener.accept().await?;
    if crash {
        input.write_all(&[1]).await?;
        tree.wait().await?;
    } else {
        drop(tree);
    }
    // 必须早于孙进程自行退出，才能证明进程树已被清理。
    match timeout(Duration::from_secs(8), socket.read(&mut [0])).await? {
        Ok(0) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::ConnectionReset => Ok(()),
        other => Err(format!("unexpected socket result: {other:?}").into()),
    }
}

#[tokio::test]
async fn grandchild_dies_on_drop() -> Result {
    timeout(Duration::from_secs(30), check(false)).await?
}

#[tokio::test]
async fn grandchild_dies_after_leader_crash() -> Result {
    timeout(Duration::from_secs(30), check(true)).await?
}

#[tokio::test]
async fn normal_exit_without_descendants() -> Result {
    timeout(Duration::from_secs(30), async {
        let mut cmd = Command::new(env::current_exe()?);
        cmd.args(["--exact", "tests::helper"])
            .env_remove("CUSTOS_TEST_ADDRESS");
        let (mut tree, ..) = tokio::task::spawn_blocking(move || ProcessTree::start(cmd)).await??;
        tree.wait().await?;
        Ok(())
    })
    .await?
}

//! 供 scripts/verify.mjs 使用：启动临时 MySQL，并保持一个可供终止的会话。
//! 就绪后输出一行 JSON，标准输入关闭时停止服务端并删除数据。没有 mysqld 时输出 null。
use custos_test_mysql::{Result, Template, find};
use mysql_async::{Conn, OptsBuilder, prelude::Queryable};

#[tokio::main]
async fn main() -> Result {
    let Some(program) = find(1) else {
        println!("null");
        return Ok(());
    };
    let password = std::env::var("CUSTOS_VERIFY_PASSWORD")?;
    if !password
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("invalid password".into());
    }
    let server = Template::new(program)?.start(None, &[])?;
    let opts = |user: &str, password: &str| {
        OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(server.port)
            .prefer_socket(false)
            .user(Some(user))
            .pass(Some(password))
    };
    let mut admin = Conn::new(opts("root", "")).await?;
    for user in ["ops", "batch"] {
        admin
            .query_drop(format!("CREATE USER {user}@'%' IDENTIFIED BY '{password}'"))
            .await?;
    }
    admin.query_drop("GRANT ALL ON *.* TO ops@'%'").await?;
    let version: Option<String> = admin.query_first("SELECT VERSION()").await?;
    // 真实行锁等待，用于验证层级、详情和终止阻塞方后的清理。
    admin.query_drop("CREATE DATABASE shop").await?;
    admin
        .query_drop("CREATE TABLE shop.orders(id INT PRIMARY KEY,n INT) ENGINE=InnoDB")
        .await?;
    admin
        .query_drop("INSERT INTO shop.orders VALUES (1,0)")
        .await?;
    admin
        .query_drop("GRANT SELECT,UPDATE ON shop.* TO batch@'%'")
        .await?;
    admin.disconnect().await?;
    let mut victim = Conn::new(opts("batch", &password)).await?;
    victim.query_drop("USE shop").await?;
    victim.query_drop("BEGIN").await?;
    victim
        .query_drop("UPDATE orders SET n=1 WHERE id=1")
        .await?;
    let mut waiter = Conn::new(opts("ops", &password)).await?;
    waiter.query_drop("USE shop").await?;
    waiter
        .query_drop("SET SESSION innodb_lock_wait_timeout=900")
        .await?;
    tokio::spawn(async move {
        let _ = waiter.query_drop("UPDATE orders SET n=2 WHERE id=1").await;
    });
    println!(
        "{}",
        serde_json::json!({"port":server.port,"version":version,"session":victim.id()})
    );
    tokio::task::spawn_blocking(|| std::io::copy(&mut std::io::stdin(), &mut std::io::sink()))
        .await??;
    Ok(())
}

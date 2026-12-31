//! 只接受登记的文件编号。校验完成之前，目标文件保持原样。
use super::*;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::{io::AsyncWriteExt, task::spawn_blocking};

fn write_error() -> Failure {
    failure("write_failed", "无法保存文件，请检查目录权限与磁盘空间")
}

/// 取消只中止传输。校验通过后的原子替换一旦开始，就等待其真实结果。
pub struct VerifiedDownload {
    file: tempfile::TempPath,
    destination: PathBuf,
}

impl VerifiedDownload {
    pub async fn publish(self) -> Result<()> {
        spawn_blocking(move || {
            self.file
                .persist(self.destination)
                .map_err(|_| write_error())
        })
        .await
        .map_err(|_| write_error())?
    }
}

// 保留复合扩展名，以登记时间区分同名文件。`offset` 为页面所在时区与 UTC 相差的分钟数，与界面显示一致。
fn filename(path: &str, created_at: i64, offset: i32, id: u64, index: usize) -> String {
    let name: String = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control() && !r#":*?"<>|"#.contains(*c))
        .collect();
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() {
        return format!("backup-{id}-{index}.bin");
    }
    let Ok(t) = time::OffsetDateTime::from_unix_timestamp(
        created_at.div_euclid(1000) + i64::from(offset.clamp(-1440, 1440)) * 60,
    ) else {
        return name.to_owned();
    };
    let split = name
        .char_indices()
        .find(|(i, c)| *i > 0 && *c == '.')
        .map_or(name.len(), |(i, _)| i);
    let (stem, suffix) = name.split_at(split);
    format!(
        "{stem}-{:04}{:02}{:02}-{:02}{:02}{suffix}",
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute()
    )
}

impl Service {
    pub async fn download_name(&self, id: u64, index: usize, offset: i32) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Metadata {
            created_at: i64,
            files: Vec<RegisteredFile>,
        }
        #[derive(serde::Deserialize)]
        struct RegisteredFile {
            path: String,
        }
        let invalid = || failure("download_failed", "无法获取备份文件信息，请刷新后重试");
        let reply = self.request("GET", &format!("backups/{id}"), None).await?;
        if reply.status != 200 {
            return Err(invalid());
        }
        let meta: Metadata = serde_json::from_str(&reply.body).map_err(|_| invalid())?;
        let file = meta.files.get(index).ok_or_else(invalid)?;
        Ok(filename(&file.path, meta.created_at, offset, id, index))
    }

    pub async fn download(&self, id: u64, index: usize, path: PathBuf) -> Result<VerifiedDownload> {
        let endpoint = self.endpoint().await?;
        let response = self
            .send(
                &endpoint,
                Method::GET,
                &format!("backups/{id}/files/{index}"),
                None,
            )
            .await
            .map_err(|_| Self::offline())?;
        if response.status() != 200 {
            return Err(failure(
                "download_failed",
                "备份不存在、不可用或正在使用，请刷新后重试",
            ));
        }
        save(response, path).await
    }
}

async fn save(mut response: reqwest::Response, path: PathBuf) -> Result<VerifiedDownload> {
    let invalid = || failure("checksum", "SHA-256 校验失败，未保存文件");
    // 下载接口以登记时的 SHA-256 作为强 ETag，不依赖页面传来的校验值。
    let expected = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix('"')?.strip_suffix('"'))
        .filter(|s| s.len() == 64)
        .ok_or_else(invalid)?
        .to_owned();
    let (file, temp, path) = spawn_blocking(move || {
        let (file, temp) = NamedTempFile::new_in(path.parent().ok_or_else(write_error)?)
            .map_err(|_| write_error())?
            .into_parts();
        Ok((file, temp, path))
    })
    .await
    .map_err(|_| write_error())??;
    let mut file = tokio::fs::File::from_std(file);
    let mut digest = Sha256::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| failure("interrupted", "下载中断，请重试"))?
    {
        digest.update(&bytes);
        file.write_all(&bytes).await.map_err(|_| write_error())?;
    }
    file.flush().await.map_err(|_| write_error())?;
    file.sync_all().await.map_err(|_| write_error())?;
    drop(file);
    if !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&expected) {
        return Err(invalid());
    }
    Ok(VerifiedDownload {
        file: temp,
        destination: path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    type Test<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn registered_filename() {
        assert_eq!(
            filename("../dir\\mysql-\nshop.sql.gz", 8040000, 0, 7, 1),
            "mysql-shop-19700101-0214.sql.gz"
        );
        assert_eq!(filename("目录/副本", 0, 480, 7, 1), "副本-19700101-0800");
        for path in ["", "dir/", "..", "\r\n\0"] {
            assert_eq!(filename(path, 0, 0, 7, 1), "backup-7-1.bin");
        }
    }

    // 声明固定长度，写入部分内容后等待客户端主动断开。
    async fn response(data: &'static str) -> Test<reqwest::Response> {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = server.local_addr()?;
        tokio::spawn(async move {
            let (mut socket, _) = server.accept().await?;
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await?)
            }
            let hash = Sha256::digest(b"new");
            let headers =
                format!("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"{hash:x}\"\r\n\r\n");
            socket.write_all(headers.as_bytes()).await?;
            socket.write_all(data.as_bytes()).await?;
            socket.read(&mut [0; 1]).await
        });
        Ok(Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()?
            .get(format!("http://{addr}"))
            .send()
            .await?)
    }

    #[tokio::test]
    async fn cancelling_keeps_destination() -> Test {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("existing");
        fs::write(&path, b"old")?;
        let pending = tokio::spawn(save(response("n").await?, path.clone()));
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let mut files = tokio::fs::read_dir(dir.path()).await?;
                if files.next_entry().await?.is_some() && files.next_entry().await?.is_some() {
                    break;
                }
            }
            pending.abort();
            assert!(matches!(pending.await,Err(e) if e.is_cancelled()));
            // 取消时可能仍有一次阻塞写入在收尾。
            while fs::read_dir(dir.path())?.count() != 1 {
                tokio::task::yield_now().await
            }
            Ok::<_, io::Error>(())
        })
        .await??;
        assert_eq!(fs::read_to_string(path)?, "old");
        Ok(())
    }

    #[tokio::test]
    async fn only_publish_verified_file() -> Test {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("existing");
        fs::write(&path, b"old")?;
        for data in ["bad", "new"] {
            let result = save(response(data).await?, path.clone()).await;
            assert_eq!(result.is_ok(), data == "new");
            assert_eq!(fs::read_to_string(&path)?, "old");
            if let Ok(ready) = result {
                assert!(ready.publish().await.is_ok())
            }
            assert_eq!(
                fs::read_to_string(&path)?,
                if data == "new" { "new" } else { "old" }
            );
            assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        }
        Ok(())
    }
}

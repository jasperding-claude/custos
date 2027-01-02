use super::*;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::{io::AsyncWriteExt, task::spawn_blocking};

fn write_error<E>(_: E) -> Failure {
    failure("write_failed", "无法保存文件，请检查目录权限与磁盘空间")
}

pub struct VerifiedDownload {
    file: tempfile::TempPath,
    destination: PathBuf,
}

impl VerifiedDownload {
    pub async fn publish(self) -> Result<()> {
        spawn_blocking(move || self.file.persist(self.destination).map_err(write_error))
            .await
            .map_err(write_error)?
    }
}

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

async fn save(response: reqwest::Response, path: PathBuf) -> Result<VerifiedDownload> {
    let invalid = || failure("checksum", "SHA-256 校验失败，未保存文件");
    let expected = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix('"')?.strip_suffix('"'))
        .filter(|s| s.len() == 64)
        .ok_or_else(invalid)?
        .to_owned();
    let (file, temp, path) = spawn_blocking(move || {
        let (file, temp) = NamedTempFile::new_in(path.parent().ok_or_else(|| write_error(()))?)
            .map_err(write_error)?
            .into_parts();
        Ok((file, temp, path))
    })
    .await
    .map_err(write_error)??;
    let digest = write_body(response, tokio::fs::File::from_std(file)).await?;
    if !digest.eq_ignore_ascii_case(&expected) {
        return Err(invalid());
    }
    Ok(VerifiedDownload {
        file: temp,
        destination: path,
    })
}

async fn write_body(mut response: reqwest::Response, mut file: tokio::fs::File) -> Result<String> {
    let mut digest = Sha256::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| failure("interrupted", "下载中断，请重试"))?
    {
        digest.update(&bytes);
        file.write_all(&bytes).await.map_err(write_error)?;
    }
    file.flush().await.map_err(write_error)?;
    file.sync_all().await.map_err(write_error)?;
    Ok(format!("{:x}", digest.finalize()))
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

    async fn wait_for_files(dir: &std::path::Path, count: usize) -> io::Result<()> {
        while fs::read_dir(dir)?.count() != count {
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_keeps_destination() -> Test {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("existing");
        fs::write(&path, b"old")?;
        let pending = tokio::spawn(save(response("n").await?, path.clone()));
        tokio::time::timeout(Duration::from_secs(15), async {
            wait_for_files(dir.path(), 2).await?;
            pending.abort();
            assert!(matches!(pending.await,Err(e) if e.is_cancelled()));
            wait_for_files(dir.path(), 1).await?;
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

    use crate::tests::{Server, TOKEN, discovery, reply};

    #[tokio::test]
    async fn rejects_invalid_metadata_and_incomplete_files() {
        let hash = Sha256::digest(b"new");
        let server = Server::new(discovery().into_iter().chain([
            reply(404, TOKEN),
            reply(200, "invalid"),
            reply(200, r#"{"files":[],"created_at":0}"#),
            reply(
                200,
                r#"{"files":[{"path":"../bad:*?.sql..."}],"created_at":9223372036854775807}"#,
            ),
            reply(409, TOKEN),
            reply(200, "new"),
            format!("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: W/\"{hash:x}\"\r\n\r\nnew"),
            format!("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"{hash:x}\"\r\n\r\nnew"),
            String::new(),
        ]))
        .await;
        let service = &server.service;
        for _ in 0..3 {
            let err = service.download_name(5, 0, 0).await.unwrap_err();
            assert_eq!(err.code, "download_failed");
            assert!(!format!("{err:?}").contains(TOKEN));
        }
        assert_eq!(service.download_name(5, 0, 0).await.unwrap(), "bad.sql");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("destination");
        fs::write(&path, "original").unwrap();
        for code in [
            "download_failed",
            "checksum",
            "checksum",
            "interrupted",
            "offline",
        ] {
            let err = service.download(5, 0, path.clone()).await.err().unwrap();
            assert_eq!(err.code, code);
            assert!(!serde_json::to_string(&err).unwrap().contains(TOKEN));
            assert_eq!(fs::read_to_string(&path).unwrap(), "original");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn write_failures() -> Test {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("file");
        fs::write(&file, "original")?;
        let readonly = tokio::fs::File::open(&file).await?;
        let err = write_body(response("new").await?, readonly)
            .await
            .unwrap_err();
        assert_eq!(err.code, "write_failed");
        let err = save(response("new").await?, file.join("invalid"))
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, "write_failed");
        let root = dir.path().ancestors().last().unwrap();
        let err = save(response("new").await?, root.into())
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, "write_failed");
        let folder = dir.path().join("folder");
        fs::create_dir(&folder)?;
        let marker = folder.join("marker");
        fs::write(&marker, "occupied")?;
        let ready = save(response("new").await?, folder.clone()).await.unwrap();
        assert_eq!(ready.publish().await.unwrap_err().code, "write_failed");
        assert!(folder.is_dir());
        assert_eq!(fs::read_to_string(marker)?, "occupied");
        assert_eq!(fs::read_to_string(&file)?, "original");
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }
}

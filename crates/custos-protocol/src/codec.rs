use crate::{Error, Message};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use zeroize::{Zeroize, Zeroizing};

const LIMIT: usize = 4 * 1024 * 1024;

pub struct MessageReader<R> {
    reader: BufReader<R>,
    line: Zeroizing<Vec<u8>>,
}

impl<R: AsyncRead + Unpin> MessageReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
            line: Zeroizing::default(),
        }
    }

    /// 可在 select! 中取消。完整行之间的 EOF 返回 None，超长后须关闭连接。
    pub async fn read(&mut self) -> Result<Option<Message>, Error> {
        loop {
            // 唯一挂起点。消费前将分片存入实例，取消不会丢失前缀。
            let buf = self.reader.fill_buf().await?;
            if buf.is_empty() {
                return if self.line.is_empty() {
                    Ok(None)
                } else {
                    Err(Error::Truncated)
                };
            }
            let end = buf.iter().position(|&b| b == b'\n');
            let len = end.unwrap_or(buf.len());
            if len > LIMIT - self.line.len() {
                return Err(Error::TooLong);
            }
            self.line.extend_from_slice(&buf[..len]);
            self.reader.consume(len + usize::from(end.is_some()));
            if end.is_some() {
                let result = serde_json::from_slice(&self.line).map_err(|_| Error::InvalidMessage);
                self.line.zeroize();
                return result.map(Some);
            }
        }
    }
}

// 在序列化过程中限制缓冲区，避免为超大结果再分配完整副本。
struct Line(Zeroizing<Vec<u8>>);

impl std::io::Write for Line {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > LIMIT - self.0.len() {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 完成编码与长度检查后才写入，调用方负责串行写入。
/// 此操作不具备取消安全性。中途取消可能留下半行，之后不得继续使用该写入端。
pub async fn write_message(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &Message,
) -> Result<(), Error> {
    let mut line = Line(Zeroizing::default());
    serde_json::to_writer(&mut line, message).map_err(|error| {
        if error.io_error_kind() == Some(std::io::ErrorKind::FileTooLarge) {
            Error::TooLong
        } else {
            Error::InvalidMessage
        }
    })?;
    let Line(mut bytes) = line;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

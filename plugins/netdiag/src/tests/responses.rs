use super::*;

use std::future::{pending, ready};

pub struct Replies {
    pub echo: Option<Vec<Ipv4Addr>>,
    pub connect: fn(Ipv4Addr, u16) -> Reply,
}
impl Replies {
    pub fn tcp(&self, ip: Ipv4Addr, port: u16) -> Reply {
        (self.connect)(ip, port)
    }
    pub async fn sweep<F: Future<Output = ()>>(
        &self,
        targets: &[Ipv4Addr],
        mut event: impl FnMut(Ipv4Addr, u8, f64) -> F,
    ) -> io::Result<HashMap<Ipv4Addr, f64>> {
        let Some(ips) = &self.echo else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        let mut answers = HashMap::new();
        for &ip in targets.iter().filter(|ip| ips.contains(ip)) {
            event(ip, 1, 1.).await;
            answers.insert(ip, 1.);
        }
        Ok(answers)
    }
}

impl Limiter {
    pub fn simulate(&mut self, echo: Option<Vec<Ipv4Addr>>, connect: fn(Ipv4Addr, u16) -> Reply) {
        self.replies = Some(Replies { echo, connect });
    }
}

#[tokio::test(start_paused = true)]
async fn failures() {
    use io::ErrorKind::*;
    let l = Limiter::new(100);
    let wait = Duration::from_secs(1);
    assert_eq!(retry::<(), _>(&l, wait, pending).await, Reply::Silent);
    for (kind, reply, reason) in [
        (TimedOut, Reply::Silent, "超时"),
        (NetworkUnreachable, Reply::Unreachable, "不可达"),
        (ConnectionReset, Reply::Refused, "拒绝"),
        (Other, Reply::Failed, "系统错误"),
    ] {
        assert_eq!(
            retry(&l, wait, || ready(Err::<(), _>(kind.into()))).await,
            reply
        );
        assert!(reply.text().contains(reason));
    }
    let mut attempts = 0;
    let result = retry(&l, wait, || {
        attempts += 1;
        ready(Err::<(), _>(platform::exhaustion_error()))
    })
    .await;
    assert_eq!(attempts, 20);
    assert_eq!(result, Reply::Failed);
    assert_eq!(result.level(), LogLevel::Warn);
}

#[derive(Default)]
struct Fake(std::cell::Cell<usize>);
impl Datagram for Fake {
    async fn send(&self, data: &[u8], _: SocketAddr) {
        assert_eq!(data[0], 8);
        self.0.set(self.0.get() + 1);
    }
    async fn receive(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        match self.0.get() {
            0 => pending().await,
            1 => {
                buf[..8].fill(0);
                self.0.set(2);
                Ok((8, (Ipv4Addr::LOCALHOST, 0).into()))
            }
            2 => {
                self.0.set(3);
                Ok((1, (Ipv4Addr::LOCALHOST, 0).into()))
            }
            4 => {
                self.0.set(5);
                Err(io::ErrorKind::Interrupted.into())
            }
            _ => pending().await,
        }
    }
}

#[tokio::test(start_paused = true)]
async fn packets() -> io::Result<()> {
    let socket = datagram(socket2::Protocol::UDP)?;
    let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    Datagram::send(&socket, b"ping", peer.local_addr()?).await;
    let mut buf = [0; 8];
    let (_, addr) = peer.recv_from(&mut buf).await?;
    peer.send_to(b"pong", addr).await?;
    assert_eq!(socket.receive(&mut buf).await?.0, 4);
    assert_eq!(&buf[..4], b"pong");
    let other = Ipv4Addr::new(127, 0, 0, 2);
    let l = Limiter::new(10);
    let mut events = vec![];
    let fake = Fake::default();
    let found = exchange(
        &l,
        &[Ipv4Addr::LOCALHOST, other],
        Duration::from_secs(1),
        |ip, n, _| {
            events.push((ip, n));
            ready(())
        },
        &fake,
    )
    .await?;
    assert_eq!(events, [(Ipv4Addr::LOCALHOST, 1)]);
    assert_eq!(found.len(), 1);
    assert_eq!(fake.0.get(), 6);
    assert!(
        sweep_with(
            &l,
            &[],
            Duration::ZERO,
            |_, _, _| ready(()),
            socket2::Protocol::UDP
        )
        .await?
        .is_empty()
    );
    if let Ok(empty) = sweep(&l, &[], Duration::ZERO, |_, _, _| ready(())).await {
        assert!(empty.is_empty());
    }
    Ok(())
}

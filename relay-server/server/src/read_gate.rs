//! 鉴权之前,一条连接最多能让中转读进多少字节。
//!
//! WebSocket 的单条消息上限在升级那一刻就定死了,桌面端那个端点得按握手之后的对话镜像给到
//! 16 MiB —— 于是谁都能不带密钥连上来,先让中转收下一条 16 MiB 的「hello」。上限没法等鉴权
//! 通过再放宽(axum 不开放),所以闸设在它下面一层:TCP 流每读一次记一次数,鉴权通过之前读够
//! [`HANDSHAKE_READ_BUDGET`] 就报错断开,通过之后放开。
//!
//! 接法:用 [`GatedListener`] 包住监听器起服务,连接信息取 [`PeerConn`](`main.rs`)。只在
//! WebSocket 升级到鉴权之间生效,PWA 静态资源不受影响。

use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

/// 握手(第一条 hello)的读取额度:64 KiB。hello 只有版本号、密钥 / 配对码、设备标识与名字,
/// 正常几百字节。
pub const HANDSHAKE_READ_BUDGET: u64 = 64 << 10;

/// 不限。
const UNLIMITED: u64 = u64::MAX;

/// 一条连接的读闸:还能再读多少字节。
pub struct ReadGate(AtomicU64);

impl Default for ReadGate {
    fn default() -> Self {
        Self(AtomicU64::new(UNLIMITED))
    }
}

impl ReadGate {
    /// 从现在起最多再读 `budget` 字节。
    pub(crate) fn arm(&self, budget: u64) {
        self.0.store(budget, Ordering::Release);
    }

    /// 鉴权通过,不再限制(单条消息上限照旧)。
    pub(crate) fn lift(&self) {
        self.0.store(UNLIMITED, Ordering::Release);
    }

    fn is_exhausted(&self) -> bool {
        self.0.load(Ordering::Acquire) == 0
    }

    fn consume(&self, read: usize) {
        // 读到一半恰好放开(`lift`)时保持「不限」,不能把它减成一个有限的额度
        let _ = self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                (left != UNLIMITED).then(|| left.saturating_sub(read as u64))
            });
    }
}

/// 带读闸的 TCP 流。写方向原样透传。
pub struct GatedStream {
    inner: TcpStream,
    gate: Arc<ReadGate>,
}

impl AsyncRead for GatedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.gate.is_exhausted() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "handshake exceeds the read budget",
            )));
        }
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        // 多读的至多是这一次的缓冲(几十 KB 量级),下一次读就报错
        self.gate.consume(buf.filled().len().saturating_sub(before));
        polled
    }
}

impl AsyncWrite for GatedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// 给每条连接装上读闸的监听器。
pub struct GatedListener(TcpListener);

impl GatedListener {
    pub fn new(listener: TcpListener) -> Self {
        Self(listener)
    }
}

impl Listener for GatedListener {
    type Io = GatedStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        // 走 axum 给 TcpListener 的实现:accept 出错时的记日志与重试都在里面
        let (inner, addr) = <TcpListener as Listener>::accept(&mut self.0).await;
        let gate = Arc::new(ReadGate::default());
        (GatedStream { inner, gate }, addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// 随请求带给处理函数的连接信息:对端地址与这条连接的读闸。
#[derive(Clone)]
pub struct PeerConn {
    pub(crate) addr: SocketAddr,
    pub(crate) gate: Arc<ReadGate>,
}

impl Connected<IncomingStream<'_, GatedListener>> for PeerConn {
    fn connect_info(stream: IncomingStream<'_, GatedListener>) -> Self {
        Self {
            addr: *stream.remote_addr(),
            gate: stream.io().gate.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_only_limits_between_arm_and_lift() {
        let gate = ReadGate::default();
        gate.consume(10 << 20);
        assert!(!gate.is_exhausted(), "升级之前(静态资源等)不限");

        gate.arm(100);
        gate.consume(60);
        assert!(!gate.is_exhausted());
        gate.consume(60);
        assert!(gate.is_exhausted(), "超出的部分不能绕回成一个大数");

        gate.lift();
        gate.consume(10 << 20);
        assert!(!gate.is_exhausted());
    }
}

//! Phonest framing, the encrypted channel and the TCP connection driver.
//!
//! Wire format (little endian):
//!
//! ```text
//! int32 length (excludes itself) | uint16 rpc index | protobuf body
//! ```
//!
//! After the RSA handshake every byte in both directions is passed through a zlib
//! stream and an RC4 keystream (see `ro3-crypto::StreamConverter`). The handshake
//! frames themselves are plaintext.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

pub use ro3_crypto::StreamConverter;

/// Largest accepted client frame (body + index).
pub const MAX_FRAME: usize = 1024 * 1024;
const READ_CHUNK: usize = 16 * 1024;
const MAX_SEND_BATCH: usize = 256 * 1024;
const OUTBOUND_QUEUE: usize = 4096;
static NEXT_CHANNEL_ID: AtomicU64 = AtomicU64::new(1);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the reader must do with the bytes that follow the frame it just handled.
pub enum InboundDirective {
    None,
    /// The handshake completed: from now on, bytes in this direction are compressed and encrypted.
    Enable(Vec<u8>),
}

pub trait FrameHandler: Send + Sync + 'static {
    fn handle<'a>(
        &'a self,
        channel: ChannelHandle,
        index: u16,
        body: Bytes,
    ) -> BoxFuture<'a, Result<InboundDirective, NetError>>;
}

/// A cloneable handle used by services to enqueue outbound frames.
#[derive(Clone)]
pub struct ChannelHandle {
    id: u64,
    tx: mpsc::Sender<Outbound>,
    encrypted: Arc<AtomicBool>,
    open: Arc<AtomicBool>,
    remote: std::net::SocketAddr,
    metrics: Arc<Metrics>,
    reader_wake: Arc<Notify>,
}

impl ChannelHandle {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn same_channel(&self, other: &Self) -> bool {
        self.id == other.id
    }

    pub fn remote(&self) -> std::net::SocketAddr {
        self.remote
    }

    pub fn is_encrypted(&self) -> bool {
        self.encrypted.load(Ordering::Acquire)
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    /// Enqueues one frame. Ordering with `enable_encryption` is preserved.
    pub fn send(&self, index: u16, body: impl Into<Bytes>) {
        if !self.is_open() {
            return;
        }
        let frame = Outbound::Frame {
            index,
            body: body.into(),
            plaintext: false,
        };
        if self.tx.try_send(frame).is_err() {
            tracing::warn!(remote = %self.remote, "outbound queue full; closing connection");
            self.close();
        }
    }

    /// Sends a frame without encryption even if a converter is installed. Only the
    /// handshake path needs this.
    pub fn send_plaintext(&self, index: u16, body: impl Into<Bytes>) {
        if !self.is_open() {
            return;
        }
        let _ = self.tx.try_send(Outbound::Frame {
            index,
            body: body.into(),
            plaintext: true,
        });
    }

    /// Installs the outbound converter. Frames enqueued after this call are encrypted.
    pub fn enable_encryption(&self, session_key: Vec<u8>) {
        self.encrypted.store(true, Ordering::Release);
        let _ = self.tx.try_send(Outbound::EnableEncryption(session_key));
    }

    pub fn close(&self) {
        self.open.store(false, Ordering::Release);
        let _ = self.tx.try_send(Outbound::Shutdown);
        self.reader_wake.notify_one();
    }

    /// Enqueue a final frame, shut down the writer after a bounded flush, and wake
    /// the reader. The close callback still runs once, after the writer drains.
    pub fn retire(&self, index: u16, body: impl Into<Bytes>) {
        self.send(index, body);
        self.open.store(false, Ordering::Release);
        let _ = self.tx.try_send(Outbound::Shutdown);
        self.reader_wake.notify_one();
    }
}

/// Internal outbound queue item, exposed for in-memory service tests.
#[doc(hidden)]
pub enum Outbound {
    Frame {
        index: u16,
        body: Bytes,
        plaintext: bool,
    },
    EnableEncryption(Vec<u8>),
    Shutdown,
}

impl ChannelHandle {
    /// Creates an in-memory outbound queue for service tests.
    #[doc(hidden)]
    pub fn test_channel(tx: mpsc::Sender<Outbound>) -> Self {
        Self {
            id: NEXT_CHANNEL_ID.fetch_add(1, Ordering::Relaxed),
            tx,
            encrypted: Arc::new(AtomicBool::new(false)),
            open: Arc::new(AtomicBool::new(true)),
            remote: "127.0.0.1:0".parse().expect("socket address"),
            metrics: Arc::new(Metrics::default()),
            reader_wake: Arc::new(Notify::new()),
        }
    }
}

/// Process-wide counters exposed on `/prontera/metrics`.
#[derive(Default)]
pub struct Metrics {
    pub connections_total: AtomicU64,
    pub connections_active: AtomicU64,
    pub frames_in: AtomicU64,
    pub frames_out: AtomicU64,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    pub refused: AtomicU64,
}

impl Metrics {
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            connections_total: self.connections_total.load(Ordering::Relaxed),
            connections_active: self.connections_active.load(Ordering::Relaxed),
            frames_in: self.frames_in.load(Ordering::Relaxed),
            frames_out: self.frames_out.load(Ordering::Relaxed),
            bytes_in: self.bytes_in.load(Ordering::Relaxed),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct MetricsSnapshot {
    pub connections_total: u64,
    pub connections_active: u64,
    pub frames_in: u64,
    pub frames_out: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub refused: u64,
}

/// Encodes one Phonest frame.
pub fn encode_frame(index: u16, body: &[u8]) -> Vec<u8> {
    let len = body.len() as i32 + 2;
    let mut out = Vec::with_capacity(6 + body.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&index.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// Incremental parser for a byte stream of Phonest frames.
#[derive(Default)]
pub struct FrameReader {
    pending: Vec<u8>,
    cursor: usize,
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
    }

    /// Returns the next complete frame, or `None` when more bytes are needed.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<(u16, Bytes)>, NetError> {
        let available = self.pending.len() - self.cursor;
        if available < 4 {
            return Ok(None);
        }
        let start = self.cursor;
        let size = i32::from_le_bytes(
            self.pending[start..start + 4]
                .try_into()
                .expect("four bytes"),
        );
        if !(2..=MAX_FRAME as i32).contains(&size) {
            return Err(NetError::BadFrame(size));
        }
        let size = size as usize;
        if available < 4 + size {
            return Ok(None);
        }
        let index = u16::from_le_bytes(
            self.pending[start + 4..start + 6]
                .try_into()
                .expect("two bytes"),
        );
        let body = Bytes::copy_from_slice(&self.pending[start + 6..start + 4 + size]);
        self.cursor = start + 4 + size;
        Ok(Some((index, body)))
    }

    /// Bytes already received but not yet consumed. After enabling encryption these
    /// must be replayed through the converter.
    pub fn take_remaining(&mut self) -> Vec<u8> {
        let rest = self.pending.split_off(self.cursor);
        self.pending.clear();
        self.cursor = 0;
        rest
    }

    pub fn compact(&mut self) {
        if self.cursor == 0 {
            return;
        }
        if self.cursor >= self.pending.len() {
            self.pending.clear();
            self.cursor = 0;
        } else {
            self.pending.drain(..self.cursor);
            self.cursor = 0;
        }
    }

    pub fn buffered(&self) -> usize {
        self.pending.len() - self.cursor
    }
}

/// Optional per-connection deadlines. Services that do not supply a policy retain the legacy
/// no-timeout behavior; the game gate supplies its handshake/login policy.
pub struct ConnectionPolicy {
    pub handshake_timeout: std::time::Duration,
    pub login_timeout: std::time::Duration,
    authenticated: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ConnectionPolicy {
    pub fn new(
        handshake_timeout: std::time::Duration,
        login_timeout: std::time::Duration,
        authenticated: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            handshake_timeout,
            login_timeout,
            authenticated: Arc::new(authenticated),
        }
    }

    fn deadline(
        &self,
        encrypted: bool,
        now: tokio::time::Instant,
        handshake_deadline: &mut Option<tokio::time::Instant>,
        login_deadline: &mut Option<tokio::time::Instant>,
    ) -> Option<tokio::time::Instant> {
        if (self.authenticated)() {
            return None;
        }
        if encrypted {
            Some(*login_deadline.get_or_insert_with(|| now + self.login_timeout))
        } else {
            Some(*handshake_deadline.get_or_insert_with(|| now + self.handshake_timeout))
        }
    }
}

/// Drives one accepted socket until it closes: reads, decrypts/inflates, parses frames,
/// dispatches to `handler` and runs the writer task.
pub async fn serve_connection(
    socket: TcpStream,
    handler: Arc<dyn FrameHandler>,
    metrics: Arc<Metrics>,
    on_disconnect: Arc<dyn Fn() + Send + Sync>,
) {
    serve_connection_with_policy(socket, handler, metrics, on_disconnect, None).await;
}

pub async fn serve_connection_with_policy(
    socket: TcpStream,
    handler: Arc<dyn FrameHandler>,
    metrics: Arc<Metrics>,
    on_disconnect: Arc<dyn Fn() + Send + Sync>,
    policy: Option<ConnectionPolicy>,
) {
    let remote = socket
        .peer_addr()
        .unwrap_or_else(|_| "0.0.0.0:0".parse().expect("addr"));
    socket.set_nodelay(true).ok();
    let (mut reader, writer) = socket.into_split();
    let (tx, rx) = mpsc::channel(OUTBOUND_QUEUE);
    let open = Arc::new(AtomicBool::new(true));
    let encrypted = Arc::new(AtomicBool::new(false));

    let channel = ChannelHandle {
        id: NEXT_CHANNEL_ID.fetch_add(1, Ordering::Relaxed),
        tx,
        encrypted: encrypted.clone(),
        open: open.clone(),
        remote,
        metrics: metrics.clone(),
        reader_wake: Arc::new(Notify::new()),
    };

    metrics.connections_total.fetch_add(1, Ordering::Relaxed);
    metrics.connections_active.fetch_add(1, Ordering::Relaxed);

    let reader_wake = channel.reader_wake.clone();
    let writer_metrics = metrics.clone();
    let writer_task = tokio::spawn(async move {
        writer_loop(writer, rx, writer_metrics, remote).await;
        // A failed or retired writer must also end a half-open reader, matching upstream's
        // writer-finally Abort. `serve_connection` still owns the single disconnect callback.
        reader_wake.notify_one();
    });
    let result = read_loop(
        &mut reader,
        &channel,
        &channel.reader_wake,
        handler,
        metrics.clone(),
        policy,
    )
    .await;
    if let Err(error) = result {
        tracing::debug!(%remote, %error, "connection closed");
    }
    open.store(false, Ordering::Release);
    // Wake the writer if it is still waiting, then let it flush what it can.
    let _ = channel.tx.try_send(Outbound::Shutdown);
    finish_writer(writer_task, std::time::Duration::from_secs(2)).await;
    metrics.connections_active.fetch_sub(1, Ordering::Relaxed);
    on_disconnect();
}

async fn finish_writer(mut writer: JoinHandle<()>, drain_timeout: std::time::Duration) {
    if tokio::time::timeout(drain_timeout, &mut writer)
        .await
        .is_err()
    {
        writer.abort();
        let _ = writer.await;
    }
}

async fn wait_for_deadline(deadline: Option<tokio::time::Instant>) -> Result<usize, NetError> {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
        return Err(NetError::Protocol("connection stage timeout"));
    }
    std::future::pending().await
}

async fn read_loop(
    reader: &mut OwnedReadHalf,
    channel: &ChannelHandle,
    reader_wake: &Notify,
    handler: Arc<dyn FrameHandler>,
    metrics: Arc<Metrics>,
    policy: Option<ConnectionPolicy>,
) -> Result<(), NetError> {
    let mut parser = FrameReader::new();
    let mut converter: Option<StreamConverter> = None;
    let mut handshake_deadline = None;
    let mut login_deadline = None;
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let deadline = policy.as_ref().and_then(|policy| {
            policy.deadline(
                channel.is_encrypted(),
                tokio::time::Instant::now(),
                &mut handshake_deadline,
                &mut login_deadline,
            )
        });
        let n = tokio::select! {
            biased;
            _ = reader_wake.notified() => return Ok(()),
            result = wait_for_deadline(deadline) => result?,
            read = reader.read(&mut buf) => read?,
        };
        if n == 0 {
            return Ok(());
        }
        metrics.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
        match converter.as_mut() {
            Some(conv) => {
                let plain = conv.open(&buf[..n]).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::OutOfMemory {
                        NetError::Protocol("single inflate output exceeds 4 MiB")
                    } else {
                        NetError::Io(error)
                    }
                })?;
                parser.push(&plain);
            }
            None => parser.push(&buf[..n]),
        }

        while let Some((index, body)) = parser.next()? {
            metrics.frames_in.fetch_add(1, Ordering::Relaxed);
            let directive = handler.handle(channel.clone(), index, body).await?;
            if let InboundDirective::Enable(key) = directive {
                // Bytes already buffered after the confirm frame are encrypted; replay them.
                let rest = parser.take_remaining();
                let mut conv = StreamConverter::new(&key);
                converter = Some(StreamConverter::new(&key));
                if !rest.is_empty() {
                    let plain = conv.open(&rest)?;
                    parser.push(&plain);
                }
            }
        }
        parser.compact();
    }
}

/// Process-lifetime per-message counters shared by the game and network paths.
pub fn message_metrics() -> &'static ro3_metrics::MessageMetrics {
    static METRICS: std::sync::OnceLock<ro3_metrics::MessageMetrics> = std::sync::OnceLock::new();
    METRICS.get_or_init(ro3_metrics::MessageMetrics::default)
}

fn record_written_frames(metrics: &Metrics, frames: &[(u16, u64)]) {
    for &(index, body_bytes) in frames {
        metrics.frames_out.fetch_add(1, Ordering::Relaxed);
        message_metrics().record_outbound(u32::from(index), body_bytes);
    }
}

async fn writer_loop(
    mut writer: OwnedWriteHalf,
    mut rx: mpsc::Receiver<Outbound>,
    metrics: Arc<Metrics>,
    remote: std::net::SocketAddr,
) {
    let mut converter: Option<StreamConverter> = None;
    let mut batch: Vec<u8> = Vec::with_capacity(8 * 1024);
    let mut batch_frames: Vec<(u16, u64)> = Vec::new();

    async fn flush(
        writer: &mut OwnedWriteHalf,
        converter: &mut Option<StreamConverter>,
        batch: &mut Vec<u8>,
        batch_frames: &mut Vec<(u16, u64)>,
        metrics: &Metrics,
    ) -> std::io::Result<()> {
        if batch.is_empty() {
            batch_frames.clear();
            return Ok(());
        }
        let prepared = match converter.as_mut() {
            Some(conv) => conv.seal(batch)?,
            None => std::mem::take(batch),
        };
        batch.clear();
        writer.write_all(&prepared).await?;
        metrics
            .bytes_out
            .fetch_add(prepared.len() as u64, Ordering::Relaxed);
        record_written_frames(metrics, batch_frames);
        batch_frames.clear();
        Ok(())
    }

    'outer: while let Some(first) = rx.recv().await {
        let mut pending = Some(first);
        loop {
            let Some(message) = pending.take() else { break };
            match message {
                Outbound::Shutdown => {
                    if flush(
                        &mut writer,
                        &mut converter,
                        &mut batch,
                        &mut batch_frames,
                        &metrics,
                    )
                    .await
                    .is_err()
                    {
                        break 'outer;
                    }
                    let _ = writer.shutdown().await;
                    break 'outer;
                }
                Outbound::EnableEncryption(key) => {
                    if flush(
                        &mut writer,
                        &mut converter,
                        &mut batch,
                        &mut batch_frames,
                        &metrics,
                    )
                    .await
                    .is_err()
                    {
                        break 'outer;
                    }
                    converter = Some(StreamConverter::new(&key));
                }
                Outbound::Frame {
                    index,
                    body,
                    plaintext,
                } => {
                    if plaintext {
                        if flush(
                            &mut writer,
                            &mut converter,
                            &mut batch,
                            &mut batch_frames,
                            &metrics,
                        )
                        .await
                        .is_err()
                        {
                            break 'outer;
                        }
                        let frame = encode_frame(index, &body);
                        if writer.write_all(&frame).await.is_err() {
                            break 'outer;
                        }
                        metrics
                            .bytes_out
                            .fetch_add(frame.len() as u64, Ordering::Relaxed);
                        record_written_frames(&metrics, &[(index, body.len() as u64)]);
                    } else {
                        batch.extend_from_slice(&encode_frame(index, &body));
                        batch_frames.push((index, body.len() as u64));
                        if batch.len() >= MAX_SEND_BATCH
                            && flush(
                                &mut writer,
                                &mut converter,
                                &mut batch,
                                &mut batch_frames,
                                &metrics,
                            )
                            .await
                            .is_err()
                        {
                            break 'outer;
                        }
                    }
                }
            }
            pending = rx.try_recv().ok();
        }
        if flush(
            &mut writer,
            &mut converter,
            &mut batch,
            &mut batch_frames,
            &metrics,
        )
        .await
        .is_err()
        {
            break;
        }
    }
    let _ = flush(
        &mut writer,
        &mut converter,
        &mut batch,
        &mut batch_frames,
        &metrics,
    )
    .await;
    let _ = writer.shutdown().await;
    tracing::trace!(%remote, "writer closed");
}

#[cfg(test)]
pub mod metrics {
    mod tests {
        use crate::*;
        use std::time::Duration;
        use tokio::io::AsyncReadExt;
        use tokio::task::JoinHandle;

        struct Capture(mpsc::Sender<ChannelHandle>);

        impl FrameHandler for Capture {
            fn handle<'a>(
                &'a self,
                channel: ChannelHandle,
                _index: u16,
                _body: Bytes,
            ) -> BoxFuture<'a, Result<InboundDirective, NetError>> {
                Box::pin(async move {
                    let _ = self.0.send(channel).await;
                    Ok(InboundDirective::None)
                })
            }
        }

        async fn captured_channel() -> (TcpStream, ChannelHandle, Arc<Metrics>, JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (captured, mut receiver) = mpsc::channel(1);
            let metrics = Arc::new(Metrics::default());
            let server_metrics = metrics.clone();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                serve_connection(
                    socket,
                    Arc::new(Capture(captured)),
                    server_metrics,
                    Arc::new(|| {}),
                )
                .await;
            });
            let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
            client.write_all(&encode_frame(1, b"hello")).await.unwrap();
            let channel = receiver.recv().await.unwrap();
            (client, channel, metrics, server)
        }

        #[tokio::test]
        async fn outbound_counts_only_after_successful_socket_write() {
            let (mut client, channel, metrics, server) = captured_channel().await;
            channel.send_plaintext(62_001, &b"abc"[..]);
            let mut wire = vec![0u8; encode_frame(62_001, b"abc").len()];
            tokio::time::timeout(Duration::from_secs(3), client.read_exact(&mut wire))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(wire, encode_frame(62_001, b"abc"));
            let snapshot = metrics.snapshot();
            assert_eq!(snapshot.frames_out, 1);
            assert_eq!(snapshot.bytes_out, wire.len() as u64);
            assert_eq!(message_metrics().outbound_snapshot()[&62_001].count, 1);
            assert_eq!(message_metrics().outbound_snapshot()[&62_001].bytes, 3);

            let key = b"0123456789abcdefghij";
            channel.enable_encryption(key.to_vec());
            channel.send(62_002, &b"four"[..]);
            channel.send(62_003, &b"z"[..]);
            let mut converter = StreamConverter::new(key);
            let mut parser = FrameReader::new();
            let mut decoded = Vec::new();
            let mut network_bytes = 0u64;
            while decoded.len() < 2 {
                let mut buf = [0u8; 1024];
                let n = tokio::time::timeout(Duration::from_secs(3), client.read(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
                assert_ne!(n, 0);
                network_bytes += n as u64;
                let plain = converter.open(&buf[..n]).unwrap();
                parser.push(&plain);
                while let Some(frame) = parser.next().unwrap() {
                    decoded.push(frame);
                }
            }
            assert_eq!(
                decoded,
                vec![
                    (62_002, Bytes::from_static(b"four")),
                    (62_003, Bytes::from_static(b"z"))
                ]
            );
            let snapshot = metrics.snapshot();
            assert_eq!(snapshot.frames_out, 3);
            assert_eq!(snapshot.bytes_out, wire.len() as u64 + network_bytes);
            assert_eq!(message_metrics().outbound_snapshot()[&62_002].count, 1);
            assert_eq!(message_metrics().outbound_snapshot()[&62_002].bytes, 4);
            assert_eq!(message_metrics().outbound_snapshot()[&62_003].bytes, 1);
            server.abort();
            let _ = server.await;
        }

        async fn failed_writer_does_not_record(encrypted: bool, id: u16) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (client, accepted) =
                tokio::join!(tokio::net::TcpStream::connect(address), listener.accept());
            let client = client.unwrap();
            let (socket, _) = accepted.unwrap();
            let (_, mut writer) = socket.into_split();
            writer.shutdown().await.unwrap();
            // Keep the peer alive until the writer has observed the failed write.
            drop(client);
            let (tx, rx) = mpsc::channel(8);
            if encrypted {
                tx.send(Outbound::EnableEncryption(b"0123456789abcdefghij".to_vec()))
                    .await
                    .unwrap();
            }
            tx.send(Outbound::Frame {
                index: id,
                body: Bytes::from_static(b"not-written"),
                plaintext: !encrypted,
            })
            .await
            .unwrap();
            tx.send(Outbound::Shutdown).await.unwrap();
            drop(tx);
            let metrics = Arc::new(Metrics::default());
            writer_loop(writer, rx, metrics.clone(), address).await;
            assert_eq!(metrics.snapshot().frames_out, 0);
            assert_eq!(metrics.snapshot().bytes_out, 0);
            assert!(!message_metrics()
                .outbound_snapshot()
                .contains_key(&u32::from(id)));
        }

        #[tokio::test]
        async fn failed_plaintext_and_encrypted_batches_do_not_record() {
            failed_writer_does_not_record(false, 62_010).await;
            failed_writer_does_not_record(true, 62_011).await;
        }

        #[tokio::test]
        async fn closed_or_full_queue_does_not_record_outbound() {
            let (tx, _rx) = mpsc::channel(1);
            let full = ChannelHandle::test_channel(tx);
            full.send(62_020, &b"queued"[..]);
            full.send(62_021, &b"overflow"[..]);
            assert!(!full.is_open());
            assert!(!message_metrics().outbound_snapshot().contains_key(&62_020));
            assert!(!message_metrics().outbound_snapshot().contains_key(&62_021));

            let (tx, _rx) = mpsc::channel(1);
            let closed = ChannelHandle::test_channel(tx);
            closed.close();
            closed.send(62_022, &b"closed"[..]);
            assert!(!message_metrics().outbound_snapshot().contains_key(&62_022));

            let (mut client, channel, metrics, server) = captured_channel().await;
            channel.retire(62_023, &b"bye"[..]);
            let mut wire = vec![0u8; encode_frame(62_023, b"bye").len()];
            tokio::time::timeout(Duration::from_secs(3), client.read_exact(&mut wire))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(wire, encode_frame(62_023, b"bye"));
            assert_eq!(metrics.snapshot().frames_out, 1);
            assert_eq!(message_metrics().outbound_snapshot()[&62_023].count, 1);
            assert_eq!(message_metrics().outbound_snapshot()[&62_023].bytes, 3);
            server.abort();
            let _ = server.await;
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("crypto: {0}")]
    Crypto(#[from] ro3_crypto::CryptoError),
    #[error("invalid frame size {0}")]
    BadFrame(i32),
    #[error("protocol violation: {0}")]
    Protocol(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn finish_writer_aborts_and_awaits_a_stalled_task() {
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let task_dropped = dropped.clone();
        let writer = tokio::spawn(async {
            let _guard = Dropped(task_dropped);
            let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
            sender.send(()).unwrap();
            let _ = receiver.await;
        });
        finish_writer(writer, Duration::from_millis(10)).await;
        assert!(dropped.load(Ordering::Relaxed));
    }

    struct Capture(mpsc::Sender<ChannelHandle>);

    impl FrameHandler for Capture {
        fn handle<'a>(
            &'a self,
            channel: ChannelHandle,
            _index: u16,
            _body: Bytes,
        ) -> BoxFuture<'a, Result<InboundDirective, NetError>> {
            Box::pin(async move {
                let _ = self.0.send(channel).await;
                Ok(InboundDirective::None)
            })
        }
    }

    #[tokio::test]
    async fn retire_flushes_reason_and_wakes_half_open_reader_before_callback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (captured, mut receiver) = mpsc::channel(1);
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        let closed = Arc::new(std::sync::Mutex::new(Some(closed_tx)));
        let callback_closed = closed.clone();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            serve_connection(
                socket,
                Arc::new(Capture(captured)),
                Arc::new(Metrics::default()),
                Arc::new(move || {
                    if let Some(sender) = callback_closed.lock().unwrap().take() {
                        let _ = sender.send(());
                    }
                }),
            )
            .await;
        });
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client.write_all(&encode_frame(1, b"hello")).await.unwrap();
        let channel = receiver.recv().await.unwrap();
        assert!(channel.is_open());
        channel.retire(5, b"reason-10".as_slice());
        let mut wire = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), client.read_to_end(&mut wire))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wire, encode_frame(5, b"reason-10"));
        tokio::time::timeout(Duration::from_secs(3), closed_rx)
            .await
            .unwrap()
            .unwrap();
        server.await.unwrap();
        assert!(!channel.is_open());
    }

    #[test]
    fn connection_policy_keeps_stage_deadlines_stable() {
        let policy =
            ConnectionPolicy::new(Duration::from_secs(30), Duration::from_secs(120), || false);
        let now = tokio::time::Instant::now();
        let mut handshake = None;
        let mut login = None;
        assert_eq!(
            policy.deadline(false, now, &mut handshake, &mut login),
            Some(now + Duration::from_secs(30))
        );
        assert_eq!(
            policy.deadline(
                false,
                now + Duration::from_secs(5),
                &mut handshake,
                &mut login
            ),
            Some(now + Duration::from_secs(30))
        );
        assert_eq!(
            policy.deadline(
                true,
                now + Duration::from_secs(10),
                &mut handshake,
                &mut login
            ),
            Some(now + Duration::from_secs(130))
        );
        assert_eq!(
            policy.deadline(
                true,
                now + Duration::from_secs(20),
                &mut handshake,
                &mut login
            ),
            Some(now + Duration::from_secs(130))
        );
        let authenticated =
            ConnectionPolicy::new(Duration::from_secs(30), Duration::from_secs(120), || true);
        assert_eq!(
            authenticated.deadline(true, now, &mut handshake, &mut login),
            None
        );
    }

    #[tokio::test]
    async fn connection_policy_closes_an_encrypted_but_unauthenticated_idle_socket() {
        struct EnableOnFrame(mpsc::Sender<ChannelHandle>);
        impl FrameHandler for EnableOnFrame {
            fn handle<'a>(
                &'a self,
                channel: ChannelHandle,
                _index: u16,
                _body: Bytes,
            ) -> BoxFuture<'a, Result<InboundDirective, NetError>> {
                Box::pin(async move {
                    channel.enable_encryption(b"test-session-key".to_vec());
                    let _ = self.0.send(channel).await;
                    Ok(InboundDirective::None)
                })
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (captured, mut receiver) = mpsc::channel(1);
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            serve_connection_with_policy(
                socket,
                Arc::new(EnableOnFrame(captured)),
                Arc::new(Metrics::default()),
                Arc::new(|| {}),
                Some(ConnectionPolicy::new(
                    Duration::from_millis(20),
                    Duration::from_millis(40),
                    || false,
                )),
            )
            .await;
        });
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client.write_all(&encode_frame(1, b"enable")).await.unwrap();
        let channel = receiver.recv().await.unwrap();
        assert!(channel.is_encrypted());
        let started = std::time::Instant::now();
        let mut wire = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), client.read_to_end(&mut wire))
            .await
            .unwrap()
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(30));
        server.await.unwrap();
        assert!(!channel.is_open());
    }

    #[tokio::test]
    async fn connection_policy_closes_an_idle_plaintext_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            serve_connection_with_policy(
                socket,
                Arc::new(Capture(mpsc::channel(1).0)),
                Arc::new(Metrics::default()),
                Arc::new(|| {}),
                Some(ConnectionPolicy::new(
                    Duration::from_millis(20),
                    Duration::from_millis(40),
                    || false,
                )),
            )
            .await;
        });
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        let started = std::time::Instant::now();
        let mut wire = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), client.read_to_end(&mut wire))
            .await
            .unwrap()
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(10));
        server.await.unwrap();
    }

    #[test]
    fn frame_round_trip_in_pieces() {
        let frame = encode_frame(33, b"hello");
        let mut reader = FrameReader::new();
        reader.push(&frame[..3]);
        assert!(reader.next().unwrap().is_none());
        reader.push(&frame[3..]);
        let (index, body) = reader.next().unwrap().unwrap();
        assert_eq!(index, 33);
        assert_eq!(&body[..], b"hello");
        assert!(reader.next().unwrap().is_none());
    }

    #[test]
    fn rejects_oversized_frames() {
        let mut reader = FrameReader::new();
        reader.push(&(MAX_FRAME as i32 + 1).to_le_bytes());
        assert!(matches!(reader.next(), Err(NetError::BadFrame(_))));
    }
}

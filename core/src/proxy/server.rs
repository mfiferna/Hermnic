//! An HTTP forward proxy on 127.0.0.1 whose outbound connections are bound to one NIC's
//! address. One instance per session/NIC. Port of ProxyServer.cs + ProxyConnection.cs.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::dns::Resolver;
use crate::nic::{pin_to_device, Egress};
use crate::proxy::request::{ProxyRequest, RequestKind};
use crate::proxy::throughput::ThroughputMeter;

const THROUGHPUT_WINDOW: Duration = Duration::from_secs(5);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const MAX_HEAD_BYTES: usize = 32 * 1024;
const PUMP_BUFFER_SIZE: usize = 81920;

/// Observable proxy events, delivered synchronously from connection tasks.
#[derive(Debug, Clone)]
pub enum ProxyEvent {
    /// The number of accepted, in-flight client connections changed.
    ActiveConnectionsChanged,
    /// A connection failed before its tunnel was established (short message).
    ConnectionError(String),
    /// An outbound connection was established (used to clear error states).
    ConnectionSucceeded,
    /// The rolling throughput rate was resampled.
    ThroughputChanged,
}

type EventCallback = Box<dyn Fn(&ProxyEvent) + Send + Sync>;

struct ServerInner {
    outbound: Egress,
    resolver: Arc<dyn Resolver>,
    connect_timeout: Duration,
    throughput: ThroughputMeter,
    active_connections: AtomicUsize,
    callbacks: RwLock<Vec<EventCallback>>,
    cancel: CancellationToken,
}

impl ServerInner {
    fn emit(&self, event: ProxyEvent) {
        for cb in self.callbacks.read().unwrap().iter() {
            cb(&event);
        }
    }
}

pub struct ProxyServer {
    port: u16,
    inner: Arc<ServerInner>,
    tasks: std::sync::Mutex<Vec<JoinHandle<()>>>,
}

impl ProxyServer {
    /// Binds a listener on 127.0.0.1:0 and starts accepting.
    pub async fn start(
        outbound: impl Into<Egress>,
        resolver: Arc<dyn Resolver>,
        connect_timeout: Option<Duration>,
        throughput_sample_interval: Option<Duration>,
    ) -> std::io::Result<ProxyServer> {
        let outbound = outbound.into();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let inner = Arc::new(ServerInner {
            outbound,
            resolver,
            connect_timeout: connect_timeout.unwrap_or(DEFAULT_CONNECT_TIMEOUT),
            throughput: ThroughputMeter::new(THROUGHPUT_WINDOW),
            active_connections: AtomicUsize::new(0),
            callbacks: RwLock::new(Vec::new()),
            cancel: CancellationToken::new(),
        });

        let accept_inner = inner.clone();
        let accept_task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = accept_inner.cancel.cancelled() => break,
                    accepted = listener.accept() => accepted,
                };
                match accepted {
                    Ok((stream, _)) => {
                        let conn_inner = accept_inner.clone();
                        tokio::spawn(async move { handle_client(conn_inner, stream).await });
                    }
                    Err(_) => break,
                }
            }
        });

        let sample_interval = throughput_sample_interval.unwrap_or(DEFAULT_SAMPLE_INTERVAL);
        let sample_inner = inner.clone();
        let sample_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(sample_interval);
            interval.tick().await; // first tick is immediate; skip it
            loop {
                tokio::select! {
                    _ = sample_inner.cancel.cancelled() => break,
                    _ = interval.tick() => {
                        sample_inner.throughput.tick();
                        sample_inner.emit(ProxyEvent::ThroughputChanged);
                    }
                }
            }
        });

        Ok(ProxyServer {
            port,
            inner,
            tasks: std::sync::Mutex::new(vec![accept_task, sample_task]),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn active_connections(&self) -> usize {
        self.inner.active_connections.load(Ordering::SeqCst)
    }

    pub fn total_bytes_sent(&self) -> u64 {
        self.inner.throughput.total_bytes_sent()
    }

    pub fn total_bytes_received(&self) -> u64 {
        self.inner.throughput.total_bytes_received()
    }

    pub fn sent_bytes_per_second(&self) -> f64 {
        self.inner.throughput.sent_bytes_per_second()
    }

    pub fn received_bytes_per_second(&self) -> f64 {
        self.inner.throughput.received_bytes_per_second()
    }

    /// Registers a callback invoked synchronously for every proxy event.
    pub fn on_event(&self, callback: impl Fn(&ProxyEvent) + Send + Sync + 'static) {
        self.inner.callbacks.write().unwrap().push(Box::new(callback));
    }

    /// Cancels the listener and all active tunnels, then awaits the background tasks.
    /// Idempotent; callable through a shared reference so an owner behind `Arc` can stop it.
    pub async fn shutdown(&self) {
        self.inner.cancel.cancel();
        let tasks: Vec<JoinHandle<()>> = std::mem::take(&mut *self.tasks.lock().unwrap());
        for task in tasks {
            let _ = task.await;
        }
    }
}

impl Drop for ProxyServer {
    fn drop(&mut self) {
        // Safety net if shutdown() wasn't awaited: cancelling stops the accept loop
        // and unblocks every tunnel select.
        self.inner.cancel.cancel();
    }
}


/// One bound-and-pinned connect attempt to a single candidate address.
async fn connect_candidate(
    outbound: &Egress,
    candidate: IpAddr,
    port: u16,
) -> std::io::Result<TcpStream> {
    let stream = match candidate {
        IpAddr::V4(v4) => {
            let socket = TcpSocket::new_v4()?;
            pin_to_device(&socket, outbound.device.as_deref());
            socket.bind(SocketAddr::V4(SocketAddrV4::new(outbound.address, 0)))?;
            socket.connect(SocketAddr::V4(SocketAddrV4::new(v4, port, ))).await?
        }
        IpAddr::V6(v6) => {
            let socket = TcpSocket::new_v6()?;
            pin_to_device(&socket, outbound.device.as_deref());
            match outbound.address_v6 {
                Some(source) => {
                    socket.bind(SocketAddr::V6(SocketAddrV6::new(source, 0, 0, 0)))?;
                }
                // Without a v6 source, only a device pin (Linux) still guarantees the
                // egress interface; elsewhere the candidate is unusable.
                None if outbound.device.is_none() => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "no IPv6 source address on this NIC",
                    ));
                }
                None => {}
            }
            socket.connect(SocketAddr::V6(SocketAddrV6::new(v6, port, 0, 0))).await?
        }
    };
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

async fn handle_client(inner: Arc<ServerInner>, stream: TcpStream) {
    inner.active_connections.fetch_add(1, Ordering::SeqCst);
    inner.emit(ProxyEvent::ActiveConnectionsChanged);
    run_connection(&inner, stream).await;
    inner.active_connections.fetch_sub(1, Ordering::SeqCst);
    inner.emit(ProxyEvent::ActiveConnectionsChanged);
}

enum ReadHead {
    Completed { head: String, leftover: Vec<u8> },
    ClientClosed,
    TooLarge,
}

async fn run_connection(inner: &Arc<ServerInner>, mut client: TcpStream) {
    let _ = client.set_nodelay(true); // small proxied writes must not wait for a batch
    let ct = inner.cancel.clone();

    let head = tokio::select! {
        _ = ct.cancelled() => return,
        head = read_head(&mut client) => head,
    };
    let (head, leftover) = match head {
        Ok(ReadHead::Completed { head, leftover }) => (head, leftover),
        Ok(ReadHead::ClientClosed) | Err(_) => return,
        Ok(ReadHead::TooLarge) => {
            inner.emit(ProxyEvent::ConnectionError("request head exceeded 32 KiB".into()));
            write_error(&mut client, "431 Request Header Fields Too Large", "Request head exceeded 32 KiB").await;
            return;
        }
    };

    let request = match ProxyRequest::parse(&head) {
        Ok(request) => request,
        Err(parse_error) => {
            inner.emit(ProxyEvent::ConnectionError(format!("bad request: {parse_error}")));
            write_error(&mut client, "400 Bad Request", &parse_error).await;
            return;
        }
    };

    let candidates = tokio::select! {
        _ = ct.cancelled() => return,
        resolved = inner.resolver.resolve(&request.host) => match resolved {
            Ok(addresses) => addresses,
            Err(err) => {
                inner.emit(ProxyEvent::ConnectionError(format!("DNS: {err}")));
                write_error(&mut client, "502 Bad Gateway", &format!("DNS resolution failed: {err}")).await;
                return;
            }
        },
    };

    // Ad-blocking DNS servers commonly sinkhole blocked hosts to 0.0.0.0 (and :: for AAAA).
    // Connecting there would always fail, and it isn't a proxy error worth reporting -
    // it's the DNS block working as intended, so drop those candidates and, if nothing
    // remains, answer without emitting ConnectionError.
    let sinkhole = candidates.iter().find(|a| a.is_unspecified()).copied();
    let candidates: Vec<IpAddr> = candidates.into_iter().filter(|a| !a.is_unspecified()).collect();
    if candidates.is_empty() {
        let blocked = sinkhole.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        write_error(
            &mut client,
            "502 Bad Gateway",
            &format!("{} resolved to {} (blocked by DNS)", request.host, blocked),
        )
        .await;
        return;
    }

    // Try candidates in order (v6 first when present), sharing one connect budget so the
    // total wait never exceeds connect_timeout. A broken family typically fails instantly
    // (unreachable / unsupported), falling through to the next candidate.
    let mut server: Option<TcpStream> = None;
    let mut last_error: Option<std::io::Error> = None;
    let mut timed_out = false;
    let deadline = tokio::time::Instant::now() + inner.connect_timeout;
    for candidate in candidates {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            timed_out = true;
            break;
        }
        // The bind below is the entire point of this app: it pins the outbound
        // connection to the selected NIC.
        let connect = connect_candidate(&inner.outbound, candidate, request.port);
        tokio::select! {
            _ = ct.cancelled() => return,
            connected = tokio::time::timeout(remaining, connect) => match connected {
                Err(_elapsed) => timed_out = true,
                Ok(Err(err)) => last_error = Some(err),
                Ok(Ok(stream)) => {
                    server = Some(stream);
                    break;
                }
            },
        }
    }
    let mut server = match server {
        Some(stream) => stream,
        None if timed_out && last_error.is_none() => {
            inner.emit(ProxyEvent::ConnectionError(format!(
                "connect timeout: {}:{}", request.host, request.port
            )));
            write_error(&mut client, "504 Gateway Timeout",
                &format!("Connect to {}:{} timed out", request.host, request.port)).await;
            return;
        }
        None => {
            let kind = last_error.map(|e| e.kind()).unwrap_or(std::io::ErrorKind::Unsupported);
            inner.emit(ProxyEvent::ConnectionError(format!(
                "connect {}:{}: {}", request.host, request.port, kind
            )));
            write_error(&mut client, "502 Bad Gateway", &format!("Connect failed: {kind}")).await;
            return;
        }
    };

    inner.emit(ProxyEvent::ConnectionSucceeded);

    let established = async {
        if request.kind == RequestKind::Connect {
            client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        } else {
            server.write_all(request.rewritten_head.as_bytes()).await?;
        }
        if !leftover.is_empty() {
            server.write_all(&leftover).await?;
        }
        Ok::<(), std::io::Error>(())
    };
    tokio::select! {
        _ = ct.cancelled() => return,
        result = established => if result.is_err() { return; },
    }

    pump(inner, client, server, &ct).await;
}

/// Reads until the end-of-head marker, returning the head (without CRLFCRLF) and any bytes
/// already received past it.
async fn read_head(stream: &mut TcpStream) -> std::io::Result<ReadHead> {
    let mut buffer = vec![0u8; MAX_HEAD_BYTES];
    let mut filled = 0usize;
    loop {
        let read = stream.read(&mut buffer[filled..]).await?;
        if read == 0 {
            return Ok(ReadHead::ClientClosed);
        }
        filled += read;
        if let Some(end) = find_head_end(&buffer[..filled]) {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            let leftover = buffer[end + 4..filled].to_vec();
            return Ok(ReadHead::Completed { head, leftover });
        }
        if filled == buffer.len() {
            return Ok(ReadHead::TooLarge);
        }
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Pumps bytes bidirectionally until either side closes (or the server is shutting down),
/// then tears down both directions so neither read blocks forever.
async fn pump(inner: &Arc<ServerInner>, client: TcpStream, server: TcpStream, ct: &CancellationToken) {
    let (client_read, client_write) = client.into_split();
    let (server_read, server_write) = server.into_split();

    let up_inner = inner.clone();
    let mut up = tokio::spawn(async move {
        copy_silently(client_read, server_write, |n| up_inner.throughput.add_sent(n)).await;
    });
    let down_inner = inner.clone();
    let mut down = tokio::spawn(async move {
        copy_silently(server_read, client_write, |n| down_inner.throughput.add_received(n)).await;
    });

    tokio::select! {
        _ = ct.cancelled() => {},
        _ = &mut up => {},
        _ = &mut down => {},
    }
    // Aborting drops the remaining halves, closing both sockets and unblocking
    // whichever direction is still reading.
    up.abort();
    down.abort();
    let _ = up.await;
    let _ = down.await;
}

async fn copy_silently<R, W>(mut from: R, mut to: W, on_bytes_copied: impl Fn(u64))
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buffer = vec![0u8; PUMP_BUFFER_SIZE];
    loop {
        // Disconnects end the pump; nothing to report.
        let read = match from.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if to.write_all(&buffer[..read]).await.is_err() {
            break;
        }
        on_bytes_copied(read as u64);
    }
}

async fn write_error(stream: &mut TcpStream, status: &str, reason: &str) {
    let body = format!("{reason}\n");
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await; // client already gone otherwise
}

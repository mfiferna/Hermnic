//! Resolves A and AAAA records by querying servers in order over UDP sockets bound to a
//! local address (and, on Linux, pinned to the NIC with SO_BINDTODEVICE), so DNS traffic
//! leaves through the same NIC as proxied traffic.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;

use super::message::{self, QueryType};
use crate::nic::{pin_to_device, Egress};

/// Resolution failure. `Resolution` carries the final per-host message
/// (port of DnsResolutionException); `Message` is any inner failure.
#[derive(Debug, Clone)]
pub enum DnsError {
    Message(String),
    Resolution { host: String, reason: String },
    Timeout,
}

impl fmt::Display for DnsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DnsError::Message(message) => write!(f, "{message}"),
            DnsError::Resolution { host, reason } => {
                write!(f, "Could not resolve '{host}': {reason}")
            }
            DnsError::Timeout => write!(f, "timed out waiting for a response"),
        }
    }
}

impl std::error::Error for DnsError {}

pub type ResolveFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, DnsError>> + Send + 'a>>;

/// Resolves a hostname (or parses an IP literal) to an ordered candidate list.
/// IPv6 candidates come first when present; the proxy tries them in order.
pub trait Resolver: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a>;
}

const MAX_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

pub struct DnsResolver {
    local: Egress,
    servers: Vec<SocketAddr>,
    timeout: Duration,
    cache: Mutex<HashMap<String, (Vec<IpAddr>, Instant)>>,
}

impl DnsResolver {
    /// AAAA records are only queried when `local` carries an IPv6 source address —
    /// there is no point collecting v6 candidates the egress can't use.
    pub fn new(local: impl Into<Egress>, servers: Vec<SocketAddr>, timeout: Option<Duration>) -> Self {
        Self {
            local: local.into(),
            servers,
            timeout: timeout.unwrap_or(DEFAULT_TIMEOUT),
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn flush_cache(&self) {
        self.cache.lock().unwrap().clear();
    }

    fn query_aaaa(&self) -> bool {
        self.local.address_v6.is_some()
    }

    async fn resolve_inner(&self, host: &str) -> Result<Vec<IpAddr>, DnsError> {
        if let Ok(literal) = host.parse::<IpAddr>() {
            return Ok(vec![literal]);
        }
        let key = host.to_ascii_lowercase();
        if let Some((addrs, expires)) = self.cache.lock().unwrap().get(&key) {
            if *expires > Instant::now() {
                return Ok(addrs.clone());
            }
        }
        if self.servers.is_empty() {
            return Err(DnsError::Resolution {
                host: host.to_string(),
                reason: "no DNS servers configured for this NIC (set a DNS override)".into(),
            });
        }

        let mut last_failure: Option<DnsError> = None;
        for server in &self.servers {
            match self.query_server(*server, host).await {
                Ok((addresses, ttl)) => {
                    let cache_ttl = ttl.min(MAX_CACHE_TTL);
                    if cache_ttl > Duration::ZERO {
                        self.cache
                            .lock()
                            .unwrap()
                            .insert(key, (addresses.clone(), Instant::now() + cache_ttl));
                    }
                    return Ok(addresses);
                }
                Err(err) => last_failure = Some(err), // timeout or bad response: try the next server
            }
        }
        let reason = match last_failure {
            Some(DnsError::Timeout) => "timed out waiting for a response".to_string(),
            Some(other) => other.to_string(),
            None => "all DNS servers failed".to_string(),
        };
        Err(DnsError::Resolution { host: host.to_string(), reason })
    }

    /// Queries one server for A and (when enabled) AAAA concurrently. Succeeds if either
    /// family answers; a family that times out or errors while the other succeeds is
    /// simply dropped from the candidate list.
    async fn query_server(&self, server: SocketAddr, host: &str) -> Result<(Vec<IpAddr>, Duration), DnsError> {
        if self.query_aaaa() {
            let (v4, v6) = tokio::join!(
                self.query_one(server, host, QueryType::A),
                self.query_one(server, host, QueryType::Aaaa),
            );
            let mut addresses: Vec<IpAddr> = Vec::new();
            let mut ttl = MAX_CACHE_TTL;
            if let Ok((addrs, t)) = &v6 {
                addresses.extend(addrs.iter().copied()); // v6 first
                ttl = ttl.min(*t);
            }
            if let Ok((addrs, t)) = &v4 {
                addresses.extend(addrs.iter().copied());
                ttl = ttl.min(*t);
            }
            if !addresses.is_empty() {
                return Ok((addresses, ttl));
            }
            // Both failed: report the v4 error (v6-only failures are rarely the root cause).
            Err(v4.err().or(v6.err()).unwrap())
        } else {
            self.query_one(server, host, QueryType::A).await
        }
    }

    async fn query_one(
        &self,
        server: SocketAddr,
        host: &str,
        qtype: QueryType,
    ) -> Result<(Vec<IpAddr>, Duration), DnsError> {
        let id: u16 = rand_u16();
        let query = message::build_query(id, host, qtype).map_err(DnsError::Message)?;
        // Match the socket family to the server; bind the corresponding local source.
        let local_bind: SocketAddr = match server {
            SocketAddr::V4(_) => SocketAddr::from((self.local.address, 0)),
            SocketAddr::V6(_) => match self.local.address_v6 {
                Some(v6) => SocketAddr::from((v6, 0)),
                None => {
                    return Err(DnsError::Message(format!(
                        "IPv6 DNS server {server} unusable: NIC has no IPv6 address"
                    )))
                }
            },
        };
        let socket = UdpSocket::bind(local_bind)
            .await
            .map_err(|e| DnsError::Message(e.to_string()))?;
        pin_to_device(&socket, self.local.device.as_deref());
        // Connecting the socket makes the OS drop any datagram not from `server`, so a spoofed
        // reply from another source (guessing the transaction id and our ephemeral port) is
        // never delivered to recv.
        socket
            .connect(server)
            .await
            .map_err(|e| DnsError::Message(e.to_string()))?;
        socket
            .send(&query)
            .await
            .map_err(|e| DnsError::Message(e.to_string()))?;
        let mut buf = [0u8; 4096];
        let len = tokio::time::timeout(self.timeout, socket.recv(&mut buf))
            .await
            .map_err(|_| DnsError::Timeout)?
            .map_err(|e| DnsError::Message(e.to_string()))?;
        let answer = message::parse(&buf[..len], id).map_err(|e| DnsError::Message(e.0))?;
        if answer.addresses.is_empty() {
            return Err(DnsError::Message(format!("No address records for '{host}'")));
        }
        Ok((answer.addresses, answer.ttl))
    }
}

impl Resolver for DnsResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        Box::pin(self.resolve_inner(host))
    }
}

/// Lets a running proxy switch DNS servers atomically when the override changes.
/// Swapping discards the old resolver and therefore its cache.
pub struct SwappableResolver {
    inner: RwLock<Arc<dyn Resolver>>,
}

impl SwappableResolver {
    pub fn new(initial: Arc<dyn Resolver>) -> Self {
        Self { inner: RwLock::new(initial) }
    }

    pub fn swap(&self, next: Arc<dyn Resolver>) {
        *self.inner.write().unwrap() = next;
    }
}

impl Resolver for SwappableResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        let resolver = self.inner.read().unwrap().clone();
        Box::pin(async move { resolver.resolve(host).await })
    }
}

fn rand_u16() -> u16 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(Instant::now().elapsed().as_nanos() as u64);
    (hasher.finish() & 0xFFFF) as u16
}

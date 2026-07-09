//! Per-NIC proxy sessions: each session owns one bound ProxyServer, the effective DNS
//! setting, launched-browser bookkeeping and a last-error state. Sessions are keyed per
//! NIC — launching several browsers on one NIC reuses that NIC's session.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tokio::sync::watch;

use crate::dns::{DnsResolver, Resolver, SwappableResolver};
use crate::nic::NicInfo;
use crate::proxy::{ProxyEvent, ProxyServer};

#[derive(Debug, Clone)]
pub struct ConnectionErrorLogEntry {
    pub timestamp: SystemTime,
    pub nic_name: String,
    pub message: String,
}

/// A rolling, in-memory record of connection errors across all sessions. Runtime-only:
/// nothing here is persisted. Capped, oldest evicted first.
pub struct ConnectionErrorLog {
    capacity: usize,
    entries: Mutex<VecDeque<ConnectionErrorLogEntry>>,
    changed: watch::Sender<u64>,
}

impl ConnectionErrorLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Mutex::new(VecDeque::new()),
            changed: watch::channel(0).0,
        }
    }

    /// Snapshot of current entries, oldest first.
    pub fn entries(&self) -> Vec<ConnectionErrorLogEntry> {
        self.entries.lock().unwrap().iter().cloned().collect()
    }

    pub fn add(&self, nic_name: &str, message: &str) {
        {
            let mut entries = self.entries.lock().unwrap();
            entries.push_back(ConnectionErrorLogEntry {
                timestamp: SystemTime::now(),
                nic_name: nic_name.to_string(),
                message: message.to_string(),
            });
            while entries.len() > self.capacity {
                entries.pop_front();
            }
        }
        self.changed.send_modify(|v| *v += 1);
    }

    pub fn clear(&self) {
        self.entries.lock().unwrap().clear();
        self.changed.send_modify(|v| *v += 1);
    }

    /// A counter that increments whenever an entry is added or the log is cleared.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

impl Default for ConnectionErrorLog {
    fn default() -> Self {
        Self::new(200)
    }
}

/// One NIC's running proxy plus its DNS setting and launched-browser bookkeeping.
pub struct ProxySession {
    nic: NicInfo,
    server: ProxyServer,
    resolver: Arc<SwappableResolver>,
    dns_override: Mutex<Option<IpAddr>>,
    last_error: Mutex<Option<String>>,
    pids: Mutex<Vec<u32>>,
    changed: watch::Sender<u64>,
}

impl ProxySession {
    async fn start(
        nic: NicInfo,
        dns_override: Option<IpAddr>,
        error_log: Arc<ConnectionErrorLog>,
    ) -> std::io::Result<Arc<ProxySession>> {
        let resolver = Arc::new(SwappableResolver::new(build_resolver(&nic, dns_override)));
        let server =
            ProxyServer::start(nic.egress(), resolver.clone() as Arc<dyn Resolver>, None, None).await?;
        let session = Arc::new(ProxySession {
            nic,
            server,
            resolver,
            dns_override: Mutex::new(dns_override),
            last_error: Mutex::new(None),
            pids: Mutex::new(Vec::new()),
            changed: watch::channel(0).0,
        });

        let weak = Arc::downgrade(&session);
        session.server.on_event(move |event| {
            let Some(session) = weak.upgrade() else { return };
            match event {
                ProxyEvent::ConnectionError(message) => {
                    *session.last_error.lock().unwrap() = Some(message.clone());
                    error_log.add(&session.nic.name, message);
                    session.notify_changed();
                }
                ProxyEvent::ConnectionSucceeded => {
                    let mut last_error = session.last_error.lock().unwrap();
                    if last_error.is_some() {
                        *last_error = None;
                        drop(last_error);
                        session.notify_changed();
                    }
                }
                ProxyEvent::ActiveConnectionsChanged | ProxyEvent::ThroughputChanged => {
                    session.notify_changed();
                }
            }
        });
        Ok(session)
    }

    fn notify_changed(&self) {
        self.changed.send_modify(|v| *v += 1);
    }

    /// A counter that increments on any observable change: connections, DNS, PIDs, errors.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn nic(&self) -> &NicInfo {
        &self.nic
    }

    pub fn dns_override(&self) -> Option<IpAddr> {
        *self.dns_override.lock().unwrap()
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap().clone()
    }

    pub fn port(&self) -> u16 {
        self.server.port()
    }

    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    pub fn active_connections(&self) -> usize {
        self.server.active_connections()
    }

    pub fn total_bytes_sent(&self) -> u64 {
        self.server.total_bytes_sent()
    }

    pub fn total_bytes_received(&self) -> u64 {
        self.server.total_bytes_received()
    }

    pub fn sent_bytes_per_second(&self) -> f64 {
        self.server.sent_bytes_per_second()
    }

    pub fn received_bytes_per_second(&self) -> f64 {
        self.server.received_bytes_per_second()
    }

    pub fn launched_process_ids(&self) -> Vec<u32> {
        self.pids.lock().unwrap().clone()
    }

    /// Applies to new lookups (existing tunnels are unaffected) and discards the old cache.
    pub fn set_dns_override(&self, server: Option<IpAddr>) {
        *self.dns_override.lock().unwrap() = server;
        self.resolver.swap(build_resolver(&self.nic, server));
        self.notify_changed();
    }

    pub fn add_launched_process(&self, pid: u32) {
        self.pids.lock().unwrap().push(pid);
        self.notify_changed();
    }

    /// Tears down the listener and all active tunnels.
    pub async fn shutdown(&self) {
        self.server.shutdown().await;
    }
}

fn build_resolver(nic: &NicInfo, dns_override: Option<IpAddr>) -> Arc<dyn Resolver> {
    let servers: Vec<SocketAddr> = match dns_override {
        Some(server) => vec![SocketAddr::from((server, 53))],
        None => nic.dns_servers.iter().map(|&s| SocketAddr::from((s, 53))).collect(),
    };
    Arc::new(DnsResolver::new(nic.egress(), servers, None))
}

/// Registry of running sessions, keyed per NIC.
pub struct SessionManager {
    sessions: Mutex<HashMap<String, Arc<ProxySession>>>,
    error_log: Arc<ConnectionErrorLog>,
    sessions_changed: watch::Sender<u64>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            error_log: Arc::new(ConnectionErrorLog::default()),
            sessions_changed: watch::channel(0).0,
        }
    }

    /// Connection errors across every session, for the runtime lifetime of this manager.
    pub fn error_log(&self) -> &Arc<ConnectionErrorLog> {
        &self.error_log
    }

    /// A counter that increments when a session starts or stops.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.sessions_changed.subscribe()
    }

    pub fn sessions(&self) -> Vec<Arc<ProxySession>> {
        self.sessions.lock().unwrap().values().cloned().collect()
    }

    pub fn get_session(&self, nic_id: &str) -> Option<Arc<ProxySession>> {
        self.sessions.lock().unwrap().get(nic_id).cloned()
    }

    /// Returns the existing running session for `nic` or starts a new one.
    pub async fn get_or_start(
        &self,
        nic: &NicInfo,
        dns_override: Option<IpAddr>,
    ) -> std::io::Result<Arc<ProxySession>> {
        if let Some(existing) = self.get_session(&nic.id) {
            return Ok(existing);
        }
        let session = ProxySession::start(nic.clone(), dns_override, self.error_log.clone()).await?;
        let inserted = {
            let mut sessions = self.sessions.lock().unwrap();
            match sessions.get(&nic.id) {
                Some(raced) => Err(raced.clone()),
                None => {
                    sessions.insert(nic.id.clone(), session.clone());
                    Ok(session)
                }
            }
        };
        match inserted {
            Ok(session) => {
                self.sessions_changed.send_modify(|v| *v += 1);
                Ok(session)
            }
            Err(existing) => Ok(existing), // lost a start race; the new session drops and shuts down
        }
    }

    /// Stops and removes the session for `nic_id`. No-op for unknown ids.
    pub async fn stop(&self, nic_id: &str) {
        let removed = self.sessions.lock().unwrap().remove(nic_id);
        if let Some(session) = removed {
            session.shutdown().await;
            self.sessions_changed.send_modify(|v| *v += 1);
        }
    }

    /// Stops everything (hook to Quit and Ctrl+C).
    pub async fn shutdown(&self) {
        let sessions: Vec<Arc<ProxySession>> = {
            let mut map = self.sessions.lock().unwrap();
            map.drain().map(|(_, s)| s).collect()
        };
        for session in sessions {
            session.shutdown().await;
        }
        self.sessions_changed.send_modify(|v| *v += 1);
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

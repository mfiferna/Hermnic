#![allow(dead_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use hermnic_core::dns::resolver::{DnsError, ResolveFuture, Resolver};
use hermnic_core::nic::{NicInfo, NicKind};
use tokio::net::UdpSocket;

/// Builds a valid DNS response to `query` with one A record
/// (port of the C# DnsTestData.BuildResponse helper).
pub fn build_dns_response(query: &[u8], answer: IpAddr, ttl_seconds: u32) -> Vec<u8> {
    let mut buf = vec![
        query[0], query[1], // same transaction id
        0x81, 0x80, // QR=1 (response), RD, RA, rcode 0
        0x00, 0x01, // QDCOUNT 1
        0x00, 0x01, // ANCOUNT 1
        0x00, 0x00, 0x00, 0x00,
    ];
    buf.extend_from_slice(&query[12..]); // echo the question section
    buf.extend_from_slice(&[0xC0, 0x0C]); // answer name: pointer to offset 12
    match answer {
        IpAddr::V4(v4) => {
            buf.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // type A, class IN
            buf.extend_from_slice(&ttl_seconds.to_be_bytes());
            buf.extend_from_slice(&[0x00, 0x04]); // RDLENGTH 4
            buf.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            buf.extend_from_slice(&[0x00, 0x1C, 0x00, 0x01]); // type AAAA, class IN
            buf.extend_from_slice(&ttl_seconds.to_be_bytes());
            buf.extend_from_slice(&[0x00, 0x10]); // RDLENGTH 16
            buf.extend_from_slice(&v6.octets());
        }
    }
    buf
}

/// A fake DNS server on 127.0.0.1 (v4 UDP transport) that answers A and/or AAAA
/// queries with configured records and counts queries per type.
pub struct FakeDnsServer {
    pub addr: SocketAddr,
    pub a_queries: Arc<AtomicUsize>,
    pub aaaa_queries: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeDnsServer {
    pub async fn start(answer: Ipv4Addr, ttl_seconds: u32) -> FakeDnsServer {
        Self::start_dual(Some(answer), None, ttl_seconds).await
    }

    pub async fn start_dual(
        v4: Option<Ipv4Addr>,
        v6: Option<std::net::Ipv6Addr>,
        ttl_seconds: u32,
    ) -> FakeDnsServer {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = socket.local_addr().unwrap();
        let a_queries = Arc::new(AtomicUsize::new(0));
        let aaaa_queries = Arc::new(AtomicUsize::new(0));
        let a_counter = a_queries.clone();
        let aaaa_counter = aaaa_queries.clone();
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            loop {
                let Ok((len, from)) = socket.recv_from(&mut buf).await else { break };
                // QTYPE is the 4th-from-last..3rd-from-last byte of the query.
                let qtype = (buf[len - 4] as u16) << 8 | buf[len - 3] as u16;
                let answer: Option<IpAddr> = match qtype {
                    1 => {
                        a_counter.fetch_add(1, Ordering::SeqCst);
                        v4.map(IpAddr::V4)
                    }
                    28 => {
                        aaaa_counter.fetch_add(1, Ordering::SeqCst);
                        v6.map(IpAddr::V6)
                    }
                    _ => None,
                };
                let response = match answer {
                    Some(answer) => build_dns_response(&buf[..len], answer, ttl_seconds),
                    None => build_empty_response(&buf[..len]), // NOERROR, zero answers
                };
                let _ = socket.send_to(&response, from).await;
            }
        });
        FakeDnsServer { addr, a_queries, aaaa_queries, task }
    }

    pub fn query_count(&self) -> usize {
        self.a_queries.load(Ordering::SeqCst) + self.aaaa_queries.load(Ordering::SeqCst)
    }
}

/// A NOERROR response with an empty answer section.
pub fn build_empty_response(query: &[u8]) -> Vec<u8> {
    let mut buf = vec![
        query[0], query[1],
        0x81, 0x80,
        0x00, 0x01, // QDCOUNT 1
        0x00, 0x00, // ANCOUNT 0
        0x00, 0x00, 0x00, 0x00,
    ];
    buf.extend_from_slice(&query[12..]);
    buf
}

impl Drop for FakeDnsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A UDP socket that receives queries but never responds (for timeout tests).
pub struct SilentDnsServer {
    pub addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl SilentDnsServer {
    pub async fn start() -> SilentDnsServer {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = socket.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            while socket.recv_from(&mut buf).await.is_ok() {}
        });
        SilentDnsServer { addr, task }
    }
}

impl Drop for SilentDnsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A resolver stub returning a fixed address for any host.
pub struct FixedResolver(pub Ipv4Addr);

impl Resolver for FixedResolver {
    fn resolve<'a>(&'a self, _host: &'a str) -> ResolveFuture<'a> {
        let addr = self.0;
        Box::pin(async move { Ok(vec![IpAddr::V4(addr)]) })
    }
}

/// A resolver stub returning a fixed ordered candidate list for any host.
pub struct MultiResolver(pub Vec<IpAddr>);

impl Resolver for MultiResolver {
    fn resolve<'a>(&'a self, _host: &'a str) -> ResolveFuture<'a> {
        let addrs = self.0.clone();
        Box::pin(async move { Ok(addrs) })
    }
}

/// A resolver stub that always fails.
pub struct FailingResolver(pub String);

impl Resolver for FailingResolver {
    fn resolve<'a>(&'a self, host: &'a str) -> ResolveFuture<'a> {
        let reason = self.0.clone();
        let host = host.to_string();
        Box::pin(async move { Err(DnsError::Resolution { host, reason }) })
    }
}

/// A fake NIC bound to loopback so sessions can actually run in tests.
pub fn fake_nic(id: &str) -> NicInfo {
    NicInfo {
        id: id.to_string(),
        name: format!("Fake {id}"),
        description: "test adapter".to_string(),
        ipv4_address: Ipv4Addr::LOCALHOST,
        ipv6_address: None,
        dns_servers: vec![],
        kind: NicKind::Ethernet,
    }
}

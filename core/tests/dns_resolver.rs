mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use hermnic_core::dns::resolver::{DnsResolver, Resolver};
use common::{build_dns_response, FakeDnsServer, SilentDnsServer};
use tokio::net::UdpSocket;

const SHORT_TIMEOUT: Option<Duration> = Some(Duration::from_millis(300));

#[tokio::test]
async fn resolves_ipv4_literal_without_any_server() {
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![], SHORT_TIMEOUT);
    let addrs = resolver.resolve("192.168.1.10").await.unwrap();
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))], addrs);
}

#[tokio::test]
async fn resolves_hostname_via_udp_server() {
    let server = FakeDnsServer::start(Ipv4Addr::new(93, 184, 216, 34), 60).await;
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![server.addr], SHORT_TIMEOUT);
    let addrs = resolver.resolve("example.com").await.unwrap();
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))], addrs);
    assert_eq!(1, server.query_count());
}

#[tokio::test]
async fn caches_answers_within_ttl() {
    let server = FakeDnsServer::start(Ipv4Addr::new(1, 2, 3, 4), 300).await;
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![server.addr], SHORT_TIMEOUT);
    resolver.resolve("cached.example").await.unwrap();
    resolver.resolve("cached.example").await.unwrap();
    resolver.resolve("CACHED.example").await.unwrap(); // cache key is case-insensitive
    assert_eq!(1, server.query_count());
}

#[tokio::test]
async fn does_not_cache_zero_ttl_answers() {
    let server = FakeDnsServer::start(Ipv4Addr::new(1, 2, 3, 4), 0).await;
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![server.addr], SHORT_TIMEOUT);
    resolver.resolve("volatile.example").await.unwrap();
    resolver.resolve("volatile.example").await.unwrap();
    assert_eq!(2, server.query_count());
}

#[tokio::test]
async fn flush_cache_forces_a_new_query() {
    let server = FakeDnsServer::start(Ipv4Addr::new(1, 2, 3, 4), 300).await;
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![server.addr], SHORT_TIMEOUT);
    resolver.resolve("host.example").await.unwrap();
    resolver.flush_cache();
    resolver.resolve("host.example").await.unwrap();
    assert_eq!(2, server.query_count());
}

#[tokio::test]
async fn falls_back_to_second_server_when_first_times_out() {
    let dead = SilentDnsServer::start().await;
    let live = FakeDnsServer::start(Ipv4Addr::new(5, 6, 7, 8), 60).await;
    let resolver =
        DnsResolver::new(Ipv4Addr::LOCALHOST, vec![dead.addr, live.addr], SHORT_TIMEOUT);
    let addrs = resolver.resolve("fallback.example").await.unwrap();
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(5, 6, 7, 8))], addrs);
}

#[tokio::test]
async fn reports_missing_server_configuration() {
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![], SHORT_TIMEOUT);
    let err = resolver.resolve("nowhere.example").await.unwrap_err();
    assert!(
        err.to_string().contains("no DNS servers configured for this NIC (set a DNS override)"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn reports_timeout_when_all_servers_stay_silent() {
    let dead1 = SilentDnsServer::start().await;
    let dead2 = SilentDnsServer::start().await;
    let resolver =
        DnsResolver::new(Ipv4Addr::LOCALHOST, vec![dead1.addr, dead2.addr], SHORT_TIMEOUT);
    let err = resolver.resolve("silent.example").await.unwrap_err();
    assert!(
        err.to_string().contains("timed out waiting for a response"),
        "unexpected error: {err}"
    );
}

/// A spoofed reply from a different source address must never reach the resolver:
/// the resolver's socket is connect()ed to the real server, so the OS drops it.
#[tokio::test]
async fn ignores_forged_response_from_other_source() {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let server_addr = server.local_addr().unwrap();
    let attacker = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();

    let task = tokio::spawn(async move {
        let mut buf = [0u8; 512];
        let (len, client) = server.recv_from(&mut buf).await.unwrap();
        // Attacker races in first with a forged answer (even with the right id),
        // but from a different source port.
        let forged = build_dns_response(&buf[..len], IpAddr::V4(Ipv4Addr::new(6, 6, 6, 6)), 60);
        attacker.send_to(&forged, client).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let genuine = build_dns_response(&buf[..len], IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)), 60);
        server.send_to(&genuine, client).await.unwrap();
    });

    let resolver = DnsResolver::new(
        Ipv4Addr::LOCALHOST,
        vec![server_addr],
        Some(Duration::from_secs(2)),
    );
    let addrs = resolver.resolve("target.example").await.unwrap();
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9))], addrs);
    task.await.unwrap();
}

/// Swapping the resolver behind a SwappableResolver changes which server answers
/// and discards the old cache.
#[tokio::test]
async fn swappable_resolver_switches_backends() {
    use hermnic_core::dns::resolver::SwappableResolver;

    let first = FakeDnsServer::start(Ipv4Addr::new(1, 1, 1, 1), 300).await;
    let second = FakeDnsServer::start(Ipv4Addr::new(2, 2, 2, 2), 300).await;

    let swappable = SwappableResolver::new(Arc::new(DnsResolver::new(
        Ipv4Addr::LOCALHOST,
        vec![first.addr],
        SHORT_TIMEOUT,
    )));
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))], swappable.resolve("host.example").await.unwrap());

    swappable.swap(Arc::new(DnsResolver::new(
        Ipv4Addr::LOCALHOST,
        vec![second.addr],
        SHORT_TIMEOUT,
    )));
    // Cache lived in the old resolver, so this must hit the new server.
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2))], swappable.resolve("host.example").await.unwrap());
    assert_eq!(1, first.query_count());
    assert_eq!(1, second.query_count());
}

/// Linux only: the DNS UDP socket pinned to "lo" must still reach a loopback server.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn resolves_with_device_pinned_to_loopback() {
    use hermnic_core::nic::Egress;

    let server = FakeDnsServer::start(Ipv4Addr::new(10, 0, 0, 42), 60).await;
    let egress = Egress { address: Ipv4Addr::LOCALHOST, address_v6: None, device: Some("lo".to_string()) };
    let resolver = DnsResolver::new(egress, vec![server.addr], SHORT_TIMEOUT);
    let addrs = resolver.resolve("pinned.example").await.unwrap();
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 42))], addrs);
}

fn dual_egress() -> hermnic_core::nic::Egress {
    hermnic_core::nic::Egress {
        address: Ipv4Addr::LOCALHOST,
        // Any v6 address enables AAAA queries; DNS transport here is still v4 UDP.
        address_v6: Some(Ipv6Addr::LOCALHOST),
        device: None,
    }
}

#[tokio::test]
async fn dual_stack_returns_v6_candidates_first() {
    let v6: Ipv6Addr = "2001:db8::42".parse().unwrap();
    let server = FakeDnsServer::start_dual(Some(Ipv4Addr::new(1, 2, 3, 4)), Some(v6), 60).await;
    let resolver = DnsResolver::new(dual_egress(), vec![server.addr], SHORT_TIMEOUT);
    let addrs = resolver.resolve("dual.example").await.unwrap();
    assert_eq!(vec![IpAddr::V6(v6), IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))], addrs);
    assert_eq!(1, server.a_queries.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(1, server.aaaa_queries.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn aaaa_is_not_queried_without_a_v6_source() {
    let server =
        FakeDnsServer::start_dual(Some(Ipv4Addr::new(1, 2, 3, 4)), Some("2001:db8::1".parse().unwrap()), 60).await;
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![server.addr], SHORT_TIMEOUT);
    let addrs = resolver.resolve("v4only.example").await.unwrap();
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))], addrs);
    assert_eq!(0, server.aaaa_queries.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn v4_answer_alone_still_succeeds_in_dual_stack_mode() {
    // AAAA gets an empty NOERROR answer; A succeeds. The resolve must not fail.
    let server = FakeDnsServer::start_dual(Some(Ipv4Addr::new(7, 7, 7, 7)), None, 60).await;
    let resolver = DnsResolver::new(dual_egress(), vec![server.addr], SHORT_TIMEOUT);
    let addrs = resolver.resolve("v4answer.example").await.unwrap();
    assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(7, 7, 7, 7))], addrs);
}

#[tokio::test]
async fn ipv6_literal_passes_through() {
    let resolver = DnsResolver::new(Ipv4Addr::LOCALHOST, vec![], SHORT_TIMEOUT);
    let addrs = resolver.resolve("2001:db8::9").await.unwrap();
    assert_eq!(vec![IpAddr::V6("2001:db8::9".parse::<Ipv6Addr>().unwrap())], addrs);
}

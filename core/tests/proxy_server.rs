mod common;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermnic_core::proxy::{ProxyEvent, ProxyServer};
use common::{FailingResolver, FixedResolver, MultiResolver};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CONNECT_TIMEOUT: Option<Duration> = Some(Duration::from_secs(2));

struct RecordedEvents {
    errors: Arc<Mutex<Vec<String>>>,
    successes: Arc<Mutex<usize>>,
}

fn record_events(server: &ProxyServer) -> RecordedEvents {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let successes = Arc::new(Mutex::new(0usize));
    let e = errors.clone();
    let s = successes.clone();
    server.on_event(move |event| match event {
        ProxyEvent::ConnectionError(message) => e.lock().unwrap().push(message.clone()),
        ProxyEvent::ConnectionSucceeded => *s.lock().unwrap() += 1,
        _ => {}
    });
    RecordedEvents { errors, successes }
}

async fn start_proxy(resolver: impl hermnic_core::dns::Resolver + 'static) -> ProxyServer {
    ProxyServer::start(Ipv4Addr::LOCALHOST, Arc::new(resolver), CONNECT_TIMEOUT, None)
        .await
        .unwrap()
}

async fn read_until_close(stream: &mut TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => out.extend_from_slice(&buf[..n]),
            Ok(Err(_)) => break,
        }
    }
    out
}

/// Origin that records the request head+body it receives and replies with a
/// fixed HTTP response, then closes.
async fn start_recording_origin(response: &'static str) -> (u16, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let sink = sink.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                // Read one chunk-burst: for these tests the client sends the whole
                // request in one go, so read until the response is due.
                let mut got = Vec::new();
                loop {
                    match tokio::time::timeout(Duration::from_millis(300), stream.read(&mut buf)).await
                    {
                        Ok(Ok(0)) | Err(_) => break,
                        Ok(Ok(n)) => got.extend_from_slice(&buf[..n]),
                        Ok(Err(_)) => break,
                    }
                }
                sink.lock().unwrap().extend_from_slice(&got);
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (port, received)
}

#[tokio::test]
async fn forwards_plain_http_request_rewritten_to_origin_form() {
    let (origin_port, received) =
        start_recording_origin("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello").await;
    let proxy = start_proxy(FixedResolver(Ipv4Addr::LOCALHOST)).await;

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    let request = format!(
        "GET http://upstream.example:{origin_port}/hello?x=1 HTTP/1.1\r\nHost: upstream.example:{origin_port}\r\nProxy-Connection: keep-alive\r\nX-Test: yes\r\n\r\n"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();

    assert!(response.starts_with("HTTP/1.1 200 OK"), "response: {response}");
    assert!(response.ends_with("hello"), "response: {response}");

    let head = String::from_utf8(received.lock().unwrap().clone()).unwrap();
    assert!(head.starts_with("GET /hello?x=1 HTTP/1.1\r\n"), "origin got: {head}");
    assert!(!head.contains("Proxy-Connection"), "origin got: {head}");
    assert!(head.contains("X-Test: yes"), "origin got: {head}");
    assert!(head.contains("Connection: close"), "origin got: {head}");
    // Note: byte totals are counted in the tunnel pump; for plain HTTP the request
    // head is consumed before pumping, so only the response direction registers.
    assert!(proxy.total_bytes_received() > 0);
}

#[tokio::test]
async fn forwards_post_body_after_rewritten_head() {
    let (origin_port, received) =
        start_recording_origin("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await;
    let proxy = start_proxy(FixedResolver(Ipv4Addr::LOCALHOST)).await;

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    let body = "name=marek&lang=cs";
    let request = format!(
        "POST http://upstream.example:{origin_port}/submit HTTP/1.1\r\nHost: upstream.example\r\nContent-Length: {}\r\nContent-Type: application/x-www-form-urlencoded\r\n\r\n{body}",
        body.len()
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();
    assert!(response.starts_with("HTTP/1.1 204"), "response: {response}");

    let origin_got = String::from_utf8(received.lock().unwrap().clone()).unwrap();
    assert!(origin_got.starts_with("POST /submit HTTP/1.1\r\n"), "origin got: {origin_got}");
    assert!(origin_got.ends_with(body), "origin got: {origin_got}");
}

#[tokio::test]
async fn connect_establishes_a_bidirectional_tunnel() {
    // Ping/pong echo peer: reads 4 bytes, answers "pong".
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let target_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(b"ping", &buf);
        stream.write_all(b"pong").await.unwrap();
    });

    let proxy = start_proxy(FixedResolver(Ipv4Addr::LOCALHOST)).await;
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client
        .write_all(format!("CONNECT tunnel.example:{target_port} HTTP/1.1\r\nHost: tunnel.example:{target_port}\r\n\r\n").as_bytes())
        .await
        .unwrap();

    let mut buf = [0u8; 512];
    let n = client.read(&mut buf).await.unwrap();
    let established = String::from_utf8_lossy(&buf[..n]);
    assert!(
        established.starts_with("HTTP/1.1 200 Connection Established"),
        "got: {established}"
    );

    client.write_all(b"ping").await.unwrap();
    let mut pong = [0u8; 4];
    client.read_exact(&mut pong).await.unwrap();
    assert_eq!(b"pong", &pong);
    assert_eq!(1, *events.successes.lock().unwrap());
    assert!(events.errors.lock().unwrap().is_empty());
}

#[tokio::test]
async fn connect_to_dead_port_returns_502_and_reports_error() {
    // Bind and drop a listener so the port is (very likely) closed.
    let dead_port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        listener.local_addr().unwrap().port()
    };

    let proxy = start_proxy(FixedResolver(Ipv4Addr::LOCALHOST)).await;
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client
        .write_all(format!("CONNECT dead.example:{dead_port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();
    assert!(response.starts_with("HTTP/1.1 502 Bad Gateway"), "got: {response}");
    assert!(response.contains("Connect failed:"), "got: {response}");

    let errors = events.errors.lock().unwrap();
    assert_eq!(1, errors.len());
    assert!(errors[0].starts_with("connect dead.example:"), "got: {}", errors[0]);
}

#[tokio::test]
async fn dns_failure_returns_502_and_reports_error() {
    let proxy = start_proxy(FailingResolver("NXDOMAIN".into())).await;
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client
        .write_all(b"CONNECT missing.example:443 HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();
    assert!(response.starts_with("HTTP/1.1 502 Bad Gateway"), "got: {response}");
    assert!(response.contains("DNS resolution failed:"), "got: {response}");

    let errors = events.errors.lock().unwrap();
    assert_eq!(1, errors.len());
    assert!(errors[0].starts_with("DNS:"), "got: {}", errors[0]);
}

#[tokio::test]
async fn dns_sinkhole_returns_502_without_error_event() {
    let proxy = start_proxy(FixedResolver(Ipv4Addr::UNSPECIFIED)).await;
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client
        .write_all(b"CONNECT ads.example:443 HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();
    assert!(response.starts_with("HTTP/1.1 502 Bad Gateway"), "got: {response}");
    assert!(response.contains("resolved to 0.0.0.0 (blocked by DNS)"), "got: {response}");

    // The sinkhole is DNS blocking working as intended - not a proxy error.
    assert!(events.errors.lock().unwrap().is_empty());
}

#[tokio::test]
async fn malformed_request_returns_400_and_reports_error() {
    let proxy = start_proxy(FixedResolver(Ipv4Addr::LOCALHOST)).await;
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client.write_all(b"NOT A REQUEST AT ALL\r\n\r\n").await.unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();
    assert!(response.starts_with("HTTP/1.1 400 Bad Request"), "got: {response}");

    let errors = events.errors.lock().unwrap();
    assert_eq!(1, errors.len());
    assert!(errors[0].starts_with("bad request:"), "got: {}", errors[0]);
}

#[tokio::test]
async fn oversized_head_returns_431() {
    let proxy = start_proxy(FixedResolver(Ipv4Addr::LOCALHOST)).await;
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    let huge = format!(
        "GET http://big.example/ HTTP/1.1\r\nX-Padding: {}\r\n\r\n",
        "a".repeat(40 * 1024)
    );
    client.write_all(huge.as_bytes()).await.unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();
    assert!(
        response.starts_with("HTTP/1.1 431 Request Header Fields Too Large"),
        "got: {response}"
    );
    let errors = events.errors.lock().unwrap();
    assert_eq!(vec!["request head exceeded 32 KiB".to_string()], *errors);
}

#[tokio::test]
async fn shutdown_closes_the_listening_port() {
    let proxy = start_proxy(FixedResolver(Ipv4Addr::LOCALHOST)).await;
    let port = proxy.port();
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_ok());
    proxy.shutdown().await;
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_err());
}

/// Linux only: with SO_BINDTODEVICE("lo") set on the outbound socket, a CONNECT
/// tunnel to a loopback target must still work end-to-end. This exercises the real
/// setsockopt path (unprivileged since kernel 5.7).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn connect_works_with_device_pinned_to_loopback() {
    use hermnic_core::nic::Egress;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let target_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await.unwrap();
        stream.write_all(&buf).await.unwrap();
    });

    let egress = Egress { address: Ipv4Addr::LOCALHOST, address_v6: None, device: Some("lo".to_string()) };
    let proxy = ProxyServer::start(egress, Arc::new(FixedResolver(Ipv4Addr::LOCALHOST)), CONNECT_TIMEOUT, None)
        .await
        .unwrap();

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client
        .write_all(format!("CONNECT 127.0.0.1:{target_port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut buf = [0u8; 128];
    let n = client.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"));
    client.write_all(b"lo!!").await.unwrap();
    let mut echoed = [0u8; 4];
    client.read_exact(&mut echoed).await.unwrap();
    assert_eq!(b"lo!!", &echoed);
}

/// The resolver hands back a v6 candidate first. In an environment (or on a network)
/// without a working IPv6 stack, socket creation/connect fails immediately and the
/// proxy must fall through to the v4 candidate within the same connect budget.
#[tokio::test]
async fn falls_back_to_v4_when_v6_candidate_is_unusable() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let target_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await.unwrap();
        stream.write_all(b"pong").await.unwrap();
    });

    let candidates = vec![
        IpAddr::V6("2001:db8::1".parse().unwrap()),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    ];
    let proxy = ProxyServer::start(
        Ipv4Addr::LOCALHOST,
        Arc::new(MultiResolver(candidates)),
        CONNECT_TIMEOUT,
        None,
    )
    .await
    .unwrap();
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client
        .write_all(format!("CONNECT dual.example:{target_port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut buf = [0u8; 128];
    let n = client.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"));
    client.write_all(b"ping").await.unwrap();
    let mut pong = [0u8; 4];
    client.read_exact(&mut pong).await.unwrap();
    assert_eq!(b"pong", &pong);
    assert_eq!(1, *events.successes.lock().unwrap());
}

/// AAAA sinkholed to :: alongside A sinkholed to 0.0.0.0 — the block message and
/// no-error-event behavior must hold for the all-v6/mixed case too.
#[tokio::test]
async fn dns_sinkhole_v6_returns_502_without_error_event() {
    let candidates = vec![
        IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    ];
    let proxy = ProxyServer::start(
        Ipv4Addr::LOCALHOST,
        Arc::new(MultiResolver(candidates)),
        CONNECT_TIMEOUT,
        None,
    )
    .await
    .unwrap();
    let events = record_events(&proxy);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).await.unwrap();
    client.write_all(b"CONNECT ads.example:443 HTTP/1.1\r\n\r\n").await.unwrap();
    let response = String::from_utf8(read_until_close(&mut client).await).unwrap();
    assert!(response.starts_with("HTTP/1.1 502 Bad Gateway"), "got: {response}");
    assert!(response.contains("(blocked by DNS)"), "got: {response}");
    assert!(events.errors.lock().unwrap().is_empty());
}

mod common;

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use hermnic_core::session::SessionManager;
use common::fake_nic;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[tokio::test]
async fn get_or_start_reuses_the_running_session() {
    let manager = SessionManager::new();
    let nic = fake_nic("nic-a");
    let first = manager.get_or_start(&nic, None).await.unwrap();
    let second = manager.get_or_start(&nic, None).await.unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(first.port(), second.port());
    manager.shutdown().await;
}

#[tokio::test]
async fn distinct_nics_get_distinct_ports() {
    let manager = SessionManager::new();
    let a = manager.get_or_start(&fake_nic("nic-a"), None).await.unwrap();
    let b = manager.get_or_start(&fake_nic("nic-b"), None).await.unwrap();
    assert_ne!(a.port(), b.port());
    assert_eq!(2, manager.sessions().len());
    manager.shutdown().await;
}

#[tokio::test]
async fn stop_closes_the_port_and_removes_the_session() {
    let manager = SessionManager::new();
    let nic = fake_nic("nic-a");
    let session = manager.get_or_start(&nic, None).await.unwrap();
    let port = session.port();
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_ok());

    manager.stop(&nic.id).await;
    assert!(manager.get_session(&nic.id).is_none());
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_err());
}

#[tokio::test]
async fn proxy_url_reflects_the_bound_port() {
    let manager = SessionManager::new();
    let session = manager.get_or_start(&fake_nic("nic-a"), None).await.unwrap();
    assert_eq!(format!("http://127.0.0.1:{}", session.port()), session.proxy_url());
    manager.shutdown().await;
}

#[tokio::test]
async fn dns_override_change_raises_changed() {
    let manager = SessionManager::new();
    let session = manager.get_or_start(&fake_nic("nic-a"), None).await.unwrap();
    let mut changed = session.subscribe();
    let before = *changed.borrow_and_update();

    session.set_dns_override(Some(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
    assert_eq!(Some(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))), session.dns_override());
    changed.changed().await.unwrap();
    assert!(*changed.borrow() > before);
    manager.shutdown().await;
}

#[tokio::test]
async fn tracks_launched_process_ids() {
    let manager = SessionManager::new();
    let session = manager.get_or_start(&fake_nic("nic-a"), None).await.unwrap();
    session.add_launched_process(1234);
    session.add_launched_process(5678);
    assert_eq!(vec![1234, 5678], session.launched_process_ids());
    manager.shutdown().await;
}

#[tokio::test]
async fn connection_error_sets_last_error_and_logs_it() {
    let manager = SessionManager::new();
    let session = manager.get_or_start(&fake_nic("nic-a"), None).await.unwrap();
    assert!(session.last_error().is_none());

    // Malformed request produces a "bad request:" connection error.
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, session.port())).await.unwrap();
    client.write_all(b"GARBAGE\r\n\r\n").await.unwrap();
    let mut sink = Vec::new();
    let _ = client.read_to_end(&mut sink).await;

    wait_until(|| session.last_error().is_some()).await;
    assert!(session.last_error().unwrap().starts_with("bad request:"));

    let entries = manager.error_log().entries();
    assert_eq!(1, entries.len());
    assert_eq!(session.nic().name, entries[0].nic_name);
    assert!(entries[0].message.starts_with("bad request:"));
    manager.shutdown().await;
}

#[tokio::test]
async fn successful_connection_clears_last_error_and_counts_bytes() {
    let manager = SessionManager::new();
    let session = manager.get_or_start(&fake_nic("nic-a"), None).await.unwrap();

    // First, provoke an error.
    let mut bad = TcpStream::connect((Ipv4Addr::LOCALHOST, session.port())).await.unwrap();
    bad.write_all(b"GARBAGE\r\n\r\n").await.unwrap();
    let mut sink = Vec::new();
    let _ = bad.read_to_end(&mut sink).await;
    wait_until(|| session.last_error().is_some()).await;

    // Then tunnel successfully through CONNECT to a local echo peer.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let target_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await.unwrap();
        stream.write_all(&buf).await.unwrap();
    });

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, session.port())).await.unwrap();
    client
        .write_all(format!("CONNECT 127.0.0.1:{target_port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut buf = [0u8; 512];
    let n = client.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"));
    client.write_all(b"echo").await.unwrap();
    let mut echoed = [0u8; 4];
    client.read_exact(&mut echoed).await.unwrap();
    drop(client);

    wait_until(|| session.last_error().is_none()).await;
    wait_until(|| session.total_bytes_sent() >= 4 && session.total_bytes_received() >= 4).await;
    manager.shutdown().await;
}

#[tokio::test]
async fn error_log_clear_empties_entries() {
    let manager = SessionManager::new();
    manager.error_log().add("nic", "boom");
    assert_eq!(1, manager.error_log().entries().len());
    manager.error_log().clear();
    assert!(manager.error_log().entries().is_empty());
}

#[tokio::test]
async fn error_log_keeps_only_the_newest_200_entries() {
    let manager = SessionManager::new();
    for i in 0..250 {
        manager.error_log().add("nic", &format!("error {i}"));
    }
    let entries = manager.error_log().entries();
    assert_eq!(200, entries.len());
    assert_eq!("error 50", entries.first().unwrap().message);
    assert_eq!("error 249", entries.last().unwrap().message);
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    for _ in 0..100 {
        if predicate() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition not reached within 2s");
}

#![allow(missing_docs)]

pub mod common;

use common::{read_from_server, send_to_server};
use libunftp::ServerBuilder;
use std::ops::RangeInclusive;
use tokio::net::{TcpListener, TcpStream};
use unftp_sbe_fs::Filesystem;

// Pooled mode needs at least two configured ports for its reservation logic.
// Find an available pair at runtime so parallel test runs do not share a fixed range.
async fn available_pooled_ports() -> (RangeInclusive<u16>, [TcpListener; 2]) {
    for _ in 0..10 {
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = first.local_addr().unwrap().port();
        let Some(next) = port.checked_add(1) else { continue };
        if let Ok(second) = TcpListener::bind(("127.0.0.1", next)).await {
            return (port..=next, [first, second]);
        }
    }
    panic!("Could not find adjacent free passive ports");
}

async fn features(control: &TcpStream) -> String {
    let mut reply = [0_u8; 1024];
    send_to_server("FEAT\r\n", control).await;
    let mut features = String::new();
    while !features.contains("211 END\r\n") {
        features.push_str(read_from_server(&mut reply, control).await);
    }
    features
}

#[tokio::test(flavor = "current_thread")]
async fn feat_lists_epsv_in_legacy_passive_mode() {
    let server = common::TestServer::start().await;
    let control = server.connect().await;
    let mut reply = [0_u8; 1024];
    assert!(read_from_server(&mut reply, &control).await.starts_with("220 "));

    let features = features(&control).await;
    assert!(features.contains(" EPSV\r\n"), "FEAT response: {features}");
}

#[tokio::test(flavor = "current_thread")]
async fn feat_omits_epsv_in_pooled_listener_mode() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (passive_ports, reserved_listeners) = available_pooled_ports().await;
    // Connect while the candidate data ports are held so the client does not
    // claim one of them as its ephemeral source port.
    let control = TcpStream::connect(addr).await.unwrap();
    let root = common::TempRoot::new();
    let storage_root = root.0.clone();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(storage_root.clone()).unwrap()))
        .passive_ports(passive_ports)
        .pooled_listener_mode()
        .build()
        .unwrap();
    drop(reserved_listeners);
    let task = tokio::spawn(async move { server.listen_with_listener(listener).await.unwrap() });
    let mut reply = [0_u8; 1024];
    assert!(read_from_server(&mut reply, &control).await.starts_with("220 "));

    let features = features(&control).await;
    assert!(!features.contains(" EPSV\r\n"), "FEAT response: {features}");

    send_to_server("USER anonymous\r\n", &control).await;
    assert!(read_from_server(&mut reply, &control).await.starts_with("331 "));
    send_to_server("PASS anonymous\r\n", &control).await;
    assert!(read_from_server(&mut reply, &control).await.starts_with("230 "));
    send_to_server("EPSV\r\n", &control).await;
    assert_eq!(read_from_server(&mut reply, &control).await, "502 EPSV not supported in this mode\r\n");
    send_to_server("PASV\r\n", &control).await;
    assert!(read_from_server(&mut reply, &control).await.starts_with("227 "));
    task.abort();
}

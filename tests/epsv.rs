#![allow(missing_docs)]

pub mod common;

use common::{read_from_server, send_to_server};
use libunftp::ServerBuilder;
use tokio::net::{TcpListener, TcpStream};
use unftp_sbe_fs::Filesystem;

// Pooled mode binds its passive listeners from a configured range. Keep this
// range small and apart from the ranges of the other pooled mode tests.
const POOLED_PASSIVE_PORTS: std::ops::RangeInclusive<u16> = 2210..=2211;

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
    let root = common::TempRoot::new();
    let storage_root = root.0.clone();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(storage_root.clone()).unwrap()))
        .passive_ports(POOLED_PASSIVE_PORTS)
        .pooled_listener_mode()
        .build()
        .unwrap();
    let task = tokio::spawn(async move { server.listen_with_listener(listener).await.unwrap() });
    let control = TcpStream::connect(addr).await.unwrap();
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
    task.abort();
}

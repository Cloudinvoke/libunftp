#![allow(missing_docs)]

use libunftp::ServerBuilder;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use unftp_sbe_fs::Filesystem;

const PORT: u16 = 2184;
const IPV6_PASSIVE_PORTS: std::ops::RangeInclusive<u16> = 2190..=2190;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("libunftp-pooled-ipv6-pasv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Returns true when the host can bind and reach the IPv6 loopback address.
async fn ipv6_loopback_supported() -> bool {
    let Ok(listener) = TcpListener::bind(format!("[::1]:{PORT}")).await else {
        return false;
    };
    drop(listener);
    true
}

/// Sends a command and returns the reply, which is one line
async fn command(stream: &mut BufReader<TcpStream>, command: &str) -> String {
    stream.get_mut().write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
    reply(stream).await
}

async fn reply(stream: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_line(&mut line))
        .await
        .expect("no reply")
        .unwrap();
    line
}

#[tokio::test(flavor = "current_thread")]
async fn pasv_over_ipv6_control_connection_gets_an_error_reply_in_pooled_mode() {
    if !ipv6_loopback_supported().await {
        return;
    }

    let root = TempDir::new();
    let root_path = root.0.clone();

    let server = tokio::spawn(async move {
        let server = ServerBuilder::new(Box::new(move || Filesystem::new(root_path.clone()).unwrap()))
            .greeting("Welcome test")
            .passive_ports(IPV6_PASSIVE_PORTS)
            .pooled_listener_mode()
            .build()
            .unwrap();
        server.listen(format!("[::1]:{PORT}")).await.unwrap();
    });

    let mut stream = None;
    for _ in 0..50 {
        if let Ok(s) = TcpStream::connect(("::1", PORT)).await {
            stream = Some(s);
            break;
        }
        if server.is_finished() {
            panic!("server task failed before accepting connections: {:?}", server.await);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut stream = BufReader::new(stream.expect("server did not start within five seconds"));
    assert_eq!(reply(&mut stream).await, "220 Welcome test\r\n");

    let r = command(&mut stream, "USER anonymous").await;
    assert!(r.starts_with("331"), "unexpected USER reply: {r:?}");
    let r = command(&mut stream, "PASS anonymous").await;
    assert!(r.starts_with("230"), "unexpected PASS reply: {r:?}");

    // PASV cannot express an IPv6 address, so the server must refuse it with a 425 reply.
    let r = command(&mut stream, "PASV").await;
    assert!(r.starts_with("425"), "expected 425 for PASV over IPv6, got {r:?}");

    // The listener must survive the PASV request: a panic here would take it down with it.
    let second = TcpStream::connect(("::1", PORT)).await;
    assert!(
        second.is_ok(),
        "expected the server to still accept connections after PASV over IPv6: {second:?}"
    );
}

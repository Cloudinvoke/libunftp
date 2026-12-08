#![allow(missing_docs)]

use libunftp::ServerBuilder;
use libunftp::options::ActivePassiveMode;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use unftp_sbe_fs::Filesystem;

const LEGACY_PORT: u16 = 2182;
const POOLED_PORT: u16 = 2183;
const POOLED_PASSIVE_PORTS: std::ops::RangeInclusive<u16> = 2190..=2199;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("libunftp-passive-dual-stack-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Returns true when binding `[::]` accepts IPv4 connections by default.
/// Windows, BSDs, and Linux hosts with `net.ipv6.bindv6only=1` create
/// IPv6-only sockets, and IPv6-disabled hosts cannot bind `[::]` at all.
async fn dual_stack_supported() -> bool {
    let Ok(listener) = TcpListener::bind("[::]:0").await else {
        return false;
    };
    let port = listener.local_addr().unwrap().port();
    matches!(
        tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(("127.0.0.1", port))).await,
        Ok(Ok(_))
    )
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

/// Starts a dual-stack server on `port` and connects to it over IPv4, logging in as anonymous.
async fn connect_ipv4_client(port: u16, pooled: bool) -> (TempDir, BufReader<TcpStream>) {
    let root = TempDir::new();
    let root_path = root.0.clone();

    tokio::spawn(async move {
        let mut builder = ServerBuilder::new(Box::new(move || Filesystem::new(root_path.clone()).unwrap()))
            .greeting("Welcome test")
            .active_passive_mode(ActivePassiveMode::ActiveAndPassive);
        if pooled {
            builder = builder.passive_ports(POOLED_PASSIVE_PORTS).pooled_listener_mode();
        }
        builder.build().unwrap().listen(format!("[::]:{port}")).await.unwrap();
    });
    let mut stream = None;
    for _ in 0..50 {
        // Over IPv4: the server sees the client as ::ffff:127.0.0.1
        if let Ok(s) = TcpStream::connect(("127.0.0.1", port)).await {
            stream = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut stream = BufReader::new(stream.expect("server did not start"));
    assert_eq!(reply(&mut stream).await, "220 Welcome test\r\n");

    let r = command(&mut stream, "USER anonymous").await;
    assert!(r.starts_with("331"), "unexpected USER reply: {r:?}");
    let r = command(&mut stream, "PASS anonymous").await;
    assert!(r.starts_with("230"), "unexpected PASS reply: {r:?}");

    (root, stream)
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_passive_mode_works_for_an_ipv4_client_of_a_dual_stack_listener() {
    if !dual_stack_supported().await {
        return;
    }

    let (_root, mut stream) = connect_ipv4_client(LEGACY_PORT, false).await;

    let r = command(&mut stream, "PASV").await;
    assert!(r.starts_with("227 Entering Passive Mode (127,0,0,1,"), "unexpected PASV reply: {r:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn pooled_passive_mode_works_for_an_ipv4_client_of_a_dual_stack_listener() {
    if !dual_stack_supported().await {
        return;
    }

    let (_root, mut stream) = connect_ipv4_client(POOLED_PORT, true).await;

    let r = command(&mut stream, "PASV").await;
    assert!(r.starts_with("227 Entering Passive Mode (127,0,0,1,"), "unexpected PASV reply: {r:?}");
}

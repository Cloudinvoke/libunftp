#![cfg(feature = "proxy_protocol")]
#![allow(missing_docs)]

pub mod common;

use async_trait::async_trait;
use common::{read_from_server, send_to_server};
use lazy_static::lazy_static;
use libunftp::ServerBuilder;
use libunftp::options::ActivePassiveMode;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal};
use unftp_sbe_fs::Filesystem;

const ADDR: &str = "127.0.0.1:2172";
const EXTERNAL_CONTROL_PORT: u16 = 2121;
const CLIENT_IP: &str = "203.0.113.7";

lazy_static! {
    static ref SEEN_SOURCE_IPS: Arc<Mutex<Vec<IpAddr>>> = Arc::new(Mutex::new(Vec::new()));
}

/// Accepts every login and records the source IP it was given.
#[derive(Debug)]
struct RecordingAuthenticator;

#[async_trait]
impl Authenticator for RecordingAuthenticator {
    async fn authenticate(&self, username: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
        SEEN_SOURCE_IPS.lock().await.push(creds.source_ip);
        Ok(Principal {
            username: username.to_string(),
        })
    }
}

async fn run_in_proxy_protocol_mode() {
    let root = std::env::temp_dir();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
        .authenticator(Arc::new(RecordingAuthenticator))
        .greeting("Welcome test")
        .proxy_protocol_mode(EXTERNAL_CONTROL_PORT)
        .build()
        .unwrap();
    server.listen(ADDR).await.unwrap();
}

async fn connect() -> TcpStream {
    for _ in 0..10 {
        if let Ok(stream) = TcpStream::connect(ADDR).await {
            return stream;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    panic!("could not connect to {ADDR}");
}

#[tokio::test(flavor = "current_thread")]
async fn test_proxy_header_client_ip_reaches_auth_and_stat() {
    tokio::spawn(run_in_proxy_protocol_mode());

    let mut stream = connect().await;
    let header = format!("PROXY TCP4 {CLIENT_IP} 127.0.0.1 51234 {EXTERNAL_CONTROL_PORT}\r\n");
    stream.write_all(header.as_bytes()).await.unwrap();

    let mut buffer = vec![0_u8; 1024];
    assert_eq!(read_from_server(&mut buffer, &stream).await, "220 Welcome test\r\n");
    send_to_server("USER test\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "331 Password Required\r\n");
    send_to_server("PASS test\r\n", &stream).await;
    assert_eq!(read_from_server(&mut buffer, &stream).await, "230 User logged in, proceed\r\n");

    let expected: IpAddr = CLIENT_IP.parse().unwrap();
    assert_eq!(*SEEN_SOURCE_IPS.lock().await, vec![expected]);

    send_to_server("STAT\r\n", &stream).await;
    let mut reply = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !reply.contains("\r\n211 ") {
        let chunk = tokio::time::timeout_at(deadline, read_from_server(&mut buffer, &stream))
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for the end of the STAT reply: {reply}"));
        assert!(!chunk.is_empty(), "connection closed before the end of the STAT reply: {reply}");
        reply.push_str(chunk);
    }
    assert!(reply.contains(&format!("client addr: {CLIENT_IP}:51234\r\n")), "unexpected STAT reply: {reply}");
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("libunftp-proxy-active-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn read_line(stream: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_line(&mut line))
        .await
        .expect("timed out waiting for control reply")
        .unwrap();
    line
}

async fn send_command(stream: &mut BufReader<TcpStream>, cmd: &str) -> String {
    stream.get_mut().write_all(format!("{cmd}\r\n").as_bytes()).await.unwrap();
    read_line(stream).await
}

fn parse_pasv_port(reply: &str) -> u16 {
    let start = reply.find('(').expect("missing '(' in PASV reply") + 1;
    let end = reply.find(')').expect("missing ')' in PASV reply");
    let parts: Vec<u16> = reply[start..end].split(',').map(|s| s.parse().unwrap()).collect();
    assert_eq!(parts.len(), 6, "unexpected PASV reply: {reply:?}");
    parts[4] * 256 + parts[5]
}

#[tokio::test(flavor = "current_thread")]
async fn test_proxy_mode_active_and_passive_transfers_use_proxy_header_client_ip() {
    // Pick a server listen address whose socket peer IP differs from the IPv4 client address
    // advertised in the PROXY header so the test exercises proxy-IP != client-IP.
    let (server_addr, client_ip, foreign_ip, proxy_eprt) = if TcpListener::bind("[::1]:0").await.is_ok() {
        ("[::1]:2173", Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(127, 0, 0, 2), "EPRT |2|::1|51201|")
    } else if TcpListener::bind("127.0.0.2:0").await.is_ok() {
        (
            "127.0.0.1:2173",
            Ipv4Addr::new(127, 0, 0, 2),
            Ipv4Addr::new(127, 0, 0, 1),
            "EPRT |1|127.0.0.1|51201|",
        )
    } else {
        return;
    };

    let root = TempDir::new();
    std::fs::write(root.0.join("marker.txt"), b"ok").unwrap();
    let root_path = root.0.clone();

    let server_task = tokio::spawn(async move {
        let server = ServerBuilder::new(Box::new(move || Filesystem::new(root_path.clone()).unwrap()))
            .greeting("Welcome test")
            .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
            .passive_ports(50100..=50110)
            .proxy_protocol_mode(EXTERNAL_CONTROL_PORT)
            .build()
            .unwrap();
        server.listen(server_addr).await.unwrap();
    });

    let mut raw_stream = None;
    for _ in 0..50 {
        if let Ok(s) = TcpStream::connect(server_addr).await {
            raw_stream = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut raw_stream = raw_stream.expect("proxy-mode server did not start");
    let header = format!("PROXY TCP4 {client_ip} 127.0.0.1 51234 {EXTERNAL_CONTROL_PORT}\r\n");
    raw_stream.write_all(header.as_bytes()).await.unwrap();

    let mut control = BufReader::new(raw_stream);
    assert_eq!(read_line(&mut control).await, "220 Welcome test\r\n");
    assert!(send_command(&mut control, "USER anonymous").await.starts_with("331"));
    assert!(send_command(&mut control, "PASS anonymous").await.starts_with("230"));

    // A foreign IPv4 address or the proxy's own socket address must be refused.
    let [f1, f2, f3, f4] = foreign_ip.octets();
    assert_eq!(
        send_command(&mut control, &format!("PORT {f1},{f2},{f3},{f4},200,1")).await,
        "501 Illegal PORT command\r\n"
    );
    assert_eq!(send_command(&mut control, proxy_eprt).await, "501 Illegal EPRT address\r\n");

    // Active PORT transfer to the PROXY-header client IP must complete end to end.
    let client_listener = TcpListener::bind((client_ip, 0)).await.unwrap();
    let port = client_listener.local_addr().unwrap().port();
    let [c1, c2, c3, c4] = client_ip.octets();
    assert_eq!(
        send_command(&mut control, &format!("PORT {c1},{c2},{c3},{c4},{},{}", port / 256, port % 256)).await,
        "200 PORT command successful\r\n"
    );
    let (mut data, _) = tokio::time::timeout(Duration::from_secs(5), client_listener.accept())
        .await
        .expect("no active PORT data connection")
        .unwrap();
    assert!(send_command(&mut control, "NLST").await.starts_with("150"));
    let mut listing = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), data.read_to_end(&mut listing))
        .await
        .expect("PORT listing did not finish")
        .unwrap();
    assert!(
        String::from_utf8_lossy(&listing).contains("marker.txt"),
        "unexpected PORT NLST output: {:?}",
        String::from_utf8_lossy(&listing)
    );
    assert!(read_line(&mut control).await.starts_with("226"));

    // Active EPRT transfer to the PROXY-header client IP must also complete end to end.
    let client_listener = TcpListener::bind((client_ip, 0)).await.unwrap();
    let port = client_listener.local_addr().unwrap().port();
    assert_eq!(
        send_command(&mut control, &format!("EPRT |1|{client_ip}|{port}|")).await,
        "200 EPRT command successful\r\n"
    );
    let (mut data, _) = tokio::time::timeout(Duration::from_secs(5), client_listener.accept())
        .await
        .expect("no active EPRT data connection")
        .unwrap();
    assert!(send_command(&mut control, "NLST").await.starts_with("150"));
    let mut listing = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), data.read_to_end(&mut listing))
        .await
        .expect("EPRT listing did not finish")
        .unwrap();
    assert!(
        String::from_utf8_lossy(&listing).contains("marker.txt"),
        "unexpected EPRT NLST output: {:?}",
        String::from_utf8_lossy(&listing)
    );
    assert!(read_line(&mut control).await.starts_with("226"));

    // Passive PASV transfer through the proxy must still work when proxy IP != client IP.
    let pasv_reply = send_command(&mut control, "PASV").await;
    assert!(pasv_reply.starts_with("227 "), "unexpected PASV reply: {pasv_reply:?}");
    let pasv_port = parse_pasv_port(&pasv_reply);
    let mut pasv_data = TcpStream::connect(server_addr).await.unwrap();
    let data_header = format!("PROXY TCP4 {client_ip} 127.0.0.1 51235 {pasv_port}\r\n");
    pasv_data.write_all(data_header.as_bytes()).await.unwrap();
    assert!(send_command(&mut control, "NLST").await.starts_with("150"));
    let mut listing = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), pasv_data.read_to_end(&mut listing))
        .await
        .expect("PASV listing did not finish")
        .unwrap();
    assert!(
        String::from_utf8_lossy(&listing).contains("marker.txt"),
        "unexpected PASV NLST output: {:?}",
        String::from_utf8_lossy(&listing)
    );
    assert!(read_line(&mut control).await.starts_with("226"));

    server_task.abort();
}

#![allow(missing_docs)]

//! FTPS control channel upgrade via `AUTH TLS` (RFC 4217, section 4) and TLS session reuse.

use libunftp::ServerBuilder;
use libunftp::options::{ActivePassiveMode, FtpsSessionReuse, TlsFlags};
use rustls::client::Resumption;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use rustls::{ClientConfig, ClientConnection, RootCertStore, SupportedProtocolVersion};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use unftp_sbe_fs::Filesystem;

const CERTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/server.pem");
const KEY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/server.key");
const CA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/ca.pem");

/// How many control connections each test upgrades.
const SESSIONS: usize = 50;

async fn start_server(addr: &'static str) {
    let root = std::env::temp_dir();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
        .greeting("Welcome test")
        .ftps(CERTS, KEY)
        .build()
        .unwrap();
    tokio::spawn(server.listen(addr));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the FTPS test server did not start on {addr}");
}

fn client_config() -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(CA).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth())
}

/// Reads one reply line, one byte at a time so that nothing after the line is consumed.
fn read_line(stream: &mut impl Read) -> std::io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    while !line.ends_with(b"\r\n") {
        if stream.read(&mut byte)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        line.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// Upgrades one control connection with `AUTH TLS` and sends a command over TLS.
///
/// The client sends its TLS ClientHello as soon as it has read the 234 reply, or, when
/// `pipelined` is set, in the same write as the `AUTH TLS` command.
fn upgrade_session(addr: &str, config: &Arc<ClientConfig>, pipelined: bool) -> Result<(), String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    let greeting = read_line(&mut stream).map_err(|e| format!("greeting: {e}"))?;
    if !greeting.starts_with("220") {
        return Err(format!("greeting: {greeting:?}"));
    }

    let mut tls = ClientConnection::new(config.clone(), ServerName::try_from("localhost").unwrap()).map_err(|e| e.to_string())?;
    let mut client_hello = Vec::new();
    tls.write_tls(&mut client_hello).map_err(|e| e.to_string())?;

    let reply = if pipelined {
        stream
            .write_all(&[b"AUTH TLS\r\n".as_slice(), &client_hello].concat())
            .map_err(|e| e.to_string())?;
        read_line(&mut stream).map_err(|e| format!("AUTH reply: {e}"))?
    } else {
        stream.write_all(b"AUTH TLS\r\n").map_err(|e| e.to_string())?;
        let reply = read_line(&mut stream).map_err(|e| format!("AUTH reply: {e}"))?;
        stream.write_all(&client_hello).map_err(|e| e.to_string())?;
        reply
    };
    if !reply.starts_with("234") {
        return Err(format!("AUTH reply: {reply:?}"));
    }

    let mut channel = rustls::Stream::new(&mut tls, &mut stream);
    channel.write_all(b"NOOP\r\n").map_err(|e| format!("TLS handshake: {e}"))?;
    let reply = read_line(&mut channel).map_err(|e| format!("NOOP over TLS: {e}"))?;
    if !reply.starts_with("200") {
        return Err(format!("NOOP over TLS: {reply:?}"));
    }
    Ok(())
}

async fn upgrade_sessions(addr: &'static str, pipelined: bool) {
    start_server(addr).await;
    let failures = tokio::task::spawn_blocking(move || {
        let config = client_config();
        (0..SESSIONS)
            .filter_map(|_| upgrade_session(addr, &config, pipelined).err())
            .collect::<Vec<_>>()
    })
    .await
    .unwrap();
    assert!(
        failures.is_empty(),
        "{} of {SESSIONS} upgrades failed, first: {}",
        failures.len(),
        failures.first().unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_tls_upgrades_when_the_client_hello_follows_the_reply() {
    upgrade_sessions("127.0.0.1:2160", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_tls_upgrades_when_the_client_hello_arrives_with_the_command() {
    upgrade_sessions("127.0.0.1:2161", true).await;
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("libunftp_ftps_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn client_config_for(versions: &[&'static SupportedProtocolVersion], resume: bool) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(CA).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    let mut config = ClientConfig::builder_with_protocol_versions(versions)
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.resumption = if resume { Resumption::in_memory_sessions(32) } else { Resumption::disabled() };
    Arc::new(config)
}

async fn start_ftps_server(addr: &'static str, root: PathBuf, passive_ports: RangeInclusive<u16>, tls_flags: TlsFlags, session_reuse: FtpsSessionReuse) {
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
        .greeting("Welcome test")
        .passive_ports(passive_ports)
        .ftps(CERTS, KEY)
        .ftps_tls_flags(tls_flags)
        .ftps_session_reuse(session_reuse)
        .build()
        .unwrap();
    tokio::spawn(server.listen(addr));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the FTPS test server did not start on {addr}");
}

struct FtpsControlClient {
    stream: TcpStream,
    tls: ClientConnection,
    config: Arc<ClientConfig>,
}

impl FtpsControlClient {
    fn connect_tls_only(addr: &str, config: Arc<ClientConfig>) -> Self {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();

        let greeting = read_line(&mut stream).unwrap();
        assert!(greeting.starts_with("220"), "unexpected greeting: {greeting:?}");

        stream.write_all(b"AUTH TLS\r\n").unwrap();
        let auth_reply = read_line(&mut stream).unwrap();
        assert!(auth_reply.starts_with("234"), "unexpected AUTH reply: {auth_reply:?}");

        let mut tls = ClientConnection::new(config.clone(), ServerName::try_from("localhost").unwrap()).unwrap();
        {
            let mut channel = rustls::Stream::new(&mut tls, &mut stream);
            // Send NOOP so any TLS 1.3 post-handshake NewSessionTicket messages are flushed and
            // processed by the client before we open a data connection.
            channel.write_all(b"NOOP\r\n").unwrap();
            let reply = read_line(&mut channel).unwrap();
            assert!(reply.starts_with("200"), "unexpected NOOP reply: {reply:?}");
        }

        Self { stream, tls, config }
    }

    fn connect_and_login(addr: &str, config: Arc<ClientConfig>) -> Self {
        let mut client = Self::connect_tls_only(addr, config);
        let reply = client.cmd("USER anonymous");
        assert!(reply.starts_with("331"), "USER reply: {reply:?}");
        let reply = client.cmd("PASS test");
        assert!(reply.starts_with("230"), "PASS reply: {reply:?}");
        let reply = client.cmd("PBSZ 0");
        assert!(reply.starts_with("200"), "PBSZ reply: {reply:?}");
        let reply = client.cmd("PROT P");
        assert!(reply.starts_with("200"), "PROT P reply: {reply:?}");
        client
    }

    fn cmd(&mut self, command: &str) -> String {
        let mut channel = rustls::Stream::new(&mut self.tls, &mut self.stream);
        channel.write_all(format!("{command}\r\n").as_bytes()).unwrap();
        read_line(&mut channel).unwrap()
    }

    fn read_reply(&mut self) -> String {
        let mut channel = rustls::Stream::new(&mut self.tls, &mut self.stream);
        read_line(&mut channel).unwrap()
    }

    fn pasv(&mut self) -> SocketAddr {
        let reply = self.cmd("PASV");
        assert!(reply.starts_with("227"), "PASV reply: {reply:?}");
        parse_pasv(&reply)
    }

    fn stor(&mut self, filename: &str, data: &[u8], data_config: Arc<ClientConfig>) -> String {
        let data_addr = self.pasv();
        let mut data_tcp = TcpStream::connect(data_addr).unwrap();
        data_tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        data_tcp.set_write_timeout(Some(Duration::from_secs(5))).unwrap();

        let prelim = self.cmd(&format!("STOR {filename}"));
        assert!(prelim.starts_with("150"), "STOR prelim reply: {prelim:?}");

        let mut data_tls = ClientConnection::new(data_config, ServerName::try_from("localhost").unwrap()).unwrap();
        {
            let mut stream = rustls::Stream::new(&mut data_tls, &mut data_tcp);
            let _ = stream.write_all(data);
            let _ = stream.flush();
            stream.conn.send_close_notify();
            let _ = stream.flush();
            // Drain server close_notify (and any TLS 1.3 NewSessionTicket) before closing.
            let mut drain = [0u8; 64];
            let _ = stream.read(&mut drain);
        }
        drop(data_tcp);

        self.read_reply()
    }

    fn download(&mut self, command: &str, data_config: Arc<ClientConfig>) -> (String, Vec<u8>) {
        let data_addr = self.pasv();
        let mut data_tcp = TcpStream::connect(data_addr).unwrap();
        data_tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        data_tcp.set_write_timeout(Some(Duration::from_secs(5))).unwrap();

        let prelim = self.cmd(command);
        assert!(prelim.starts_with("150"), "{command} prelim reply: {prelim:?}");

        let mut data_tls = ClientConnection::new(data_config, ServerName::try_from("localhost").unwrap()).unwrap();
        let mut out = Vec::new();
        {
            let mut stream = rustls::Stream::new(&mut data_tls, &mut data_tcp);
            let _ = stream.read_to_end(&mut out);
        }
        drop(data_tcp);

        let final_reply = self.read_reply();
        (final_reply, out)
    }
}

fn parse_pasv(reply: &str) -> SocketAddr {
    let start = reply.find('(').expect("PASV opening paren") + 1;
    let end = reply.find(')').expect("PASV closing paren");
    let parts: Vec<u16> = reply[start..end].split(',').map(|p| p.trim().parse().unwrap()).collect();
    assert_eq!(parts.len(), 6, "unexpected PASV reply: {reply:?}");
    let ip = IpAddr::V4(Ipv4Addr::new(parts[0] as u8, parts[1] as u8, parts[2] as u8, parts[3] as u8));
    let port = (parts[4] << 8) | parts[5];
    SocketAddr::new(ip, port)
}

async fn assert_required_session_reuse_flow(
    addr: &'static str,
    test_name: &str,
    passive_ports: RangeInclusive<u16>,
    tls_flags: TlsFlags,
    client_versions: &'static [&'static SupportedProtocolVersion],
) {
    let root = TempRoot::new(test_name);
    let root_path = root.0.clone();
    start_ftps_server(addr, root_path.clone(), passive_ports, tls_flags, FtpsSessionReuse::Required).await;

    tokio::task::spawn_blocking(move || {
        let victim_cfg = client_config_for(client_versions, true);
        let mut victim = FtpsControlClient::connect_and_login(addr, victim_cfg);

        // 1. Legitimate data transfers reusing the control connection's TLS session succeed.
        let payload = b"secret ftps payload\n";
        let stor_reply = victim.stor("hello.txt", payload, victim.config.clone());
        assert!(stor_reply.starts_with("226"), "expected 226 on resumed STOR, got: {stor_reply:?}");

        let (list_reply, list_body) = victim.download("LIST", victim.config.clone());
        assert!(list_reply.starts_with("226"), "expected 226 on resumed LIST, got: {list_reply:?}");
        assert!(
            String::from_utf8_lossy(&list_body).contains("hello.txt"),
            "LIST output should include uploaded file: {:?}",
            String::from_utf8_lossy(&list_body)
        );

        let (retr_reply, retr_body) = victim.download("RETR hello.txt", victim.config.clone());
        assert!(retr_reply.starts_with("226"), "expected 226 on resumed RETR, got: {retr_reply:?}");
        assert_eq!(retr_body, payload);

        // A second RETR verifies repeated transfers on the same control session keep working.
        let (retr2_reply, retr2_body) = victim.download("RETR hello.txt", victim.config.clone());
        assert!(retr2_reply.starts_with("226"), "expected 226 on second resumed RETR, got: {retr2_reply:?}");
        assert_eq!(retr2_body, payload);

        // 2. Fresh TLS handshake (no session resumption) on STOR is rejected with 522, does not
        // write the file, and keeps the control channel usable.
        let no_resume_cfg = client_config_for(client_versions, false);
        let rejected_stor = victim.stor("unauth.txt", b"should not be stored", no_resume_cfg.clone());
        assert!(rejected_stor.starts_with("522"), "expected 522 on non-resumed STOR, got: {rejected_stor:?}");
        assert!(!root_path.join("unauth.txt").exists(), "rejected STOR must not create the file on storage");
        assert!(victim.cmd("NOOP").starts_with("200"), "control channel should remain usable after 522");

        // Fresh TLS handshake on LIST is also rejected with 522 and leaks no listing data.
        let (rejected_list, leaked_list) = victim.download("LIST", no_resume_cfg);
        assert!(rejected_list.starts_with("522"), "expected 522 on non-resumed LIST, got: {rejected_list:?}");
        assert!(leaked_list.is_empty(), "rejected LIST must not leak directory data");

        // 3. Cross-session connection stealing: an attacker opens a separate control connection,
        // completes AUTH TLS to obtain a valid server-issued TLS session/ticket, and tries to
        // present that session on the victim's passive data port. It must be rejected with 522.
        let attacker_cfg = client_config_for(client_versions, true);
        let _attacker = FtpsControlClient::connect_tls_only(addr, attacker_cfg.clone());

        let (stolen_reply, stolen_data) = victim.download("RETR hello.txt", attacker_cfg);
        assert!(
            stolen_reply.starts_with("522"),
            "expected 522 when presenting another control session's TLS session, got: {stolen_reply:?}"
        );
        assert!(stolen_data.is_empty(), "cross-session TLS ticket/ID must not leak file contents");

        // Control connection is still healthy and legitimate resumed transfers still work.
        let (after_reply, after_body) = victim.download("RETR hello.txt", victim.config.clone());
        assert!(after_reply.starts_with("226"), "expected 226 after rejected theft, got: {after_reply:?}");
        assert_eq!(after_body, payload);
    })
    .await
    .unwrap();
}

const TLS12_ONLY: &[&SupportedProtocolVersion] = &[&rustls::version::TLS12];
const TLS13_ONLY: &[&SupportedProtocolVersion] = &[&rustls::version::TLS13];

#[tokio::test(flavor = "current_thread")]
async fn tls12_session_id_reuse_allows_transfers_and_rejects_fresh_and_stolen_sessions() {
    assert_required_session_reuse_flow(
        "127.0.0.1:2162",
        "tls12_sess_id",
        51000..=51099,
        TlsFlags::V1_2 | TlsFlags::RESUMPTION_SESS_ID,
        TLS12_ONLY,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn tls12_ticket_reuse_allows_transfers_and_rejects_cross_session_tickets() {
    assert_required_session_reuse_flow(
        "127.0.0.1:2163",
        "tls12_tickets",
        51100..=51199,
        TlsFlags::V1_2 | TlsFlags::RESUMPTION_TICKETS,
        TLS12_ONLY,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn tls13_ticket_reuse_allows_multiple_transfers_and_rejects_cross_session_tickets() {
    assert_required_session_reuse_flow(
        "127.0.0.1:2164",
        "tls13_tickets",
        51200..=51299,
        TlsFlags::V1_3 | TlsFlags::RESUMPTION_TICKETS,
        TLS13_ONLY,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn tls13_stateful_session_reuse_allows_multiple_transfers_and_rejects_cross_session() {
    assert_required_session_reuse_flow(
        "127.0.0.1:2165",
        "tls13_sess_id",
        51300..=51399,
        TlsFlags::V1_3 | TlsFlags::RESUMPTION_SESS_ID,
        TLS13_ONLY,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn ftps_session_reuse_optional_allows_fresh_data_handshake() {
    let addr = "127.0.0.1:2166";
    let root = TempRoot::new("optional");
    let root_path = root.0.clone();
    start_ftps_server(
        addr,
        root_path,
        51400..=51499,
        TlsFlags::V1_2 | TlsFlags::V1_3 | TlsFlags::RESUMPTION_SESS_ID | TlsFlags::RESUMPTION_TICKETS,
        FtpsSessionReuse::Optional,
    )
    .await;

    tokio::task::spawn_blocking(move || {
        let versions = &[&rustls::version::TLS12, &rustls::version::TLS13];
        let mut client = FtpsControlClient::connect_and_login(addr, client_config_for(versions, true));

        let no_resume_cfg = client_config_for(versions, false);
        let stor_reply = client.stor("optional.txt", b"hello optional", no_resume_cfg.clone());
        assert!(stor_reply.starts_with("226"), "expected 226 when reuse is optional, got: {stor_reply:?}");

        let (retr_reply, retr_body) = client.download("RETR optional.txt", no_resume_cfg);
        assert!(retr_reply.starts_with("226"), "expected 226 when reuse is optional, got: {retr_reply:?}");
        assert_eq!(retr_body, b"hello optional");
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn plain_ftp_without_tls_works_with_default_session_reuse_setting() {
    let addr = "127.0.0.1:2167";
    let root = TempRoot::new("plain");
    let root_path = root.0.clone();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root_path.clone()).unwrap()))
        .greeting("Welcome plain")
        .passive_ports(51500..=51599)
        .build()
        .unwrap();
    tokio::spawn(server.listen(addr));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("220"));
        stream.write_all(b"USER anonymous\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("331"));
        stream.write_all(b"PASS test\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("230"));
        stream.write_all(b"PASV\r\n").unwrap();
        let data_addr = parse_pasv(&read_line(&mut stream).unwrap());

        let mut data = TcpStream::connect(data_addr).unwrap();
        data.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(b"LIST\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("150"));
        let mut buf = Vec::new();
        data.read_to_end(&mut buf).unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("226"));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn prot_p_on_plaintext_control_channel_rejected_when_session_reuse_required() {
    let addr = "127.0.0.1:2168";
    let root = TempRoot::new("prot_p_plain");
    start_ftps_server(
        addr,
        root.0.clone(),
        51600..=51649,
        TlsFlags::V1_2 | TlsFlags::RESUMPTION_SESS_ID,
        FtpsSessionReuse::Required,
    )
    .await;

    tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("220"));
        stream.write_all(b"USER anonymous\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("331"));
        stream.write_all(b"PASS test\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("230"));
        stream.write_all(b"PBSZ 0\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("200"));
        stream.write_all(b"PROT P\r\n").unwrap();
        let reply = read_line(&mut stream).unwrap();
        assert!(reply.starts_with("534"), "expected 534 for PROT P without AUTH TLS, got: {reply:?}");
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn active_mode_port_enforces_tls_session_reuse() {
    let addr = "127.0.0.1:2169";
    let root = TempRoot::new("active_port");
    let root_path = root.0.clone();
    std::fs::write(root_path.join("active.txt"), b"active ftps data").unwrap();

    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root_path.clone()).unwrap()))
        .greeting("Welcome active")
        .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
        .ftps(CERTS, KEY)
        .ftps_tls_flags(TlsFlags::V1_2 | TlsFlags::RESUMPTION_SESS_ID)
        .ftps_session_reuse(FtpsSessionReuse::Required)
        .build()
        .unwrap();
    tokio::spawn(server.listen(addr));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    tokio::task::spawn_blocking(move || {
        let mut client = FtpsControlClient::connect_and_login(addr, client_config_for(TLS12_ONLY, true));

        // 1. Resumed active-mode RETR succeeds.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let port_reply = client.cmd(&format!("PORT 127,0,0,1,{},{}", port >> 8, port & 0xff));
        assert!(port_reply.starts_with("200"), "PORT reply: {port_reply:?}");
        let (mut data_tcp, _) = listener.accept().unwrap();
        data_tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let prelim = client.cmd("RETR active.txt");
        assert!(prelim.starts_with("150"), "RETR prelim: {prelim:?}");
        let mut data_tls = ClientConnection::new(client.config.clone(), ServerName::try_from("localhost").unwrap()).unwrap();
        let mut body = Vec::new();
        {
            let mut stream = rustls::Stream::new(&mut data_tls, &mut data_tcp);
            stream.read_to_end(&mut body).unwrap();
        }
        drop(data_tcp);
        assert_eq!(body, b"active ftps data");
        assert!(client.read_reply().starts_with("226"));

        // 2. Non-resumed active-mode RETR is rejected with 522.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let port_reply = client.cmd(&format!("PORT 127,0,0,1,{},{}", port >> 8, port & 0xff));
        assert!(port_reply.starts_with("200"), "PORT reply: {port_reply:?}");
        let (mut data_tcp, _) = listener.accept().unwrap();
        data_tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let prelim = client.cmd("RETR active.txt");
        assert!(prelim.starts_with("150"), "RETR prelim: {prelim:?}");
        let no_resume_cfg = client_config_for(TLS12_ONLY, false);
        let mut data_tls = ClientConnection::new(no_resume_cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let mut leaked = Vec::new();
        {
            let mut stream = rustls::Stream::new(&mut data_tls, &mut data_tcp);
            let _ = stream.read_to_end(&mut leaked);
        }
        drop(data_tcp);
        assert!(leaked.is_empty(), "non-resumed active RETR must not leak data");
        let final_reply = client.read_reply();
        assert!(final_reply.starts_with("522"), "expected 522 on non-resumed active RETR, got: {final_reply:?}");
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_passive_mode_skips_mismatched_ip_and_accepts_legitimate_client() {
    // Check whether the host loopback interface allows binding 127.0.0.2 (true on Linux and
    // Windows, disabled by default on macOS).
    let probe = tokio::net::TcpSocket::new_v4().unwrap();
    if probe.bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), 0)).is_err() {
        return;
    }
    drop(probe);

    let addr = "127.0.0.1:2175";
    let root = TempRoot::new("pasv_wrong_ip");
    let root_path = root.0.clone();
    std::fs::write(root_path.join("visible.txt"), b"ok").unwrap();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root_path.clone()).unwrap()))
        .greeting("Welcome pasv")
        .passive_ports(51650..=51699)
        .build()
        .unwrap();
    tokio::spawn(server.listen(addr));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Control connection originates from 127.0.0.1; enter PASV.
    let (mut ctrl, data_addr) = tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("220"));
        stream.write_all(b"USER anonymous\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("331"));
        stream.write_all(b"PASS test\r\n").unwrap();
        assert!(read_line(&mut stream).unwrap().starts_with("230"));
        stream.write_all(b"PASV\r\n").unwrap();
        let data_addr = parse_pasv(&read_line(&mut stream).unwrap());
        (stream, data_addr)
    })
    .await
    .unwrap();

    // First, an unrelated peer connects from 127.0.0.2 to the passive port. The server must close
    // it and keep accepting for the real client.
    let attacker_sock = tokio::net::TcpSocket::new_v4().unwrap();
    attacker_sock.bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), 0)).unwrap();
    let mut attacker = attacker_sock.connect(data_addr).await.unwrap();
    let mut buf = [0u8; 16];
    let n = tokio::io::AsyncReadExt::read(&mut attacker, &mut buf).await.unwrap_or(0);
    assert_eq!(n, 0, "mismatched-IP connection should be closed without data");
    drop(attacker);

    // Now the legitimate client connects from 127.0.0.1 and LIST succeeds.
    tokio::task::spawn_blocking(move || {
        let mut data = TcpStream::connect(data_addr).unwrap();
        data.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        ctrl.write_all(b"LIST\r\n").unwrap();
        assert!(read_line(&mut ctrl).unwrap().starts_with("150"));
        let mut listing = Vec::new();
        data.read_to_end(&mut listing).unwrap();
        assert!(String::from_utf8_lossy(&listing).contains("visible.txt"));
        assert!(read_line(&mut ctrl).unwrap().starts_with("226"));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn data_tls_requirement_covers_setup_transfers_and_downgrades() {
    use libunftp::options::FtpsRequired;

    for (requirement, addr) in [
        (FtpsRequired::All, "127.0.0.1:2176"),
        (FtpsRequired::Accounts, "127.0.0.1:2177"),
        (FtpsRequired::None, "127.0.0.1:2178"),
    ] {
        let root = TempRoot::new("data_tls_policy");
        let path = root.0.clone();
        let server = ServerBuilder::new(Box::new(move || Filesystem::new(path.clone()).unwrap()))
            .ftps(CERTS, KEY)
            .ftps_required(FtpsRequired::None, requirement)
            .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
            .build()
            .unwrap();
        tokio::spawn(server.listen(addr));
        for _ in 0..50 {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::task::spawn_blocking(move || {
            for username in ["account", "anonymous"] {
                let mut client = FtpsControlClient::connect_tls_only(addr, client_config());
                assert!(client.cmd(&format!("USER {username}")).starts_with("331"));
                assert!(client.cmd("PASS test").starts_with("230"));
                assert!(client.cmd("PBSZ 0").starts_with("200"));
                let required = requirement == FtpsRequired::All || (requirement == FtpsRequired::Accounts && username != "anonymous");
                if required {
                    for command in [
                        "PASV",
                        "EPSV",
                        "PORT 127,0,0,1,200,1",
                        "EPRT |1|127.0.0.1|51201|",
                        "RETR absent",
                        "STOR absent",
                        "APPE absent",
                        "STOU",
                        "LIST",
                        "NLST",
                        "MLSD",
                    ] {
                        let reply = client.cmd(command);
                        assert!(reply.starts_with("534"), "{requirement:?} {command}: {reply:?}");
                    }
                }
                assert!(client.cmd("PROT P").starts_with("200"));
                client.pasv();
                assert!(client.cmd("PROT C").starts_with("200"));
                if required {
                    for command in ["RETR absent", "STOR absent", "APPE absent", "STOU", "LIST", "NLST", "MLSD"] {
                        assert!(client.cmd(command).starts_with("534"), "downgraded {command}");
                    }
                    assert!(client.cmd("PROT P").starts_with("200"));
                    let (reply, _) = client.download("LIST", client.config.clone());
                    assert!(reply.starts_with("226"), "protected transfer: {reply:?}");
                } else {
                    let data_addr = client.pasv();
                    let mut data = TcpStream::connect(data_addr).unwrap();
                    data.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    assert!(client.cmd("LIST").starts_with("150"));
                    data.read_to_end(&mut Vec::new()).unwrap();
                    assert!(client.read_reply().starts_with("226"));
                }
            }
        })
        .await
        .unwrap();
    }
}

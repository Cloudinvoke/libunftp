#![allow(missing_docs)]

//! Implicit FTPS: the TLS handshake comes first and the greeting follows over TLS.
//!
//! These tests need their own client, because the one in `tests/ftps.rs` starts in plaintext and
//! always sends `PROT P`. Here the client sends neither `AUTH TLS` nor `PROT P` unless a test asks
//! for it, so it only works when the server protects data connections from the start.

mod common;

use async_trait::async_trait;
use common::{TempRoot, TestServer};
use libunftp::options::{FtpsClientAuth, FtpsNegotiation, FtpsRequired, FtpsSessionReuse, Shutdown, TlsFlags};
use libunftp::{ServerBuilder, ServerError};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject};
use rustls::{ClientConfig, RootCertStore, SupportedProtocolVersion, client::Resumption};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::{TlsConnector, client::TlsStream};
use unftp_core::auth::{AuthenticationError, Authenticator, ChannelEncryptionState, Credentials, DefaultUser, Principal};
use unftp_sbe_fs::Filesystem;

const CERTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/server.pem");
const KEY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/server.key");
const CA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/ca.pem");
/// Self-signed, so the server trusts it by using the certificate itself as the trust store.
const CLIENT_CERT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/client.pem");
const CLIENT_KEY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/resources/ftps/client.key");

const TLS12: &[&SupportedProtocolVersion] = &[&rustls::version::TLS12];
const TLS13: &[&SupportedProtocolVersion] = &[&rustls::version::TLS13];

/// How long any single step may take. Shorter than the server's handshake limit, so a handshake
/// that blocks another client fails the test.
const STEP: Duration = Duration::from_secs(10);

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(STEP, future).await.unwrap_or_else(|_| panic!("timed out: {what}"))
}

type Builder = ServerBuilder<Filesystem, DefaultUser>;

/// Turns on implicit FTPS. The data ports are chosen by the OS.
fn implicit(builder: Builder) -> Builder {
    builder
        .greeting("Welcome test")
        .passive_ports(0..=0)
        .ftps(CERTS, KEY)
        .ftps_negotiation(FtpsNegotiation::Implicit)
}

async fn start(configure: impl FnOnce(Builder) -> Builder) -> TestServer {
    TestServer::start_with(|builder| configure(implicit(builder))).await
}

fn client_config(versions: &[&'static SupportedProtocolVersion], with_certificate: bool) -> Arc<ClientConfig> {
    // The crypto provider the server uses too (see `src/server/tls.rs`).
    #[cfg(feature = "aws_lc_rs")]
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    #[cfg(all(not(feature = "aws_lc_rs"), feature = "ring"))]
    let provider = rustls::crypto::ring::default_provider();

    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(CA).unwrap()).unwrap();
    let builder = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)
        .unwrap()
        .with_root_certificates(roots);
    Arc::new(if with_certificate {
        let certificate = CertificateDer::from_pem_file(CLIENT_CERT).unwrap();
        builder
            .with_client_auth_cert(vec![certificate], PrivateKeyDer::from_pem_file(CLIENT_KEY).unwrap())
            .unwrap()
    } else {
        builder.with_no_client_auth()
    })
}

async fn tls_connect(stream: TcpStream, config: Arc<ClientConfig>) -> std::io::Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from("localhost").unwrap();
    within("TLS handshake", TlsConnector::from(config).connect(name, stream)).await
}

/// A client of the implicit mode. Data connections use TLS with `data_config`, or plaintext when
/// that is `None`.
struct Client {
    control: BufReader<TlsStream<TcpStream>>,
    data_config: Option<Arc<ClientConfig>>,
}

impl Client {
    async fn connect(addr: SocketAddr, config: Arc<ClientConfig>) -> Self {
        Self::handshake(TcpStream::connect(addr).await.unwrap(), config).await
    }

    async fn handshake(stream: TcpStream, config: Arc<ClientConfig>) -> Self {
        let control = tls_connect(stream, config.clone()).await.unwrap();
        let mut client = Self {
            control: BufReader::new(control),
            data_config: Some(config),
        };
        assert_eq!(client.reply().await, "220 Welcome test\r\n");
        client
    }

    async fn login(addr: SocketAddr, config: Arc<ClientConfig>) -> Self {
        let mut client = Self::connect(addr, config).await;
        client.log_in().await;
        client
    }

    async fn log_in(&mut self) {
        self.expect("USER anonymous", "331 ").await;
        self.expect("PASS test", "230 ").await;
    }

    /// Reads one reply and returns its last line, or all lines when there is more than one.
    async fn reply(&mut self) -> String {
        within("reply", async {
            let mut reply = String::new();
            loop {
                let start = reply.len();
                assert_ne!(self.control.read_line(&mut reply).await.unwrap(), 0, "connection closed after {reply:?}");
                let line = &reply.as_bytes()[start..];
                if line.len() > 3 && line[..3].iter().all(u8::is_ascii_digit) && line[3] == b' ' {
                    return reply;
                }
            }
        })
        .await
    }

    async fn send(&mut self, command: &str) -> String {
        self.control.write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
        self.control.flush().await.unwrap();
        self.reply().await
    }

    async fn expect(&mut self, command: &str, code: &str) -> String {
        let reply = self.send(command).await;
        assert!(reply.starts_with(code), "{command}: {reply:?}");
        reply
    }

    /// Runs one transfer: sends `upload` when it is given and otherwise reads until the end.
    /// Returns the final reply and the bytes read.
    async fn transfer(&mut self, command: &str, upload: Option<&[u8]>) -> (String, Vec<u8>) {
        let port = epsv_port(&self.expect("EPSV", "229 ").await);
        let peer = self.control.get_ref().get_ref().0.peer_addr().unwrap();
        self.transfer_over(TcpStream::connect((peer.ip(), port)).await.unwrap(), command, upload).await
    }

    async fn transfer_over(&mut self, mut data: TcpStream, command: &str, upload: Option<&[u8]>) -> (String, Vec<u8>) {
        self.expect(command, "150 ").await;
        let received = match self.data_config.clone() {
            // Errors are left to the final reply: the server may refuse the TLS session after the
            // handshake, while the client is already using the connection.
            Some(config) => match tls_connect(data, config).await {
                Ok(mut data) => exchange(&mut data, upload).await.unwrap_or_default(),
                Err(_) => Vec::new(),
            },
            None => exchange(&mut data, upload).await.unwrap(),
        };
        (self.reply().await, received)
    }
}

async fn exchange(data: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin), upload: Option<&[u8]>) -> std::io::Result<Vec<u8>> {
    within("data connection", async {
        if let Some(upload) = upload {
            data.write_all(upload).await?;
            data.shutdown().await?;
        }
        let mut received = Vec::new();
        data.read_to_end(&mut received).await?;
        Ok(received)
    })
    .await
}

fn epsv_port(reply: &str) -> u16 {
    reply.split('|').nth(3).expect("EPSV port").parse().unwrap()
}

/// Reads what the server sends in plaintext until it closes the connection.
async fn read_plaintext(mut stream: TcpStream) -> Vec<u8> {
    within("server to close the connection", async {
        let mut received = Vec::new();
        // The server closes with unread input, which can show up as a reset instead of an EOF.
        if let Err(err) = stream.read_to_end(&mut received).await {
            assert_eq!(err.kind(), std::io::ErrorKind::ConnectionReset);
        }
        received
    })
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn transfers_are_protected_without_auth_or_prot() {
    for versions in [TLS12, TLS13] {
        // `Required` is the default, set here because it is what this test is about: the data
        // connections must be able to resume the session of the implicit handshake.
        let server = start(|b| {
            b.ftps_tls_flags(TlsFlags::LATEST_VERSIONS | TlsFlags::RESUMPTION_SESS_ID)
                .ftps_session_reuse(FtpsSessionReuse::Required)
                .ftps_required(FtpsRequired::All, FtpsRequired::All)
        })
        .await;
        let config = client_config(versions, false);
        let mut client = Client::login(server.addr, config.clone()).await;

        let payload = b"implicit FTPS payload\n".repeat(5000);
        let (reply, _) = client.transfer("STOR file.txt", Some(&payload)).await;
        assert!(reply.starts_with("226 "), "STOR: {reply:?}");
        assert_eq!(std::fs::read(server.root.0.join("file.txt")).unwrap(), payload);

        let (reply, downloaded) = client.transfer("RETR file.txt", None).await;
        assert!(reply.starts_with("226 "), "RETR: {reply:?}");
        assert!(downloaded == payload, "RETR returned {} bytes that differ from the upload", downloaded.len());

        for command in ["LIST", "NLST", "MLSD"] {
            let (reply, listing) = client.transfer(command, None).await;
            assert!(reply.starts_with("226 "), "{command}: {reply:?}");
            assert!(String::from_utf8_lossy(&listing).contains("file.txt"), "{command}: {listing:?}");
        }

        // A data connection that does not resume the session is refused.
        let mut fresh = (*config).clone();
        fresh.resumption = Resumption::disabled();
        client.data_config = Some(Arc::new(fresh));
        let (reply, leaked) = client.transfer("RETR file.txt", None).await;
        assert!(reply.starts_with("522 "), "RETR without session reuse: {reply:?}");
        assert!(leaked.is_empty());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn client_can_change_the_data_protection_level() {
    let server = start(|b| b).await;
    std::fs::write(server.root.0.join("file.txt"), "content").unwrap();
    let mut client = Client::login(server.addr, client_config(TLS12, false)).await;
    let protected = client.data_config.take();

    client.expect("PROT C", "200 ").await;
    let (reply, content) = client.transfer("RETR file.txt", None).await;
    assert!(reply.starts_with("226 "), "{reply:?}");
    assert_eq!(content, b"content");

    // Most clients send this sequence in implicit mode too.
    client.expect("PBSZ 0", "200 ").await;
    client.expect("PROT P", "200 ").await;
    client.data_config = protected;
    let (reply, content) = client.transfer("RETR file.txt", None).await;
    assert!(reply.starts_with("226 "), "{reply:?}");
    assert_eq!(content, b"content");

    let server = start(|b| b.ftps_required(FtpsRequired::All, FtpsRequired::All)).await;
    let mut client = Client::login(server.addr, client_config(TLS12, false)).await;
    client.expect("PROT C", "200 ").await;
    client.expect("EPSV", "534 ").await;
    client.expect("CCC", "534 ").await;
}

#[tokio::test(flavor = "current_thread")]
async fn auth_tls_is_rejected_before_and_after_ccc() {
    let server = start(|b| b).await;
    let mut client = Client::connect(server.addr, client_config(TLS12, false)).await;
    client.expect("AUTH TLS", "534 ").await;
    // The rejection leaves the connection usable.
    client.log_in().await;

    client.expect("CCC", "200 ").await;
    let mut byte = [0];
    assert_eq!(within("close_notify", client.control.read(&mut byte)).await.unwrap(), 0);
    let mut plain = BufReader::new(client.control.into_inner().into_inner().0);
    for (command, code) in [("AUTH TLS", "534 "), ("PROT C", "503 "), ("NOOP", "200 ")] {
        plain.write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
        let mut reply = String::new();
        within(command, plain.read_line(&mut reply)).await.unwrap();
        assert!(reply.starts_with(code), "{command}: {reply:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn plaintext_client_is_disconnected_without_a_reply() {
    let server = start(|b| b).await;
    let mut stream = server.connect().await;
    stream.write_all(b"USER anonymous\r\n").await.unwrap();
    assert_eq!(read_plaintext(stream).await, b"");
}

/// A plaintext FTP client waits for a greeting and sends nothing. This is also the only test that
/// collects metrics, because the session gauge is shared by all servers in the process.
#[tokio::test(flavor = "current_thread")]
async fn silent_client_is_disconnected_and_no_longer_counted() {
    let server = start(|b| b.idle_session_timeout(1).metrics()).await;
    let stream = server.connect().await;
    #[cfg(feature = "prometheus")]
    within("the session to be counted", async {
        while sessions() != 1.0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(read_plaintext(stream).await, b"");
    #[cfg(feature = "prometheus")]
    within("the session count to drop", async {
        while sessions() != 0.0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[cfg(feature = "prometheus")]
fn sessions() -> f64 {
    prometheus::gather()
        .iter()
        .find(|family| family.name() == "ftp_sessions_total")
        .map_or(0.0, |family| family.get_metric()[0].get_gauge().get_value())
}

/// Logs in with a client certificate and no password, and checks what the server passes on.
#[derive(Debug)]
struct CertificateAuthenticator;

#[async_trait]
impl Authenticator for CertificateAuthenticator {
    async fn authenticate(&self, username: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
        let expected = CertificateDer::from_pem_file(CLIENT_CERT).unwrap();
        let presented = creds.certificate_chain.as_ref().is_some_and(|chain| chain[0].0 == expected.as_ref());
        if presented && matches!(creds.command_channel_security, ChannelEncryptionState::Tls) {
            Ok(Principal {
                username: username.to_string(),
            })
        } else {
            Err(AuthenticationError::BadCert)
        }
    }

    async fn cert_auth_sufficient(&self, _username: &str) -> bool {
        true
    }
}

#[tokio::test(flavor = "current_thread")]
async fn client_certificate_is_available_at_login() {
    let server = start(|b| {
        b.ftps_client_auth(FtpsClientAuth::Require)
            .ftps_trust_store(CLIENT_CERT)
            .authenticator(Arc::new(CertificateAuthenticator))
    })
    .await;
    let mut client = Client::connect(server.addr, client_config(TLS12, true)).await;
    client.expect("USER device", "232 ").await;
    // The data connection must present the same certificate.
    let (reply, _) = client.transfer("STOR file.txt", Some(b"content")).await;
    assert!(reply.starts_with("226 "), "{reply:?}");
    assert_eq!(std::fs::read(server.root.0.join("file.txt")).unwrap(), b"content");

    let stream = server.connect().await;
    let err = tls_connect(stream, client_config(TLS12, false))
        .await
        .expect_err("a client certificate is required");
    // On Windows the connection can be reset before the client has read the alert.
    let reset = cfg!(windows) && err.kind() == std::io::ErrorKind::ConnectionReset;
    assert!(
        reset || err.to_string().contains("CertificateRequired") || err.to_string().contains("HandshakeFailure"),
        "{err}"
    );
}

/// All listener modes await the start of a control connection in the loop that accepts new ones.
/// While one client keeps its handshake open, another one must be able to connect and transfer.
#[tokio::test(flavor = "current_thread")]
async fn silent_client_does_not_block_others_in_any_listener_mode() {
    check_listener(ListeningServer::start(|b| b).await, None).await;

    let pooled = within("free ports for the pooled mode", async {
        loop {
            let (ports, reserved) = common::available_pooled_ports([127, 0, 0, 1].into()).await;
            // Hold the ports until the control port is bound. macOS can hand out ports in order, and
            // would then use one of these for it, on every attempt.
            let server = ListeningServer::start(|b| {
                drop(reserved);
                b.passive_ports(ports).pooled_listener_mode()
            })
            .await;
            // The tests in this file run in parallel and also get their ports from the OS, so one of
            // them can take a port before the server binds it. The server then stops right away.
            if !server.task.is_finished() {
                break server;
            }
        }
    })
    .await;
    check_listener(pooled, None).await;

    #[cfg(feature = "proxy_protocol")]
    {
        // The server does not bind these ports. They only have meaning in the PROXY header.
        let proxied = ListeningServer::start(|b| b.passive_ports(40000..=40010).proxy_protocol_mode(990)).await;
        check_listener(proxied, Some(990)).await;
    }
}

/// A server that accepts the connections itself, while `TestServer` hands them over one by one.
struct ListeningServer {
    addr: SocketAddr,
    root: TempRoot,
    stop: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServerError>>,
}

impl ListeningServer {
    async fn start(configure: impl FnOnce(Builder) -> Builder) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let root = TempRoot::new();
        let storage_root = root.0.clone();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let builder = implicit(ServerBuilder::new(Box::new(move || Filesystem::new(storage_root.clone()).unwrap())));
        let server = configure(builder)
            .shutdown_indicator(async {
                let _ = stopped.await;
                Shutdown::new().grace_period(STEP)
            })
            .build()
            .unwrap();
        let task = tokio::spawn(server.listen_with_listener(listener));
        // Let the server bind its data ports, so that the caller can see whether that failed.
        tokio::task::yield_now().await;
        Self { addr, root, stop, task }
    }
}

/// Connects like a client, or like a proxy that announces `port` as the destination.
async fn connect_through(addr: SocketAddr, proxied_port: Option<u16>) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    if let Some(port) = proxied_port {
        let header = format!("PROXY TCP4 192.0.2.7 192.0.2.1 51234 {port}\r\n");
        stream.write_all(header.as_bytes()).await.unwrap();
    }
    stream
}

async fn check_listener(server: ListeningServer, control_port: Option<u16>) {
    let ListeningServer { addr, root, stop, task } = server;
    let silent = connect_through(addr, control_port).await;

    let stream = connect_through(addr, control_port).await;
    let mut client = Client::handshake(stream, client_config(TLS12, false)).await;
    client.log_in().await;
    let data_port = epsv_port(&client.expect("EPSV", "229 ").await);
    let data = match control_port {
        Some(_) => connect_through(addr, Some(data_port)).await,
        None => TcpStream::connect((addr.ip(), data_port)).await.unwrap(),
    };
    let (reply, _) = client.transfer_over(data, "STOR file.txt", Some(b"content")).await;
    assert!(reply.starts_with("226 "), "{reply:?}");
    assert_eq!(std::fs::read(root.0.join("file.txt")).unwrap(), b"content");
    drop(client);

    // Shutdown must not wait for the handshake that is still open. `listen` returns an error when
    // connections are left after the grace period.
    stop.send(()).unwrap();
    within("shutdown", task).await.unwrap().unwrap();
    assert_eq!(read_plaintext(silent).await, b"");
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_mode_greets_in_plaintext_by_default() {
    let explicit: fn(Builder) -> Builder = |b| b.ftps_negotiation(FtpsNegotiation::Explicit);
    for configure in [|b| b, explicit] {
        let server = TestServer::start_with(|b| configure(b.greeting("Welcome test").ftps(CERTS, KEY))).await;
        let mut control = BufReader::new(server.connect().await);
        let mut line = String::new();
        within("greeting", control.read_line(&mut line)).await.unwrap();
        assert_eq!(line, "220 Welcome test\r\n");
        control.write_all(b"AUTH TLS\r\n").await.unwrap();
        line.clear();
        within("AUTH reply", control.read_line(&mut line)).await.unwrap();
        assert!(line.starts_with("234 "), "{line:?}");

        let config = client_config(TLS12, false);
        let mut client = Client {
            control: BufReader::new(tls_connect(control.into_inner(), config).await.unwrap()),
            data_config: None,
        };
        client.log_in().await;
        // RFC 4217: data connections are clear until the client sends PROT P.
        let (reply, _) = client.transfer("STOR file.txt", Some(b"content")).await;
        assert!(reply.starts_with("226 "), "{reply:?}");
        assert_eq!(std::fs::read(server.root.0.join("file.txt")).unwrap(), b"content");
    }
}

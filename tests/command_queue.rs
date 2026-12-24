#![allow(missing_docs)]
//! The control loop, the transfers and, in pooled mode, the listener wait for each other through
//! queues and the session lock. A client can send commands without waiting for the replies, so any
//! two of them can be in progress at once. None of that may leave them waiting for each other: the
//! idle timeout can't end such a session, so its connection would stay open until the server stops.

mod common;

use async_trait::async_trait;
use common::{TempRoot, TestServer};
use libunftp::{Server, ServerBuilder};
use std::{
    ops::RangeInclusive,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, DefaultUser, Principal};
use unftp_sbe_fs::Filesystem;

const BIG: &str = "big.bin";
/// More than the socket buffers hold, so a transfer lasts until the client has read it.
const BIG_LEN: usize = 32 * 1024 * 1024;

/// A server that goes silent must fail the test and not hang it.
async fn in_time<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("nothing happened: {what}"))
}

struct Client(BufReader<TcpStream>);

impl Client {
    async fn connect(addr: std::net::SocketAddr) -> Self {
        let mut client = Client(BufReader::new(TcpStream::connect(addr).await.unwrap()));
        client.expect_reply("220 ").await;
        client
    }

    async fn log_in(addr: std::net::SocketAddr) -> Self {
        let mut client = Self::connect(addr).await;
        client.expect("USER anonymous", "331 ").await;
        client.expect("PASS anonymous", "230 ").await;
        client
    }

    async fn send(&mut self, commands: &str) {
        self.0.get_mut().write_all(format!("{commands}\r\n").as_bytes()).await.unwrap();
    }

    async fn reply(&mut self) -> String {
        let mut line = String::new();
        in_time("reply", self.0.read_line(&mut line)).await.unwrap();
        line
    }

    async fn expect_reply(&mut self, code: &str) -> String {
        let reply = self.reply().await;
        assert!(reply.starts_with(code), "expected {code}, got {reply:?}");
        reply
    }

    async fn expect(&mut self, command: &str, code: &str) -> String {
        self.send(command).await;
        self.expect_reply(code).await
    }

    async fn passive(&mut self) -> TcpStream {
        let reply = self.expect("EPSV", "229 ").await;
        let port: u16 = reply.split('|').nth(3).unwrap().parse().unwrap();
        TcpStream::connect(("127.0.0.1", port)).await.unwrap()
    }

    async fn nlst_over(&mut self, mut data: TcpStream) {
        self.expect("NLST", "150 ").await;
        let mut listing = String::new();
        in_time("listing", data.read_to_string(&mut listing)).await.unwrap();
        assert_eq!(listing, format!("{BIG}\r\n"));
        self.expect_reply("226 ").await;
    }

    /// Starts to download the big file, and returns once the transfer is running.
    async fn start_download(&mut self) -> TcpStream {
        let mut data = self.passive().await;
        self.expect(&format!("RETR {BIG}"), "150 ").await;
        let mut start = [0; 1];
        in_time("start of the download", data.read_exact(&mut start)).await.unwrap();
        data
    }
}

async fn start() -> TestServer {
    let server = TestServer::start_with(|builder| builder).await;
    std::fs::write(server.root.0.join(BIG), vec![b'x'; BIG_LEN]).unwrap();
    server
}

fn free_ports(count: u16) -> RangeInclusive<u16> {
    // Below the ports that the OS assigns and the default passive range, and apart from the ones that
    // `passive_replace.rs` takes in the same way.
    static NEXT: AtomicU16 = AtomicU16::new(24_000);
    loop {
        let start = NEXT.fetch_add(count, Ordering::Relaxed);
        if (start..start + count).all(|port| std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()) {
            return start..=start + count - 1;
        }
    }
}

/// Starts a server in pooled listener mode, where one task serves the passive ports of all sessions.
async fn start_pooled(ports: u16) -> (TempRoot, std::net::SocketAddr) {
    let root = TempRoot::new();
    std::fs::write(root.0.join(BIG), vec![b'x'; BIG_LEN]).unwrap();
    let storage_root = root.0.clone();
    let server: Server<Filesystem, DefaultUser> = ServerBuilder::new(Box::new(move || Filesystem::new(storage_root.clone()).unwrap()))
        .passive_ports(free_ports(ports))
        .pooled_listener_mode()
        .build()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { server.listen_with_listener(listener).await.unwrap() });
    (root, addr)
}

/// Refuses everyone, and holds up USER for long enough that the outcome of a password check is ready
/// before the control loop looks for its next command.
#[derive(Debug)]
struct SlowUserCommand;

#[async_trait]
impl Authenticator for SlowUserCommand {
    async fn authenticate(&self, _username: &str, _creds: &Credentials) -> Result<Principal, AuthenticationError> {
        Err(AuthenticationError::BadUser)
    }

    async fn cert_auth_sufficient(&self, _username: &str) -> bool {
        tokio::time::sleep(Duration::from_millis(50)).await;
        false
    }
}

/// Anyone who can connect can do this, without an account.
#[tokio::test]
async fn quit_ends_the_session_while_the_outcome_of_a_login_is_waiting() {
    let server = TestServer::start_with(|builder| builder.authenticator(Arc::new(SlowUserCommand))).await;
    // The control loop picks one of the two at random, so one attempt could miss the problem.
    let clients = (0..20).map(|_| async {
        let mut client = Client::connect(server.addr).await;
        client.send("USER a\r\nPASS b\r\nUSER a\r\nQUIT").await;
        let mut replies = String::new();
        in_time("QUIT to close the connection", client.0.read_to_string(&mut replies)).await.unwrap();
        assert!(replies.contains("\r\n221 "), "{replies}");
    });
    futures_util::future::join_all(clients).await;
}

/// Checks passwords forever, like a back-end that depends on a service that doesn't answer.
#[derive(Debug)]
struct Stuck;

#[async_trait]
impl Authenticator for Stuck {
    async fn authenticate(&self, _username: &str, _creds: &Credentials) -> Result<Principal, AuthenticationError> {
        std::future::pending().await
    }
}

/// Commands wait for the outcome of a login, so there must be an end to that.
#[tokio::test]
async fn the_idle_timeout_ends_a_session_whose_login_has_no_outcome() {
    let server = TestServer::start_with(|builder| builder.authenticator(Arc::new(Stuck)).idle_session_timeout(1)).await;
    let mut client = Client::connect(server.addr).await;
    client.send("USER a\r\nPASS b\r\nNOOP").await;
    client.expect_reply("331 ").await;
    client.expect_reply("221 Session timed out").await;
    let mut rest = String::new();
    in_time("the connection to close", client.0.read_to_string(&mut rest)).await.unwrap();
}

#[tokio::test]
async fn commands_sent_during_a_transfer_are_answered_after_it() {
    let server = start().await;
    std::fs::create_dir(server.root.0.join("dir")).unwrap();
    std::fs::write(server.root.0.join("dir/old"), "").unwrap();
    for (command, code) in [
        ("CWD dir", "250 "),
        ("CWD absent", "550 "),
        ("RNFR dir/old\r\nRNTO dir/new", "350 "),
        ("RMD absent", "550 "),
        ("SIZE big.bin\r\nSIZE big.bin\r\nPWD", "213 "),
        ("QUIT", "221 "),
    ] {
        let mut client = Client::log_in(server.addr).await;
        let mut data = client.start_download().await;
        client.send(command).await;
        // Let the control loop reach the command, which waits for the transfer to end.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut rest = Vec::new();
        in_time(command, data.read_to_end(&mut rest)).await.unwrap();
        assert_eq!(rest.len(), BIG_LEN - 1);
        if command != "QUIT" {
            client.send("NOOP").await;
        }

        let mut replies = String::new();
        while !(replies.contains(code) && (command == "QUIT" || replies.contains("226 ") && replies.contains("200 "))) {
            let reply = client.reply().await;
            assert!(!reply.is_empty(), "{command}: the connection closed after {replies:?}");
            replies.push_str(&reply);
        }
    }
}

/// In pooled and proxy protocol mode one task accepts the connections of all clients.
#[tokio::test]
async fn a_client_that_leaves_during_a_transfer_does_not_hold_up_the_pooled_listener() {
    let (_root, addr) = start_pooled(4).await;
    let mut leaving = Client::log_in(addr).await;
    let _unread = leaving.start_download().await;
    drop(leaving);
    tokio::time::sleep(Duration::from_millis(200)).await;
    Client::log_in(addr).await;
}

#[tokio::test]
async fn a_client_that_replaces_its_data_connection_does_not_hold_up_the_pooled_listener() {
    let (_root, addr) = start_pooled(4).await;
    let mut client = Client::log_in(addr).await;
    let _unread = client.passive().await;
    client.send(&format!("RETR {BIG}\r\nEPSV")).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    Client::log_in(addr).await;
}

/// A range of one port is all that some firewalls let through.
#[tokio::test]
async fn pooled_mode_works_with_a_single_passive_port() {
    let (_root, addr) = start_pooled(1).await;
    let mut client = Client::log_in(addr).await;
    for _ in 0..2 {
        let data = client.passive().await;
        client.nlst_over(data).await;
    }
}

/// The entry of a data port ends when the data connection arrives. The port can then go to another
/// connection of the same client, and is not the first one's to give up anymore.
#[tokio::test]
async fn a_session_does_not_take_the_passive_port_of_another_one_in_pooled_mode() {
    let (_root, addr) = start_pooled(1).await;
    let mut first = Client::log_in(addr).await;
    let data = first.passive().await;
    first.nlst_over(data).await;

    let mut second = Client::log_in(addr).await;
    let reply = second.expect("EPSV", "229 ").await;
    let port: u16 = reply.split('|').nth(3).unwrap().parse().unwrap();
    // The only port is taken now.
    first.expect("EPSV", "425 ").await;
    first.expect("QUIT", "221 ").await;
    let mut end = String::new();
    in_time("QUIT", first.0.read_to_string(&mut end)).await.unwrap();

    let data = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    second.nlst_over(data).await;
}

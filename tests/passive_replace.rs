#![allow(missing_docs)]
//! A client that gives up on a data connection asks for another one, aborts, or leaves. The passive
//! port it was given first must then be closed, or a late connection to it could be taken for the new
//! one, and each transfer command that got a 150 reply must still get a completion reply (#439).

mod common;

use common::{TempRoot, TestServer};
use libunftp::{
    ServerBuilder,
    options::{ActivePassiveMode, Binder},
};
use std::{
    io,
    net::IpAddr,
    ops::RangeInclusive,
    sync::atomic::{AtomicU16, Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpSocket, TcpStream},
};
use unftp_sbe_fs::Filesystem;

const FILE: &str = "file.txt";

/// A server that goes silent must fail the test and not hang it.
async fn in_time<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future).await.expect("nothing happened")
}

struct Client(BufReader<TcpStream>);

impl Client {
    async fn log_in(control: TcpStream) -> Self {
        let mut client = Client(BufReader::new(control));
        client.expect_reply("220 ").await;
        client.expect("USER anonymous", "331 ").await;
        client.expect("PASS anonymous", "230 ").await;
        client
    }

    async fn send(&mut self, command: &str) {
        self.0.get_mut().write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
    }

    async fn reply(&mut self) -> String {
        let mut line = String::new();
        in_time(self.0.read_line(&mut line)).await.unwrap();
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

    /// Sends PASV or EPSV and returns the port.
    async fn passive(&mut self, command: &str) -> u16 {
        self.send(command).await;
        self.passive_reply().await
    }

    async fn passive_reply(&mut self) -> u16 {
        let reply = self.reply().await;
        let numbers: Vec<u16> = reply[4..].split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
        match (&reply[..4], numbers.as_slice()) {
            ("227 ", [_, _, _, _, high, low]) => high * 256 + low,
            ("229 ", [port]) => *port,
            _ => panic!("no passive port in {reply:?}"),
        }
    }

    /// Lists the root over a data connection. No reply may be left over from an earlier command.
    async fn list_over(&mut self, mut data: TcpStream) {
        self.expect("NLST", "150 ").await;
        let mut listing = String::new();
        in_time(data.read_to_string(&mut listing)).await.unwrap();
        assert_eq!(listing, format!("{FILE}\r\n"));
        self.expect_reply("226 ").await;
        self.expect("NOOP", "200 ").await;
    }
}

async fn start() -> (TestServer, Client) {
    let server = TestServer::start_with(|builder| builder.active_passive_mode(ActivePassiveMode::ActiveAndPassive)).await;
    std::fs::write(server.root.0.join(FILE), "content").unwrap();
    let client = Client::log_in(server.connect().await).await;
    (server, client)
}

/// Logs in to a server in pooled listener mode, which keeps its passive ports open for all sessions.
async fn start_pooled() -> (TempRoot, Client) {
    // The server can't take over open listeners for this range. Ports assigned by the OS, or in the
    // default passive range, could go to another test before the server binds them, so these are
    // below both. Six, because the last one is never used and a session needs two.
    static NEXT: AtomicU16 = AtomicU16::new(20_000);
    let ports = loop {
        let start = NEXT.fetch_add(6, Ordering::Relaxed);
        if (start..start + 6).all(|port| std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()) {
            break start..=start + 5;
        }
    };
    let root = TempRoot::new();
    std::fs::write(root.0.join(FILE), "content").unwrap();
    let storage_root = root.0.clone();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(storage_root.clone()).unwrap()))
        .passive_ports(ports)
        .pooled_listener_mode()
        .build()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    // `TestServer` can't be used, as it serves each connection in legacy mode.
    tokio::spawn(async move { server.listen_with_listener(listener).await.unwrap() });
    (root, Client::log_in(control).await)
}

async fn connect(port: u16) -> io::Result<TcpStream> {
    TcpStream::connect(("127.0.0.1", port)).await
}

async fn assert_closed(port: u16) {
    assert!(connect(port).await.is_err(), "passive port {port} is still open");
}

/// Makes the server connect to the client with PORT or EPRT.
async fn active(client: &mut Client, command: &str) -> TcpStream {
    active_with(client, command, "").await
}

/// The same, with `next` sent right behind the command.
async fn active_with(client: &mut Client, command: &str, next: &str) -> TcpStream {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let argument = match command {
        "PORT" => format!("127,0,0,1,{},{}", port / 256, port % 256),
        _ => format!("|1|127.0.0.1|{port}|"),
    };
    client.send(&format!("{command} {argument}{next}")).await;
    in_time(listener.accept()).await.unwrap().0
}

#[tokio::test(flavor = "current_thread")]
async fn a_passive_command_closes_the_port_of_the_previous_one() {
    let (_server, mut client) = start().await;
    for (first, second) in [("PASV", "PASV"), ("EPSV", "EPSV"), ("PASV", "EPSV"), ("EPSV", "PASV")] {
        let old = client.passive(first).await;
        let new = client.passive(second).await;
        assert_closed(old).await;
        client.list_over(connect(new).await.unwrap()).await;
    }
}

// On more than one thread the old listener can be accepting while the next command replaces it.
// The transfer must use the new connection whatever became of the old one. It takes many rounds to
// hit that moment. The clients run side by side, because on Linux each round waits for a delayed ACK
// between the two replies to NLST.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_racing_the_next_passive_command_does_not_replace_the_new_one() {
    async fn race(mut client: Client) {
        for _ in 0..50 {
            let old = client.passive("EPSV").await;
            let late = tokio::spawn(connect(old));
            let new = client.passive("EPSV").await;
            // The ports are random. If they are the same, the late connection is a proper one.
            if new != old {
                client.list_over(connect(new).await.unwrap()).await;
            }
            drop(late.await.unwrap());
        }
    }

    let mut clients = tokio::task::JoinSet::new();
    for _ in 0..10 {
        clients.spawn(async {
            let (_server, client) = start().await;
            race(client).await;
        });
        clients.spawn(async {
            let (_root, client) = start_pooled().await;
            race(client).await;
        });
    }
    while let Some(result) = clients.join_next().await {
        result.unwrap();
    }
}

#[derive(Debug, Default)]
struct OnePortBinder(u16);

#[async_trait::async_trait]
impl Binder for OnePortBinder {
    async fn bind(&mut self, ip: IpAddr, _: RangeInclusive<u16>) -> io::Result<TcpSocket> {
        let socket = TcpSocket::new_v4()?;
        #[cfg(not(windows))]
        socket.set_reuseaddr(true)?;
        socket.bind((ip, self.0).into())?;
        self.0 = socket.local_addr()?.port();
        Ok(socket)
    }
}

// The previous port must be closed before the next one is opened, not some time later.
#[tokio::test(flavor = "current_thread")]
async fn a_passive_command_can_reuse_the_only_port() {
    let server = TestServer::start_with(|builder| builder.binder(OnePortBinder::default())).await;
    std::fs::write(server.root.0.join(FILE), "content").unwrap();
    let mut client = Client::log_in(server.connect().await).await;
    let first = client.passive("PASV").await;
    let second = client.passive("PASV").await;
    assert_eq!(first, second);
    client.list_over(connect(second).await.unwrap()).await;
}

#[tokio::test(flavor = "current_thread")]
async fn active_and_passive_commands_replace_each_other() {
    let (_server, mut client) = start().await;
    for command in ["PORT", "EPRT"] {
        let old = client.passive("PASV").await;
        let data = active(&mut client, command).await;
        client.expect_reply("200 ").await;
        assert_closed(old).await;
        client.list_over(data).await;

        let _unused = active(&mut client, command).await;
        client.expect_reply("200 ").await;
        let port = client.passive("PASV").await;
        client.list_over(connect(port).await.unwrap()).await;
    }
}

// The client learns that its transfer failed before it learns the new port.
#[tokio::test(flavor = "current_thread")]
async fn a_waiting_transfer_fails_when_its_data_connection_is_replaced() {
    let (_server, mut client) = start().await;
    for command in ["PASV", "EPSV"] {
        client.passive(command).await;
        client.expect("NLST", "150 ").await;
        client.send(command).await;
        client.expect_reply("425 ").await;
        let port = client.passive_reply().await;
        client.list_over(connect(port).await.unwrap()).await;
    }
    for command in ["PORT", "EPRT"] {
        client.passive("PASV").await;
        client.expect("NLST", "150 ").await;
        let data = active(&mut client, command).await;
        client.expect_reply("425 ").await;
        client.expect_reply("200 ").await;
        client.list_over(data).await;
    }
}

// A command that gives up a waiting transfer has two replies: the one that completes the transfer and
// its own. A client may send the next command without waiting for them, and must not get the reply to
// that one in between, as it could only tell them apart by their order. It takes a few rounds,
// because a server that gets this wrong still picks the right order now and then.
#[tokio::test(flavor = "current_thread")]
async fn both_replies_precede_the_reply_to_the_next_command() {
    async fn wait_for_connection(client: &mut Client) {
        client.passive("EPSV").await;
        client.expect("NLST", "150 ").await;
    }

    let (_server, mut legacy) = start().await;
    let (_root, mut pooled) = start_pooled().await;
    for _ in 0..10 {
        for client in [&mut legacy, &mut pooled] {
            for (command, transfer_reply, reply) in [("ABOR", "426 ", "226 "), ("PASV", "425 ", "227 "), ("EPSV", "425 ", "229 ")] {
                wait_for_connection(client).await;
                client.send(&format!("{command}\r\nNOOP")).await;
                client.expect_reply(transfer_reply).await;
                client.expect_reply(reply).await;
                client.expect_reply("200 Successful").await;
            }
        }
        // The pooled server does not allow active mode.
        for command in ["PORT", "EPRT"] {
            wait_for_connection(&mut legacy).await;
            let _data = active_with(&mut legacy, command, "\r\nNOOP").await;
            legacy.expect_reply("425 ").await;
            legacy.expect_reply(&format!("200 {command}")).await;
            legacy.expect_reply("200 Successful").await;
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn abor_closes_the_passive_port() {
    let (_server, mut client) = start().await;
    let port = client.passive("PASV").await;
    client.expect("ABOR", "226 ").await;
    assert_closed(port).await;
    client.expect("NLST", "425 ").await;

    // RFC 959: 426 for the transfer that is aborted, then 226 for ABOR.
    let port = client.passive("PASV").await;
    client.expect("NLST", "150 ").await;
    client.expect("ABOR", "426 ").await;
    client.expect_reply("226 ").await;
    assert_closed(port).await;

    // A data connection that is open but unused is closed too.
    let port = client.passive("PASV").await;
    let mut data = connect(port).await.unwrap();
    // The server closes the port when it has taken the connection.
    while connect(port).await.is_ok() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    client.expect("ABOR", "226 ").await;
    assert_eq!(data.read(&mut [0; 1]).await.unwrap(), 0);
    client.expect("NLST", "425 ").await;

    let port = client.passive("PASV").await;
    client.list_over(connect(port).await.unwrap()).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_passive_command_does_not_harm_a_running_transfer() {
    let (server, mut client) = start().await;
    // More than the socket buffers hold, so that the transfer runs until the client reads.
    let content: Vec<u8> = (0..32 * 1024 * 1024_u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(server.root.0.join("big"), &content).unwrap();

    let port = client.passive("PASV").await;
    let mut data = connect(port).await.unwrap();
    client.expect("RETR big", "150 ").await;
    let mut received = vec![0; 1024];
    data.read_exact(&mut received).await.unwrap();
    client.send("PASV").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    data.read_to_end(&mut received).await.unwrap();
    assert!(received == content, "the download is damaged: {} bytes", received.len());

    // PASV waits for the transfer, and then its reply can overtake the one to RETR.
    let mut port = None;
    for _ in 0..2 {
        let reply = client.reply().await;
        match &reply[..4] {
            "226 " => {}
            "227 " => port = Some(reply),
            _ => panic!("unexpected reply {reply:?}"),
        }
    }
    assert!(port.is_some(), "no reply to PASV");
    std::fs::remove_file(server.root.0.join("big")).unwrap();
    let port = client.passive("PASV").await;
    client.list_over(connect(port).await.unwrap()).await;
}

// The server must not go on waiting for a connection that it has already had.
#[tokio::test(flavor = "current_thread")]
async fn a_transfer_gets_a_completion_reply_after_a_reset_data_connection() {
    let (_server, mut client) = start().await;
    let port = client.passive("PASV").await;
    // Nothing is awaited here, so the connection is reset before the server gets to accept it.
    let data = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    data.set_nonblocking(true).unwrap();
    let data = TcpStream::from_std(data).unwrap();
    data.set_zero_linger().unwrap();
    drop(data);
    tokio::time::sleep(Duration::from_millis(50)).await;
    client.send("NLST").await;
    let mut reply = client.reply().await;
    if reply.starts_with("150 ") {
        reply = client.reply().await;
    }
    assert!(reply.starts_with("425 ") || reply.starts_with("426 "), "{reply}");
}

#[tokio::test(flavor = "current_thread")]
async fn the_passive_port_closes_with_the_control_connection() {
    let (server, mut client) = start().await;
    let after_quit = client.passive("PASV").await;
    client.expect("QUIT", "221 ").await;
    let mut client = Client::log_in(server.connect().await).await;
    let after_disconnect = client.passive("PASV").await;
    drop(client);

    // Nothing tells the client when the server is done, but it must not take the 15 seconds that the
    // server waits for a data connection. Connecting would end that wait, so try to take the port.
    in_time(async {
        for port in [after_quit, after_disconnect] {
            while std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await;
}

// The passive port stays open in this mode, but the replies are the same.
#[tokio::test(flavor = "current_thread")]
async fn abor_completes_a_waiting_transfer_in_pooled_mode() {
    let (_root, mut client) = start_pooled().await;
    client.passive("EPSV").await;
    client.expect("NLST", "150 ").await;
    client.expect("ABOR", "426 ").await;
    client.expect_reply("226 ").await;
    client.expect("NLST", "425 ").await;
}

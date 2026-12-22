#![allow(missing_docs)]
//! A client can open a data connection and never use it: it opens another one, or leaves. The server
//! must then close the unused one. It used to keep it for five minutes, and with it the storage
//! back-end of the session, which for a file system back-end can be a handle on the directory served.

pub mod common;

use common::TestServer;
use libunftp::options::ActivePassiveMode;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

const IDLE_TIMEOUT_SECS: u64 = 1;

/// A server that goes silent must fail the test and not hang it.
async fn in_time<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future).await.expect("nothing happened")
}

struct Client(BufReader<TcpStream>);

impl Client {
    async fn log_in(server: &TestServer) -> Self {
        let mut client = Client(BufReader::new(server.connect().await));
        client.expect_reply("220 ").await;
        client.expect("USER anonymous", "331 ").await;
        client.expect("PASS anonymous", "230 ").await;
        client
    }

    async fn expect_reply(&mut self, code: &str) -> String {
        let mut line = String::new();
        in_time(self.0.read_line(&mut line)).await.unwrap();
        assert!(line.starts_with(code), "expected {code}, got {line:?}");
        line
    }

    async fn expect(&mut self, command: &str, code: &str) -> String {
        self.0.get_mut().write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
        self.expect_reply(code).await
    }

    /// Opens a data connection with PORT. The server has taken it into use when this returns.
    async fn open_data_connection(&mut self) -> TcpStream {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        self.expect(&format!("PORT 127,0,0,1,{},{}", port / 256, port % 256), "200 ").await;
        in_time(listener.accept()).await.unwrap().0
    }
}

async fn start() -> TestServer {
    let server = TestServer::start_with(|builder| {
        builder
            .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
            .idle_session_timeout(IDLE_TIMEOUT_SECS)
    })
    .await;
    std::fs::write(server.root.0.join("file.txt"), "content").unwrap();
    server
}

async fn assert_closed_by_server(mut data: TcpStream) {
    assert_eq!(in_time(data.read(&mut [0; 1])).await.unwrap(), 0, "data on an unused connection");
}

#[tokio::test(flavor = "current_thread")]
async fn a_replaced_data_connection_is_closed() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    let unused = client.open_data_connection().await;
    let mut data = client.open_data_connection().await;
    assert_closed_by_server(unused).await;

    // The connection that replaced it works.
    client.expect("RETR file.txt", "150 ").await;
    let mut content = String::new();
    in_time(data.read_to_string(&mut content)).await.unwrap();
    assert_eq!(content, "content");
    client.expect_reply("226 ").await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_unused_data_connection_closes_after_quit() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    let unused = client.open_data_connection().await;
    client.expect("QUIT", "221 ").await;
    assert_closed_by_server(unused).await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_unused_data_connection_closes_when_the_control_connection_is_lost() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    let unused = client.open_data_connection().await;
    drop(client);
    assert_closed_by_server(unused).await;
}

// The replaced connection ends while the next one is in use. That must not make the session look idle,
// or the client gets 221 instead of 226 after a transfer that takes longer than the idle timeout.
#[tokio::test(flavor = "current_thread")]
async fn a_long_transfer_after_a_replaced_data_connection_is_not_idle() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    let _unused = client.open_data_connection().await;
    let mut data = client.open_data_connection().await;

    client.expect("STOR upload.txt", "150 ").await;
    data.write_all(b"slow ").await.unwrap();
    tokio::time::sleep(Duration::from_secs(2 * IDLE_TIMEOUT_SECS)).await;
    data.write_all(b"upload").await.unwrap();
    drop(data);

    client.expect_reply("226 ").await;
    assert_eq!(std::fs::read_to_string(server.root.0.join("upload.txt")).unwrap(), "slow upload");
}

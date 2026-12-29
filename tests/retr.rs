#![allow(missing_docs)]
//! `RETR` of a file that does not exist must be refused with 550 and without a 150 reply first. Some
//! clients look for a free file name with `RETR` and take the 150 as proof that the file exists.

pub mod common;

use async_trait::async_trait;
use common::{TempRoot, TestServer};
use libunftp::{ServerBuilder, options::ActivePassiveMode};
use std::{
    fmt::Debug,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use unftp_core::{
    auth::DefaultUser,
    storage::{Error, ErrorKind, Fileinfo, Result, StorageBackend},
};
use unftp_sbe_fs::{Filesystem, Meta};

/// A server that goes silent must fail the test and not hang it.
async fn in_time<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future).await.expect("nothing happened")
}

struct Client(BufReader<TcpStream>);

impl Client {
    async fn log_in(server: &TestServer) -> Self {
        Self::log_in_as(server, "anonymous").await
    }

    async fn log_in_as(server: &TestServer, user: &str) -> Self {
        let mut client = Client(BufReader::new(server.connect().await));
        client.expect_reply("220 ").await;
        client.expect(&format!("USER {user}"), "331 ").await;
        client.expect("PASS test", "230 ").await;
        client
    }

    async fn expect_reply(&mut self, reply: &str) -> String {
        let mut line = String::new();
        in_time(self.0.read_line(&mut line)).await.unwrap();
        assert!(line.starts_with(reply), "expected {reply}, got {line:?}");
        line
    }

    async fn expect(&mut self, command: &str, reply: &str) -> String {
        self.0.get_mut().write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
        self.expect_reply(reply).await
    }

    /// Opens a data connection with PORT.
    async fn active(&mut self) -> TcpStream {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        self.expect(&format!("PORT 127,0,0,1,{},{}", port / 256, port % 256), "200 ").await;
        in_time(listener.accept()).await.unwrap().0
    }

    /// Asks for a passive port and does not connect to it yet.
    async fn passive(&mut self) -> u16 {
        let reply = self.expect("EPSV", "229 ").await;
        reply.split('|').nth(3).unwrap().parse().unwrap()
    }

    async fn retrieve(&mut self, mut data: TcpStream) {
        self.expect("RETR file.txt", "150 ").await;
        let mut content = String::new();
        in_time(data.read_to_string(&mut content)).await.unwrap();
        assert_eq!(content, "content");
        self.expect_reply("226 ").await;
    }
}

async fn start() -> TestServer {
    let server = TestServer::start_with(|builder| builder.active_passive_mode(ActivePassiveMode::ActiveAndPassive)).await;
    std::fs::write(server.root.0.join("file.txt"), "content").unwrap();
    server
}

// What a scanner does that looks for a free name before it uploads.
#[tokio::test(flavor = "current_thread")]
async fn a_missing_file_is_refused_at_once_and_can_be_stored_next() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    let mut data = client.active().await;
    client.expect("RETR scan.pdf", "550 File not found").await;
    // The transfer is over, so the data connection is too.
    assert_eq!(in_time(data.read(&mut [0; 1])).await.unwrap(), 0);
    client.expect("NOOP", "200 ").await;

    let mut data = client.active().await;
    client.expect("STOR scan.pdf", "150 ").await;
    data.write_all(b"scan").await.unwrap();
    drop(data);
    client.expect_reply("226 ").await;
    assert_eq!(std::fs::read(server.root.0.join("scan.pdf")).unwrap(), b"scan");
}

#[tokio::test(flavor = "current_thread")]
async fn a_missing_file_is_refused_before_the_client_connects_to_the_passive_port() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    client.passive().await;
    client.expect("RETR missing", "550 ").await;
    client.expect("RETR file.txt", "425 ").await;

    let port = client.passive().await;
    let data = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    client.retrieve(data).await;
}

// A client that connects late must not get the data connection of its next transfer. The refusal closes
// the port, and a fresh EPSV that gets another port leaves it closed.
#[tokio::test(flavor = "current_thread")]
async fn a_late_connection_after_a_refusal_does_not_replace_the_next_one() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    // The ports are random. If they are the same, nothing tells the late connection from the right one, so
    // this test is about two different ports.
    let new = loop {
        let old = client.passive().await;
        client.expect("RETR missing", "550 ").await;
        assert!(TcpStream::connect(("127.0.0.1", old)).await.is_err(), "the port is open after the refusal");
        let new = client.passive().await;
        if new != old {
            assert!(TcpStream::connect(("127.0.0.1", old)).await.is_err(), "the port is open after the next EPSV");
            break new;
        }
    };
    let data = TcpStream::connect(("127.0.0.1", new)).await.unwrap();
    client.retrieve(data).await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_existing_file_is_sent() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    let data = client.active().await;
    client.retrieve(data).await;
}

#[tokio::test(flavor = "current_thread")]
async fn without_a_data_connection_the_reply_is_425() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    client.expect("RETR file.txt", "425 ").await;
    client.expect("RETR missing", "425 ").await;
}

// Looking for the file is part of the download, so it takes the permission to download and no other.
#[tokio::test(flavor = "current_thread")]
async fn a_user_who_may_only_download_gets_the_same_refusal() {
    let server = common::permissions::server().await;
    let mut client = Client::log_in_as(&server, "download").await;
    client.expect("SIZE payload", "550 Permission denied").await;
    client.passive().await;
    client.expect("RETR missing", "550 File not found").await;
}

// The replies must not tell this user which files exist.
#[tokio::test(flavor = "current_thread")]
async fn a_user_who_may_not_download_gets_the_same_replies_for_any_file() {
    let server = common::permissions::server().await;
    let mut client = Client::log_in_as(&server, "list").await;
    for file in ["payload", "missing"] {
        let port = client.passive().await;
        let _data = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        client.expect(&format!("RETR {file}"), "150 ").await;
        client.expect_reply("550 Permission denied").await;
    }
}

/// Serves files that it can't describe.
#[derive(Debug)]
struct WithoutMetadata(Filesystem);

#[async_trait]
impl StorageBackend<DefaultUser> for WithoutMetadata {
    type Metadata = Meta;

    async fn metadata<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P) -> Result<Meta> {
        Err(Error::from(ErrorKind::CommandNotImplemented))
    }

    async fn list<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, path: P) -> Result<Vec<Fileinfo<PathBuf, Meta>>> {
        self.0.list(user, path).await
    }

    async fn get<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, path: P, start_pos: u64) -> Result<Box<dyn AsyncRead + Send + Sync + Unpin>> {
        self.0.get(user, path, start_pos).await
    }

    async fn put<P: AsRef<Path> + Send + Debug, R: AsyncRead + Send + Sync + Unpin + 'static>(
        &self,
        user: &DefaultUser,
        input: R,
        path: P,
        start_pos: u64,
    ) -> Result<u64> {
        self.0.put(user, input, path, start_pos).await
    }

    async fn del<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, path: P) -> Result<()> {
        self.0.del(user, path).await
    }

    async fn mkd<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, path: P) -> Result<()> {
        self.0.mkd(user, path).await
    }

    async fn rename<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, from: P, to: P) -> Result<()> {
        self.0.rename(user, from, to).await
    }

    async fn rmd<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, path: P) -> Result<()> {
        self.0.rmd(user, path).await
    }

    async fn cwd<P: AsRef<Path> + Send + Debug>(&self, user: &DefaultUser, path: P) -> Result<()> {
        self.0.cwd(user, path).await
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_back_end_without_metadata_still_sends_files() {
    let root = TempRoot::new();
    std::fs::write(root.0.join("file.txt"), "content").unwrap();
    let storage_root = root.0.clone();
    let server = ServerBuilder::new(Box::new(move || WithoutMetadata(Filesystem::new(storage_root.clone()).unwrap())))
        .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
        .build()
        .unwrap();
    let server = TestServer::serve(root, server).await;
    let mut client = Client::log_in(&server).await;
    let data = client.active().await;
    client.retrieve(data).await;
}

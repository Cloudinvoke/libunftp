#![allow(missing_docs)]
//! Every command takes a relative path from the working directory at the time it is sent, and commands
//! that are sent without waiting for the replies are carried out one after the other.

mod common;

use common::TestServer;
use libunftp::options::SiteMd5;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};

struct Client(BufReader<TcpStream>);

impl Client {
    async fn log_in(server: &TestServer) -> Self {
        let mut client = Client(BufReader::new(server.connect().await));
        client.expect_reply("220 ").await;
        client.expect("USER anonymous", "331 ").await;
        client.expect("PASS anonymous", "230 ").await;
        client
    }

    async fn send(&mut self, commands: &str) {
        self.0.get_mut().write_all(format!("{commands}\r\n").as_bytes()).await.unwrap();
    }

    /// Reads a reply of one or more lines.
    async fn reply(&mut self) -> String {
        let mut reply = String::new();
        loop {
            let start = reply.len();
            tokio::time::timeout(Duration::from_secs(5), self.0.read_line(&mut reply))
                .await
                .expect("no reply")
                .unwrap();
            let line = &reply[start..];
            assert!(!line.is_empty(), "connection closed after {reply:?}");
            if line.len() > 3 && line.as_bytes()[..3].iter().all(u8::is_ascii_digit) && line.as_bytes()[3] == b' ' {
                return reply;
            }
        }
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

    async fn expect_pwd(&mut self, path: &str) {
        let reply = self.expect("PWD", "257 ").await;
        assert!(reply.contains(&format!("\"{path}\"")), "expected {path}, got {reply:?}");
    }
}

/// The root and `sub` have a file of the same name, so a path taken from the wrong one is found too.
async fn start() -> TestServer {
    let server = TestServer::start_with(|builder| builder.sitemd5(SiteMd5::All)).await;
    std::fs::create_dir_all(server.root.0.join("sub/deep")).unwrap();
    std::fs::write(server.root.0.join("file"), "root").unwrap();
    std::fs::write(server.root.0.join("sub/file"), "in sub").unwrap();
    std::fs::write(server.root.0.join("sub/only-in-sub"), "").unwrap();
    server
}

#[tokio::test]
async fn mlst_and_stat_take_a_relative_path_from_the_working_directory() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    client.expect("CWD sub", "250 ").await;

    let reply = client.expect("MLST file", "250-").await;
    assert!(reply.contains("size=6;") && reply.contains(" /sub/file\r\n"), "{reply}");
    client.expect("MLST only-in-sub", "250-").await;
    let reply = client.expect("MLST /file", "250-").await;
    assert!(reply.contains("size=4;") && reply.contains(" /file\r\n"), "{reply}");

    let reply = client.expect("STAT .", "200-").await;
    assert!(reply.contains("only-in-sub"), "{reply}");
    let reply = client.expect("STAT /", "200-").await;
    assert!(!reply.contains("only-in-sub"), "{reply}");
}

#[tokio::test]
async fn stat_of_a_path_that_is_not_utf8_keeps_the_connection() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    client.0.get_mut().write_all(b"STAT caf\xe9\r\n").await.unwrap();
    client.expect_reply("550 ").await;
    client.expect("NOOP", "200 ").await;
}

/// Many clients open the data connection first and then go to the directory of the file.
#[tokio::test]
async fn a_transfer_uses_the_working_directory_at_the_time_of_the_command() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;

    let mut data = client.passive().await;
    client.expect("CWD sub", "250 ").await;
    client.expect("RETR file", "150 ").await;
    let mut content = String::new();
    data.read_to_string(&mut content).await.unwrap();
    assert_eq!(content, "in sub");
    client.expect_reply("226 ").await;

    let mut data = client.passive().await;
    client.expect("CWD deep", "250 ").await;
    client.expect("STOR new", "150 ").await;
    data.write_all(b"new").await.unwrap();
    drop(data);
    client.expect_reply("226 ").await;
    assert_eq!(std::fs::read_to_string(server.root.0.join("sub/deep/new")).unwrap(), "new");
}

#[tokio::test]
async fn cwd_resolves_dot_segments() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    for (command, pwd) in [
        ("CWD sub", "/sub"),
        ("CWD ..", "/"),
        ("CWD sub/deep/..", "/sub"),
        ("CWD ./deep", "/sub/deep"),
        ("CDUP", "/sub"),
        ("CWD /sub/../sub/.", "/sub"),
        ("CWD ../../..", "/"),
        ("CDUP", "/"),
    ] {
        client.expect(command, "2").await;
        client.expect_pwd(pwd).await;
    }
    client.expect("CWD sub/../absent", "550 ").await;
    client.expect_pwd("/").await;
}

#[tokio::test]
async fn pipelined_commands_run_and_reply_in_order() {
    let server = start().await;
    let mut client = Client::log_in(&server).await;
    for i in 0..20 {
        client
            .send(&format!(
                "MKD d{i}\r\nCWD d{i}\r\nMLST .\r\nSIZE /file\r\nPWD\r\nMDTM /absent\r\nSITE MD5 /file\r\nSTAT /absent\r\nCDUP\r\nRMD d{i}\r\nDELE /absent\r\nPWD"
            ))
            .await;
        for code in [
            "257 ",
            "250 ",
            "250-",
            "213 4",
            "257 ",
            "550 ",
            "213 ",
            "550 ",
            "2",
            "250 ",
            "550 ",
            "257 \"/\"",
        ] {
            client.expect_reply(code).await;
        }
    }
}

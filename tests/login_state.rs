#![allow(missing_docs)]

//! Checks that the login state of a session cannot be abused ([RFC 959, section 5.4](https://www.rfc-editor.org/rfc/rfc959#section-5.4)).
//!
//! `USER` and `PASS` are two commands, and the password is checked in the background, so a client
//! can send other commands between them, or before the check is done. Whatever the order, a
//! session must only ever act as the user whose password was accepted.

pub mod common;

use async_trait::async_trait;
use common::{TempRoot, TestServer};
use libunftp::options::ActivePassiveMode;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Mutex, Semaphore};
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal, StoragePermissions, UserDetail, UserDetailError, UserDetailProvider};
use unftp_sbe_fs::Filesystem;

// Give each identity a distinct home and policy: STAT alone only checks the session name,
// whereas filesystem results and denied writes also check the effective authenticated user.
#[derive(Debug)]
struct LoginUser {
    name: String,
    home: PathBuf,
}
impl std::fmt::Display for LoginUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.name.fmt(f)
    }
}
impl UserDetail for LoginUser {
    fn home(&self) -> Option<&Path> {
        Some(&self.home)
    }
    fn storage_permissions(&self) -> StoragePermissions {
        if self.name == "alice" {
            StoragePermissions::all() - StoragePermissions::WRITE_OPS
        } else {
            StoragePermissions::all()
        }
    }
}
#[derive(Debug)]
struct LoginUsers(PathBuf);
#[async_trait]
impl UserDetailProvider for LoginUsers {
    type User = LoginUser;
    async fn provide_user_detail(&self, principal: &Principal) -> Result<LoginUser, UserDetailError> {
        Ok(LoginUser {
            name: principal.username.clone(),
            home: self.0.join(&principal.username),
        })
    }
}

/// Accepts the password `good` for every user. The password `slow` is good too, but its check only
/// finishes when the test adds a permit, so that the test decides the order of events.
#[derive(Debug)]
struct GatedAuthenticator(Arc<Semaphore>);

#[async_trait]
impl Authenticator for GatedAuthenticator {
    async fn authenticate(&self, username: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
        match creds.password.as_deref() {
            Some("good") => {}
            Some("slow") => self.0.acquire().await.unwrap().forget(),
            _ => return Err(AuthenticationError::BadPassword),
        }
        Ok(Principal {
            username: username.to_string(),
        })
    }
}

// TCP reads need not align with reply lines. Keep buffered bytes for the next reply,
// and terminate multiline replies only on the opening code followed by a space.
async fn read_reply(reader: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<String> {
    let mut reply = String::new();
    let mut code = None;
    loop {
        let start = reply.len();
        if reader.read_line(&mut reply).await? == 0 || !reply.ends_with("\r\n") {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "incomplete FTP reply"));
        }
        let line = &reply.as_bytes()[start..];
        if code.is_none() {
            if line.len() < 5 || !line[..3].iter().all(u8::is_ascii_digit) || !matches!(line[3], b' ' | b'-') {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid FTP reply"));
            }
            code = Some([line[0], line[1], line[2]]);
        }
        if line.len() >= 4 && line[..3] == code.unwrap() && line[3] == b' ' {
            return Ok(reply);
        }
    }
}

struct Client {
    reader: Mutex<BufReader<OwnedReadHalf>>,
    writer: Mutex<OwnedWriteHalf>,
    server: TestServer,
    gate: Arc<Semaphore>,
}

impl Client {
    async fn connect() -> Self {
        let gate = Arc::new(Semaphore::new(0));
        let authenticator = Arc::new(GatedAuthenticator(gate.clone()));
        let root = TempRoot::new();
        for (name, content) in [("alice", "alice"), ("admin", "administrator")] {
            std::fs::create_dir(root.0.join(name)).unwrap();
            std::fs::write(root.0.join(name).join("identity"), content).unwrap();
        }
        let path = root.0.clone();
        let server = libunftp::ServerBuilder::new(Box::new(move || Filesystem::new(&path).unwrap()))
            .user_detail_provider(Arc::new(LoginUsers(root.0.clone())))
            .authenticator(authenticator)
            .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
            .build()
            .unwrap();
        let server = TestServer::serve(root, server).await;
        let (reader, writer) = server.connect().await.into_split();
        let client = Self {
            reader: Mutex::new(BufReader::new(reader)),
            writer: Mutex::new(writer),
            server,
            gate,
        };
        client.expect("220").await;
        client
    }

    async fn expect(&self, code: &str) -> String {
        let reply = tokio::time::timeout(Duration::from_secs(5), async { read_reply(&mut *self.reader.lock().await).await })
            .await
            .unwrap_or_else(|_| panic!("no complete reply, expected {code}"))
            .expect("failed to read FTP reply");
        assert!(reply.starts_with(code), "expected {code}, got {reply:?}");
        reply
    }

    async fn send(&self, command: &str) {
        self.writer.lock().await.write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
    }

    async fn command(&self, command: &str, code: &str) -> String {
        self.send(command).await;
        self.expect(code).await
    }

    /// Checks who the server thinks is logged in.
    async fn assert_user(&self, username: &str) {
        let status = self.command("STAT", "211").await;
        assert!(status.contains(&format!("user: {username}")), "expected {username}, got {status:?}");
        // The same path resolves to different bytes in each user's confined backend.
        let size = if username == "alice" { 5 } else { 13 };
        assert_eq!(self.command("SIZE identity", "213").await, format!("213 {size}\r\n"));
        if username == "alice" {
            self.command("DELE identity", "550").await;
            assert_eq!(std::fs::read(self.server.root.0.join("alice/identity")).unwrap(), b"alice");
        }
    }
}

/// Every command that needs a login, apart from the data commands, which
/// `unauthenticated_data_commands_return_530_before_data_tls_check` in `ftps.rs` covers.
const PROTECTED: [&str; 24] = [
    "ABOR",
    "ACCT x",
    "ALLO 1",
    "CCC",
    "CDUP",
    "CWD /",
    "DELE f",
    "MDTM f",
    "MFMT 20200101000000 f",
    "MKD d",
    "MLST f",
    "MODE S",
    "PASV",
    "PWD",
    "REST 1",
    "RMD d",
    "RNFR f",
    "RNTO f",
    "SITE MD5 f",
    "SIZE f",
    "STAT",
    "STRU F",
    "SYST",
    "TYPE I",
];

#[tokio::test(flavor = "current_thread")]
async fn commands_need_a_finished_login() {
    let client = Client::connect().await;
    let assert_refused = async || {
        for command in PROTECTED {
            client.command(command, "530").await;
        }
    };

    assert_refused().await;
    client.command("PASS good", "503").await;
    assert_refused().await;
    client.command("USER alice", "331").await;
    assert_refused().await;
    client.command("PASS wrong", "530").await;
    assert_refused().await;

    // A name without a password is not enough, also not after an earlier failure.
    client.command("USER alice", "331").await;
    assert_refused().await;
    client.command("PASS good", "230").await;
    client.assert_user("alice").await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_logged_in_session_cannot_switch_user() {
    let client = Client::connect().await;
    client.command("USER alice", "331").await;
    client.command("PASS good", "230").await;

    client.command("USER admin", "503").await;
    client.assert_user("alice").await;
    client.command("PASS good", "530").await;
    client.assert_user("alice").await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_second_user_before_the_password_does_not_replace_the_first() {
    let client = Client::connect().await;
    client.command("USER alice", "331").await;
    client.command("USER admin", "503").await;
    client.command("PASS good", "230").await;
    client.assert_user("alice").await;
}

// lftp does this with `ftp:sync-mode off`. Its commands used to be refused with 530.
#[tokio::test(flavor = "current_thread")]
async fn commands_sent_after_the_password_wait_for_its_outcome() {
    let client = Client::connect().await;
    client.command("USER alice", "331").await;
    client.send("PASS slow\r\nSIZE identity").await;
    let early = tokio::time::timeout(Duration::from_millis(200), client.expect("")).await;
    assert!(early.is_err(), "a command overtook the password check: {early:?}");
    client.gate.add_permits(1);
    client.expect("230").await;
    client.expect("213 5").await;

    // Waiting for the outcome must not mean assuming that it is good.
    let client = Client::connect().await;
    client
        .send("USER alice\r\nPASS wrong\r\nSIZE identity\r\nUSER alice\r\nPASS good\r\nSIZE identity")
        .await;
    for code in ["331", "530", "530", "331", "230", "213 5"] {
        client.expect(code).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_name_cannot_change_while_the_password_is_checked() {
    let client = Client::connect().await;
    client.command("USER alice", "331").await;

    // If this second password were checked along with the first, its failure would let the client
    // send another USER, and the first check would then log alice in under that name.
    client.send("PASS slow\r\nPASS wrong\r\nUSER admin").await;
    client.gate.add_permits(1);
    client.expect("230").await;
    client.expect("530").await;
    client.expect("503").await;
    client.assert_user("alice").await;
}

// Prove the privileged fixture really grants access, so a blanket denial cannot pass
// the rejected-switch tests above.
#[tokio::test(flavor = "current_thread")]
async fn a_fresh_admin_login_uses_its_own_home_and_permissions() {
    let client = Client::connect().await;
    client.command("USER admin", "331").await;
    client.command("PASS good", "230").await;
    client.assert_user("admin").await;
    client.command("DELE identity", "250").await;
    assert!(!client.server.root.0.join("admin/identity").exists());
    assert_eq!(std::fs::read(client.server.root.0.join("alice/identity")).unwrap(), b"alice");
}

#[tokio::test(flavor = "current_thread")]
async fn reply_reader_handles_fragmented_and_adjacent_replies() {
    // A one-byte buffer forces fragments within codes and CRLF, without sleeps.
    let replies = b"213 5\r\n211-Status\r\n213 not the terminator\r\n211 End\r\n250 Done\r\n";
    for capacity in [1, 4096] {
        let mut reader = BufReader::with_capacity(capacity, &replies[..]);
        assert_eq!(read_reply(&mut reader).await.unwrap(), "213 5\r\n");
        assert_eq!(read_reply(&mut reader).await.unwrap(), "211-Status\r\n213 not the terminator\r\n211 End\r\n");
        assert_eq!(read_reply(&mut reader).await.unwrap(), "250 Done\r\n");
    }

    let mut reader = BufReader::new(&b"213 5\r"[..]);
    assert_eq!(read_reply(&mut reader).await.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
}

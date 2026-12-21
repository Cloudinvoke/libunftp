#![allow(missing_docs)]

//! Checks that the login state of a session cannot be abused ([RFC 959, section 5.4](https://www.rfc-editor.org/rfc/rfc959#section-5.4)).
//!
//! `USER` and `PASS` are two commands, and the password is checked in the background, so a client
//! can send other commands between them, or before the check is done. Whatever the order, a
//! session must only ever act as the user whose password was accepted.

pub mod common;

use async_trait::async_trait;
use common::{TestServer, read_from_server, send_to_server};
use libunftp::options::ActivePassiveMode;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal};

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

struct Client {
    stream: TcpStream,
    _server: TestServer,
    gate: Arc<Semaphore>,
}

impl Client {
    async fn connect() -> Self {
        let gate = Arc::new(Semaphore::new(0));
        let authenticator = Arc::new(GatedAuthenticator(gate.clone()));
        let server = TestServer::start_with(|builder| builder.authenticator(authenticator).active_passive_mode(ActivePassiveMode::ActiveAndPassive)).await;
        let client = Self {
            stream: server.connect().await,
            _server: server,
            gate,
        };
        client.expect("220").await;
        client
    }

    async fn expect(&self, code: &str) -> String {
        let mut buffer = [0; 1024];
        let reply = tokio::time::timeout(Duration::from_secs(5), read_from_server(&mut buffer, &self.stream))
            .await
            .unwrap_or_else(|_| panic!("no reply, expected {code}"));
        assert!(reply.starts_with(code), "expected {code}, got {reply:?}");
        reply.to_string()
    }

    async fn command(&self, command: &str, code: &str) -> String {
        send_to_server(&format!("{command}\r\n"), &self.stream).await;
        self.expect(code).await
    }

    /// Checks who the server thinks is logged in.
    async fn assert_user(&self, username: &str) {
        let status = self.command("STAT", "211").await;
        assert!(status.contains(&format!("user: {username}")), "expected {username}, got {status:?}");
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

#[tokio::test(flavor = "current_thread")]
async fn commands_are_refused_while_the_password_is_checked() {
    let client = Client::connect().await;
    client.command("USER alice", "331").await;
    send_to_server("PASS slow\r\n", &client.stream).await;
    for command in PROTECTED {
        client.command(command, "530").await;
    }
    client.gate.add_permits(1);
    client.expect("230").await;
    client.assert_user("alice").await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_name_cannot_change_while_the_password_is_checked() {
    let client = Client::connect().await;
    client.command("USER alice", "331").await;
    send_to_server("PASS slow\r\n", &client.stream).await;

    // If this second password were checked too, its failure would let the client send another
    // USER, and the first check would then log alice in under that name.
    client.command("PASS wrong", "503").await;
    client.command("USER admin", "503").await;

    client.gate.add_permits(1);
    client.expect("230").await;
    client.assert_user("alice").await;
}

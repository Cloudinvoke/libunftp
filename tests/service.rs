#![allow(missing_docs)]

use async_trait::async_trait;
use libunftp::ServerBuilder;
use libunftp::options::{FailedLoginsBlock, FailedLoginsPolicy};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal};
use unftp_sbe_fs::Filesystem;

#[derive(Debug)]
struct PasswordAuthenticator;

#[async_trait]
impl Authenticator for PasswordAuthenticator {
    async fn authenticate(&self, username: &str, credentials: &Credentials) -> Result<Principal, AuthenticationError> {
        if username == "test" && credentials.password.as_deref() == Some("correct") {
            Ok(Principal {
                username: username.to_string(),
            })
        } else {
            Err(AuthenticationError::BadPassword)
        }
    }
}

async fn command(stream: &mut BufReader<TcpStream>, input: &str) -> String {
    stream.get_mut().write_all(format!("{input}\r\n").as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_line(&mut reply).await.unwrap();
    reply
}

#[tokio::test(flavor = "current_thread")]
async fn failed_logins_are_shared_across_service_calls() {
    let root = std::env::temp_dir();
    let server = Arc::new(
        ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
            .authenticator(Arc::new(PasswordAuthenticator))
            .failed_logins_policy(FailedLoginsPolicy::new(2, Duration::from_secs(60), FailedLoginsBlock::User))
            .build()
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();

    for password in ["wrong", "wrong", "correct"] {
        let stream = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let server = Arc::clone(&server);
        let service = tokio::spawn(async move { server.service(accepted).await.unwrap() });
        let mut stream = BufReader::new(stream);

        let mut greeting = String::new();
        stream.read_line(&mut greeting).await.unwrap();
        assert!(greeting.starts_with("220"), "{greeting:?}");
        assert_eq!(command(&mut stream, "USER test").await, "331 Password Required\r\n");
        assert_eq!(command(&mut stream, &format!("PASS {password}")).await, "530 Authentication failed\r\n");

        drop(stream);
        tokio::time::timeout(Duration::from_secs(5), service)
            .await
            .expect("service did not finish")
            .unwrap();
    }
}

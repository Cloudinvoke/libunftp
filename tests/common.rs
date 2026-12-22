#![allow(missing_docs)]
#![allow(dead_code)]

#[path = "common/timestamps.rs"]
pub mod timestamps;

use async_trait::async_trait;
use libunftp::options::{ActivePassiveMode, FailedLoginsBlock, FailedLoginsPolicy};
use libunftp::{Server, ServerBuilder};
use std::io::Error;
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, DefaultUser, Principal};
use unftp_sbe_fs::Filesystem;

pub struct TempRoot(pub PathBuf);

impl TempRoot {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("libunftp-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Default for TempRoot {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub root: TempRoot,
    task: JoinHandle<()>,
}

impl TestServer {
    pub async fn start() -> Self {
        Self::start_with(|builder| {
            builder
                .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
                .authenticator(Arc::new(TestAuthenticator {}))
                .greeting("Welcome test")
                .failed_logins_policy(FailedLoginsPolicy::new(3, std::time::Duration::new(5, 0), FailedLoginsBlock::User))
        })
        .await
    }

    pub async fn start_with(configure: impl FnOnce(ServerBuilder<Filesystem, DefaultUser>) -> ServerBuilder<Filesystem, DefaultUser>) -> Self {
        Self::start_with_root(TempRoot::new(), configure).await
    }

    async fn start_with_root(root: TempRoot, configure: impl FnOnce(ServerBuilder<Filesystem, DefaultUser>) -> ServerBuilder<Filesystem, DefaultUser>) -> Self {
        let storage_root = root.0.clone();
        let builder = ServerBuilder::new(Box::new(move || Filesystem::new(storage_root.clone()).unwrap()));
        let server = configure(builder).build().unwrap();
        Self::serve(root, server).await
    }

    pub async fn serve<S, U>(root: TempRoot, server: Server<S, U>) -> Self
    where
        S: unftp_core::storage::StorageBackend<U> + 'static,
        U: unftp_core::auth::UserDetail + 'static,
        S::Metadata: 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = Arc::new(server);
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let server = Arc::clone(&server);
                tokio::spawn(async move {
                    let _ = server.service(stream).await;
                });
            }
        });
        Self { addr, root, task }
    }

    pub async fn connect(&self) -> TcpStream {
        TcpStream::connect(self.addr).await.unwrap()
    }
}

/// Give rename tests an existing file outside the FTP root so a missing file cannot account for a 550 reply.
#[cfg(unix)]
pub async fn symlink_rename_server() -> (TempRoot, TestServer) {
    let parent = TempRoot::new();
    let root = TempRoot(parent.0.join("root"));
    std::fs::create_dir(&root.0).unwrap();
    std::fs::write(parent.0.join("outside.txt"), "outside").unwrap();
    std::os::unix::fs::symlink("..", root.0.join("up")).unwrap();
    let server = TestServer::start_with_root(root, |builder| builder).await;
    (parent, server)
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Pooled mode needs at least two configured ports for its reservation logic.
/// Find an available pair at runtime so parallel test runs do not share a fixed range.
/// Drop the listeners just before the server starts.
pub async fn available_pooled_ports(ip: IpAddr) -> (RangeInclusive<u16>, [TcpListener; 2]) {
    for _ in 0..10 {
        let first = TcpListener::bind((ip, 0)).await.unwrap();
        let port = first.local_addr().unwrap().port();
        let Some(next) = port.checked_add(1) else { continue };
        if let Ok(second) = TcpListener::bind((ip, next)).await {
            return (port..=next, [first, second]);
        }
    }
    panic!("Could not find adjacent free passive ports");
}

/// Reads one reply. The server may send the next one before this one is read, for example 226 right
/// after 150, and that one is left for the next call. Returns what has arrived if that is not a
/// complete reply.
pub async fn read_from_server<'a>(buffer: &'a mut [u8], stream: &TcpStream) -> &'a str {
    loop {
        let available = stream.peek(buffer).await.unwrap();
        let len = first_reply_len(&buffer[..available]).unwrap_or(available);
        let n = match stream.try_read(&mut buffer[..len]) {
            Ok(n) => n,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(e) => panic!("{}", e),
        };
        return std::str::from_utf8(&buffer[0..n]).unwrap();
    }
}

/// The length of the first reply in `data`, up to and including the line that starts with its code
/// and a space.
fn first_reply_len(data: &[u8]) -> Option<usize> {
    let mut len = 0;
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        len += line.len();
        if line.ends_with(b"\n") && line.len() > 3 && line[..3].iter().all(u8::is_ascii_digit) && line[3] == b' ' {
            return Some(len);
        }
    }
    None
}

pub async fn send_to_server(buffer: &str, stream: &TcpStream) {
    loop {
        stream.writable().await.unwrap();

        match stream.try_write(buffer.as_bytes()) {
            Ok(_) => break,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(e) => panic!("{}", e),
        };
    }
}

pub async fn tcp_pasv_connect(addr: SocketAddr) -> Result<TcpStream, Error> {
    let mut errcount: i32 = 0;
    loop {
        match TcpStream::connect(addr).await {
            Ok(s) => return Ok(s),
            Err(e) => {
                if errcount > 2 {
                    return Err(e);
                }
                errcount += 1;
                tokio::time::sleep(std::time::Duration::new(1, 0)).await;
                continue;
            }
        }
    }
}

#[derive(Debug)]
pub struct TestAuthenticator;

#[async_trait]
impl Authenticator for TestAuthenticator {
    async fn authenticate(&self, username: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
        return match (username, &creds.password) {
            ("test" | "testpol", Some(pwd)) => {
                if pwd == "test" {
                    Ok(Principal {
                        username: username.to_string(),
                    })
                } else {
                    Err(AuthenticationError::BadPassword)
                }
            }
            ("test" | "test2", None) => Err(AuthenticationError::BadPassword),
            _ => Err(AuthenticationError::BadUser),
        };
    }
}

#[path = "common/permissions.rs"]
pub mod permissions;

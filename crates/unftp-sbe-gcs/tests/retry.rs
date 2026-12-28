//! Checks which failed GCS requests the back-end repeats, when it does so, and which error it
//! reports in the end.
//!
//! These tests run against a small in-process HTTP server that fails on command, so unlike the tests
//! in `main.rs` they need neither Docker nor fixed ports. They use the paused clock of Tokio, which
//! skips the waiting time but still measures it.

use async_ftp::FtpStream;
use libunftp::ServerBuilder;
use pretty_assertions::assert_eq;
use std::collections::VecDeque;
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::Instant;
use unftp_core::auth::DefaultUser;
use unftp_core::storage::{Error, ErrorKind, Metadata, StorageBackend};
use unftp_sbe_gcs::{CloudStorage, options::AuthMethod};

const USER: DefaultUser = DefaultUser {};
const OBJECT: &str = r#"{"name":"file","updated":"2025-01-01T00:00:00Z","size":"4"}"#;
const EMPTY_DIR: &str = r#"{"items":[{"name":"dir/","updated":"2025-01-01T00:00:00Z","size":"0"}]}"#;

/// How the mock treats one request.
#[derive(Clone, Copy)]
enum Reply {
    Ok(&'static str),
    Status(u16),
    SlowStatus(Duration, u16),
    Disconnect,
}

#[derive(Default)]
struct State {
    /// The replies to give, of which the last one is repeated.
    replies: VecDeque<Reply>,
    /// The method of each request and when it came in.
    requests: Vec<(String, Instant)>,
}

/// Stands in for GCS.
struct MockGcs {
    storage: CloudStorage,
    state: Arc<Mutex<State>>,
}

impl MockGcs {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));

        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0, "incomplete request: {request}");
                }
                if request.to_ascii_lowercase().contains("transfer-encoding: chunked") {
                    while !request.ends_with("\r\n0\r\n\r\n") {
                        assert_ne!(stream.read_line(&mut request).await.unwrap(), 0, "incomplete request: {request}");
                    }
                }

                let reply = {
                    let mut state = shared.lock().unwrap();
                    state.requests.push((request.split(' ').next().unwrap().to_string(), Instant::now()));
                    if state.replies.len() > 1 {
                        state.replies.pop_front().unwrap()
                    } else {
                        state.replies[0]
                    }
                };
                let (status, body) = match reply {
                    Reply::Ok(body) => (200, body),
                    Reply::Status(status) => (status, "details"),
                    Reply::SlowStatus(delay, status) => {
                        tokio::time::sleep(delay).await;
                        (status, "details")
                    }
                    Reply::Disconnect => continue,
                };
                let response = format!("HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });

        Self {
            storage: CloudStorage::with_api_base(base_url, "bucket".to_string(), PathBuf::new(), AuthMethod::None),
            state,
        }
    }

    fn will_reply(&self, replies: impl Into<VecDeque<Reply>>) {
        self.state.lock().unwrap().replies = replies.into();
    }

    /// Takes the methods of the requests received so far.
    fn methods(&self) -> Vec<String> {
        self.requests().into_iter().map(|(method, _)| method).collect()
    }

    fn requests(&self) -> Vec<(String, Instant)> {
        std::mem::take(&mut self.state.lock().unwrap().requests)
    }
}

fn kind<T: Debug>(result: Result<T, Error>) -> ErrorKind {
    result.unwrap_err().kind()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn retries_transient_failures_with_increasing_delays() {
    let gcs = MockGcs::start().await;
    let failures = [408, 429, 500, 502, 503, 504].map(Reply::Status).into_iter().chain([Reply::Disconnect]);
    for failure in failures {
        gcs.will_reply([failure, failure, failure, Reply::Ok(OBJECT)]);
        assert_eq!(gcs.storage.metadata(&USER, "file").await.unwrap().len(), 4);

        let requests = gcs.requests();
        let delays: Vec<Duration> = requests.windows(2).map(|pair| pair[1].1 - pair[0].1).collect();
        assert_eq!(delays.len(), 3);
        for (delay, seconds) in delays.iter().zip([1, 2, 4]) {
            // Up to a second of jitter, and some room for the granularity of the timer.
            let expected = Duration::from_secs(seconds)..Duration::from_millis(seconds * 1000 + 1010);
            assert!(expected.contains(delay), "{delays:?}");
        }
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn spreads_retries() {
    let gcs = MockGcs::start().await;
    let mut delays = Vec::new();
    for _ in 0..5 {
        gcs.will_reply([Reply::Status(503), Reply::Ok(OBJECT)]);
        gcs.storage.metadata(&USER, "file").await.unwrap();
        let requests = gcs.requests();
        delays.push((requests[1].1 - requests[0].1).as_millis());
    }
    delays.sort();
    delays.dedup();
    assert!(delays.len() > 1, "the delay is always {delays:?} ms");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn retries_every_kind_of_read() {
    let gcs = MockGcs::start().await;

    gcs.will_reply([Reply::Status(503), Reply::Ok("content")]);
    let mut content = String::new();
    let mut reader = gcs.storage.get(&USER, "file", 0).await.unwrap();
    reader.read_to_string(&mut content).await.unwrap();
    assert_eq!(content, "content");
    assert_eq!(gcs.methods(), ["GET", "GET"]);

    gcs.will_reply([Reply::Status(503), Reply::Ok(r#"{"prefixes":["dir/"]}"#)]);
    assert_eq!(gcs.storage.list(&USER, "/").await.unwrap().len(), 1);
    assert_eq!(gcs.methods(), ["GET", "GET"]);

    gcs.will_reply([Reply::Status(503), Reply::Ok(EMPTY_DIR)]);
    gcs.storage.cwd(&USER, "dir").await.unwrap();
    assert_eq!(gcs.methods(), ["GET", "GET"]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn gives_up_after_three_retries() {
    let gcs = MockGcs::start().await;
    for (failure, expected) in [
        (Reply::Status(429), ErrorKind::TransientFileNotAvailable),
        (Reply::Status(503), ErrorKind::LocalError),
        (Reply::Disconnect, ErrorKind::TransientFileNotAvailable),
    ] {
        gcs.will_reply([failure]);
        assert_eq!(kind(gcs.storage.metadata(&USER, "file").await), expected);
        assert_eq!(gcs.methods().len(), 4);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn gives_up_sooner_when_requests_are_slow() {
    let gcs = MockGcs::start().await;
    gcs.will_reply([Reply::SlowStatus(Duration::from_secs(15), 503)]);
    assert_eq!(kind(gcs.storage.metadata(&USER, "file").await), ErrorKind::LocalError);
    assert_eq!(gcs.methods().len(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn does_not_retry_permanent_failures() {
    let gcs = MockGcs::start().await;
    for status in [400, 401, 403, 404, 412, 416] {
        gcs.will_reply([Reply::Status(status)]);
        gcs.storage.metadata(&USER, "file").await.unwrap_err();
        assert_eq!(gcs.methods().len(), 1, "{status}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn does_not_repeat_modifications() {
    let gcs = MockGcs::start().await;
    for failure in [Reply::Status(429), Reply::Status(503), Reply::Disconnect] {
        gcs.will_reply([failure]);

        gcs.storage.put(&USER, &b"content"[..], "file", 0).await.unwrap_err();
        assert_eq!(gcs.methods(), ["POST"]);

        gcs.storage.mkd(&USER, "dir").await.unwrap_err();
        assert_eq!(gcs.methods(), ["POST"]);

        gcs.storage.del(&USER, "file").await.unwrap_err();
        assert_eq!(gcs.methods(), ["DELETE"]);

        gcs.will_reply([Reply::Ok(EMPTY_DIR), failure]);
        gcs.storage.rmd(&USER, "dir").await.unwrap_err();
        assert_eq!(gcs.methods(), ["GET", "DELETE"]);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn tells_permanent_from_transient_failures() {
    let gcs = MockGcs::start().await;
    for (status, expected) in [
        (307, ErrorKind::PermanentFileNotAvailable),
        (400, ErrorKind::PermanentFileNotAvailable),
        (401, ErrorKind::PermissionDenied),
        (403, ErrorKind::PermissionDenied),
        (404, ErrorKind::PermanentFileNotAvailable),
        (408, ErrorKind::LocalError),
        (409, ErrorKind::LocalError),
        (411, ErrorKind::PermanentFileNotAvailable),
        (412, ErrorKind::PermanentFileNotAvailable),
        (413, ErrorKind::PermanentFileNotAvailable),
        (416, ErrorKind::PermanentFileNotAvailable),
        (429, ErrorKind::TransientFileNotAvailable),
        (500, ErrorKind::LocalError),
        (503, ErrorKind::LocalError),
    ] {
        gcs.will_reply([Reply::Status(status)]);
        assert_eq!(kind(gcs.storage.del(&USER, "file").await), expected, "{status}");
    }
}

/// Logs in to an FTP server that stores its files in the mock.
async fn ftp_client(gcs: &MockGcs) -> FtpStream {
    let storage = gcs.storage.clone();
    let server = ServerBuilder::new(Box::new(move || storage.clone())).build().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(server.listen_with_listener(listener));

    let mut client = FtpStream::connect(addr).await.unwrap();
    client.login("anonymous", "").await.unwrap();
    client
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ftp_client_changes_directory_after_transient_failures() {
    let gcs = MockGcs::start().await;
    let mut client = ftp_client(&gcs).await;

    gcs.will_reply([Reply::Status(503), Reply::Disconnect, Reply::Status(429), Reply::Ok(EMPTY_DIR)]);
    client.cwd("dir").await.unwrap();
    assert_eq!(gcs.methods().len(), 4);
    assert_eq!(client.pwd().await.unwrap(), "/dir");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ftp_client_stays_in_directory_when_retries_run_out() {
    let gcs = MockGcs::start().await;
    let mut client = ftp_client(&gcs).await;
    gcs.will_reply([Reply::Ok(EMPTY_DIR)]);
    client.cwd("dir").await.unwrap();
    gcs.requests();

    for (failure, expected) in [(Reply::Status(503), "451 "), (Reply::Status(429), "450 ")] {
        gcs.will_reply([failure]);
        let error = client.cwd("other").await.unwrap_err().to_string();
        assert!(error.contains(expected), "expected {expected}, got {error}");
        assert_eq!(gcs.methods().len(), 4);
        assert_eq!(client.pwd().await.unwrap(), "/dir");
    }
}

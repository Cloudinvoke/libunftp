//! Checks renaming of files with the GCS `Objects: move` API.
//!
//! fake-gcs-server, which the tests in `main.rs` use, does not implement that endpoint. These tests
//! run against a small in-process HTTP server instead, so they need neither Docker nor fixed ports.

use async_ftp::FtpStream;
use libunftp::ServerBuilder;
use pretty_assertions::assert_eq;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use unftp_core::auth::DefaultUser;
use unftp_core::storage::{ErrorKind, StorageBackend};
use unftp_sbe_gcs::{CloudStorage, options::AuthMethod};

const OBJECT: &str = r#"{"name":"file","updated":"2025-01-01T00:00:00Z","size":"4"}"#;

/// Stands in for GCS: answers metadata and move requests with the configured status and records
/// them.
struct MockGcs {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    move_status: Arc<Mutex<&'static str>>,
}

impl MockGcs {
    async fn start(metadata_status: &'static str, move_status: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));

        let move_status = Arc::new(Mutex::new(move_status));

        let recorded = Arc::clone(&requests);
        let status_of_move = Arc::clone(&move_status);
        tokio::spawn(async move {
            loop {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0, "incomplete request: {request}");
                }

                let status = if request.starts_with("GET ") {
                    metadata_status
                } else {
                    *status_of_move.lock().unwrap()
                };
                recorded.lock().unwrap().push(request);

                let head = format!("HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", status, OBJECT.len());
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(OBJECT.as_bytes()).await.unwrap();
            }
        });

        Self {
            base_url,
            requests,
            move_status,
        }
    }

    // Creating a client loads the system's root certificates, which is slow on some platforms. The
    // tests therefore reuse clients and change how the mock answers.
    fn storage(&self, root: &str) -> CloudStorage {
        CloudStorage::with_api_base(self.base_url.clone(), "bucket".to_string(), PathBuf::from(root), AuthMethod::None)
    }

    /// Takes the method and URL of the requests received so far.
    fn request_lines(&self) -> Vec<String> {
        let requests = std::mem::take(&mut *self.requests.lock().unwrap());
        requests
            .iter()
            .map(|request| request.lines().next().unwrap().trim_end_matches(" HTTP/1.1").to_string())
            .collect()
    }
}

async fn rename(storage: &CloudStorage, from: &str, to: &str) -> Result<(), ErrorKind> {
    storage.rename(&DefaultUser {}, from, to).await.map_err(|e| e.kind())
}

#[tokio::test(flavor = "current_thread")]
async fn sends_authorized_post_without_body() {
    let gcs = MockGcs::start("200 OK", "200 OK").await;
    assert_eq!(rename(&gcs.storage(""), "/from", "/to").await, Ok(()));

    let request = gcs.requests.lock().unwrap()[0].to_ascii_lowercase();
    assert_eq!(gcs.request_lines(), ["POST /storage/v1/b/bucket/o/from/moveTo/o/to"]);
    let headers: Vec<&str> = request.lines().collect();
    assert!(headers.contains(&"authorization: bearer unftp_test"), "{request}");
    let framing: Vec<_> = headers
        .iter()
        .filter(|h| h.starts_with("content-length:") || h.starts_with("transfer-encoding:"))
        .collect();
    assert_eq!(framing, [&"content-length: 0"]);
}

#[tokio::test(flavor = "current_thread")]
async fn encodes_both_names_below_the_bucket_root() {
    // (bucket root, from, to, encoded source, encoded destination)
    let cases = [
        ("", "/a b.txt", "/c+d?.txt", "a%20b%2Etxt", "c%2Bd%3F%2Etxt"),
        ("", "dir/sub/a", "/other/b", "dir%2Fsub%2Fa", "other%2Fb"),
        ("unftp", "/a", "/dir/b", "unftp%2Fa", "unftp%2Fdir%2Fb"),
        ("/unftp/x", "/50%", "/é#", "unftp%2Fx%2F50%25", "unftp%2Fx%2F%C3%A9%23"),
        // As with an upload, a trailing slash must not turn the file into a directory marker.
        ("unftp", "/a", "/b/", "unftp%2Fa", "unftp%2Fb"),
    ];

    let gcs = MockGcs::start("200 OK", "200 OK").await;
    let storages = [("", gcs.storage("")), ("unftp", gcs.storage("unftp")), ("/unftp/x", gcs.storage("/unftp/x"))];
    for (root, from, to, source, destination) in cases {
        let storage = &storages.iter().find(|(r, _)| *r == root).unwrap().1;
        assert_eq!(rename(storage, from, to).await, Ok(()));
        assert_eq!(gcs.request_lines(), [format!("POST /storage/v1/b/bucket/o/{source}/moveTo/o/{destination}")]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn same_name_only_checks_that_the_file_exists() {
    // GCS would answer 400 if we asked it to move an object onto itself.
    let gcs = MockGcs::start("200 OK", "400 Bad Request").await;
    assert_eq!(rename(&gcs.storage("unftp"), "/a", "a").await, Ok(()));
    assert_eq!(gcs.request_lines(), ["GET /storage/v1/b/bucket/o/unftp%2Fa"]);

    let gcs = MockGcs::start("404 Not Found", "400 Bad Request").await;
    assert_eq!(rename(&gcs.storage("unftp"), "/a", "/a").await, Err(ErrorKind::PermanentFileNotAvailable));
    assert_eq!(gcs.request_lines(), ["GET /storage/v1/b/bucket/o/unftp%2Fa"]);
}

#[tokio::test(flavor = "current_thread")]
async fn refuses_to_rename_from_or_to_the_root() {
    let gcs = MockGcs::start("200 OK", "200 OK").await;
    for storage in [gcs.storage(""), gcs.storage("unftp")] {
        assert_eq!(rename(&storage, "/", "/a").await, Err(ErrorKind::PermanentFileNotAvailable));
        assert_eq!(rename(&storage, "/a", "/").await, Err(ErrorKind::FileNameNotAllowedError));
    }
    assert_eq!(gcs.request_lines(), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn maps_gcs_errors() {
    let cases = [
        ("400 Bad Request", ErrorKind::PermanentFileNotAvailable),
        ("401 Unauthorized", ErrorKind::PermissionDenied),
        ("403 Forbidden", ErrorKind::PermissionDenied),
        ("404 Not Found", ErrorKind::PermanentFileNotAvailable),
        ("412 Precondition Failed", ErrorKind::PermanentFileNotAvailable),
        ("429 Too Many Requests", ErrorKind::TransientFileNotAvailable),
        ("503 Service Unavailable", ErrorKind::LocalError),
    ];

    let gcs = MockGcs::start("200 OK", "200 OK").await;
    let storage = gcs.storage("");
    for (status, expected) in cases {
        *gcs.move_status.lock().unwrap() = status;
        assert_eq!(rename(&storage, "/a", "/b").await, Err(expected), "{status}");
    }
}

async fn start_ftp_server(storage: CloudStorage) -> SocketAddr {
    let server = ServerBuilder::new(Box::new(move || storage.clone())).build().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(server.listen_with_listener(listener));
    addr
}

#[tokio::test(flavor = "current_thread")]
async fn ftp_client_renames_file() {
    let gcs = MockGcs::start("200 OK", "200 OK").await;
    let mut ftp_stream = FtpStream::connect(start_ftp_server(gcs.storage("unftp")).await).await.unwrap();
    ftp_stream.login("anonymous", "").await.unwrap();

    ftp_stream.rename("old name", "dir/new name").await.unwrap();
    assert_eq!(
        gcs.request_lines(),
        [
            "GET /storage/v1/b/bucket/o/unftp%2Fold%20name",
            "POST /storage/v1/b/bucket/o/unftp%2Fold%20name/moveTo/o/unftp%2Fdir%2Fnew%20name",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn ftp_client_sees_refused_rename() {
    let gcs = MockGcs::start("200 OK", "403 Forbidden").await;
    let mut ftp_stream = FtpStream::connect(start_ftp_server(gcs.storage("")).await).await.unwrap();
    ftp_stream.login("anonymous", "").await.unwrap();

    let error = ftp_stream.rename("a", "b").await.unwrap_err().to_string();
    assert!(error.contains("550 Permission denied"), "{error}");
}

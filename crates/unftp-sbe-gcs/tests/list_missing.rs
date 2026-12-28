//! Checks that listing a directory that does not exist fails, while an empty one can be listed.
//!
//! GCS answers both without an error. These tests run against a small in-process HTTP server that
//! lists like GCS does, so unlike the tests in `main.rs` they need neither Docker nor fixed ports.

use async_ftp::FtpStream;
use libunftp::ServerBuilder;
use pretty_assertions::assert_eq;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use unftp_core::{
    auth::DefaultUser,
    storage::{ErrorKind, StorageBackend},
};
use unftp_sbe_gcs::{CloudStorage, options::AuthMethod};

/// What the bucket root of the back-end contains: a file next to directories with and without
/// an object of their own.
const OBJECTS: [&str; 4] = ["root/test_thingy", "root/empty/", "root/virtual/file", "root/paged/file"];

async fn gcs(bucket_root: &str) -> CloudStorage {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(serve_listing(stream));
        }
    });
    CloudStorage::with_api_base(base_url, "bucket".to_string(), PathBuf::from(bucket_root), AuthMethod::None)
}

async fn serve_listing(stream: TcpStream) {
    let mut stream = BufReader::new(stream);
    let mut request = String::new();
    stream.read_line(&mut request).await.unwrap();
    let mut header = String::new();
    while stream.read_line(&mut header).await.unwrap() > 2 {
        header.clear();
    }

    let query = request.split_whitespace().nth(1).unwrap().split_once('?').unwrap().1;
    let parameter = |name: &str| query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('=').map(str::to_string));
    let prefix = parameter("prefix").unwrap_or_default().replace("%2F", "/").replace("%5F", "_");

    let body = if prefix == "root/empty-arrays/" {
        // fake-gcs-server represents a missing directory with empty arrays rather than omitted fields.
        r#"{"items":[],"prefixes":[]}"#.to_string()
    } else if prefix == "root/paged/" && parameter("pageToken").is_none() {
        // GCS may return a page without any results before the last one.
        r#"{"nextPageToken":"a+b/c="}"#.to_string()
    } else if parameter("pageToken").is_some_and(|token| token != "a%2Bb%2Fc%3D") {
        // GCS refuses a token that it did not hand out. Nothing in the listing means the same here.
        "{}".to_string()
    } else {
        // Like GCS with `delimiter=/&includeTrailingDelimiter=true`, and without the empty fields.
        let mut items = Vec::new();
        let mut prefixes = Vec::new();
        for name in OBJECTS {
            let Some(rest) = name.strip_prefix(&prefix) else { continue };
            let end = rest.find('/').map(|i| prefix.len() + i + 1);
            if let Some(end) = end {
                prefixes.push(format!("\"{}\"", &name[..end]));
            }
            if end.is_none_or(|end| end == name.len()) {
                items.push(format!(r#"{{"name":"{name}","updated":"2020-09-01T12:13:14Z","size":"0"}}"#));
            }
        }
        let mut fields = Vec::new();
        if !items.is_empty() {
            fields.push(format!(r#""items":[{}]"#, items.join(",")));
        }
        if !prefixes.is_empty() {
            fields.push(format!(r#""prefixes":[{}]"#, prefixes.join(",")));
        }
        format!("{{{}}}", fields.join(","))
    };
    let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(response.as_bytes()).await.unwrap();
}

async fn count(storage: &CloudStorage, path: &str) -> Result<usize, ErrorKind> {
    storage.list(&DefaultUser {}, path).await.map(|entries| entries.len()).map_err(|err| err.kind())
}

#[tokio::test(flavor = "current_thread")]
async fn missing_directory_cannot_be_listed() {
    let storage = gcs("/root").await;
    // The first one is the start of the name of a file, which must not match (#62).
    for path in ["/t", "/test_thingy", "/missing", "/virtual/missing", "/empty-arrays"] {
        assert_eq!(count(&storage, path).await, Err(ErrorKind::PermanentDirectoryNotAvailable), "{path}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn existing_directory_can_be_listed() {
    let storage = gcs("/root").await;
    for (path, entries) in [("/", 4), ("/empty", 0), ("/virtual", 1), ("/paged", 1)] {
        assert_eq!(count(&storage, path).await, Ok(entries), "{path}");
    }
}

/// A new bucket has no objects at all, and still users must be able to log in and look around.
#[tokio::test(flavor = "current_thread")]
async fn root_of_an_empty_bucket_can_be_listed() {
    assert_eq!(count(&gcs("/not-created-yet").await, "/").await, Ok(0));
}

#[tokio::test(flavor = "current_thread")]
async fn ftp_client_gets_an_error_for_a_missing_directory() {
    let storage = gcs("/root").await;
    let server = ServerBuilder::new(Box::new(move || storage.clone())).build().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(server.listen_with_listener(listener));

    let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
    ftp_stream.login("anonymous", "").await.unwrap();
    for listing in [ftp_stream.list(Some("t")).await, ftp_stream.nlst(Some("t")).await] {
        let error = listing.unwrap_err().to_string();
        assert!(error.contains("550 Directory not found"), "{error}");
    }
    assert_eq!(ftp_stream.list(Some("virtual")).await.unwrap().len(), 1);
}

/// MLSD has a separate data-channel executor, so LIST/NLST alone cannot protect its error mapping.
#[tokio::test(flavor = "current_thread")]
async fn mlsd_rejects_missing_directory_and_recovers() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let storage = gcs("/root").await;
        let server = ServerBuilder::new(Box::new(move || storage.clone())).build().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(server.listen_with_listener(listener));
        // async_ftp has no MLSD API; use the wire protocol to check both replies and data bytes.
        let mut control = BufReader::new(TcpStream::connect(addr).await.unwrap());
        read_reply(&mut control, "220 ").await;
        for (command, code) in [("USER anonymous", "331 "), ("PASS anonymous", "230 ")] {
            control.get_mut().write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
            read_reply(&mut control, code).await;
        }
        for (path, expected) in [
            ("missing", "550 Directory not found\r\n"),
            ("empty-arrays", "550 Directory not found\r\n"),
            ("virtual", "226 "),
        ] {
            control.get_mut().write_all(b"EPSV\r\n").await.unwrap();
            let passive = read_reply(&mut control, "229 ").await;
            let port: u16 = passive.split('|').nth(3).unwrap().parse().unwrap();
            let mut data = TcpStream::connect((addr.ip(), port)).await.unwrap();
            control.get_mut().write_all(format!("MLSD {path}\r\n").as_bytes()).await.unwrap();
            read_reply(&mut control, "150 ").await;
            let mut listing = String::new();
            data.read_to_string(&mut listing).await.unwrap();
            read_reply(&mut control, expected).await;
            if path == "virtual" {
                assert_eq!(listing.lines().count(), 1);
                assert!(listing.contains("type=file;"), "{listing}");
                assert!(listing.ends_with(" file\r\n"), "{listing}");
            } else {
                assert!(listing.is_empty(), "{listing}");
            }
        }
    })
    .await
    .expect("MLSD exchange timed out");
}

async fn read_reply(control: &mut BufReader<TcpStream>, expected: &str) -> String {
    let mut reply = String::new();
    control.read_line(&mut reply).await.unwrap();
    assert!(reply.starts_with(expected), "expected {expected:?}, got {reply:?}");
    reply
}

/// APPE and a resumed STOR write from an offset. GCS can only replace the whole object.
#[tokio::test(flavor = "current_thread")]
async fn writing_from_an_offset_is_refused() {
    let storage = gcs("/root").await;
    let result = storage.put(&DefaultUser {}, &b"more"[..], "/test_thingy", 4).await;
    assert_eq!(result.map_err(|err| err.kind()), Err(ErrorKind::CommandNotImplemented));
}

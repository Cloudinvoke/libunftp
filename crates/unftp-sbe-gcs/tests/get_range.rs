//! Checks which byte range the back-end asks GCS for when it reads an object.
//!
//! These tests run against a small in-process HTTP server that follows the range rules of GCS, so
//! unlike the tests in `main.rs` they need neither Docker nor fixed ports.

use async_ftp::FtpStream;
use libunftp::ServerBuilder;
use pretty_assertions::assert_eq;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use unftp_core::{auth::DefaultUser, storage::StorageBackend};
use unftp_sbe_gcs::{CloudStorage, options::AuthMethod};

/// Serves every object with the given content.
async fn gcs_with_object(content: &'static [u8]) -> CloudStorage {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());

    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(serve_object(stream, content));
        }
    });

    CloudStorage::with_api_base(base_url, "bucket".to_string(), PathBuf::new(), AuthMethod::None)
}

async fn serve_object(stream: TcpStream, content: &'static [u8]) {
    let mut stream = BufReader::new(stream);
    let mut start = None;
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let line = line.trim_end().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(range) = line.strip_prefix("range: bytes=") {
            start = Some(range.strip_suffix('-').unwrap().parse::<usize>().unwrap());
        }
    }

    // RFC 9110, section 14.1.2: a range is only satisfiable if it starts before the end of the
    // content, which is never the case for empty content.
    let (status, body) = match start {
        None => ("200 OK", content),
        Some(start) if start < content.len() => ("206 Partial Content", &content[start..]),
        Some(_) => ("416 Requested Range Not Satisfiable", &b""[..]),
    };
    let head = format!("HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", status, body.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
}

async fn read_from(storage: &CloudStorage, start_pos: u64) -> Vec<u8> {
    let mut reader = storage.get(&DefaultUser {}, "file.txt", start_pos).await.unwrap();
    let mut content = Vec::new();
    reader.read_to_end(&mut content).await.unwrap();
    content
}

#[tokio::test(flavor = "current_thread")]
async fn reads_empty_object() {
    let storage = gcs_with_object(b"").await;
    assert_eq!(read_from(&storage, 0).await, b"");
}

#[tokio::test(flavor = "current_thread")]
async fn reads_object_from_start() {
    let storage = gcs_with_object(b"0123456789").await;
    assert_eq!(read_from(&storage, 0).await, b"0123456789");
}

#[tokio::test(flavor = "current_thread")]
async fn reads_object_from_offset() {
    let storage = gcs_with_object(b"0123456789").await;
    assert_eq!(read_from(&storage, 7).await, b"789");
}

#[tokio::test(flavor = "current_thread")]
async fn retr_of_empty_file_succeeds() {
    let storage = gcs_with_object(b"").await;
    let server = ServerBuilder::new(Box::new(move || storage.clone())).build().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(server.listen_with_listener(listener));

    let mut ftp_stream = FtpStream::connect(addr).await.unwrap();
    ftp_stream.login("anonymous", "").await.unwrap();
    let file = ftp_stream.simple_retr("empty.txt").await.unwrap();
    assert_eq!(file.into_inner(), b"");
}

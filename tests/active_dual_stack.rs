#![allow(missing_docs)]

use libunftp::ServerBuilder;
use libunftp::options::ActivePassiveMode;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use unftp_sbe_fs::Filesystem;

const PORT: u16 = 2181;

/// Sends a command and returns the reply, which is one line
async fn command(stream: &mut BufReader<TcpStream>, command: &str) -> String {
    stream.get_mut().write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
    reply(stream).await
}

async fn reply(stream: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_line(&mut line))
        .await
        .expect("no reply")
        .unwrap();
    line
}

#[tokio::test(flavor = "current_thread")]
async fn active_mode_works_for_an_ipv4_client_of_a_dual_stack_listener() {
    let root = std::env::temp_dir();
    tokio::spawn(async move {
        ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
            .greeting("Welcome test")
            .active_passive_mode(ActivePassiveMode::ActiveAndPassive)
            .build()
            .unwrap()
            .listen(format!("[::]:{PORT}"))
            .await
            .unwrap();
    });
    let mut stream = None;
    for _ in 0..50 {
        // Over IPv4: the server sees the client as ::ffff:127.0.0.1
        if let Ok(s) = TcpStream::connect(("127.0.0.1", PORT)).await {
            stream = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut stream = BufReader::new(stream.expect("server did not start"));
    assert_eq!(reply(&mut stream).await, "220 Welcome test\r\n");
    assert!(command(&mut stream, "USER anonymous").await.starts_with("331"));
    assert!(command(&mut stream, "PASS anonymous").await.starts_with("230"));
    let client = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = client.local_addr().unwrap().port();

    assert!(
        command(&mut stream, &format!("PORT 127,0,0,1,{},{}", port / 256, port % 256))
            .await
            .starts_with("200")
    );
    let (mut data, _) = tokio::time::timeout(Duration::from_secs(5), client.accept())
        .await
        .expect("no data connection")
        .unwrap();
    assert!(command(&mut stream, "NLST").await.starts_with("150"));
    let mut listing = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), data.read_to_end(&mut listing))
        .await
        .expect("the listing did not end")
        .unwrap();

    assert!(reply(&mut stream).await.starts_with("226"));
}

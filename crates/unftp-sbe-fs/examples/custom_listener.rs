//! Use a custom listener while sharing one server across control connections.

use libunftp::ServerBuilder;
use std::sync::Arc;
use tokio::net::TcpListener;
use unftp_sbe_fs::Filesystem;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir();
    let server = Arc::new(ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap())).build()?);
    let listener = TcpListener::bind("127.0.0.1:2121").await?;
    println!("Serving FTP with a custom listener on {}", listener.local_addr()?);

    loop {
        let (stream, _) = listener.accept().await?;
        stream.set_nodelay(true)?;
        let server = Arc::clone(&server);
        tokio::spawn(async move {
            if let Err(error) = server.service(stream).await {
                eprintln!("Control connection failed: {error}");
            }
        });
    }
}

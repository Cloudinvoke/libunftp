#![allow(missing_docs)]

pub mod common;

use common::{TestServer, read_from_server, send_to_server};

#[tokio::test(flavor = "current_thread")]
async fn mkd_and_pwd_quote_the_directory_name() {
    let server = TestServer::start_with(|builder| builder).await;
    let control = server.connect().await;
    let mut reply = [0_u8; 1024];

    assert!(read_from_server(&mut reply, &control).await.starts_with("220 "));
    send_to_server("USER anonymous\r\n", &control).await;
    assert!(read_from_server(&mut reply, &control).await.starts_with("331 "));
    send_to_server("PASS anonymous\r\n", &control).await;
    assert!(read_from_server(&mut reply, &control).await.starts_with("230 "));

    send_to_server("MKD /parent\r\n", &control).await;
    assert_eq!(read_from_server(&mut reply, &control).await, "257 \"/parent\" created\r\n");

    // A relative name is answered with the full path of the new directory.
    send_to_server("CWD parent\r\n", &control).await;
    assert!(read_from_server(&mut reply, &control).await.starts_with("250 "));
    send_to_server("MKD with space\r\n", &control).await;
    assert_eq!(read_from_server(&mut reply, &control).await, "257 \"/parent/with space\" created\r\n");

    // RFC 959 doubles a double quote inside the name. Windows does not allow one in a file name.
    #[cfg(unix)]
    {
        send_to_server("MKD say \"hi\"\r\n", &control).await;
        assert_eq!(read_from_server(&mut reply, &control).await, "257 \"/parent/say \"\"hi\"\"\" created\r\n");
        send_to_server("CWD say \"hi\"\r\n", &control).await;
        assert!(read_from_server(&mut reply, &control).await.starts_with("250 "));
        send_to_server("PWD\r\n", &control).await;
        assert_eq!(read_from_server(&mut reply, &control).await, "257 \"/parent/say \"\"hi\"\"\"\r\n");
    }
}

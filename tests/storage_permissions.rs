//! Permission failures must be protocol replies, and internal metadata must not require STAT.
mod common;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test(flavor = "current_thread")]
async fn control_permissions_and_home_confinement() {
    let server = common::permissions::server().await;
    for (user, commands) in [
        (
            "none",
            vec![
                ("STAT /", "550"),
                ("SITE MD5 payload", "550"),
                ("SIZE payload", "550"),
                ("MDTM payload", "550"),
                ("MLST payload", "550"),
                ("RNFR payload", "550"),
                ("DELE payload", "550"),
                ("MKD denied", "550"),
                ("RMD denied", "550"),
            ],
        ),
        (
            "read",
            vec![
                ("SIZE payload", "213"),
                ("SIZE /outside", "550"),
                ("RNFR payload", "550"),
                ("DELE payload", "550"),
            ],
        ),
        (
            "write",
            vec![
                ("SIZE payload", "550"),
                ("RNFR payload", "350"),
                ("RNTO renamed", "250"),
                ("MKD allowed", "257"),
                ("RMD allowed", "250"),
                ("DELE renamed", "250"),
            ],
        ),
    ] {
        let mut stream = BufReader::new(server.connect().await);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("220"));
        for (command, code) in [(format!("USER {user}"), "331"), ("PASS test".to_string(), "230")]
            .into_iter()
            .chain(commands.into_iter().map(|(cmd, code)| (cmd.to_string(), code)))
        {
            stream.write_all(format!("{command}\r\n").as_bytes()).await.unwrap();
            line.clear();
            stream.read_line(&mut line).await.unwrap();
            assert!(line.starts_with(code), "{user}: {command}: {line}");
        }
    }
    assert_eq!(std::fs::read(server.root.0.join("outside")).unwrap(), b"private");
}

//! Native PAM interoperability through an actual FTP client.
//! See `tests/real_clients/README.md` for the disposable Linux fixture.
#![cfg(target_family = "unix")]

mod common;

use common::TestServer;

const CONTENT: &str = "real FTP client interoperability\n";

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires Python 3 and a configured PAM test account; see tests/real_clients/README.md"]
async fn python_pam_authentication() {
    let service = std::env::var("UNFTP_PAM_SERVICE").expect("set UNFTP_PAM_SERVICE to a configured PAM service");
    // Require credentials explicitly; never fall back to a real host account.
    std::env::var("UNFTP_PAM_USERNAME").expect("set UNFTP_PAM_USERNAME to a disposable PAM test account");
    std::env::var("UNFTP_PAM_PASSWORD").expect("set UNFTP_PAM_PASSWORD to its password");
    let server = TestServer::start_with(|builder| {
        builder
            .passive_ports(0..=0)
            .authenticator(std::sync::Arc::new(unftp_auth_pam::PamAuthenticator::new(service)))
    })
    .await;
    std::fs::write(server.root.0.join("payload"), CONTENT).unwrap();
    let script = r#"
import ftplib
import os
import sys

username = os.environ['UNFTP_PAM_USERNAME']
password = os.environ['UNFTP_PAM_PASSWORD']

def connect():
    ftp = ftplib.FTP()
    ftp.connect('127.0.0.1', int(sys.argv[1]), timeout=10)
    return ftp

with connect() as ftp:
    try:
        ftp.login(username, password + '-wrong')
    except ftplib.error_perm as error:
        assert str(error).startswith('530 '), str(error)
    else:
        raise AssertionError('PAM accepted an incorrect password')
    assert ftp.sendcmd('NOOP').startswith('200 ')

with connect() as ftp:
    assert ftp.login(username, password).startswith('230 ')
    received = bytearray()
    assert ftp.retrbinary('RETR payload', received.extend).startswith('226 ')
    assert received == b'real FTP client interoperability\n', received
    assert ftp.sendcmd('NOOP').startswith('200 ')
"#;
    let python = std::env::var("UNFTP_INTEROP_PYTHON3").unwrap_or_else(|_| "python3".to_owned());
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::process::Command::new(python)
            .args(["-I", "-c", script, &server.addr.port().to_string()])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("PAM FTP client timed out")
    .expect("install Python 3 for the PAM FTP test");
    assert!(output.status.success(), "PAM FTP client failed: {}", String::from_utf8_lossy(&output.stderr));
}

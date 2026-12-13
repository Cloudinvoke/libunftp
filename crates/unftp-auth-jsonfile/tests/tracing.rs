//! Capture emitted spans as well as Debug output to prevent credential regressions.
use std::{
    io,
    sync::{Arc, Mutex},
};
use tracing_subscriber::fmt::format::FmtSpan;
use unftp_core::auth::{Authenticator, Credentials};

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn authentication_spans_and_debug_omit_credentials() {
    let output = Capture(Arc::default());
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_span_events(FmtSpan::NEW)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let auth =
        unftp_auth_jsonfile::JsonFileAuthenticator::from_json(r#"[{"username":"sensitive-configured-user","password":"sensitive-stored-password"}]"#).unwrap();
    assert!(auth.authenticate("sensitive-username", &Credentials::from("sensitive-password")).await.is_err());
    let spans = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    assert!(spans.contains("authenticate"), "{spans}");
    assert!(!spans.contains("sensitive"), "{spans}");
    assert!(!format!("{auth:?}").contains("sensitive"));
}

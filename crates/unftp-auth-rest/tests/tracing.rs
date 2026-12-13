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
    let builder = unftp_auth_rest::Builder::new()
        .with_url("http://127.0.0.1:1/sensitive-service-token".into())
        .with_body("sensitive-body-token".into())
        .with_selector("/status".into())
        .with_regex("success".into());
    assert!(!format!("{builder:?}").contains("sensitive"));
    let auth = builder.build().unwrap();
    assert!(
        auth.authenticate(
            "sensitive-username",
            &Credentials {
                password: None,
                ..Credentials::from("sensitive-password")
            }
        )
        .await
        .is_err()
    );
    let spans = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    assert!(spans.contains("authenticate"), "{spans}");
    assert!(!spans.contains("sensitive"), "{spans}");
    assert!(!format!("{auth:?}").contains("sensitive"));
}

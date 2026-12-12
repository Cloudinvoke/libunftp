//! Native PAM regression tests. Run in the disposable fixture documented in
//! `tests/real_clients/README.md` at the workspace root.
#![cfg(target_family = "unix")]

use unftp_auth_pam::PamAuthenticator;
use unftp_core::auth::{Authenticator, Credentials};

fn fixture(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name} using the disposable PAM fixture"))
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the disposable PAM account fixture"]
async fn native_password_and_account_policy() {
    let authenticator = PamAuthenticator::new(fixture("UNFTP_PAM_SERVICE"));
    let username = fixture("UNFTP_PAM_USERNAME");
    let password = fixture("UNFTP_PAM_PASSWORD");
    let credentials = Credentials::from(password.as_str());
    assert_eq!(authenticator.authenticate(&username, &credentials).await.unwrap().username, username);

    for (user, pass) in [
        (username.clone(), format!("{password}-wrong")),
        (username.clone(), String::new()),
        ("unftp-nonexistent-test-user".into(), password.clone()),
        (fixture("UNFTP_PAM_EXPIRED_USERNAME"), password.clone()),
        (fixture("UNFTP_PAM_LOCKED_USERNAME"), password.clone()),
        (fixture("UNFTP_PAM_CHANGE_USERNAME"), password),
    ] {
        let error = authenticator.authenticate(&user, &Credentials::from(pass.as_str())).await.unwrap_err();
        // Preserve native diagnostics as a source rather than flattening the error.
        assert!(
            std::error::Error::source(&error).unwrap().is::<nonstick2::ErrorCode>(),
            "missing PAM error source for {user}"
        );
    }
    // Each attempt owns a separate transaction; rejection must not poison reuse.
    assert_eq!(authenticator.authenticate(&username, &credentials).await.unwrap().username, username);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the disposable slow PAM service fixture"]
async fn slow_pam_does_not_block_the_async_runtime() {
    let authenticator = PamAuthenticator::new(fixture("UNFTP_PAM_SLOW_SERVICE"));
    let credentials = Credentials::from("test password");
    let authentication = authenticator.authenticate("test-user", &credentials);
    tokio::pin!(authentication);
    tokio::select! {
        biased;
        result = &mut authentication => panic!("slow PAM completed before the runtime timer: {result:?}"),
        _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
    }
    assert_eq!(authentication.await.unwrap().username, "test-user");
}

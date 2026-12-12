//! [`Authenticator`] implementation that authenticates against [`PAM`].
//!
//! Use the host's PAM policy so applications can authenticate FTP users against
//! their existing system or directory accounts without copying credentials into
//! a separate FTP-specific user database.
//!
//! nonstick2 replaces the old `pam` wrapper to remove its unmaintained `users`
//! dependency and associated audit findings ([issue #650]). Merely upgrading
//! `pam` to 0.8 retained `users` and broke macOS builds. The replacement keeps
//! native PAM authentication and account policy while allowing the backend to
//! build on macOS as well as Linux.
//!
//! This backend verifies identity for libunftp's user-detail and storage layers;
//! it does not perform an operating-system login. In particular, it does not
//! open a PAM session, change the process user, or install a login environment.
//!
//! [issue #650]: https://github.com/Cloudinvoke/libunftp/issues/650
//!
//! [`Authenticator`]: unftp_core::auth::Authenticator
//! [`PAM`]: https://en.wikipedia.org/wiki/Pluggable_authentication_module

#[cfg(target_family = "unix")]
mod conversation;

#[cfg(target_family = "unix")]
use async_trait::async_trait;
#[cfg(target_family = "unix")]
use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal};

/// [`Authenticator`] implementation that authenticates against [`PAM`].
///
/// Checks both password authentication and account policy. Native PAM calls
/// run on Tokio blocking workers and require a Tokio runtime.
///
/// [`Authenticator`]: unftp_core::auth::Authenticator
/// [`PAM`]: https://en.wikipedia.org/wiki/Pluggable_authentication_module
#[cfg(target_family = "unix")]
#[derive(Debug)]
pub struct PamAuthenticator {
    service: String,
}

#[cfg(target_family = "unix")]
impl PamAuthenticator {
    /// Initialize a new [`PamAuthenticator`] for the given PAM service.
    pub fn new<S: Into<String>>(service: S) -> Self {
        let service = service.into();
        PamAuthenticator { service }
    }
}

#[cfg(target_family = "unix")]
#[async_trait]
impl Authenticator for PamAuthenticator {
    #[allow(clippy::type_complexity)]
    #[tracing_attributes::instrument(skip(creds))]
    async fn authenticate(&self, username: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
        let username = username.to_string();
        let password = creds.password.clone().ok_or(AuthenticationError::BadPassword)?;
        let service = self.service.clone();

        // PAM modules may block on local files, remote directories, or policy
        // checks. Keep the transaction entirely on a blocking worker, including
        // cleanup, rather than holding up the async control channel runtime.
        tokio::task::spawn_blocking(move || {
            use nonstick2::{AuthnFlags, ConversationAdapter, TransactionBuilder};

            let conversation = conversation::PasswordConversation::new(username.clone(), password);
            let transaction = TransactionBuilder::new_with_service(service)
                .username(&username)
                .build(conversation.into_conversation())
                .map_err(|e| AuthenticationError::with_source("pam error", e))?;
            let authenticated = transaction
                .authenticate(AuthnFlags::empty())
                .map_err(|(_, e)| AuthenticationError::with_source("pam error", e))?;
            // Authentication alone does not reject expired or otherwise denied
            // accounts. Preserve the account check performed by the old wrapper.
            authenticated
                .account_management(AuthnFlags::empty())
                .map_err(|(_, e)| AuthenticationError::with_source("pam error", e))?;
            Ok(Principal { username })
        })
        .await
        .map_err(|e| AuthenticationError::with_source("pam task error", e))?
    }
}

#[cfg(all(test, target_family = "unix"))]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn missing_password_is_rejected_before_pam() {
        let mut credentials = Credentials::from("password");
        credentials.password = None;
        let result = PamAuthenticator::new("unused").authenticate("user", &credentials).await;
        assert!(matches!(result, Err(AuthenticationError::BadPassword)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn invalid_service_or_username_is_a_native_error() {
        let credentials = Credentials::from("password");
        for (service, username) in [("invalid\0service", "user"), ("unused", "invalid\0user")] {
            let error = PamAuthenticator::new(service).authenticate(username, &credentials).await.unwrap_err();
            assert!(std::error::Error::source(&error).unwrap().is::<nonstick2::ErrorCode>());
        }
    }
}

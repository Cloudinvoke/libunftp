//! Fetch account settings over HTTP after FTP authentication.
//!
//! Keeping the lookup separate lets you use an existing authenticator and manage account
//! settings in another service. The server fetches settings on each login, so changing an
//! account's enabled state takes effect on the next login without restarting FTP.
//!
//! This example uses the built-in anonymous authenticator so you can try the lookup without a
//! credential store. The provider sends `GET /anonymous` to the account endpoint. The decoder
//! reads a JSON boolean and maps it to [`UserDetail::account_enabled`]. A response of `true`
//! allows login, and `false` produces FTP reply 530.
//!
//! ## Try it locally
//!
//! Use Python's HTTP server to serve a sample account record from one terminal.
//!
//! ```sh
//! mkdir -p /tmp/unftp-example-accounts /tmp/unftp-example-files
//! printf 'true\n' > /tmp/unftp-example-accounts/anonymous
//! printf 'hello\n' > /tmp/unftp-example-files/hello.txt
//! python3 -m http.server 8080 --bind 127.0.0.1 --directory /tmp/unftp-example-accounts
//! ```
//!
//! In a second terminal, run the example from the workspace root. The URL ends in `/` because
//! the provider appends the percent-encoded username to the prefix.
//!
//! ```sh
//! cargo run -p unftp-auth-rest --example rest_user_detail -- \
//!     127.0.0.1:2121 /tmp/unftp-example-files http://127.0.0.1:8080/
//! ```
//!
//! In a third terminal, run `curl ftp://127.0.0.1:2121/hello.txt`. Then write `false` to
//! `/tmp/unftp-example-accounts/anonymous` and repeat the download to see the login rejected.
//!
//! To adapt the example, configure your authenticator on [`ServerBuilder`] and pass a decoder
//! to [`RestUserDetailProviderBuilder::build`] that turns your endpoint's response into your
//! application's [`UserDetail`]. For a service that requires credentials, use an HTTPS endpoint
//! and configure the request headers with [`RestUserDetailProviderBuilder::with_header`].

use libunftp::ServerBuilder;
use std::{env, fmt, path::PathBuf, sync::Arc};
use unftp_auth_rest::RestUserDetailProviderBuilder;
use unftp_core::auth::{UserDetail, UserDetailError};
use unftp_sbe_fs::Filesystem;

#[derive(Debug)]
struct Account {
    username: String,
    enabled: bool,
}

impl fmt::Display for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.username.fmt(f)
    }
}

impl UserDetail for Account {
    fn account_enabled(&self) -> bool {
        self.enabled
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let [address, root, endpoint] = env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "usage: rest_user_detail <ftp-address> <storage-directory> <account-url-prefix>")?;
    let root = PathBuf::from(root).canonicalize()?;
    let provider = RestUserDetailProviderBuilder::new(endpoint).build(|principal, body| {
        let enabled = serde_json::from_slice(body).map_err(|error| UserDetailError::with_source("expected a JSON boolean", error))?;
        Ok(Account {
            username: principal.username.clone(),
            enabled,
        })
    })?;

    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
        .user_detail_provider(Arc::new(provider))
        .build()?;
    server.listen(address).await?;
    Ok(())
}

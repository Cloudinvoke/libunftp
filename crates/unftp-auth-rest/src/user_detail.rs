//! HTTP account lookup after authentication.
//!
//! A [`UserDetailProvider`] turns an authenticated [`Principal`] into the account settings
//! the FTP server needs for the session. Keeping this lookup separate lets applications use
//! an existing authenticator while managing settings such as account status or home directory
//! in an HTTP service. New sessions pick up those settings without a server restart.
//!
//! Build a [`RestUserDetailProvider`] with [`RestUserDetailProviderBuilder`] and register it
//! with [`ServerBuilder::user_detail_provider`]. Set the endpoint to a prefix such as
//! `https://accounts.example/users/`. For the username `alice`, the provider sends
//! `GET /users/alice`. It percent-encodes the username before appending it to the prefix.
//! If the service requires credentials, use HTTPS and set its request headers with
//! [`RestUserDetailProviderBuilder::with_header`].
//!
//! The decoder passed to [`RestUserDetailProviderBuilder::build`] receives the original
//! principal and the response bytes. It converts the service's response to the application's
//! [`UserDetail`], so each application can choose its own schema and account policy.
//!
//! The provider reuses its HTTP client across logins and limits request time and body size.
//! This keeps a slow or oversized response from tying up a login indefinitely. HTTP 404
//! becomes [`UserDetailError::UserNotFound`]. Other non-2xx responses fail the lookup, and
//! only successful responses within the limits reach the decoder.
//!
//! [`ServerBuilder::user_detail_provider`]: https://docs.rs/libunftp/latest/libunftp/struct.ServerBuilder.html#method.user_detail_provider

use async_trait::async_trait;
use http_body_util::{BodyExt, Empty, LengthLimitError, Limited};
use hyper::{
    Request, StatusCode, Uri,
    body::Bytes,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
    http::uri::PathAndQuery,
};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use std::{fmt, time::Duration};
use thiserror::Error;
use unftp_core::auth::{Principal, UserDetail, UserDetailError, UserDetailProvider};

/// Looks up account settings over HTTP after an authenticator has established the principal.
///
/// A single HTTP client is reused for concurrent and successive lookups. HTTP 404 becomes
/// [`UserDetailError::UserNotFound`]. Other non-2xx statuses, including redirects, fail the
/// lookup. Only successful, bounded response bodies reach the supplied decoder.
pub struct RestUserDetailProvider<User> {
    endpoint: Uri,
    headers: HeaderMap,
    timeout: Duration,
    max_response_bytes: usize,
    client: Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    decode: Box<Decoder<User>>,
}

/// Maps a successful HTTP response to the application's user details.
///
/// The callback receives the original authenticated principal and the complete response body
/// after the provider checks the HTTP status and body size. It can use the principal to select
/// the matching account from a response that contains multiple records. Keeping this mapping
/// in the callback lets applications own their account schema and report lookup or decoding
/// failures through [`UserDetailError`]. The same callback can be used by concurrent logins.
type Decoder<User> = dyn Fn(&Principal, &[u8]) -> Result<User, UserDetailError> + Send + Sync;

// Keep RFC 3986 unreserved characters in ordinary usernames so existing paths such as
// /users/alice.smith stay the same. Whole dot segments need special handling below.
const USERNAME_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

impl<User> fmt::Debug for RestUserDetailProvider<User> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The endpoint and headers may contain credentials. ServerBuilder logs its provider.
        f.debug_struct("RestUserDetailProvider").finish_non_exhaustive()
    }
}

/// Configures HTTP account lookup separately from credential authentication.
pub struct RestUserDetailProviderBuilder {
    endpoint: String,
    headers: HeaderMap,
    timeout: Duration,
    max_response_bytes: usize,
}

/// Invalid HTTP user-detail configuration detected before the server starts.
#[derive(Debug, Error)]
pub enum RestUserDetailProviderConfigError {
    /// The lookup prefix must be an absolute HTTP(S) URI without user information or a fragment.
    #[error("user-detail URL must be an absolute HTTP(S) URI without user information or a fragment")]
    InvalidEndpoint,
    /// A zero timeout would prevent lookups from completing.
    #[error("user-detail request timeout must be greater than zero")]
    ZeroTimeout,
    /// A zero limit would prevent the provider from reading a response with account settings.
    #[error("user-detail response size limit must be greater than zero")]
    ZeroResponseLimit,
    /// The HTTPS client could not initialize the system certificate roots.
    #[error("could not initialize system certificate roots for user-detail lookup")]
    CertificateRoots(#[source] std::io::Error),
}

impl RestUserDetailProviderBuilder {
    /// Sets the URL prefix for GET requests, for example `https://accounts.example/users/`.
    ///
    /// The percent-encoded username is appended to the URL's path and query as a suffix. Include
    /// the trailing slash for a path segment, or the `=` for a final query parameter value.
    /// The defaults are a 5-second request timeout and a 1 MiB response-size limit.
    pub fn new(endpoint: impl Into<String>) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Self {
            endpoint: endpoint.into(),
            headers,
            timeout: Duration::from_secs(5),
            max_response_bytes: 1024 * 1024,
        }
    }

    /// Sets a request header, replacing any previous value for the same name.
    /// Header values are marked sensitive so HTTP request diagnostics redact them.
    pub fn with_header(mut self, name: HeaderName, mut value: HeaderValue) -> Self {
        value.set_sensitive(true);
        self.headers.insert(name, value);
        self
    }

    /// Sets the deadline for connecting, receiving headers, and reading the response body.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the maximum number of response body bytes passed to the decoder.
    pub fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }

    /// Validates the configuration and initializes the client using system certificate roots.
    /// The decoder receives the original principal and the complete response body so it can
    /// apply the caller's schema and account policy.
    pub fn build<User: UserDetail>(
        self,
        decode: impl Fn(&Principal, &[u8]) -> Result<User, UserDetailError> + Send + Sync + 'static,
    ) -> Result<RestUserDetailProvider<User>, RestUserDetailProviderConfigError> {
        use RestUserDetailProviderConfigError::*;

        let endpoint: Uri = self.endpoint.parse().map_err(|_| InvalidEndpoint)?;
        if !matches!(endpoint.scheme_str(), Some("http" | "https"))
            || endpoint.authority().is_none_or(|authority| authority.as_str().contains('@'))
            || self.endpoint.contains('#')
        {
            return Err(InvalidEndpoint);
        }
        if self.timeout.is_zero() {
            return Err(ZeroTimeout);
        }
        if self.max_response_bytes == 0 {
            return Err(ZeroResponseLimit);
        }

        // Respect a process-wide choice. The explicit fallback also works if feature
        // unification enables both providers and rustls cannot infer a default.
        let crypto = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider()));
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(crypto)
            .map_err(CertificateRoots)?
            .https_or_http()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).build(connector);

        Ok(RestUserDetailProvider {
            endpoint,
            headers: self.headers,
            timeout: self.timeout,
            max_response_bytes: self.max_response_bytes,
            client,
            decode: Box::new(decode),
        })
    }
}

impl<User> RestUserDetailProvider<User> {
    async fn fetch(&self, principal: &Principal) -> Result<Bytes, UserDetailError> {
        // Keep the authority fixed and escape reserved characters so a username cannot change
        // the URL structure. Escape "." and ".." to avoid emitting literal dot segments.
        let encode_set = match principal.username.as_str() {
            "." | ".." => NON_ALPHANUMERIC,
            _ => USERNAME_ENCODE_SET,
        };
        let username = utf8_percent_encode(&principal.username, encode_set);
        let mut parts = self.endpoint.clone().into_parts();
        let prefix = parts.path_and_query.as_ref().map_or("/", PathAndQuery::as_str);
        parts.path_and_query = Some(
            format!("{prefix}{username}")
                .parse()
                .map_err(|_| UserDetailError::new("invalid user-detail request path and query"))?,
        );
        let mut request = Request::new(Empty::new());
        *request.uri_mut() = Uri::from_parts(parts).map_err(|_| UserDetailError::new("invalid user-detail request URI"))?;
        *request.headers_mut() = self.headers.clone();

        let response = self
            .client
            .request(request)
            .await
            .map_err(|error| UserDetailError::with_source("user-detail HTTP request failed", error))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(UserDetailError::UserNotFound {
                username: principal.username.clone(),
            });
        }
        if !status.is_success() {
            return Err(UserDetailError::new(format!("user-detail endpoint returned HTTP {}", status.as_u16())));
        }

        // Enforce the bound while streaming as endpoints may omit Content-Length.
        Limited::new(response.into_body(), self.max_response_bytes)
            .collect()
            .await
            .map(|body| body.to_bytes())
            .map_err(|error| {
                if error.is::<LengthLimitError>() {
                    UserDetailError::new(format!("user-detail response exceeds {} bytes", self.max_response_bytes))
                } else {
                    UserDetailError::ImplPropagated("could not read user-detail response".into(), Some(error))
                }
            })
    }
}

#[async_trait]
impl<User: UserDetail> UserDetailProvider for RestUserDetailProvider<User> {
    type User = User;

    #[tracing_attributes::instrument(skip_all)]
    async fn provide_user_detail(&self, principal: &Principal) -> Result<User, UserDetailError> {
        // The deadline covers both the request and the streamed body, even if the endpoint
        // sends its headers promptly and then stalls.
        let body = tokio::time::timeout(self.timeout, self.fetch(principal))
            .await
            .map_err(|_| UserDetailError::new("user-detail HTTP request timed out"))??;
        (self.decode)(principal, &body)
    }
}

//! Allows implementation of custom FTP `SITE` subcommands in the unFTP ecosystem.
//!
//! [RFC 959 §4.1.3] defines `SITE` as the entry point for services specific to an FTP server.
//! Use it to expose operations such as file checksums or handing a stored file to an application
//! workflow. An application can implement its own handler or use a reusable extension crate.
//! Both implement the same trait and register through libunftp's [`ServerBuilder::site_command`].
//!
//! If you publish a crate that implements SITE commands, prefix its name with `unftp-site-`,
//! for example `unftp-site-hash`. This follows the [contribution guide] and makes SITE
//! extensions easier to find on crates.io.
//!
//! This module is the shared interface between extensions and the server. An extension library can
//! depend on `unftp-core` and use libunftp as a dev-dependency for server examples and integration
//! tests. libunftp owns registration, authentication, FTPS policy, dispatch, and encoding replies on
//! the FTP control connection.
//!
//! # Write and register a handler
//!
//! 1. Define the wire syntax, success reply, and error replies for your subcommand. A handler
//!    receives the argument text as one string, so decide how to handle spaces, quoting, and
//!    missing arguments. For a command that takes a single path, using the whole argument lets
//!    clients send filenames containing spaces.
//! 2. Implement the async [`SiteCommandHandler`] trait. An implementation generic over
//!    [`StorageBackend`] and [`UserDetail`] can work across applications and backends. Use the
//!    session's [`SiteCommandContext::storage`] and [`SiteCommandContext::user`] for storage
//!    operations, resolving relative paths against [`SiteCommandContext::cwd`]. Apply any
//!    permissions specific to the operation in the handler. Its [`help`](SiteCommandHandler::help)
//!    method describes the command to clients that send `HELP SITE` or `HELP SITE <NAME>`, as
//!    [RFC 959 §4.1.3] recommends.
//! 3. Return a [`Reply`] using a [`ReplyCode`](crate::controlchan::ReplyCode) such as `200` for success or `501` for invalid
//!    arguments. Use [`Reply::new_multiline`] for multiple lines and pass one message per line.
//!    The convenience constructors escape carriage returns and line feeds in reply text.
//!    Use [`ReplyLine::new`](crate::controlchan::ReplyLine::new) if the handler should reject them.
//! 4. Add the handler to the application's server builder. Register it as `VERSION` for the
//!    following example using `.site_command("VERSION", VersionHandler)` before `.build()`.
//!    If the application configures a user detail provider, register the handler after that call.
//!    Registration names are case-insensitive and may contain ASCII letters, digits, hyphens,
//!    and underscores. The builder rejects duplicates and reserves `MD5` and `HELP` for the
//!    built-in commands.
//!
//! ```rust
//! use async_trait::async_trait;
//! use unftp_core::auth::UserDetail;
//! use unftp_core::controlchan::{Reply, ReplyCode};
//! use unftp_core::site::{SiteCommandContext, SiteCommandHandler, SiteCommandHelp};
//! use unftp_core::storage::StorageBackend;
//!
//! #[derive(Debug)]
//! struct VersionHandler;
//!
//! #[async_trait]
//! impl<Storage, User> SiteCommandHandler<Storage, User> for VersionHandler
//! where
//!     Storage: StorageBackend<User> + 'static,
//!     User: UserDetail + 'static,
//! {
//!     async fn handle(&self, ctx: &SiteCommandContext<Storage, User>) -> Reply {
//!         if !ctx.arguments().is_empty() {
//!             return Reply::new(ReplyCode::ParameterSyntaxError, "Usage: SITE VERSION");
//!         }
//!         Reply::new(ReplyCode::CommandOkay, env!("CARGO_PKG_VERSION"))
//!     }
//!
//!     fn help(&self) -> SiteCommandHelp {
//!         SiteCommandHelp::new("Show the application version")
//!     }
//! }
//! ```
//!
//! For unit tests, construct a context with [`SiteCommandContext::new`] and use its `with_*` methods
//! to describe the case, including `with_user` when testing authenticated storage access. For an integration test,
//! connect to the server, log in, send `SITE VERSION`, and assert the reply. Also test an invalid
//! invocation, such as `SITE VERSION extra`. If the handler logs, give it an application logger at
//! construction time and attach [`SiteCommandContext::trace_id`] to correlate records with libunftp.
//!
//! # Migrating from public context fields
//!
//! Context fields are private. Replace `ctx.arguments` with `ctx.arguments()`,
//! `ctx.storage` with `ctx.storage()`, and `ctx.user.as_ref().as_ref()` with `ctx.user()`.
//! Likewise use `command()`, `username()`, `cwd()`, `source_ip()`, and `trace_id()`.
//! Replace fixture field assignments with `with_username`, `with_user`, `with_cwd`,
//! `with_source_ip`, and `with_trace_id`. For example, `.with_user(Some(user))` supplies
//! user details without requiring an `Arc`; `.with_user(None)` clears them. The constructor
//! still accepts shared storage, and `with_user` also accepts shared user details so the
//! server can create a snapshot without cloning the user itself.
//!
//! To retain the snapshot beyond `handle`, clone the context with
//! `let snapshot = (*context).clone()` and move it into the background task.
//! Cloning shares storage and user details without requiring either type to implement
//! `Clone`; the other snapshot values are copied or cloned. Access them through the
//! same methods inside the task. The snapshot does not track later session changes.
//!
//! # Background and examples
//!
//! Martin Cowie introduced [custom SITE commands in libunftp (#571)] for a project that sends
//! files received over FTP to Kafka. His [release discussion (#579)] describes the need to ship
//! SITE extensions independently. His [extension documentation (#583)] introduced the
//! `unftp-site-*` naming convention and lists [unftp-site-hash], an example of a reusable handler.
//! His [working-directory issue (#591)] and [session context PR (#604)] explain why handlers get
//! a snapshot of the current directory, client IP address, and trace ID.
//!
//! [RFC 959 §4.1.3]: https://www.rfc-editor.org/rfc/rfc959.html#section-4.1.3
//! [`ServerBuilder::site_command`]: https://docs.rs/libunftp/latest/libunftp/struct.ServerBuilder.html#method.site_command
//! [contribution guide]: https://github.com/Cloudinvoke/libunftp/blob/master/CONTRIBUTING.md#developing-your-own-authentication-or-storage-back-end-implementation
//! [custom SITE commands in libunftp (#571)]: https://github.com/Cloudinvoke/libunftp/pull/571
//! [release discussion (#579)]: https://github.com/Cloudinvoke/libunftp/issues/579
//! [extension documentation (#583)]: https://github.com/Cloudinvoke/libunftp/pull/583
//! [working-directory issue (#591)]: https://github.com/Cloudinvoke/libunftp/issues/591
//! [session context PR (#604)]: https://github.com/Cloudinvoke/libunftp/pull/604
//! [unftp-site-hash]: https://github.com/martin-cowie/unftp-site-hash

use crate::{
    auth::UserDetail,
    controlchan::Reply,
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{
    fmt::{self, Formatter},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::Arc,
};

/// Handler for a custom `SITE` subcommand registered via
/// libunftp’s `ServerBuilder::site_command`.
///
/// Implement this trait to handle a custom `SITE` subcommand. The handler receives a
/// [`SiteCommandContext`] and must return a [`Reply`].
///
/// See the [module guide](crate::site) for an implementation example and registration steps.
#[async_trait]
pub trait SiteCommandHandler<Storage, User>: Send + Sync + std::fmt::Debug
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    /// Called when the client issues the `SITE <NAME> [arguments]` command.
    async fn handle(&self, context: &SiteCommandContext<Storage, User>) -> Reply;

    /// Describes this command in the replies to `HELP SITE` and `HELP SITE <NAME>`.
    ///
    /// The server calls this once, when the handler is registered, and keeps the result. Help is
    /// only shown to authenticated clients.
    fn help(&self) -> SiteCommandHelp;
}

/// Help text for a custom `SITE` subcommand, returned by [`SiteCommandHandler::help`].
///
/// `HELP SITE` lists every subcommand with its [`summary`](Self::summary). `HELP SITE <NAME>` shows
/// the summary, the [`usage`](Self::usage) line and the [`description`](Self::description).
///
/// The summary and usage must each fit on one line. The description may span several lines,
/// separated by `\n` or `\r\n`. libunftp reports any other carriage return or line feed as a
/// configuration error when the handler is registered.
///
/// # Example
///
/// ```rust
/// use unftp_core::site::SiteCommandHelp;
///
/// let help = SiteCommandHelp::new("Show the hash of a file")
///     .with_usage("[<algorithm>] <path>")
///     .with_description(
///         "Supported algorithms: SHA-256 (default), SHA-1, MD5, CRC32.\n\
///          The hash is computed by the storage back-end.",
///     );
/// assert_eq!(help.usage(), Some("[<algorithm>] <path>"));
/// assert_eq!(help.description().lines().count(), 2);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteCommandHelp {
    summary: String,
    usage: Option<String>,
    description: String,
}

impl SiteCommandHelp {
    /// Creates help with a one-line summary of what the command does.
    pub fn new(summary: impl Into<String>) -> Self {
        SiteCommandHelp {
            summary: summary.into(),
            usage: None,
            description: String::new(),
        }
    }

    /// Sets the arguments the command accepts, for example `"[<algorithm>] <path>"`.
    ///
    /// Leave out the command itself: the server prefixes the registered `SITE <NAME>`.
    #[must_use = "with_usage returns the updated help rather than changing it in place"]
    pub fn with_usage(mut self, usage: impl Into<String>) -> Self {
        self.usage = Some(usage.into());
        self
    }

    /// Sets further text shown by `HELP SITE <NAME>`, for example from `include_str!`.
    ///
    /// The text is split into reply lines at `\n` and `\r\n`. A final line ending is ignored and
    /// blank lines are kept.
    #[must_use = "with_description returns the updated help rather than changing it in place"]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// The one-line summary.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// The arguments the command accepts, without the `SITE <NAME>` prefix.
    pub fn usage(&self) -> Option<&str> {
        self.usage.as_deref()
    }

    /// The text shown after the usage line by `HELP SITE <NAME>`.
    pub fn description(&self) -> &str {
        &self.description
    }
}

/// Context passed to a custom [`SiteCommandHandler`]. Custom SITE commands are dispatched only
/// after the client has authenticated successfully.
///
/// The context is a snapshot of the session taken when the command is dispatched. It is
/// read through borrowed accessors. Build synthetic contexts with [`SiteCommandContext::new`]
/// and its `with_*` methods. Synthetic contexts may omit the user and username; server dispatch
/// supplies authenticated user details. Changing a snapshot does not change the live session.
///
/// Clone the context to retain it after the handler returns, for example in a spawned task.
/// Clones share storage and user details; neither `Storage` nor `User` needs to implement `Clone`.
#[non_exhaustive]
pub struct SiteCommandContext<Storage, User>
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    /// The SITE subcommand name, normalised to uppercase, e.g. for `SITE FOO bar baz` this is `"FOO"`.
    command: String,
    /// The arguments provided after the SITE subcommand name, e.g. for `SITE FOO bar baz` this
    /// will be `"bar baz"`.
    arguments: String,
    /// The username of the authenticated user.
    username: Option<String>,
    /// The storage back-end instance for the session.
    storage: Arc<Storage>,
    /// The authenticated user's details.
    user: Arc<Option<User>>,
    /// The session's current working directory, as set by `CWD` and `CDUP`. Resolve relative paths
    /// in [`arguments`](Self::arguments) against it, as the built-in commands do.
    cwd: PathBuf,
    /// The IP address of the client. In proxy protocol mode this is the client's address as
    /// reported by the proxy, not the proxy's own address.
    source_ip: IpAddr,
    /// Identifies the session in libunftp logs and notification events.
    trace_id: String,
}

impl<Storage, User> SiteCommandContext<Storage, User>
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    /// Creates a context, for example to unit test a [`SiteCommandHandler`].
    ///
    /// The remaining fields describe a session with no authenticated user, a working directory of
    /// `/`, an unspecified source IP address and an empty trace ID. Use the `with_*` methods
    /// to describe a different session.
    ///
    /// # Parameters
    ///
    /// - `command`: the SITE subcommand name; it is normalised to uppercase.
    /// - `arguments`: the text following the subcommand name.
    /// - `storage`: the storage back-end the handler should use.
    ///
    /// # Example
    ///
    /// ```rust
    /// use unftp_core::site::SiteCommandContext;
    /// use std::sync::Arc;
    /// use unftp_core::auth::DefaultUser;
    /// use unftp_core::storage::StorageBackend;
    ///
    /// fn test_context<S: StorageBackend<DefaultUser> + 'static>(storage: Arc<S>) -> SiteCommandContext<S, DefaultUser> {
    ///     SiteCommandContext::new("send", "file.txt", storage)
    ///         .with_username("alice")
    ///         .with_user(Some(DefaultUser))
    ///         .with_cwd("/orders")
    /// }
    /// ```
    pub fn new(command: impl Into<String>, arguments: impl Into<String>, storage: Arc<Storage>) -> Self {
        SiteCommandContext {
            command: command.into().to_ascii_uppercase(),
            arguments: arguments.into(),
            username: None,
            storage,
            user: Arc::new(None),
            cwd: PathBuf::from("/"),
            source_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            trace_id: String::new(),
        }
    }

    /// The uppercase SITE subcommand name.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The text following the subcommand name.
    pub fn arguments(&self) -> &str {
        &self.arguments
    }

    /// The authenticated username, if present.
    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    /// The storage backend for this snapshot.
    ///
    /// This is the application backend, without libunftp's built-in-command permission
    /// wrapper. Handlers must check `UserDetail::storage_permissions()` (and any
    /// operation-specific policy) before accessing storage. This preserves concrete
    /// backend types for existing extensions.
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// The authenticated user details, if present.
    pub fn user(&self) -> Option<&User> {
        self.user.as_ref().as_ref()
    }

    /// The working directory used to resolve relative paths.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The client IP address, including the original client in proxy mode.
    pub fn source_ip(&self) -> IpAddr {
        self.source_ip
    }

    /// The session identifier used in logs and notification events.
    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    /// Sets the username for this snapshot.
    #[must_use]
    pub fn with_username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    /// Sets user details for this snapshot. Accepts `Some(user)`, `None`, or shared details.
    ///
    /// This does not authenticate a session or change its username.
    #[must_use]
    pub fn with_user(mut self, user: impl Into<Arc<Option<User>>>) -> Self {
        self.user = user.into();
        self
    }

    /// Sets the working directory for this snapshot.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = cwd.into();
        self
    }

    /// Sets the client IP address for this snapshot.
    #[must_use]
    pub fn with_source_ip(mut self, source_ip: IpAddr) -> Self {
        self.source_ip = source_ip;
        self
    }

    /// Sets the session identifier for this snapshot.
    #[must_use]
    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = trace_id.into();
        self
    }
}

impl<Storage, User> std::fmt::Debug for SiteCommandContext<Storage, User>
where
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
    User: UserDetail + 'static,
{
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("SiteCommandContext")
            .field("command", &self.command)
            .field("arguments", &self.arguments)
            .field("username", &self.username)
            .field("cwd", &self.cwd)
            .field("source_ip", &self.source_ip)
            .field("trace_id", &self.trace_id)
            .finish_non_exhaustive()
    }
}

impl<Storage, User> Clone for SiteCommandContext<Storage, User>
where
    Storage: StorageBackend<User> + 'static,
    User: UserDetail + 'static,
{
    fn clone(&self) -> Self {
        Self {
            command: self.command.clone(),
            arguments: self.arguments.clone(),
            username: self.username.clone(),
            storage: Arc::clone(&self.storage),
            user: Arc::clone(&self.user),
            cwd: self.cwd.clone(),
            source_ip: self.source_ip,
            trace_id: self.trace_id.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // This must compile with only the extension traits, without Clone bounds.
    #[allow(dead_code)]
    fn clone_without_backend_or_user_clone<Storage, User>(context: &SiteCommandContext<Storage, User>) -> SiteCommandContext<Storage, User>
    where
        Storage: StorageBackend<User> + 'static,
        User: UserDetail + 'static,
    {
        context.clone()
    }
}

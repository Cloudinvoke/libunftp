//! Shared interfaces for extending the unFTP server ecosystem.
//!
//! Depend on `unftp-core` when writing an authentication provider, a storage backend, or a
//! custom FTP `SITE` command. Use [libunftp] in the application that configures and runs the
//! FTP(S) server. An extension crate can use libunftp as a dev-dependency to test its
//! implementation over a real FTP connection.
//!
//! # Choose an extension point
//!
//! - [Authentication and user details](auth). Implement [`Authenticator`](auth::Authenticator)
//!   to verify credentials and return a [`Principal`](auth::Principal). Implement
//!   [`UserDetailProvider`](auth::UserDetailProvider) to turn that principal into the user
//!   details your storage backend or SITE handler needs.
//! - [Storage](storage). Implement [`StorageBackend`](storage::StorageBackend) for the user's
//!   FTP-visible filesystem. The storage guide shows how to provide file metadata and I/O.
//! - [Custom SITE commands](site). Implement [`SiteCommandHandler`](site::SiteCommandHandler)
//!   and register it on libunftp's server builder. The SITE guide includes a complete handler
//!   and explains how to use the authenticated user's storage and working directory.
//!
//! Use [`controlchan`] for shared control reply types. A SITE handler returns a
//! [`Reply`](controlchan::Reply) with a [`ReplyCode`](controlchan::ReplyCode) and, where
//! applicable, [`ReplyLine`](controlchan::ReplyLine) text. libunftp writes the reply to the
//! control connection and handles FTP framing.
//!
//! [libunftp]: https://docs.rs/libunftp/

pub mod auth;
pub mod controlchan;
pub mod site;
pub mod storage;

type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

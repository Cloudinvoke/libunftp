//! Shared types for the FTP control connection.
//!
//! [`Reply`], [`ReplyCode`], and [`ReplyLine`] describe the status and text a
//! server sends to its client. Extension points such as custom [`SITE`](crate::site) commands
//! use these types to return replies. libunftp encodes them for transmission.

mod reply;

pub use reply::{InvalidReplyLine, Reply, ReplyCode, ReplyLine};

//! The RFC 959 Print Working Directory (`PWD`) command
//
// This command causes the name of the current working
// directory to be returned in the reply.

use crate::{
    auth::UserDetail,
    server::controlchan::{
        Reply, ReplyCode,
        error::ControlChanError,
        handler::{CommandContext, CommandHandler},
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;

#[derive(Debug)]
pub struct Pwd;

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Pwd
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        let session = args.session.lock().await;
        let result = quoted_pathname(&session.cwd.as_path().display().to_string());

        Ok(Reply::new(ReplyCode::DirCreated, result))
    }
}

/// Formats a path for a `257` reply, which `PWD` and `MKD` share.
///
/// Clients read the path from between the double quotes, so [RFC 959, Appendix II](https://www.rfc-editor.org/rfc/rfc959#appendix-II) has
/// a double quote inside the name doubled to keep it from ending the path early.
pub(crate) fn quoted_pathname(path: &str) -> String {
    format!("\"{}\"", with_unix_separators(path).replace('"', "\"\""))
}

/// Formats a path for a reply, with `/` between the names.
///
/// On Windows systems, the path will be formatted with Windows style separators ('\')
/// Most FTP clients expect normal UNIX separators ('/'), and they have trouble handling
/// Windows style separators, so if we are on a Windows host, we replace the separators here.
pub(crate) fn with_unix_separators(path: &str) -> String {
    if cfg!(windows) {
        path.replace(std::path::MAIN_SEPARATOR, "/")
    } else {
        path.to_owned()
    }
}

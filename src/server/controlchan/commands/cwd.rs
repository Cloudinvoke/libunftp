//! The RFC 959 Change Working Directory (`CWD`) command
//
// This command allows the user to work with a different
// directory or dataset for file storage or retrieval without
// altering his login or accounting information.  Transfer
// parameters are similarly unchanged.  The argument is a
// pathname specifying a directory or other system dependent
// file group designator.

use crate::{
    auth::UserDetail,
    server::{
        chancomms::ControlChanMsg,
        controlchan::{
            Reply,
            error::ControlChanError,
            handler::{CommandContext, CommandHandler, follow_up},
        },
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Debug)]
pub struct Cwd {
    path: PathBuf,
}

impl Cwd {
    pub fn new(path: PathBuf) -> Self {
        Cwd { path }
    }
}

#[async_trait]
impl<Storage, User> CommandHandler<Storage, User> for Cwd
where
    User: UserDetail + 'static,
    Storage: StorageBackend<User> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, User>) -> Result<Reply, ControlChanError> {
        let mut session = args.session.lock().await;
        let storage = Arc::clone(&session.storage);
        let path = normalize(&session.cwd.join(&self.path));

        match storage.cwd((*session.user).as_ref().unwrap(), path.clone()).await {
            Err(err) => {
                slog::warn!(args.logger, "CWD: Failed to change directory {:?}: {} ", path, err);
                follow_up(&args.tx_follow_up, ControlChanMsg::StorageError(err))?;
            }
            _ => {
                follow_up(&args.tx_follow_up, ControlChanMsg::CwdSuccess)?;
                session.cwd = path;
            }
        }

        Ok(Reply::none())
    }
}

// Resolves `.` and `..` without looking at the storage. Kept as they are, they would show up in the
// reply to PWD, and CDUP would take them for directory names: after `CWD a` and `CWD ..` it would go
// back into `a`. As on most servers, `..` in the root is the root.
fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            // On Windows the component itself would be pushed as `\`.
            Component::RootDir => normalized.push("/"),
            other => normalized.push(other),
        }
    }
    normalized
}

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
            handler::{CommandContext, CommandHandler},
        },
    },
    storage::{Metadata, StorageBackend},
};
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc};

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
        // The storage back-end may take seconds to answer, for example because it retries failed
        // requests. Other tasks of this session need the lock in the meantime, so don't hold it.
        // The control loop handles one command at a time, so no other command can change the working
        // directory before this one does.
        let (user, storage, path) = {
            let session = args.session.lock().await;
            (Arc::clone(&session.user), Arc::clone(&session.storage), session.cwd.join(&self.path))
        };
        let logger = args.logger;

        let msg = match storage.cwd((*user).as_ref().unwrap(), path.clone()).await {
            Err(err) => {
                slog::warn!(logger, "CWD: Failed to change directory {:?}: {} ", path, err);
                ControlChanMsg::StorageError(err)
            }
            Ok(()) => {
                args.session.lock().await.cwd.push(path);
                ControlChanMsg::CwdSuccess
            }
        };
        if let Err(err) = args.tx_control_chan.send(msg).await {
            slog::warn!(logger, "CWD: Could not send internal message with the result of CWD: {}", err);
        }

        Ok(Reply::none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::AnonymousAuthenticator,
        server::{Command, session::Session},
    };
    use std::{fmt::Debug, path::Path, time::SystemTime};
    use tokio::{
        io::AsyncRead,
        sync::{Mutex, Notify, mpsc},
    };
    use unftp_core::{
        auth::{DefaultUser, DefaultUserDetailProvider},
        storage::{Error, ErrorKind, Fileinfo, Result},
    };

    #[derive(Debug)]
    struct Meta;

    impl Metadata for Meta {
        fn len(&self) -> u64 {
            0
        }
        fn is_dir(&self) -> bool {
            true
        }
        fn is_file(&self) -> bool {
            false
        }
        fn is_symlink(&self) -> bool {
            false
        }
        fn modified(&self) -> Result<SystemTime> {
            unsupported()
        }
        fn gid(&self) -> u32 {
            0
        }
        fn uid(&self) -> u32 {
            0
        }
    }

    fn unsupported<T>() -> Result<T> {
        Err(Error::from(ErrorKind::CommandNotImplemented))
    }

    /// Announces a call to `cwd`, and answers it when told to.
    #[derive(Debug, Default)]
    struct SlowStorage {
        called: Notify,
        answer: Notify,
    }

    #[async_trait]
    impl StorageBackend<DefaultUser> for SlowStorage {
        type Metadata = Meta;

        async fn metadata<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P) -> Result<Meta> {
            unsupported()
        }
        async fn list<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P) -> Result<Vec<Fileinfo<PathBuf, Meta>>> {
            unsupported()
        }
        async fn get<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P, _: u64) -> Result<Box<dyn AsyncRead + Send + Sync + Unpin>> {
            unsupported()
        }
        async fn put<P: AsRef<Path> + Send + Debug, R: AsyncRead + Send + Sync + Unpin + 'static>(&self, _: &DefaultUser, _: R, _: P, _: u64) -> Result<u64> {
            unsupported()
        }
        async fn del<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P) -> Result<()> {
            unsupported()
        }
        async fn mkd<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P) -> Result<()> {
            unsupported()
        }
        async fn rename<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P, _: P) -> Result<()> {
            unsupported()
        }
        async fn rmd<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P) -> Result<()> {
            unsupported()
        }
        async fn cwd<P: AsRef<Path> + Send + Debug>(&self, _: &DefaultUser, _: P) -> Result<()> {
            self.called.notify_one();
            self.answer.notified().await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn session_is_not_locked_while_storage_is_slow() {
        let storage = Arc::new(SlowStorage::default());
        let mut session = Session::new(Arc::clone(&storage), "127.0.0.1:8080".parse().unwrap());
        session.user = Arc::new(Some(DefaultUser {}));
        let session = Arc::new(Mutex::new(session));
        let (tx_control_chan, mut rx_control_chan) = mpsc::channel(1);
        let cwd = Cwd::new("dir".into());
        let handling = cwd.handle(CommandContext {
            parsed_command: Command::Cwd { path: "dir".into() },
            session: Arc::clone(&session),
            auth_pipeline: Arc::new(crate::auth::AuthenticationPipeline::new(
                Arc::new(AnonymousAuthenticator {}),
                Arc::new(DefaultUserDetailProvider {}),
            )),
            tls_configured: false,
            passive_ports: 0..=0,
            passive_host: Default::default(),
            tx_control_chan,
            tx_follow_up_reply: mpsc::channel(1).0,
            local_addr: "127.0.0.1:8080".parse().unwrap(),
            storage_features: 0,
            tx_prebound_loop: None,
            logger: slog::Logger::root(slog::Discard {}, slog::o!()),
            sitemd5: Default::default(),
            site_handlers: Default::default(),
        });

        let checking = async {
            storage.called.notified().await;
            let session = session.try_lock().expect("the session is locked during the storage call");
            assert_eq!(session.cwd, Path::new("/"));
            storage.answer.notify_one();
        };
        tokio::join!(async { handling.await.unwrap() }, checking);

        assert!(matches!(rx_control_chan.recv().await, Some(ControlChanMsg::CwdSuccess)));
        assert_eq!(session.lock().await.cwd, Path::new("/dir"));
    }
}

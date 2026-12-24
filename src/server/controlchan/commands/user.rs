use crate::server::{
    ControlChanMsg,
    controlchan::{
        Reply, ReplyCode,
        error::ControlChanError,
        handler::{CommandContext, CommandHandler, follow_up},
    },
    session::SessionState,
};
use async_trait::async_trait;
use bytes::Bytes;
use std::sync::Arc;
use unftp_core::auth::{AuthenticationError, ChannelEncryptionState, Credentials, UserDetail};
use unftp_core::storage::{Metadata, StorageBackend};

#[derive(Debug)]
pub struct User {
    username: Bytes,
}

impl User {
    pub fn new(username: Bytes) -> Self {
        User { username }
    }
}

#[async_trait]
impl<Storage, Usr> CommandHandler<Storage, Usr> for User
where
    Usr: UserDetail,
    Storage: StorageBackend<Usr> + 'static,
    Storage::Metadata: Metadata,
{
    #[tracing_attributes::instrument]
    async fn handle(&self, args: CommandContext<Storage, Usr>) -> Result<Reply, ControlChanError> {
        let mut session = args.session.lock().await;
        let username_str = std::str::from_utf8(&self.username)?;
        let cert_auth_sufficient = args.auth_pipeline.cert_auth_sufficient(username_str).await;
        match (session.state, &session.cert_chain, cert_auth_sufficient) {
            (SessionState::New, Some(_), true) => {
                let auth_result: Result<Usr, AuthenticationError> = args
                    .auth_pipeline
                    .authenticate_and_get_user(
                        username_str,
                        &Credentials {
                            certificate_chain: session.cert_chain.clone(),
                            password: None,
                            source_ip: session.client_addr().ip(),
                            command_channel_security: if session.cmd_tls.is_active() {
                                ChannelEncryptionState::Tls
                            } else {
                                ChannelEncryptionState::Plaintext
                            },
                        },
                    )
                    .await;
                match auth_result {
                    Ok(user_detail) if !user_detail.account_enabled() => {
                        slog::warn!(args.logger, "USER: User {} authenticated but account is disabled", user_detail);
                        Ok(Reply::new(ReplyCode::NotLoggedIn, "Invalid credentials"))
                    }
                    Ok(user_detail) => {
                        let user = username_str;
                        // Using Arc::get_mut means that this won't work if the Session is
                        // currently servicing multiple commands concurrently.  But it shouldn't
                        // ever be servicing USER at the same time as another command.
                        match Arc::get_mut(&mut session.storage).map(|s| s.enter(&user_detail)) {
                            Some(Err(e)) => {
                                slog::error!(args.logger, "{}", e);
                                Ok(Reply::new(ReplyCode::NotLoggedIn, "Invalid credentials"))
                            }
                            None => {
                                slog::error!(args.logger, "Failed to lock Session::storage during USER.");
                                Ok(Reply::new(ReplyCode::NotLoggedIn, "Temporarily unavailable"))
                            }
                            Some(Ok(())) => {
                                slog::info!(args.logger, "USER: User {} logged in with a client certificate", user_detail);
                                session.username = Some(user.to_string());
                                session.state = SessionState::WaitCmd;
                                session.user = Arc::new(Some(user_detail));
                                // The control loop sends the reply, and tells the presence listener.
                                follow_up(
                                    &args.tx_follow_up,
                                    ControlChanMsg::AuthSuccess {
                                        username: user.to_string(),
                                        trace_id: session.trace_id,
                                        via_cert: true,
                                    },
                                )?;
                                Ok(Reply::none())
                            }
                        }
                    }
                    Err(err) => {
                        slog::warn!(args.logger, "USER: Failed certificate login for user {}, reason={}", username_str, err);
                        Ok(Reply::new(ReplyCode::NotLoggedIn, "Invalid credentials"))
                    }
                }
            }
            (SessionState::New, None, _) | (SessionState::New, Some(_), false) => {
                let user = std::str::from_utf8(&self.username)?;
                session.username = Some(user.to_string());
                session.state = SessionState::WaitPass;
                Ok(Reply::new(ReplyCode::NeedPassword, "Password Required"))
            }
            (SessionState::Authenticating, _, _) => Ok(Reply::new(ReplyCode::BadCommandSequence, "Still checking the previous password")),
            _ => Ok(Reply::new(ReplyCode::BadCommandSequence, "Please create a new connection to switch user")),
        }
    }
}

#[cfg(test)]
mod tests {

    use crate::server::controlchan::handler::CommandHandler;
    use crate::server::session::SharedSession;
    use crate::server::{Command, ControlChanMsg, Reply, ReplyCode, Session, SessionState};
    use async_trait::async_trait;
    use bytes::Bytes;
    use pretty_assertions::assert_eq;
    use slog::o;
    use std::fmt::Debug;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::SystemTime;
    use tokio::io::AsyncRead;
    use tokio::sync::Mutex;
    use tokio::sync::mpsc;
    use unftp_core::auth::{AuthenticationError, Authenticator, ClientCert, Credentials, DefaultUserDetailProvider, Principal, UserDetail};
    use unftp_core::storage::{Fileinfo, Metadata, Result, StorageBackend};

    #[derive(Debug)]
    struct Auth {
        pub short_auth: bool,
        pub auth_ok: bool,
    }

    #[async_trait]
    #[allow(unused)]
    impl Authenticator for Auth {
        async fn authenticate(&self, username: &str, _creds: &Credentials) -> std::result::Result<Principal, AuthenticationError> {
            if self.auth_ok {
                Ok(Principal {
                    username: username.to_string(),
                })
            } else {
                Err(AuthenticationError::new("bad credentials"))
            }
        }

        async fn cert_auth_sufficient(&self, username: &str) -> bool {
            self.short_auth
        }
    }

    struct Meta {}

    #[allow(unused)]
    impl Metadata for Meta {
        fn len(&self) -> u64 {
            todo!()
        }

        fn is_dir(&self) -> bool {
            todo!()
        }

        fn is_file(&self) -> bool {
            todo!()
        }

        fn is_symlink(&self) -> bool {
            todo!()
        }

        fn modified(&self) -> Result<SystemTime> {
            todo!()
        }

        fn gid(&self) -> u32 {
            todo!()
        }

        fn uid(&self) -> u32 {
            todo!()
        }
    }

    #[derive(Debug)]
    struct Vfs {}

    #[async_trait]
    #[allow(unused)]
    impl<U: UserDetail> StorageBackend<U> for Vfs {
        type Metadata = Meta;

        async fn metadata<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> Result<Self::Metadata> {
            todo!()
        }

        async fn list<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> Result<Vec<Fileinfo<PathBuf, Self::Metadata>>>
        where
            <Self as StorageBackend<U>>::Metadata: Metadata,
        {
            todo!()
        }

        async fn get<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P, start_pos: u64) -> Result<Box<dyn AsyncRead + Send + Sync + Unpin>> {
            todo!()
        }

        async fn put<P: AsRef<Path> + Send + Debug, R: AsyncRead + Send + Sync + Unpin + 'static>(
            &self,
            user: &U,
            input: R,
            path: P,
            start_pos: u64,
        ) -> Result<u64> {
            todo!()
        }

        async fn del<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> Result<()> {
            todo!()
        }

        async fn mkd<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> Result<()> {
            todo!()
        }

        async fn rename<P: AsRef<Path> + Send + Debug>(&self, user: &U, from: P, to: P) -> Result<()> {
            todo!()
        }

        async fn rmd<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> Result<()> {
            todo!()
        }

        async fn cwd<P: AsRef<Path> + Send + Debug>(&self, user: &U, path: P) -> Result<()> {
            todo!()
        }
    }

    impl<Storage, User> super::CommandContext<Storage, User>
    where
        Storage: StorageBackend<User> + 'static,
        Storage::Metadata: Metadata + Sync,
        User: UserDetail + 'static,
    {
        fn test<P>(
            session_arc: SharedSession<Storage, User>,
            auther: Arc<dyn Authenticator>,
            user_provider: Arc<P>,
        ) -> (super::CommandContext<Storage, User>, mpsc::Receiver<ControlChanMsg>)
        where
            P: unftp_core::auth::UserDetailProvider<User = User> + Send + Sync + 'static,
        {
            let (tx, _) = mpsc::channel::<ControlChanMsg>(1);
            let auth_pipeline = Arc::new(crate::auth::AuthenticationPipeline::new(auther, user_provider));
            let (tx_follow_up, follow_up) = mpsc::channel(1);
            let ctx = super::CommandContext {
                parsed_command: Command::User {
                    username: Bytes::from("test-user"),
                },
                session: session_arc,
                auth_pipeline,
                tls_configured: true,
                passive_ports: 0..=0,
                passive_host: Default::default(),
                tx_control_chan: tx,
                tx_follow_up,
                local_addr: "127.0.0.1:8080".parse().unwrap(),
                storage_features: 0,
                tx_prebound_loop: None,
                logger: slog::Logger::root(slog::Discard {}, o!()),
                sitemd5: Default::default(),
                site_handlers: Default::default(),
            };
            (ctx, follow_up)
        }
    }

    struct Test {
        short_auth: bool,
        auth_ok: bool,
        cert: Option<Vec<unftp_core::auth::ClientCert>>,
        // None for a login that the control loop completes, with the reply to AuthSuccess
        expected_reply: Option<ReplyCode>,
        expected_state: SessionState,
    }

    async fn test(test: Test) {
        let user_cmd = super::User {
            username: Bytes::from("test-user"),
        };
        let mut session = Session::new(Arc::new(Vfs {}), "127.0.0.1:8080".parse().unwrap());
        session.cert_chain = test.cert;
        let session_arc = Arc::new(Mutex::new(session));
        let (ctx, mut follow_up) = super::CommandContext::test(
            session_arc.clone(),
            Arc::new(Auth {
                short_auth: test.short_auth,
                auth_ok: test.auth_ok,
            }),
            Arc::new(DefaultUserDetailProvider {}),
        );
        let reply = user_cmd.handle(ctx).await.unwrap();
        let code = match reply {
            Reply::None => None,
            Reply::CodeAndMsg { code, .. } | Reply::MultiLine { code, .. } => Some(code),
        };
        assert_eq!(code, test.expected_reply, "Reply code must match");
        let logged_in = matches!(follow_up.try_recv(), Ok(ControlChanMsg::AuthSuccess { username, via_cert: true, .. }) if username == "test-user");
        assert_eq!(logged_in, code.is_none(), "A login must be reported");
        assert_eq!(session_arc.lock().await.state, test.expected_state, "Next state must match");
    }

    #[tokio::test]
    async fn login_user_pass_no_cert() {
        test(Test {
            short_auth: false,
            auth_ok: false,
            cert: None,
            expected_reply: Some(ReplyCode::NeedPassword),
            expected_state: SessionState::WaitPass,
        })
        .await
    }

    #[tokio::test]
    async fn login_user_pass_with_cert() {
        test(Test {
            short_auth: false,
            auth_ok: true,
            cert: Some(vec![ClientCert(vec![0])]),
            expected_reply: Some(ReplyCode::NeedPassword),
            expected_state: SessionState::WaitPass,
        })
        .await
    }

    #[tokio::test]
    async fn login_by_cert_bad_creds() {
        test(Test {
            short_auth: true,
            auth_ok: false,
            cert: Some(vec![ClientCert(vec![0])]),
            expected_reply: Some(ReplyCode::NotLoggedIn),
            expected_state: SessionState::New,
        })
        .await
    }

    #[tokio::test]
    async fn login_by_cert_ok() {
        test(Test {
            short_auth: true,
            auth_ok: true,
            cert: Some(vec![ClientCert(vec![0])]),
            expected_reply: None,
            expected_state: SessionState::WaitCmd,
        })
        .await
    }
    #[derive(Debug)]
    struct Restricted;
    impl std::fmt::Display for Restricted {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "restricted")
        }
    }
    impl UserDetail for Restricted {
        fn storage_permissions(&self) -> unftp_core::auth::StoragePermissions {
            unftp_core::auth::StoragePermissions::LIST
        }
    }
    #[derive(Debug)]
    struct RestrictedProvider;
    #[async_trait]
    impl unftp_core::auth::UserDetailProvider for RestrictedProvider {
        type User = Restricted;
        async fn provide_user_detail(&self, _: &Principal) -> std::result::Result<Restricted, unftp_core::auth::UserDetailError> {
            Ok(Restricted)
        }
    }

    #[tokio::test]
    async fn certificate_login_captures_permissions_without_pass() {
        let mut session = Session::new(Arc::new(Vfs {}), "127.0.0.1:8080".parse().unwrap());
        session.cert_chain = Some(vec![ClientCert(vec![0])]);
        let session = Arc::new(Mutex::new(session));
        let (ctx, mut follow_up) = super::CommandContext::test(
            session.clone(),
            Arc::new(Auth {
                short_auth: true,
                auth_ok: true,
            }),
            Arc::new(RestrictedProvider),
        );
        let reply = super::User {
            username: Bytes::from("test-user"),
        }
        .handle(ctx)
        .await
        .unwrap();
        assert!(matches!(reply, Reply::None));
        assert!(matches!(follow_up.try_recv(), Ok(ControlChanMsg::AuthSuccess { via_cert: true, .. })));
        let session = session.lock().await;
        assert!(session.storage.require(unftp_core::auth::StoragePermissions::LIST).is_ok());
        assert!(session.storage.require(unftp_core::auth::StoragePermissions::PUT).is_err());
    }

    #[derive(Debug)]
    struct Disabled;
    impl std::fmt::Display for Disabled {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "disabled")
        }
    }
    impl UserDetail for Disabled {
        fn account_enabled(&self) -> bool {
            false
        }
    }
    #[derive(Debug)]
    struct DisabledProvider;
    #[async_trait]
    impl unftp_core::auth::UserDetailProvider for DisabledProvider {
        type User = Disabled;
        async fn provide_user_detail(&self, _: &Principal) -> std::result::Result<Disabled, unftp_core::auth::UserDetailError> {
            Ok(Disabled)
        }
    }

    #[tokio::test]
    async fn certificate_login_is_refused_for_a_disabled_account() {
        let mut session = Session::new(Arc::new(Vfs {}), "127.0.0.1:8080".parse().unwrap());
        session.cert_chain = Some(vec![ClientCert(vec![0])]);
        let session = Arc::new(Mutex::new(session));
        let auth = Auth {
            short_auth: true,
            auth_ok: true,
        };
        let (ctx, mut follow_up) = super::CommandContext::test(session.clone(), Arc::new(auth), Arc::new(DisabledProvider));
        let user = super::User {
            username: Bytes::from("test-user"),
        };
        assert!(matches!(
            user.handle(ctx).await.unwrap(),
            Reply::CodeAndMsg {
                code: ReplyCode::NotLoggedIn,
                ..
            }
        ));
        assert!(follow_up.try_recv().is_err());
        let session = session.lock().await;
        assert_eq!(session.state, SessionState::New);
        assert!(session.user.is_none());
    }
}

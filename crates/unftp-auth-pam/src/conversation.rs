//! Adapt credentials already collected by FTP to PAM's request/response interface.
//!
//! FTP supplies a username and password through `USER` and `PASS` before this
//! backend calls PAM. PAM modules, however, obtain credentials by issuing
//! conversation prompts. Moving from `pam` to nonstick2 removed the old wrapper's
//! built-in password handler, so this module provides that bridge explicitly.
//!
//! Preserve the existing single-password behavior: answer visible prompts with
//! the username and masked prompts with the password. Use the prompt style,
//! rather than its text, because PAM modules can localize their messages. This
//! is not an interactive terminal conversation and does not implement additional
//! authentication factors or password-change dialogues.
//!
//! Keeping these responses separate from the transaction lifecycle makes the
//! credential-handling policy reviewable and testable without a configured PAM
//! service. The adapter stays private because it is an implementation detail of
//! FTP authentication, not a general-purpose PAM conversation API.

use nonstick2::{ConversationAdapter, Result};
use std::ffi::{OsStr, OsString};

// Deliberately no Debug implementation: this owns a client's password.
pub(super) struct PasswordConversation {
    username: String,
    password: String,
}

impl PasswordConversation {
    pub(super) fn new(username: String, password: String) -> Self {
        Self { username, password }
    }
}

impl ConversationAdapter for PasswordConversation {
    fn prompt(&self, _: impl AsRef<OsStr>) -> Result<OsString> {
        Ok(self.username.clone().into())
    }

    fn masked_prompt(&self, _: impl AsRef<OsStr>) -> Result<OsString> {
        Ok(self.password.clone().into())
    }

    // FTP has no interactive PAM dialogue. Do not send module messages to the
    // client or logs: they may contain authentication details.
    fn error_msg(&self, _: impl AsRef<OsStr>) {}
    fn info_msg(&self, _: impl AsRef<OsStr>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responds_to_repeated_prompts_without_consuming_credentials() {
        let conversation = PasswordConversation::new("alice".into(), "test password".into());
        for _ in 0..2 {
            assert_eq!(conversation.prompt("Login:").unwrap(), OsString::from("alice"));
            assert_eq!(conversation.masked_prompt("Password:").unwrap(), OsString::from("test password"));
        }
        conversation.info_msg("message");
        conversation.error_msg("message");
    }

    #[test]
    fn unsupported_interactive_challenges_are_rejected() {
        let conversation = PasswordConversation::new("alice".into(), "test password".into());
        assert!(conversation.radio_prompt("Approve?").is_err());
        assert!(conversation.binary_prompt((&[], 0)).is_err());
    }
}

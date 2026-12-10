use std::fmt;

/// One line of UTF-8 message text for an FTP control reply.
///
/// [RFC 959 §4.2] uses CRLF to delimit reply lines. This type keeps raw carriage
/// returns and line feeds out of message text. To send several lines, pass a
/// separate value for each line in [`Reply::MultiLine`].
///
/// [RFC 854] defines `CR NUL` for a literal carriage return in Telnet, and
/// [RFC 2640 §3.1] applies it to FTP pathnames. That escaping is outside the
/// scope of this type. An empty string is a valid `ReplyLine`.
/// Commands and reply formats can impose stricter rules, as [RFC 2389 §3.2]
/// does for `FEAT`.
///
/// ```
/// use unftp_core::controlchan::{Reply, ReplyCode, ReplyLine};
///
/// let line = ReplyLine::try_from(String::from("Résumé saved"))?;
/// let text: &str = line.as_ref();
/// assert_eq!(text, "Résumé saved");
/// assert_eq!(String::from(line.clone()), "Résumé saved");
/// let reply = Reply::new(ReplyCode::CommandOkay, line);
/// assert_eq!(reply, Reply::new(ReplyCode::CommandOkay, "Résumé saved"));
/// assert!(ReplyLine::try_from("first\nsecond").is_err());
/// assert!(ReplyLine::try_from(String::from("first\rsecond")).is_err());
/// # Ok::<(), unftp_core::controlchan::InvalidReplyLine>(())
/// ```
///
/// [RFC 959 §4.2]: https://www.rfc-editor.org/rfc/rfc959.html#section-4.2
/// [RFC 854]: https://www.rfc-editor.org/rfc/rfc854.html#page-11
/// [RFC 2640 §3.1]: https://www.rfc-editor.org/rfc/rfc2640.html#section-3.1
/// [RFC 2389 §3.2]: https://www.rfc-editor.org/rfc/rfc2389.html#section-3.2
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyLine(String);

/// A reply line contained a carriage return or line feed.
#[derive(Debug, thiserror::Error)]
#[error("FTP reply text contains a carriage return or line feed")]
pub struct InvalidReplyLine;

impl ReplyLine {
    /// Creates a single reply line from UTF-8 text.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidReplyLine`] if the text contains `\r` or `\n`.
    pub fn new(text: impl Into<String>) -> Result<Self, InvalidReplyLine> {
        let text = text.into();
        if text.contains(['\r', '\n']) {
            return Err(InvalidReplyLine);
        }
        Ok(Self(text))
    }

    /// Returns the message text for this line.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn escaped(text: String) -> Self {
        if text.contains(['\r', '\n']) {
            Self(text.replace('\r', "\\r").replace('\n', "\\n"))
        } else {
            Self(text)
        }
    }
}

impl fmt::Display for ReplyLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TryFrom<String> for ReplyLine {
    type Error = InvalidReplyLine;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(text)
    }
}

impl TryFrom<&str> for ReplyLine {
    type Error = InvalidReplyLine;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        Self::new(text)
    }
}

impl AsRef<str> for ReplyLine {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<ReplyLine> for String {
    fn from(line: ReplyLine) -> Self {
        line.0
    }
}

/// A server reply sent to the client over the FTP control connection.
///
/// [RFC 959 §4.2] defines the three-digit [`ReplyCode`] and the wire format for
/// single-line and multiline replies. Use [`Reply::new`] for a single message or
/// pass two or more message lines to [`Reply::new_multiline`]. libunftp adds the
/// numeric prefix, multiline delimiters, and CRLF line endings when it encodes the
/// reply.
///
/// # Message text
///
/// Each message or line is a [`ReplyLine`]. libunftp writes its UTF-8 bytes to
/// the control connection without character-set conversion. ASCII is the most
/// portable choice for fixed messages. Non-ASCII text such as `Résumé saved`
/// is transmitted as UTF-8 and requires a client that can display it. The
/// [RFC 2640 §3] `UTF8` feature describes pathname support.
///
/// Use [`ReplyLine::new`] to reject embedded carriage returns or line feeds.
/// The convenience constructors on [`Reply`] render these characters as the
/// visible escape sequences `\r` and `\n` in human-readable text.
///
/// [RFC 1123 §4.1.2.11] also gives guidance on choosing reply codes, including
/// when to use a temporary (`4xx`) or permanent (`5xx`) failure.
///
/// [RFC 959 §4.2]: https://www.rfc-editor.org/rfc/rfc959.html#section-4.2
/// [RFC 1123 §4.1.2.11]: https://www.rfc-editor.org/rfc/rfc1123.html#section-4.1.2.11
/// [RFC 2640 §3]: https://www.rfc-editor.org/rfc/rfc2640.html#section-3
#[derive(Clone, PartialEq, Eq)]
pub enum Reply {
    /// No reply is sent for this command.
    None,
    /// A single-line reply with a reply code and a message.
    CodeAndMsg {
        /// The FTP reply code.
        code: ReplyCode,
        /// One line of human-readable text. libunftp writes the space after the
        /// code even when the text is empty. Individual commands can require text.
        msg: ReplyLine,
    },
    /// A multi-line reply (`code-first line\r\n...\r\ncode last line`).
    MultiLine {
        /// The FTP reply code used on the first and last lines.
        code: ReplyCode,
        /// One value per reply line. For a generic multiline reply, supply
        /// text on the first line. Interior
        /// lines can be blank, and the final line may have empty text. Commands
        /// such as `FEAT` can impose stricter rules on the body. With zero or one
        /// element, libunftp sends a single-line reply.
        lines: Vec<ReplyLine>,
    },
}

// A custom debug implementation to avoid spamming the log with a large amount of data
impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reply::None => write!(f, "None"),
            Reply::CodeAndMsg { code, msg } => write!(f, "CodeAndMsg {{ code: {:?}, msg: {:?} }}", code, msg),
            Reply::MultiLine { code, lines } => {
                if lines.len() > 1 {
                    write!(f, "MultiLine {{ code: {:?}, {} lines ({}...) }}", code, lines.len(), lines[0])
                } else {
                    write!(f, "MultiLine {{ code: {:?}, line: {:?} }}", code, lines)
                }
            }
        }
    }
}

/// Numeric status codes for FTP control replies.
///
/// This enum includes the base codes from [RFC 959 §4.2.2] and selected codes
/// from FTP extensions. [RFC 959 §4.2] describes the meaning of each digit and
/// [RFC 1123 §4.1.2.11] gives guidance on selecting a code.
///
/// Downstream matches must include a wildcard arm because future releases may
/// add variants.
///
/// [RFC 959 §4.2]: https://www.rfc-editor.org/rfc/rfc959.html#section-4.2
/// [RFC 959 §4.2.2]: https://www.rfc-editor.org/rfc/rfc959.html#section-4.2.2
/// [RFC 1123 §4.1.2.11]: https://www.rfc-editor.org/rfc/rfc1123.html#section-4.1.2.11
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
#[non_exhaustive]
pub enum ReplyCode {
    /// 110 — Reports a restart marker for resuming a transfer.
    RestartMarker = 110,
    /// 120 — Delays service and gives the expected wait in minutes.
    InNMinutes = 120,
    /// 125 — The data connection is already open and the transfer is starting.
    ConnectionAlreadyOpen = 125,
    /// 150 — The server is about to open the data connection for a file operation.
    FileStatusOkay = 150,

    /// 200 — The command completed successfully.
    CommandOkay = 200,
    /// 202 — The command is superfluous on this server and processing can continue.
    CommandOkayNotImplemented = 202,
    /// 211 — Reports system status or system help. Also frames a
    /// [RFC 2389 `FEAT` reply](https://www.rfc-editor.org/rfc/rfc2389.html#section-3.2).
    SystemStatus = 211,
    /// 212 — Reports directory status over the control connection.
    DirectoryStatus = 212,
    /// 213 — Reports file status. [RFC 3659 `MDTM`](https://www.rfc-editor.org/rfc/rfc3659.html#section-3.1)
    /// and [`SIZE`](https://www.rfc-editor.org/rfc/rfc3659.html#section-4.1) specify exact text formats.
    FileStatus = 213,
    /// 214 — Provides help text about the server or a command.
    HelpMessage = 214,
    /// 215 — Identifies the server system type in response to `SYST`.
    SystemType = 215,
    /// 220 — The server is ready to accept commands from a new client.
    ServiceReady = 220,
    /// 221 — The server is closing the control connection, typically after `QUIT`.
    ClosingControlConnection = 221,
    /// 225 — The data connection is open and there is no transfer in progress.
    DataConnectionOpen = 225,
    /// 226 — The server is closing the data connection after a successful file action or abort.
    ClosingDataConnection = 226,
    /// 227 — Gives the IPv4 address and port for a `PASV` data connection.
    EnteringPassiveMode = 227,
    /// 229 — Gives the listening port for an `EPSV` data connection.
    /// See [RFC 2428 §3](https://www.rfc-editor.org/rfc/rfc2428.html#section-3).
    EnteringExtendedPassiveMode = 229,
    /// 230 — Authentication succeeded and the client can proceed.
    UserLoggedIn = 230,
    /// 232 — The user was authorized by a security data exchange. libunftp uses it for
    /// certificate-based login. See [RFC 2228 §5.1](https://www.rfc-editor.org/rfc/rfc2228.html#section-5.1).
    UserLoggedInViaCert = 232,
    /// 234 — The server accepts `AUTH TLS` and the TLS handshake can begin.
    /// See [RFC 4217 §4.2](https://www.rfc-editor.org/rfc/rfc4217.html#section-4.2).
    AuthOkayNoDataNeeded = 234,
    /// 250 — The requested file action completed successfully.
    FileActionOkay = 250,
    /// 257 — Reports a pathname, for example after `MKD` or in response to `PWD`.
    /// See [RFC 959 Appendix II](https://www.rfc-editor.org/rfc/rfc959.html#page-63) for pathname quoting.
    DirCreated = 257,

    /// 331 — The username was accepted and the client should send `PASS`.
    NeedPassword = 331,
    /// 332 — The server needs account information to complete login.
    NeedAccount = 332,
    /// 350 — The server needs another command to complete the file action, for example
    /// `RNTO` after `RNFR`.
    FileActionPending = 350,

    /// 421 — The service is unavailable and the server is closing the control connection.
    ServiceNotAvailable = 421,
    /// 425 — The server could not open the data connection.
    CantOpenDataConnection = 425,
    /// 426 — The data connection closed and the transfer was aborted.
    ConnectionClosed = 426,
    /// 450 — The file action failed because the file is temporarily unavailable.
    TransientFileError = 450,
    /// 451 — A server-side processing error aborted the requested action.
    LocalError = 451,
    /// 452 — The server lacks storage space to perform the requested action.
    OutOfSpace = 452,

    /// 500 — The command was unrecognized or its command line was invalid.
    CommandSyntaxError = 500,
    /// 501 — The command arguments are invalid.
    ParameterSyntaxError = 501,
    /// 502 — The command is recognized but has no implementation on this server.
    CommandNotImplemented = 502,
    /// 503 — The command is out of sequence for the current session state.
    BadCommandSequence = 503,
    /// 504 — The command is implemented but the requested parameter is unsupported.
    CommandNotImplementedForParameter = 504,
    /// 522 — The requested data connection protocol is unsupported for `EPRT` or `EPSV`.
    /// See [RFC 2428 §§2–3](https://www.rfc-editor.org/rfc/rfc2428.html#section-2).
    /// [RFC 4217 §10.2](https://www.rfc-editor.org/rfc/rfc4217.html#section-10.2)
    /// also uses 522 when data-channel TLS negotiation fails or is unacceptable.
    UnsupportedNetworkProtocol = 522,
    /// 530 — The client must log in before it can use the requested command.
    NotLoggedIn = 530,
    /// 532 — The server needs account information before it can store the file.
    NeedAccountToStore = 532,
    /// 533 — The command protection level was denied by policy.
    /// [RFC 4217 §5](https://www.rfc-editor.org/rfc/rfc4217.html#section-5) uses this
    /// code for `CCC` on a control connection without TLS protection.
    Resp533 = 533,
    /// 534 — The server denied the request under its security policy. libunftp uses it
    /// for FTPS policy failures. See [RFC 2228 §5.1](https://www.rfc-editor.org/rfc/rfc2228.html#section-5.1).
    FtpsRequired = 534,
    /// 550 — The file is unavailable, for example because it is missing or inaccessible.
    FileError = 550,
    /// 551 — The requested action was aborted because the FTP page type is unknown.
    PageTypeUnknown = 551,
    /// 552 — The requested file action exceeded the applicable storage allocation.
    ExceededStorageAllocation = 552,
    /// 553 — The server rejected the requested filename.
    BadFileName = 553,
}

impl Reply {
    /// Creates a single-line reply with the given code and message.
    ///
    /// Accepts borrowed or owned text. Carriage returns and line feeds are escaped
    /// as visible text.
    pub fn new(code: ReplyCode, message: impl Into<String>) -> Self {
        Self::CodeAndMsg {
            code,
            msg: ReplyLine::escaped(message.into()),
        }
    }

    /// Create a multi-line reply.
    ///
    /// Each item renders one line. Carriage returns and line feeds are escaped as visible text.
    pub fn new_multiline<I>(code: ReplyCode, lines: I) -> Self
    where
        I: IntoIterator,
        I::Item: std::fmt::Display,
    {
        Reply::MultiLine {
            code,
            lines: lines.into_iter().map(|item| ReplyLine::escaped(item.to_string())).collect(),
        }
    }

    /// Create a no-op reply — no bytes are sent to the client.
    pub fn none() -> Self {
        Reply::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_lines_reject_protocol_delimiters() {
        for text in ["first\rsecond", "first\nsecond", "first\r\nsecond"] {
            assert!(ReplyLine::new(text).is_err());
            assert!(ReplyLine::try_from(text.to_owned()).is_err());
        }
        for text in ["", "Résumé saved", "a\0b"] {
            let line = ReplyLine::new(text).unwrap();
            assert_eq!(line.as_str(), text);
            assert_eq!(String::from(line), text);
        }
    }

    #[test]
    fn single_line_construction_accepts_owned_and_borrowed_text() {
        let expected = Reply::CodeAndMsg {
            code: ReplyCode::CommandOkay,
            msg: ReplyLine::new("Saved").unwrap(),
        };
        assert_eq!(Reply::new(ReplyCode::CommandOkay, "Saved"), expected);
        assert_eq!(Reply::new(ReplyCode::CommandOkay, String::from("Saved")), expected);
    }

    #[test]
    fn convenience_constructors_escape_instead_of_splitting_lines() {
        let text = "first\r\nsecond";
        let escaped = ReplyLine::new(r"first\r\nsecond").unwrap();
        assert_eq!(
            Reply::new(ReplyCode::CommandOkay, text),
            Reply::CodeAndMsg {
                code: ReplyCode::CommandOkay,
                msg: escaped.clone(),
            }
        );
        assert_eq!(
            Reply::new_multiline(ReplyCode::HelpMessage, [text, "", "last"]),
            Reply::MultiLine {
                code: ReplyCode::HelpMessage,
                lines: vec![escaped, ReplyLine::default(), ReplyLine::new("last").unwrap()],
            }
        );
    }

    #[test]
    fn multiline_construction_preserves_order_and_empty_input() {
        assert_eq!(
            Reply::new_multiline(ReplyCode::HelpMessage, [1, 2]),
            Reply::MultiLine {
                code: ReplyCode::HelpMessage,
                lines: vec![ReplyLine::new("1").unwrap(), ReplyLine::new("2").unwrap()],
            }
        );
        assert_eq!(
            Reply::new_multiline(ReplyCode::HelpMessage, Vec::<String>::new()),
            Reply::MultiLine {
                code: ReplyCode::HelpMessage,
                lines: vec![],
            }
        );
    }
}

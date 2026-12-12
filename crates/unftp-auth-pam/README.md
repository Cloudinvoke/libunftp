# unftp-auth-pam

[![Crate Version](https://img.shields.io/crates/v/unftp-auth-pam.svg)](https://crates.io/crates/unftp-auth-pam)
[![API Docs](https://docs.rs/unftp-auth-pam/badge.svg)](https://docs.rs/unftp-auth-pam)
[![Build Status](https://github.com/Cloudinvoke/libunftp/actions/workflows/rust.yml/badge.svg?branch=master)](https://github.com/Cloudinvoke/libunftp/actions/workflows/rust.yml)
[![Crate License](https://img.shields.io/crates/l/unftp-auth-pam.svg)](https://crates.io/crates/unftp-auth-pam)
[![Follow on Telegram](https://img.shields.io/badge/Follow%20on-Telegram-brightgreen.svg)](https://t.me/unftp)
[![Downloads](https://img.shields.io/crates/d/unftp-auth-pam.svg?logo=rust)](https://crates.io/crates/unftp-auth-pam)
[![GitHub Stars](https://img.shields.io/github/stars/Cloudinvoke/libunftp?style=flat)](https://github.com/Cloudinvoke/libunftp/stargazers)
[![Ko-fi](https://img.shields.io/badge/donate-ko--fi-red)](https://ko-fi.com/hannesdejager)

An authenticator backend for [libunftp](https://github.com/Cloudinvoke/libunftp) that authenticates
against [PAM](https://en.wikipedia.org/wiki/Pluggable_authentication_module).

## Usage

This crate uses [nonstick2](https://docs.rs/nonstick2) to authenticate against the
host's PAM implementation on Unix systems. It checks both the password and PAM
account policy, rejecting expired accounts and required password changes. It
does not open a PAM session or change the process user. Native PAM calls run on
Tokio blocking workers; call the authenticator within a Tokio runtime.

The switch from `pam` to nonstick2 removes the unmaintained `users` dependency
and the audit findings reported in [issue #650](https://github.com/Cloudinvoke/libunftp/issues/650).
Upgrading `pam` to 0.8 would have retained `users` and broken macOS builds, so
changing wrappers lets us address that dependency without dropping macOS support.
PAM remains the native authentication mechanism; this is not a pure-Rust PAM
implementation or a change to the existing static-binary packaging constraints.

Install the PAM development libraries when building it, and
configure a PAM service on the server host. Pass that service name to
[`PamAuthenticator::new`](https://docs.rs/unftp-auth-pam/latest/unftp_auth_pam/struct.PamAuthenticator.html#method.new),
then register the authenticator with [`ServerBuilder::authenticator`](https://docs.rs/libunftp/latest/libunftp/struct.ServerBuilder.html#method.authenticator).

```rust
use unftp_auth_pam::PamAuthenticator;

let authenticator = PamAuthenticator::new("ftp");
```

The service name must match the host's PAM configuration. The authenticator uses the password
supplied by the FTP client.

## License

You're free to use, modify and distribute this software under the terms of the [Apache License v2.0](http://www.apache.org/licenses/LICENSE-2.0).

# unftp-auth-rest

[![Crate Version](https://img.shields.io/crates/v/unftp-auth-rest.svg)](https://crates.io/crates/unftp-auth-rest)
[![API Docs](https://docs.rs/unftp-auth-rest/badge.svg)](https://docs.rs/unftp-auth-rest)
[![Build Status](https://github.com/Cloudinvoke/libunftp/actions/workflows/rust.yml/badge.svg?branch=master)](https://github.com/Cloudinvoke/libunftp/actions/workflows/rust.yml)
[![Crate License](https://img.shields.io/crates/l/unftp-auth-rest.svg)](https://crates.io/crates/unftp-auth-rest)
[![Follow on Telegram](https://img.shields.io/badge/Follow%20on-Telegram-brightgreen.svg)](https://t.me/unftp)
[![Downloads](https://img.shields.io/crates/d/unftp-auth-rest.svg?logo=rust)](https://crates.io/crates/unftp-auth-rest)
[![GitHub Stars](https://img.shields.io/github/stars/Cloudinvoke/libunftp?style=flat)](https://github.com/Cloudinvoke/libunftp/stargazers)
[![Ko-fi](https://img.shields.io/badge/donate-ko--fi-red)](https://ko-fi.com/hannesdejager)

An authenticator backend for [libunftp](https://github.com/Cloudinvoke/libunftp) that calls an
HTTP API to authenticate FTP users and do account lookup.

## Credential authentication

Configure a [`Builder`](https://docs.rs/unftp-auth-rest/latest/unftp_auth_rest/struct.Builder.html)
with the request URL and method. Username, password, and source IP placeholders can be used in
the URL or request body. Set a JSON Pointer with `with_selector` to choose a value from the
response, then set `with_regex` to match the accepted value. For example, a response of
`{"status":"success"}` has the selector `/status`.

Register the built authenticator with [
`ServerBuilder::authenticator`](https://docs.rs/libunftp/latest/libunftp/struct.ServerBuilder.html#method.authenticator).
See the [complete example](https://github.com/Cloudinvoke/libunftp/blob/master/crates/unftp-auth-rest/examples/rest.rs)
and the [crate documentation](https://docs.rs/unftp-auth-rest/latest/unftp_auth_rest/) for the
builder configuration.

## Account lookup

Use [
`RestUserDetailProviderBuilder`](https://docs.rs/unftp-auth-rest/latest/unftp_auth_rest/struct.RestUserDetailProviderBuilder.html)
to look up settings such as account status and home directory after authentication. This works
with the REST authenticator, an LDAP or certificate authenticator, or any other `Authenticator`
that returns a `Principal`. Each can talk to a different service. Register the provider with
`ServerBuilder::user_detail_provider` and supply a decoder that converts response bytes and the
authenticated principal into your application's `UserDetail` type.

The provider sends a GET with the percent-encoded username appended to the endpoint prefix.
For example, `https://accounts.example/users/` gives `/users/alice`, and
`https://accounts.example/users?name=` gives `/users?name=alice`. HTTP 404 means the user
does not exist. Other non-2xx statuses fail the lookup. The default deadline is five seconds
for the request and body combined. The default response limit is 1 MiB. Use `with_header`
to configure service credentials, and use HTTPS for endpoints that require them.

The [`rest_user_detail` example](examples/rest_user_detail.rs) uses anonymous FTP authentication
and reads a JSON boolean to decide whether the account is enabled. From the workspace root,
create a local account endpoint in one terminal:

```sh
mkdir -p /tmp/unftp-example-accounts /tmp/unftp-example-files
printf 'true\n' > /tmp/unftp-example-accounts/anonymous
printf 'hello\n' > /tmp/unftp-example-files/hello.txt
python3 -m http.server 8080 --bind 127.0.0.1 --directory /tmp/unftp-example-accounts
```

In another terminal, start FTP and then download `hello.txt` from a third terminal:

```sh
cargo run -p unftp-auth-rest --example rest_user_detail -- \
    127.0.0.1:2121 /tmp/unftp-example-files http://127.0.0.1:8080/
```

```sh
curl ftp://127.0.0.1:2121/hello.txt
```

Write `false` to the `anonymous` file and repeat the download. The server rejects the new
login with FTP reply 530 because the fetched account is disabled.

## License

You're free to use, modify and distribute this software under the terms of
the [Apache License v2.0](http://www.apache.org/licenses/LICENSE-2.0).

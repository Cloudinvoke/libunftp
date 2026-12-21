# unftp-sbe-gcs

[![Crate Version](https://img.shields.io/crates/v/unftp-sbe-gcs.svg)](https://crates.io/crates/unftp-sbe-gcs)
[![API Docs](https://docs.rs/unftp-sbe-gcs/badge.svg)](https://docs.rs/unftp-sbe-gcs)
[![Build Status](https://github.com/Cloudinvoke/libunftp/actions/workflows/rust.yml/badge.svg?branch=master)](https://github.com/Cloudinvoke/libunftp/actions/workflows/rust.yml)
[![Crate License](https://img.shields.io/crates/l/unftp-sbe-gcs.svg)](https://crates.io/crates/unftp-sbe-gcs)
[![Follow on Telegram](https://img.shields.io/badge/Follow%20on-Telegram-brightgreen.svg)](https://t.me/unftp)
[![Downloads](https://img.shields.io/crates/d/unftp-sbe-gcs.svg?logo=rust)](https://crates.io/crates/unftp-sbe-gcs)
[![GitHub Stars](https://img.shields.io/github/stars/Cloudinvoke/libunftp?style=flat)](https://github.com/Cloudinvoke/libunftp/stargazers)
[![Ko-fi](https://img.shields.io/badge/donate-ko--fi-red)](https://ko-fi.com/hannesdejager)

A storage backend for [libunftp](https://github.com/Cloudinvoke/libunftp) that stores files
in [Google Cloud Storage](https://cloud.google.com/storage). The example below uses workload
identity; configure access to the bucket before starting the server.

## Usage

Add the dependencies to `Cargo.toml`:

```toml
[dependencies]
libunftp = "0.27.2"
unftp-sbe-gcs = "0.3.2"
tokio = { version = "1", features = ["full"] }
```

Add this to `src/main.rs`:

```rust
use libunftp::ServerBuilder;
use unftp_sbe_gcs::{CloudStorage, options::AuthMethod};
use std::path::PathBuf;

#[tokio::main]
pub async fn main() {
    let server = ServerBuilder::new(
        Box::new(move || CloudStorage::with_bucket_root("my-bucket", PathBuf::from("/unftp"), AuthMethod::WorkloadIdentity(None)))
    )
    .greeting("Welcome to my FTP server")
    .passive_ports(50000..=65535)
    .build()
    .unwrap();

    server.listen("127.0.0.1:2121").await.unwrap();
}
```

The account that the server authenticates with needs access to the objects in the bucket, for
which the `roles/storage.objectUser` role suffices. When using a custom role, note that renaming a
file requires `storage.objects.get`, `storage.objects.create` and either `storage.objects.move` or
`storage.objects.delete`. Replacing an existing file always requires `storage.objects.delete`. Files
can be renamed, directories cannot.

For other authentication methods, see [`AuthMethod`](https://docs.rs/unftp-sbe-gcs/latest/unftp_sbe_gcs/options/enum.AuthMethod.html).
For more usage information, see the [example](https://github.com/Cloudinvoke/libunftp/tree/master/crates/unftp-sbe-gcs/examples)
and the [backend API documentation](https://docs.rs/unftp-sbe-gcs/latest/unftp_sbe_gcs/).

## Getting help and staying informed

Support is given on a best effort basis. You are welcome to engage us
on [the discussions page](https://github.com/Cloudinvoke/libunftp/discussions)
or create a Github issue.

You can also follow news and talk to us on [Telegram](https://t.me/unftp)

## License

You're free to use, modify and distribute this software under the terms of
the [Apache License v2.0](http://www.apache.org/licenses/LICENSE-2.0).

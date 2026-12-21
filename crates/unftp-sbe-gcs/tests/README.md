# GCS integration tests

The tests in `main.rs` run the backend against
[fake-gcs-server](https://github.com/fsouza/fake-gcs-server) in Docker.

## Prerequisites

A `docker` command that can run Linux containers on a local daemon, without `sudo`. The daemon must be
local because the tests connect to the container on `127.0.0.1`. The first run pulls the
`fsouza/fake-gcs-server` image.

## Running

```sh
cargo test -p unftp-sbe-gcs
```

Every test starts its own container on a free loopback port and removes it when the test passes or
fails. If the test process is killed, the container notices and is removed some seconds later. Tests can
therefore run in parallel, in any order, and next to another run. Nothing is written to the source tree.

The containers have the label `unftp-sbe-gcs-test`. This should list nothing after a run:

```sh
docker ps --all --filter label=unftp-sbe-gcs-test
```

When a test fails, its output includes the log of its container.

## Running against GCP instead of fake-gcs

1. Export a service account key with access to the bucket. This can most easily
be done on the web GUI, under `IAM/Service accounts`.
Put the exported key file (in JSON format) outside the repository.

2. In `main.rs`, set `GCS_BUCKET` to the name of your bucket. In `run_test`, remove the two lines that
use `FakeGcs`, and use GCP and your key instead:

```rust
let base_url = "https://www.googleapis.com".to_string();
let auth = AuthMethod::ServiceAccountKey(std::fs::read("/path/to/key.json").unwrap());
```

Pass `auth.clone()` to `CloudStorage::with_api_base` in place of `AuthMethod::None`.

3. Run the tests one at a time, because they now share a bucket. It must be empty at the start, since
some tests check the exact number of entries:

```sh
cargo test -p unftp-sbe-gcs --test main -- --test-threads=1
```

4. Be careful not to accidentally commit and push your credentials. ;)

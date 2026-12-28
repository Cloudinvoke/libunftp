//! Decides how long to wait before a failed GCS request is sent again.
//!
//! GCS throttles clients and has short outages. Without retries every hiccup reaches the FTP client,
//! which then typically repeats its command right away and so adds to the load. Google asks to use
//! [exponential backoff with jitter](https://cloud.google.com/storage/docs/retry-strategy) instead.
//! The policy lives in its own module to keep its limits, which matter for the FTP client that waits
//! in the meantime, apart from the code that builds and sends requests.

use std::hash::{BuildHasher, RandomState};
use std::time::Duration;
use tokio::time::Instant;

/// With the delays below this adds up to 10 seconds at most. That is enough to get past a short
/// disturbance, yet well below the time after which FTP clients commonly give up on a reply. It also
/// keeps the delays small enough to need no separate maximum.
const MAX_RETRIES: u32 = 3;

/// The delay before the first retry, which doubles for every next one.
const INITIAL_DELAY: Duration = Duration::from_secs(1);

/// The upper limit of the random time that is added to each delay. It keeps sessions that were
/// throttled together from retrying together.
const MAX_JITTER_MILLIS: u64 = 1000;

/// The budget for scheduling retries, counted from the start of the first attempt. A retry is only
/// scheduled if its delay ends within this time. That keeps slow attempts, for example when
/// connecting times out, from being repeated over and over.
///
/// This is not a deadline for the request or the FTP command. The budget is checked before the delay,
/// and an attempt that has started is never cancelled. An attempt can also start after the budget
/// when the task wakes up late.
const RETRY_BUDGET: Duration = Duration::from_secs(15);

/// The state of the retries of one request.
pub(crate) struct Backoff {
    started: Instant,
    retries: u32,
}

impl Backoff {
    /// Call this right before the first attempt.
    pub(crate) fn start() -> Self {
        Self {
            started: Instant::now(),
            retries: 0,
        }
    }

    /// Returns the time to wait before the next attempt, or `None` when there are no retries left or
    /// the delay would exceed the retry budget.
    pub(crate) fn next_delay(&mut self) -> Option<Duration> {
        if self.retries == MAX_RETRIES {
            return None;
        }

        let delay = INITIAL_DELAY * 2u32.pow(self.retries) + jitter();
        self.retries += 1;

        (self.started.elapsed() + delay <= RETRY_BUDGET).then_some(delay)
    }
}

fn jitter() -> Duration {
    // The randomly seeded hasher of the standard library is random enough to spread requests, which
    // saves a dependency on a random number generator.
    Duration::from_millis(RandomState::new().hash_one(()) % MAX_JITTER_MILLIS)
}

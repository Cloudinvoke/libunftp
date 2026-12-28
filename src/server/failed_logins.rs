use crate::options::{FailedLoginsBlock, FailedLoginsPolicy};

use super::shutdown;
use slog::Logger;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Hash, Eq, PartialEq, Debug, Clone)]
struct FailedLoginsKey {
    ip: Option<IpAddr>,
    username: Option<String>,
}

#[derive(Debug, Clone)]
struct FailedLoginsEntry {
    attempts: u32,
    last_attempt_at: Instant,
}

impl FailedLoginsEntry {
    fn new() -> FailedLoginsEntry {
        FailedLoginsEntry {
            attempts: 0,
            last_attempt_at: Instant::now(),
        }
    }

    fn time_elapsed(&self) -> Duration {
        self.last_attempt_at.elapsed()
    }

    fn touch(&mut self) {
        self.last_attempt_at = Instant::now();
    }
}

/// Temporarily remembers failed logins
#[derive(Debug)]
pub struct FailedLoginsCache {
    policy: FailedLoginsPolicy,
    failed_logins: Mutex<HashMap<FailedLoginsKey, FailedLoginsEntry>>,
}

#[derive(Debug)]
pub enum LockState {
    // With this failed login attempt the lockout threshold has been reached
    MaxFailuresReached,
    // The account is already locked out from previous failed attempts
    AlreadyLocked,
}

impl FailedLoginsCache {
    pub fn new(policy: FailedLoginsPolicy) -> Arc<FailedLoginsCache> {
        Arc::new(FailedLoginsCache {
            policy,
            failed_logins: Mutex::new(HashMap::new()),
        })
    }

    fn is_expired(&self, time_elapsed: Duration) -> bool {
        time_elapsed > self.policy.expires_after
    }

    fn is_locked(&self, attempts: u32) -> bool {
        attempts >= self.policy.max_attempts
    }

    fn getkey(&self, ip: IpAddr, user: String) -> FailedLoginsKey {
        match self.policy.block_by {
            FailedLoginsBlock::UserAndIP => FailedLoginsKey {
                ip: Some(ip),
                username: Some(user),
            },
            FailedLoginsBlock::IP => FailedLoginsKey { ip: Some(ip), username: None },
            FailedLoginsBlock::User => FailedLoginsKey {
                ip: None,
                username: Some(user),
            },
        }
    }

    /// Upon failed login: increments failed attempts counter, returns the lock status if account is locked out
    pub async fn failed(&self, ip: IpAddr, user: String) -> Option<LockState> {
        // One lock for the lookup and the update. A client can try passwords over many connections at
        // once, and each of these attempts must count.
        let mut map = self.failed_logins.lock().await;
        let entry = map.entry(self.getkey(ip, user)).or_insert_with(FailedLoginsEntry::new);
        // If expired, reset to first failed login attempt
        if self.is_expired(entry.time_elapsed()) {
            entry.attempts = 0;
        }
        entry.attempts = entry.attempts.saturating_add(1);
        entry.touch();

        match entry.attempts {
            a if a == self.policy.max_attempts => Some(LockState::MaxFailuresReached),
            a if a > self.policy.max_attempts => Some(LockState::AlreadyLocked),
            _ => None,
        }
    }

    /// Upon successful login: returns a status if the account is (still) locked out, otherwise deletes the cached entry and returns no status
    pub async fn success(&self, ip: IpAddr, user: String) -> Option<LockState> {
        let key = self.getkey(ip, user);
        let mut map = self.failed_logins.lock().await;
        // if there's an existing entry, we need to check if allowed to log in
        let entry = map.get(&key)?;
        if !self.is_expired(entry.time_elapsed()) && self.is_locked(entry.attempts) {
            return Some(LockState::AlreadyLocked);
        }
        map.remove(&key);
        None
    }

    /// Remove expired entries without holding a cache reference beyond this call.
    pub async fn sweep_expired(&self, logger: &Logger) {
        self.failed_logins.lock().await.retain(|key, entry| {
            let expired = self.is_expired(entry.time_elapsed());
            if expired {
                slog::debug!(logger, "Failed logins entry expired: {:?}", key);
            }
            !expired
        });
    }

    /// Periodically sweeps expired failed login entries from the HashMap
    pub async fn sweeper(&self, logger: Logger, shutdown_topic: Arc<shutdown::Notifier>) {
        let mut shutdown_listener = shutdown_topic.subscribe().await;
        // Interval for cleaning things
        let interval = std::time::Duration::new(10, 0);
        loop {
            let mut expire_check_interval = Box::pin(tokio::time::sleep(interval));
            tokio::select! {
                _ = &mut expire_check_interval => {
                    self.sweep_expired(&logger).await;
                }
                _ = shutdown_listener.listen() => {
                    slog::info!(logger, "Sweeper received shutdown signal.");
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FailedLoginsCache, LockState};
    use crate::options::{FailedLoginsBlock, FailedLoginsPolicy};
    use std::{net::Ipv4Addr, time::Duration};

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn attempts_at_the_same_time_all_count() {
        const ATTEMPTS: u32 = 8;
        let ip = Ipv4Addr::LOCALHOST.into();
        // Each round is a chance to lose an attempt, as that takes two threads at the same place.
        for _ in 0..500 {
            let cache = FailedLoginsCache::new(FailedLoginsPolicy::new(ATTEMPTS, Duration::from_secs(60), FailedLoginsBlock::User));
            let attempts: Vec<_> = (0..ATTEMPTS)
                .map(|_| {
                    let cache = cache.clone();
                    tokio::spawn(async move { cache.failed(ip, "alice".into()).await })
                })
                .collect();
            for attempt in attempts {
                attempt.await.unwrap();
            }
            assert!(matches!(cache.success(ip, "alice".into()).await, Some(LockState::AlreadyLocked)));
            assert!(cache.success(ip, "bob".into()).await.is_none());
        }
    }

    #[tokio::test]
    async fn a_lock_expires() {
        let ip = Ipv4Addr::LOCALHOST.into();
        let cache = FailedLoginsCache::new(FailedLoginsPolicy::new(2, Duration::from_millis(50), FailedLoginsBlock::User));
        assert!(cache.failed(ip, "alice".into()).await.is_none());
        assert!(matches!(cache.failed(ip, "alice".into()).await, Some(LockState::MaxFailuresReached)));
        assert!(matches!(cache.failed(ip, "alice".into()).await, Some(LockState::AlreadyLocked)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(cache.failed(ip, "alice".into()).await.is_none());
        assert!(cache.success(ip, "alice".into()).await.is_none());
    }
}

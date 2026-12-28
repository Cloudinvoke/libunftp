use crate::server::session::{Session, SharedSession};
use crate::server::shutdown::Notifier;
use dashmap::{DashMap, Entry};
use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::Mutex;
use unftp_core::auth::UserDetail;
use unftp_core::storage::StorageBackend;

/// Identifies a passive listening port entry in the Switchboard that is associated with a specific
/// session. The key is constructed out of the external source IP of the client and the passive listening port that has
/// been reserved for the client via the 'PASV' command
#[derive(PartialEq, Eq, Hash, Clone, Debug)]
pub(crate) struct SwitchboardKey {
    source: IpAddr,
    port: u16,
}

impl SwitchboardKey {
    fn new(source: IpAddr, port: u16) -> Self {
        SwitchboardKey { source, port }
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl From<&SocketAddrPair> for SwitchboardKey {
    fn from(connection: &SocketAddrPair) -> Self {
        SwitchboardKey::new(connection.source.ip(), connection.destination.port())
    }
}

type SessionHandle<S, U> = Weak<Mutex<Session<S, U>>>;

/// Connect clients to the right data channel
#[derive(Debug)]
pub(in crate::server) struct Switchboard<S, U>
where
    S: StorageBackend<U>,
    U: UserDetail,
{
    switchboard: Arc<DashMap<SwitchboardKey, SessionHandle<S, U>>>,
    port_range: RangeInclusive<u16>,
    logger: slog::Logger,
}

#[derive(Debug)]
pub(in crate::server) enum SwitchboardError {
    // SwitchBoardNotInitialized,
    EntryNotAvailable,
    // EntryCreationFailed,
    MaxRetriesError,
}

impl<S, U> Switchboard<S, U>
where
    S: StorageBackend<U> + 'static,
    U: UserDetail + 'static,
{
    pub fn new(logger: slog::Logger, passive_ports: RangeInclusive<u16>) -> Self {
        let board = Arc::new(DashMap::new());
        Self {
            switchboard: board,
            port_range: passive_ports,
            logger,
        }
    }

    pub fn start_scavenger(&self, shutdown_topic: Arc<Notifier>) {
        let board = self.switchboard.clone();
        let logger = self.logger.clone();
        tokio::spawn(async move {
            let mut shutdown_listener = shutdown_topic.subscribe().await;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {
                        slog::debug!(logger, "Scavenging switchboard");
                        board.retain(|_, session| {
                            let session_exists = session.upgrade().is_some();
                            if !session_exists {
                                slog::info!(logger, "Scavenging zombie switchboard entry (session gone)");
                            }
                            session_exists
                        });
                    }
                    _ = shutdown_listener.listen() => {
                        slog::info!(logger, "Switchboard scavenger shutting down.");
                        break;
                    }
                }
            }
        });
    }

    pub async fn try_and_claim(&mut self, key: SwitchboardKey, session_arc: SharedSession<S, U>) -> Result<(), SwitchboardError> {
        // Atomically insert the key and value into the switchboard hashmap
        match self.switchboard.entry(key) {
            Entry::Occupied(_) => Err(SwitchboardError::EntryNotAvailable),
            Entry::Vacant(entry) => {
                entry.insert(Arc::downgrade(&session_arc));
                Ok(())
            }
        }
    }

    /// Removes the entry of a session. The entry ends when the data connection arrives, and the port can
    /// then go to another session of the same client. That one must keep it when the first session
    /// asks for a new port or leaves.
    pub fn unregister(&mut self, key: &SwitchboardKey, session_arc: &SharedSession<S, U>) {
        let session = Arc::downgrade(session_arc);
        if self.switchboard.remove_if(key, |_, owner| owner.ptr_eq(&session)).is_some() {
            slog::info!(self.logger, "Removed the data port entry {:?}", key);
        }
    }

    /// Returns the session that the data connection is for, and removes its entry.
    #[tracing_attributes::instrument]
    pub async fn take_session_by_connection_pair(&mut self, connection: &SocketAddrPair) -> Option<SharedSession<S, U>> {
        let key: SwitchboardKey = connection.into();

        self.switchboard.remove(&key).and_then(|(_, session)| session.upgrade())
    }

    /// Reserves a port of the range for data connections from `client`. `previous` is what the session had
    /// reserved before, and is given up. It can get that port again, but only if no other is free, as a
    /// late connection to it would be taken for the new one.
    pub async fn reserve(
        &mut self,
        session_arc: SharedSession<S, U>,
        client: IpAddr,
        previous: Option<SwitchboardKey>,
    ) -> Result<SwitchboardKey, SwitchboardError> {
        let offset = {
            let mut data = [0; 2];
            getrandom::fill(&mut data).expect("Error generating random free port to reserve");
            u16::from_ne_bytes(data)
        };

        for port in ports_from(&self.port_range, offset) {
            slog::debug!(self.logger, "Trying if port {} is available", port);
            let key = SwitchboardKey::new(client, port);
            if self.try_and_claim(key.clone(), session_arc.clone()).await.is_ok() {
                if let Some(previous) = previous
                    && previous != key
                {
                    self.unregister(&previous, &session_arc);
                }
                return Ok(key);
            }
            slog::debug!(self.logger, "Port entry is occupied (key: {:?}), trying to find a vacant one", &key);
        }

        // An entry at the previous key may be another session's by now: this session's own entry ends
        // when its data connection arrives, and then the port is free for others.
        if let Some(previous) = previous
            && let Entry::Occupied(entry) = self.switchboard.entry(previous.clone())
            && entry.get().ptr_eq(&Arc::downgrade(&session_arc))
        {
            return Ok(previous);
        }

        slog::warn!(self.logger, "Out of tries reserving next free port!");
        Err(SwitchboardError::MaxRetriesError)
    }
}

/// All ports of the range once, starting somewhere in the middle.
fn ports_from(range: &RangeInclusive<u16>, offset: u16) -> impl Iterator<Item = u16> + use<> {
    // The range can hold 65536 ports, which is too many to count with a u16.
    let start = u32::from(*range.start());
    let len = (u32::from(*range.end()) + 1).saturating_sub(start);
    (0..len).map(move |i| (start + (u32::from(offset) + i) % len) as u16)
}

#[derive(Debug, Copy, Clone)]
pub(crate) struct SocketAddrPair {
    pub source: SocketAddr,
    pub destination: SocketAddr,
}

#[cfg(test)]
mod tests {
    use super::ports_from;

    #[test]
    fn every_port_of_the_range_is_tried_once() {
        for (range, offsets) in [(5000..=5000, 0..=3), (5000..=5003, 0..=9), (65_530..=65_535, 65_530..=65_535)] {
            for offset in offsets {
                let mut ports: Vec<_> = ports_from(&range, offset).collect();
                ports.sort_unstable();
                assert_eq!(ports, range.clone().collect::<Vec<_>>(), "offset {offset}");
            }
        }
        assert_eq!(ports_from(&(0..=u16::MAX), u16::MAX).count(), 65_536);
    }
}

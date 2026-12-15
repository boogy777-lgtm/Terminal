use crate::Error;
use std::sync::{Arc, Mutex, Weak};
use terminal_application::snapshot::{AnalysisQueries, Cursor, Delivery, Snapshot};

/// Subscribers retain a cursor, not a queue of snapshots. The single publisher
/// replaces the entire read model; no observer callback runs under the lock.
#[derive(Default)]
pub(crate) struct Channel {
    latest: Option<Arc<Snapshot>>,
    subscribers: usize,
}

pub(crate) const MAX_SUBSCRIPTIONS: usize = 64;

#[derive(Default)]
pub(crate) struct Publisher(Arc<Mutex<Channel>>);

/// A read-only adapter must not keep an abandoned channel looking live.
#[derive(Clone)]
pub struct Reader(Weak<Mutex<Channel>>);

impl AnalysisQueries for Reader {
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.0.upgrade()?.lock().ok()?.latest.clone()
    }
}

impl Publisher {
    pub(crate) fn reader(&self) -> Reader {
        Reader(Arc::downgrade(&self.0))
    }

    pub(crate) fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.0.lock().expect("snapshot lock").latest.clone()
    }

    pub(crate) fn publish(&self, snapshot: Snapshot) {
        let next = Arc::new(snapshot);
        self.0.lock().expect("snapshot lock").latest = Some(next);
    }

    pub(crate) fn subscribe(&self) -> Result<Subscription, Error> {
        let mut state = self.0.lock().map_err(|_| Error::Closed)?;
        if state.subscribers >= MAX_SUBSCRIPTIONS {
            return Err(Error::Capacity("subscriptions"));
        }
        state.subscribers += 1;
        Ok(Subscription {
            channel: Arc::downgrade(&self.0),
            cursor: None,
        })
    }
}

pub struct Subscription {
    channel: Weak<Mutex<Channel>>,
    cursor: Option<Cursor>,
}

impl Subscription {
    pub fn poll(&mut self) -> Result<Delivery, Error> {
        let channel = self.channel.upgrade().ok_or(Error::Closed)?;
        let Some(next) = channel.lock().map_err(|_| Error::Closed)?.latest.clone() else {
            return Ok(Delivery::Unchanged);
        };
        let cursor = next.cursor();
        let old = self.cursor.replace(cursor);
        Ok(match old {
            Some(c) if c == cursor => Delivery::Unchanged,
            Some(c)
                if c.config_revision == cursor.config_revision
                    && c.seq.checked_add(1) == Some(cursor.seq) =>
            {
                Delivery::Next(next)
            }
            _ => Delivery::Resync(next),
        })
    }

    pub fn stop(&mut self) {
        if let Some(channel) = std::mem::take(&mut self.channel).upgrade() {
            if let Ok(mut state) = channel.lock() {
                state.subscribers -= 1;
            }
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.stop();
    }
}

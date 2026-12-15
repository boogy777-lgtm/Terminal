//! Transport-independent, bounded navigation dispatch.
use std::collections::HashMap;
use std::sync::Mutex;

pub const WORKSPACE: &str = "remote.snapshot";
pub const LEDGER_LIMIT: usize = 1024;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Id(String);

impl Id {
    pub fn new(value: String) -> Option<Self> {
        let mut bytes = value.bytes();
        if !(1..=64).contains(&value.len())
            || !bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return None;
        }
        Some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum View {
    Summary,
    Indicators,
    Source,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Open {
    pub runtime: Id,
    pub workspace: Id,
    pub client: Id,
    pub view: View,
    pub request_id: Id,
}

/// A transient delivery port: probing never consumes a waiting receiver.
pub trait Delivery: Send + Sync {
    fn available(&self, command: &Open) -> bool;
    /// Returns true only if a receiver accepted this command.
    fn deliver(&self, command: &Open) -> bool;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Receipt {
    Dispatched,
    NoClient,
    Conflict,
    Full,
}

pub struct Navigation<P> {
    runtime: Id,
    port: P,
    ledger: Mutex<HashMap<Id, Open>>,
}

impl<P: Delivery> Navigation<P> {
    pub fn new(runtime: Id, port: P) -> Self {
        Self {
            runtime,
            port,
            ledger: Mutex::new(HashMap::new()),
        }
    }

    pub fn open(&self, command: Open) -> Receipt {
        let mut ledger = self.ledger.lock().expect("navigation ledger");
        if let Some(previous) = ledger.get(&command.request_id) {
            return if previous == &command {
                Receipt::Dispatched
            } else {
                Receipt::Conflict
            };
        }
        if command.runtime != self.runtime || command.workspace.as_str() != WORKSPACE {
            return Receipt::NoClient;
        }
        if ledger.len() == LEDGER_LIMIT {
            return if self.port.available(&command) {
                Receipt::Full
            } else {
                Receipt::NoClient
            };
        }
        if !self.port.deliver(&command) {
            return Receipt::NoClient;
        }
        ledger.insert(command.request_id.clone(), command);
        Receipt::Dispatched
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Port {
        live: AtomicBool,
        deliveries: AtomicUsize,
    }
    impl Delivery for Port {
        fn available(&self, _: &Open) -> bool {
            self.live.load(Ordering::SeqCst)
        }
        fn deliver(&self, _: &Open) -> bool {
            if self.live.load(Ordering::SeqCst) {
                self.deliveries.fetch_add(1, Ordering::SeqCst);
                true
            } else {
                false
            }
        }
    }
    fn id(s: &str) -> Id {
        Id::new(s.into()).unwrap()
    }
    fn command(n: usize) -> Open {
        Open {
            runtime: id("runtime"),
            workspace: id(WORKSPACE),
            client: id("client"),
            view: View::Summary,
            request_id: id(&format!("id{n}")),
        }
    }
    #[test]
    fn bounded_ledger_replay_conflict_and_retry() {
        let nav = Navigation::new(
            id("runtime"),
            Port {
                live: AtomicBool::new(false),
                deliveries: AtomicUsize::new(0),
            },
        );
        assert_eq!(nav.open(command(0)), Receipt::NoClient);
        nav.port.live.store(true, Ordering::SeqCst);
        assert_eq!(nav.open(command(0)), Receipt::Dispatched);
        assert_eq!(nav.open(command(0)), Receipt::Dispatched);
        let mut changed = command(0);
        changed.view = View::Source;
        assert_eq!(nav.open(changed), Receipt::Conflict);
        assert_eq!(nav.port.deliveries.load(Ordering::SeqCst), 1);
        for n in 1..LEDGER_LIMIT {
            assert_eq!(nav.open(command(n)), Receipt::Dispatched);
        }
        assert_eq!(nav.open(command(LEDGER_LIMIT)), Receipt::Full);
        assert_eq!(nav.open(command(0)), Receipt::Dispatched);
        nav.port.live.store(false, Ordering::SeqCst);
        assert_eq!(nav.open(command(LEDGER_LIMIT)), Receipt::NoClient);
    }
    #[test]
    fn ids_are_ascii_and_bounded() {
        for bad in ["", ".bad", "x/y", "é", "x y", &"x".repeat(65)] {
            assert!(Id::new(bad.into()).is_none());
        }
        assert!(Id::new(format!("a{}", "_".repeat(63))).is_some());
    }
}

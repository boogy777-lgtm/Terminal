use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use subtle::ConstantTimeEq;
use terminal_application::navigation::{Delivery, Id, Navigation, Open, WORKSPACE};
use tokio::sync::oneshot;

type Waiters = Arc<Mutex<HashMap<Id, (u64, oneshot::Sender<Open>)>>>;

struct Port(Waiters);
impl Delivery for Port {
    fn available(&self, command: &Open) -> bool {
        self.0
            .lock()
            .expect("waiters")
            .get(&command.client)
            .is_some_and(|(_, sender)| !sender.is_closed())
    }

    fn deliver(&self, command: &Open) -> bool {
        self.0
            .lock()
            .expect("waiters")
            .remove(&command.client)
            .is_some_and(|(_, sender)| sender.send(command.clone()).is_ok())
    }
}

pub struct UiRoute {
    runtime: Id,
    sender: Vec<u8>,
    clients: HashMap<Id, Vec<u8>>,
    waiters: Waiters,
    next: AtomicU64,
    navigation: Navigation<Port>,
}

pub enum Credential {
    Sender,
    Client(Id),
}

pub fn valid_token(token: &str) -> bool {
    (32..=128).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
}

impl UiRoute {
    pub fn new(
        runtime: String,
        clients_json: &str,
        sender: String,
        read: &str,
    ) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid UI route configuration",
            )
        };
        let runtime = Id::new(runtime).ok_or_else(invalid)?;
        let clients = terminal_protocol::navigation::clients(clients_json).ok_or_else(invalid)?;
        let mut tokens = HashSet::new();
        if !valid_token(&sender) || sender == read || !tokens.insert(sender.clone()) {
            return Err(invalid());
        }
        let mut parsed = HashMap::new();
        for (client, token) in clients {
            let client = Id::new(client).ok_or_else(invalid)?;
            if !valid_token(&token) || token == read || !tokens.insert(token.clone()) {
                return Err(invalid());
            }
            parsed.insert(client, token.into_bytes());
        }
        let waiters = Arc::new(Mutex::new(HashMap::new()));
        Ok(Self {
            navigation: Navigation::new(runtime.clone(), Port(waiters.clone())),
            runtime,
            sender: sender.into_bytes(),
            clients: parsed,
            waiters,
            next: AtomicU64::new(1),
        })
    }

    pub fn authenticate(&self, token: &[u8]) -> Option<Credential> {
        if bool::from(self.sender.ct_eq(token)) {
            return Some(Credential::Sender);
        }
        self.clients.iter().find_map(|(id, secret)| {
            bool::from(secret.ct_eq(token)).then(|| Credential::Client(id.clone()))
        })
    }

    pub fn open(&self, command: Open) -> Vec<u8> {
        terminal_protocol::navigation::receipt(self.navigation.open(command))
    }

    pub async fn wait(
        &self,
        wait: terminal_protocol::navigation::Wait,
        client: &Id,
    ) -> Option<Vec<u8>> {
        if &wait.client != client
            || wait.runtime != self.runtime
            || wait.workspace.as_str() != WORKSPACE
        {
            return None;
        }
        let (sender, receiver) = oneshot::channel();
        let serial = self.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut waiters = self.waiters.lock().expect("waiters");
            if waiters.contains_key(client) {
                return Some(terminal_protocol::navigation::status("BUSY"));
            }
            waiters.insert(client.clone(), (serial, sender));
        }
        let _guard = WaitGuard {
            waiters: self.waiters.clone(),
            client: client.clone(),
            serial,
        };
        Some(
            match tokio::time::timeout(std::time::Duration::from_secs(2), receiver).await {
                Ok(Ok(command)) => terminal_protocol::navigation::delivery(&command),
                _ => terminal_protocol::navigation::status("IDLE"),
            },
        )
    }
}

struct WaitGuard {
    waiters: Waiters,
    client: Id,
    serial: u64,
}
impl Drop for WaitGuard {
    fn drop(&mut self) {
        let mut waiters = self.waiters.lock().expect("waiters");
        if waiters
            .get(&self.client)
            .is_some_and(|(serial, _)| *serial == self.serial)
        {
            waiters.remove(&self.client);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_wait_cleans_only_its_own_slot() {
        let client = Id::new("client".into()).unwrap();
        let waiters: Waiters = Arc::new(Mutex::new(HashMap::new()));
        let (sender, _receiver) = oneshot::channel();
        waiters.lock().unwrap().insert(client.clone(), (2, sender));
        drop(WaitGuard {
            waiters: waiters.clone(),
            client: client.clone(),
            serial: 1,
        });
        assert!(waiters.lock().unwrap().contains_key(&client));
        drop(WaitGuard {
            waiters: waiters.clone(),
            client: client.clone(),
            serial: 2,
        });
        assert!(!waiters.lock().unwrap().contains_key(&client));
    }

    #[test]
    fn configuration_rejects_bad_ids_duplicate_keys_and_shared_tokens() {
        let read = "r".repeat(32);
        let sender = "s".repeat(32);
        let client = "c".repeat(32);
        let build = |runtime: &str, clients: &str, sender: &str| {
            UiRoute::new(runtime.into(), clients, sender.into(), &read)
        };
        assert!(build("runtime", &format!(r#"{{"client":"{client}"}}"#), &sender).is_ok());
        assert!(build(".bad", &format!(r#"{{"client":"{client}"}}"#), &sender).is_err());
        assert!(build(
            "runtime",
            &format!(r#"{{"c":"{client}","c":"{sender}"}}"#),
            &sender
        )
        .is_err());
        assert!(build("runtime", &format!(r#"{{"c":"{sender}"}}"#), &sender).is_err());
        assert!(build("runtime", &format!(r#"{{"c":"{read}"}}"#), &sender).is_err());
        assert!(build("runtime", &format!(r#"{{"c":"{client}"}}"#), &read).is_err());
        assert!(build("runtime", r#"{"c":"short"}"#, &sender).is_err());
        let many = (0..9)
            .map(|i| format!(r#""c{i}":"{i:032}""#))
            .collect::<Vec<_>>()
            .join(",");
        assert!(build("runtime", &format!("{{{many}}}"), &sender).is_err());
    }
}

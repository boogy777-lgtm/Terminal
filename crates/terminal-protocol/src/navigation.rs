//! Strict JSON representation of navigation messages and configuration.
use serde::{
    de::{DeserializeOwned, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{collections::HashMap, fmt};
use terminal_application::navigation::{Id, Open, Receipt, View};

pub const MAX_REQUEST: usize = 1024;

fn object<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    if bytes.len() > MAX_REQUEST || bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireWait {
    runtime: String,
    workspace: String,
    client: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireOpen {
    runtime: String,
    workspace: String,
    client: String,
    view: String,
    request_id: String,
}

pub struct Wait {
    pub runtime: Id,
    pub workspace: Id,
    pub client: Id,
}

pub fn wait(bytes: &[u8]) -> Option<Wait> {
    let w: WireWait = object(bytes)?;
    Some(Wait {
        runtime: Id::new(w.runtime)?,
        workspace: Id::new(w.workspace)?,
        client: Id::new(w.client)?,
    })
}

pub fn open(bytes: &[u8]) -> Option<Open> {
    let w: WireOpen = object(bytes)?;
    Some(Open {
        runtime: Id::new(w.runtime)?,
        workspace: Id::new(w.workspace)?,
        client: Id::new(w.client)?,
        view: match w.view.as_str() {
            "summary" => View::Summary,
            "indicators" => View::Indicators,
            "source" => View::Source,
            _ => return None,
        },
        request_id: Id::new(w.request_id)?,
    })
}

#[derive(Serialize)]
struct Status<'a> {
    status: &'a str,
}

pub fn status(status: &str) -> Vec<u8> {
    serde_json::to_vec(&Status { status }).expect("status serialization")
}

pub fn receipt(receipt: Receipt) -> Vec<u8> {
    status(match receipt {
        Receipt::Dispatched => "DISPATCHED",
        Receipt::NoClient => "NO_CLIENT",
        Receipt::Conflict => "CONFLICT",
        Receipt::Full => "FULL",
    })
}

#[derive(Serialize)]
struct WireDelivery<'a> {
    status: &'static str,
    runtime: &'a str,
    workspace: &'a str,
    client: &'a str,
    view: &'static str,
    request_id: &'a str,
}

pub fn delivery(command: &Open) -> Vec<u8> {
    serde_json::to_vec(&WireDelivery {
        status: "OPEN",
        runtime: command.runtime.as_str(),
        workspace: command.workspace.as_str(),
        client: command.client.as_str(),
        view: match command.view {
            View::Summary => "summary",
            View::Indicators => "indicators",
            View::Source => "source",
        },
        request_id: command.request_id.as_str(),
    })
    .expect("delivery serialization")
}

struct Clients(HashMap<String, String>);
impl<'de> Deserialize<'de> for Clients {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ClientVisitor;
        impl<'de> Visitor<'de> for ClientVisitor {
            type Value = Clients;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with unique client IDs")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Clients, M::Error> {
                let mut clients = HashMap::new();
                while let Some((key, value)) = map.next_entry::<String, String>()? {
                    if clients.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate client"));
                    }
                    if clients.len() > 8 {
                        return Err(serde::de::Error::custom("too many clients"));
                    }
                }
                Ok(Clients(clients))
            }
        }
        deserializer.deserialize_map(ClientVisitor)
    }
}

pub fn clients(json: &str) -> Option<HashMap<String, String>> {
    let Clients(clients) = serde_json::from_str(json).ok()?;
    (!clients.is_empty()).then_some(clients)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_configuration_and_requests() {
        assert!(clients(r#"{"c":"x","c":"y"}"#).is_none());
        assert!(clients("{}").is_none());
        assert!(clients(r#"{"c":1}"#).is_none());
        assert!(
            wait(br#"{"runtime":"r","workspace":"remote.snapshot","client":"c","extra":0}"#)
                .is_none()
        );
        assert!(wait(
            br#"{"runtime":"r","runtime":"r","workspace":"remote.snapshot","client":"c"}"#
        )
        .is_none());
        assert!(open(br#"{"runtime":"r","workspace":"remote.snapshot","client":"c","view":"unknown","request_id":"a"}"#).is_none());
    }

    #[test]
    fn requests_reject_positional_arrays() {
        assert!(wait(br#"["r","remote.snapshot","c"]"#).is_none());
        assert!(open(br#"["r","remote.snapshot","c","summary","id"]"#).is_none());
        assert!(open(br#"{"runtime":"r","workspace":"remote.snapshot","client":"c","view":"summary","request_id":"id","extra":0}"#).is_none());
        assert!(open(br#"{"runtime":"r","runtime":"r","workspace":"remote.snapshot","client":"c","view":"summary","request_id":"id"}"#).is_none());
        let body = r#"{"runtime":"r","workspace":"remote.snapshot","client":"c"}"#;
        let padded = format!("{body}{}", " ".repeat(MAX_REQUEST - body.len()));
        assert!(wait(padded.as_bytes()).is_some());
        assert!(wait(format!("{padded} ").as_bytes()).is_none());
        let body = r#"{"runtime":"r","workspace":"remote.snapshot","client":"c","view":"summary","request_id":"id"}"#;
        let padded = format!("{body}{}", " ".repeat(MAX_REQUEST - body.len()));
        assert!(open(padded.as_bytes()).is_some());
        assert!(open(format!("{padded} ").as_bytes()).is_none());
    }
}

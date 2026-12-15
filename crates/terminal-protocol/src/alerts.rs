//! Read-only v1 summary of the oldest pending owner alerts.

use super::{number, validate, ProtocolError, MAX_RESPONSE, VERSION};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use terminal_application::{journal::OutboxMessage, snapshot::Snapshot};
use ProtocolError::{Invalid, TooLarge, Version};

pub const LIMIT: usize = 16;
const MAX_ID_BYTES: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct PendingAlerts {
    pub snapshot_id: String,
    pub more: bool,
    pub alerts: Vec<OwnerAlert>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct OwnerAlert {
    pub id: String,
    pub cursor: u64,
    pub instrument: String,
    pub date: String,
    pub kind: String,
    /// Unix time in milliseconds.
    pub detected_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u16,
    snapshot_id: String,
    more: bool,
    alerts: Vec<WireAlert>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireAlert {
    id: String,
    cursor: String,
    instrument: String,
    date: String,
    kind: String,
    detected_at: String,
}

// Journal payloads may have extra fields, but never supply the wire alert ID.
#[derive(Deserialize)]
struct Payload {
    version: u16,
    cursor: String,
    instrument: String,
    date: String,
    kind: String,
    detected_at: String,
}

/// `pending` is one journal read in enqueue order, with at most one lookahead.
pub fn encode(snapshot: &Snapshot, pending: &[OutboxMessage]) -> Result<Vec<u8>, ProtocolError> {
    if pending.len() > LIMIT + 1 {
        return Err(TooLarge);
    }
    validate(snapshot)?;
    let mut alerts = Vec::with_capacity(pending.len());
    for message in pending {
        if message.payload.len() > MAX_RESPONSE {
            return Err(TooLarge);
        }
        let payload: Payload =
            serde_json::from_slice(&message.payload).map_err(|_| Invalid("alert payload"))?;
        if payload.version != VERSION {
            return Err(Version);
        }
        validate_alert_id(&message.id)?;
        alerts.push(WireAlert {
            id: message.id.clone(),
            cursor: payload.cursor,
            instrument: payload.instrument,
            date: payload.date,
            kind: payload.kind,
            detected_at: payload.detected_at,
        });
    }
    validate_alerts(snapshot, &alerts)?;
    let more = alerts.len() > LIMIT;
    alerts.truncate(LIMIT);
    let bytes = serde_json::to_vec(&Envelope {
        version: VERSION,
        snapshot_id: snapshot.id(),
        more,
        alerts,
    })
    .map_err(|_| Invalid("alert serialization"))?;
    if bytes.len() > MAX_RESPONSE {
        return Err(TooLarge);
    }
    Ok(bytes)
}

/// Decodes a page only for the supplied snapshot's identity and binding.
pub fn decode(bytes: &[u8], snapshot: &Snapshot) -> Result<PendingAlerts, ProtocolError> {
    if bytes.len() > MAX_RESPONSE {
        return Err(TooLarge);
    }
    let page: Envelope = serde_json::from_slice(bytes).map_err(|_| Invalid("alert schema"))?;
    if page.version != VERSION {
        return Err(Version);
    }
    if page.alerts.len() > LIMIT {
        return Err(TooLarge);
    }
    if page.more && page.alerts.len() != LIMIT {
        return Err(Invalid("alert more"));
    }
    validate(snapshot)?;
    if page.snapshot_id != snapshot.id() {
        return Err(Invalid("snapshot_id"));
    }
    let exact = validate_alerts(snapshot, &page.alerts)?;
    let alerts = page
        .alerts
        .into_iter()
        .zip(exact)
        .map(|(alert, (cursor, detected_at))| OwnerAlert {
            id: alert.id,
            cursor,
            instrument: alert.instrument,
            date: alert.date,
            kind: alert.kind,
            detected_at,
        })
        .collect();
    Ok(PendingAlerts {
        snapshot_id: page.snapshot_id,
        more: page.more,
        alerts,
    })
}

fn validate_alert_id(id: &str) -> Result<(), ProtocolError> {
    if id.is_empty()
        || id.len() > MAX_ID_BYTES
        || id.trim() != id
        || id.chars().any(char::is_control)
    {
        return Err(Invalid("alert id"));
    }
    Ok(())
}

fn validate_alerts(
    snapshot: &Snapshot,
    alerts: &[WireAlert],
) -> Result<Vec<(u64, i64)>, ProtocolError> {
    let mut ids = HashSet::with_capacity(alerts.len());
    let mut previous = 0;
    alerts
        .iter()
        .map(|alert| {
            validate_alert_id(&alert.id)?;
            if !ids.insert(&alert.id) {
                return Err(Invalid("duplicate alert id"));
            }
            if alert.instrument != snapshot.binding.instrument {
                return Err(Invalid("alert instrument"));
            }
            let cursor = number(&alert.cursor)?;
            if cursor <= previous || cursor > snapshot.seq {
                return Err(Invalid("alert cursor"));
            }
            previous = cursor;
            terminal_domain::validate_date(&alert.date, 0).map_err(|_| Invalid("alert date"))?;
            if !matches!(alert.kind.as_str(), "EMA21_UP" | "EMA21_DOWN") {
                return Err(Invalid("alert kind"));
            }
            Ok((cursor, number(&alert.detected_at)?))
        })
        .collect()
}

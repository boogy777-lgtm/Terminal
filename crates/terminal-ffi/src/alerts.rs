use crate::snapshot::{RemoteSnapshotV1, SnapshotV1Error};
use terminal_protocol::alerts;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PendingAlertsV1 {
    pub snapshot_id: String,
    pub more: bool,
    pub alerts: Vec<OwnerAlertV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OwnerAlertV1 {
    pub id: String,
    pub cursor: u64,
    pub instrument: String,
    pub date: String,
    pub kind: String,
    /// Unix time in milliseconds.
    pub detected_at: i64,
}

/// Reads the summary only if it belongs to the supplied snapshot.
#[uniffi::export]
pub fn decode_alerts_v1(
    bytes: Vec<u8>,
    snapshot: RemoteSnapshotV1,
) -> Result<PendingAlertsV1, SnapshotV1Error> {
    Ok(alerts::decode(&bytes, &snapshot.try_into()?)?.into())
}

impl From<alerts::PendingAlerts> for PendingAlertsV1 {
    fn from(page: alerts::PendingAlerts) -> Self {
        Self {
            snapshot_id: page.snapshot_id,
            more: page.more,
            alerts: page
                .alerts
                .into_iter()
                .map(|alert| OwnerAlertV1 {
                    id: alert.id,
                    cursor: alert.cursor,
                    instrument: alert.instrument,
                    date: alert.date,
                    kind: alert.kind,
                    detected_at: alert.detected_at,
                })
                .collect(),
        }
    }
}

//! Versioned notifications for explicitly observed daily closes.
use crate::Error;
use serde_json::json;
use std::cmp::Ordering;
use terminal_application::crossing::{close_vs_ema, CrossingDirection};
use terminal_application::journal::OutboxMessage;
use terminal_application::snapshot::GRAPH_VERSION;

pub(super) fn namespace(stream: &str) -> String {
    format!("daily-alerts.v{GRAPH_VERSION}:{stream}")
}

pub(super) fn id_prefix(stream: &str) -> String {
    // FNV-1a-128 keeps the wire ID bounded and reproducible. The journal
    // scopes by the full stream above, never by this fingerprint.
    let hash = stream.bytes().fold(
        0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128,
        |hash, byte| {
            (hash ^ u128::from(byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
        },
    );
    format!("daily-alert.v{GRAPH_VERSION}:{hash:032x}:")
}

pub(super) fn ema21_side(periods: &[i32], values: &[Option<f64>], close: i64) -> Option<Ordering> {
    let ema = periods
        .iter()
        .position(|&period| period == 21)
        .and_then(|index| values[index])?;
    Some(close_vs_ema(close, ema))
}

pub(super) struct Crossing {
    evaluation: terminal_graph::EvaluationId,
    date: String,
    kind: &'static str,
    detected_at: i64,
}

impl Crossing {
    pub(super) fn detect(
        evaluation: terminal_graph::EvaluationId,
        date: &str,
        detected_at: i64,
        previous: Option<Ordering>,
        current: Option<Ordering>,
    ) -> Option<Self> {
        let kind = match CrossingDirection::between(previous?, current?)? {
            CrossingDirection::Up => "EMA21_UP",
            CrossingDirection::Down => "EMA21_DOWN",
        };
        Some(Self {
            evaluation,
            date: date.to_owned(),
            kind,
            detected_at,
        })
    }

    pub(super) fn message(&self, prefix: &str, instrument: &str) -> Result<OutboxMessage, Error> {
        Ok(OutboxMessage {
            id: format!("{prefix}{}", self.evaluation.sequence),
            payload: serde_json::to_vec(&json!({
                "version": 1,
                "cursor": self.evaluation.sequence.to_string(),
                "instrument": instrument,
                "date": self.date,
                "kind": self.kind,
                "detected_at": self.detected_at.to_string(),
            }))
            .map_err(|_| Error::Invalid("alert encoding"))?,
        })
    }
}

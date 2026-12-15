//! Read-side R05 projection for a dedicated journal partition, independent of
//! daily bars and research. Rebuild starts at cursor zero; acknowledgement is
//! local to this projection, not a durable delivery receipt.

use serde::{Deserialize, Serialize};
use std::fmt;
use terminal_analytics::shock::{Detector, ShockInput};
use terminal_application::journal::{Finality, JournalEntry, JournalError, RecoveryJournal};

pub use terminal_analytics::shock::{Direction, Origin, Phase, ShockState};

/// Version 1 of the normalized, still-forming observation envelope.
pub const EVENT_TYPE: &str = "IntrabarObservation";
const MAX_PAYLOAD_BYTES: usize = 512;

#[derive(Deserialize, Serialize)]
#[serde(remote = "Origin", rename_all = "snake_case")]
enum WireOrigin {
    Comparable,
    Rollover,
    CorporateAction,
    Correction,
    Unknown,
}

/// JSON body of `IntrabarObservation`. Prices and scale share one normalized unit.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    #[serde(with = "WireOrigin")]
    pub origin: Origin,
    pub last: i64,
    pub confirmed_reference: i64,
    pub prior_scale: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Snapshot {
    pub cursor: u64,
    pub available_at: i64,
    pub shock: ShockState,
}

#[derive(Debug)]
pub enum Error {
    Gap { expected: u64, found: u64 },
    NotDurable(u64),
    Invalid(&'static str),
    Journal(JournalError),
    Payload(serde_json::Error),
    Detector(terminal_analytics::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gap { expected, found } => write!(f, "expected cursor {expected}, found {found}"),
            Self::NotDurable(cursor) => write!(f, "intrabar cursor {cursor} is not durable"),
            Self::Invalid(reason) => write!(f, "invalid intrabar observation: {reason}"),
            Self::Journal(error) => error.fmt(f),
            Self::Payload(error) => error.fmt(f),
            Self::Detector(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for Error {}

/// One owner, bound to one dedicated stream of committed observations.
pub struct Intrabar<'a, J: ?Sized> {
    journal: &'a J,
    stream: &'a str,
    detector: Detector,
    page: Vec<JournalEntry>,
    latest: Option<Snapshot>,
}

impl<'a, J: RecoveryJournal + ?Sized> Intrabar<'a, J> {
    /// `cooldown` uses the journal availability timestamp's unit.
    pub fn new(
        journal: &'a J,
        stream: &'a str,
        recovery: f64,
        warning: f64,
        shock: f64,
        cooldown: i64,
    ) -> Result<Self, Error> {
        Ok(Self {
            journal,
            stream,
            detector: Detector::new(recovery, warning, shock, cooldown).map_err(Error::Detector)?,
            page: Vec::with_capacity(1),
            latest: None,
        })
    }

    pub fn snapshot(&self) -> Option<Snapshot> {
        self.latest
    }

    /// Apply exactly the next ingest cursor. A retry yields no new snapshot,
    /// and a gap or invalid event leaves the last accepted snapshot intact.
    pub fn apply(&mut self, cursor: u64) -> Result<Option<Snapshot>, Error> {
        let applied = self.latest.map_or(0, |snapshot| snapshot.cursor);
        if cursor <= applied {
            return Ok(None);
        }
        let expected = applied + 1;
        if cursor != expected {
            return Err(Error::Gap {
                expected,
                found: cursor,
            });
        }
        self.journal
            .read_events_into(self.stream, applied, 1, &mut self.page)
            .map_err(Error::Journal)?;
        let entry = match self.page.as_slice() {
            [] => return Err(Error::NotDurable(cursor)),
            [entry] => entry,
            _ => return Err(Error::Invalid("oversized journal page")),
        };
        if entry.record.sequence != expected {
            return Err(Error::Gap {
                expected,
                found: entry.record.sequence,
            });
        }
        let metadata = entry
            .metadata
            .as_ref()
            .filter(|metadata| {
                metadata.event_type == EVENT_TYPE
                    && metadata.schema_version == 1
                    && metadata.normalization_version == 1
                    && metadata.finality == Finality::Forming
            })
            .ok_or(Error::Invalid("expected a v1 forming envelope"))?;
        let available_at = metadata
            .available_at
            .filter(|&at| at >= metadata.received_at && at >= entry.record.timestamp)
            .ok_or(Error::Invalid("missing or inconsistent availability"))?;
        if entry.record.payload.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::Invalid("oversized observation payload"));
        }
        let observation: Observation =
            serde_json::from_slice(&entry.record.payload).map_err(Error::Payload)?;
        // Detector rejects chronology and numerical errors before touching its state.
        let shock = self
            .detector
            .observe(ShockInput {
                available_at,
                origin: observation.origin,
                last: observation.last,
                confirmed_reference: observation.confirmed_reference,
                prior_scale: observation.prior_scale,
            })
            .map_err(Error::Detector)?;
        let snapshot = Snapshot {
            cursor,
            available_at,
            shock,
        };
        self.latest = Some(snapshot);
        Ok(Some(snapshot))
    }

    pub fn acknowledge(&mut self) -> Option<Snapshot> {
        let latest = self.latest.as_mut()?;
        latest.shock = self.detector.acknowledge();
        Some(*latest)
    }
}

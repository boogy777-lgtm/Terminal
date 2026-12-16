//! Read-side R05 projection for a dedicated journal partition, independent of
//! daily bars and research. Rebuild starts at cursor zero; acknowledgement is
//! local to this projection, not a durable delivery receipt.

use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroUsize};
use terminal_analytics::shock::{Detector, ShockInput};
use terminal_application::journal::{Finality, JournalEntry, JournalError, RecoveryJournal};
use terminal_graph::Mode;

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

/// Current monitoring can recover without claiming that the missing history did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GapRecovery {
    pub reason: &'static str,
    pub required: NonZeroUsize,
    pub observed: usize,
}

impl GapRecovery {
    pub fn ready(self) -> bool {
        self.observed >= self.required.get()
    }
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
    applied: u64,
    last_available_at: Option<i64>,
    latest: Option<Snapshot>,
    gap: Option<GapRecovery>,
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
            applied: 0,
            last_available_at: None,
            latest: None,
            gap: None,
        })
    }

    pub fn snapshot(&self) -> Option<Snapshot> {
        if self.gap.is_some_and(|gap| !gap.ready()) {
            None
        } else {
            self.latest
        }
    }

    pub fn gap_recovery(&self) -> Option<GapRecovery> {
        self.gap
    }

    /// The caller reports a known input discontinuity, not a skipped journal
    /// cursor. Subsequent observations must explicitly identify their mode.
    pub fn mark_gap(&mut self, reason: &'static str, required: NonZeroUsize) -> Result<(), Error> {
        if reason.trim().is_empty() {
            return Err(Error::Invalid("empty gap reason"));
        }
        self.detector.reset();
        self.gap = Some(GapRecovery {
            reason,
            required,
            observed: 0,
        });
        Ok(())
    }

    /// Apply exactly the next ingest cursor. A retry yields no new snapshot,
    /// and a gap or invalid event leaves the last accepted snapshot intact.
    /// After an explicit input gap, use `apply_in_mode` instead.
    pub fn apply(&mut self, cursor: u64) -> Result<Option<Snapshot>, Error> {
        self.apply_inner(cursor, None)
    }

    /// Replay never produces a new condition or contributes to LIVE warmup.
    pub fn apply_in_mode(&mut self, cursor: u64, mode: Mode) -> Result<Option<Snapshot>, Error> {
        self.apply_inner(cursor, Some(mode))
    }

    fn apply_inner(&mut self, cursor: u64, mode: Option<Mode>) -> Result<Option<Snapshot>, Error> {
        let applied = self.applied;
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
        if self.gap.is_some() && mode.is_none() {
            return Err(Error::Invalid("mode required after input gap"));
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
        if self
            .last_available_at
            .is_some_and(|last| available_at < last)
        {
            return Err(Error::Detector(terminal_analytics::Error::Invalid(
                "shock chronology or baseline",
            )));
        }
        let input = ShockInput {
            available_at,
            origin: observation.origin,
            last: observation.last,
            confirmed_reference: observation.confirmed_reference,
            prior_scale: observation.prior_scale,
        };
        // Validate the unmasked input before changing either the detector or
        // warmup progress, even when replay/non-comparability suppresses it.
        let mut candidate = self.detector.clone();
        let detected = candidate.observe(input).map_err(Error::Detector)?;
        let mut gap = self.gap;
        let live = mode != Some(Mode::Replay);
        if let Some(ref mut progress) = gap {
            if !progress.ready() {
                if live
                    && observation.origin == Origin::Comparable
                    && observation.prior_scale.is_some_and(|scale| scale > 0.0)
                {
                    progress.observed += 1;
                } else {
                    progress.observed = 0;
                }
            }
        }
        let suppressed = gap.is_some_and(|progress| !progress.ready());
        let shock = if !live {
            // Validate replay without modifying the live detector.
            detected
        } else if suppressed {
            self.detector
                .observe(ShockInput {
                    origin: Origin::Unknown,
                    ..input
                })
                .map_err(Error::Detector)?
        } else {
            self.detector = candidate;
            detected
        };
        let snapshot = Snapshot {
            cursor,
            available_at,
            shock,
        };
        self.applied = cursor;
        self.last_available_at = Some(available_at);
        self.gap = gap;
        if live && !self.gap.is_some_and(|progress| !progress.ready()) {
            self.latest = Some(snapshot);
            Ok(Some(snapshot))
        } else {
            Ok(None)
        }
    }

    pub fn acknowledge(&mut self) -> Option<Snapshot> {
        if self.gap.is_some_and(|gap| !gap.ready()) {
            return None;
        }
        let latest = self.latest.as_mut()?;
        latest.shock = self.detector.acknowledge();
        Some(*latest)
    }
}

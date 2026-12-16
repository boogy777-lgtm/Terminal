//! Readiness of a published candle cut against an independent schedule.
use super::{plan::MAX_SLOTS, CandleLedger};
use crate::{
    coverage::{CoverageError, GapKind, HistoryRequest},
    identity::TimeRange,
    provider::{
        CapabilitySnapshot, Finality, FinalityPolicy, Freshness, InputRequirement, InputStatus,
    },
};

pub struct ScheduledInput<'a> {
    pub request: &'a HistoryRequest,
    /// Use the published ledger, never a candidate from an unfinished recovery.
    pub published: &'a CandleLedger,
    pub capability: &'a CapabilitySnapshot,
    pub finality: FinalityPolicy,
    pub at: i64,
    /// Maximum lateness of the latest eligible slot, beyond its delay and grace.
    /// None means that current delivery has no verified SLA.
    pub sla_seconds: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Readiness {
    pub reconstruction: InputStatus,
    pub current: InputStatus,
    pub delivery: Freshness,
    pub as_of: Option<i64>,
    pub expected_as_of: Option<i64>,
    pub verified_bars: usize,
    pub expected_bars: usize,
    pub gaps: Vec<(TimeRange, GapKind)>,
}

impl Readiness {
    pub fn source_delay(&self) -> Option<u32> {
        match self.delivery {
            Freshness::Realtime => Some(0),
            Freshness::Delayed { seconds } => Some(seconds),
            Freshness::Unknown | Freshness::Historical => None,
        }
    }
}

impl ScheduledInput<'_> {
    pub fn assess(&self, requirement: &InputRequirement) -> Result<Readiness, CoverageError> {
        if self.published.series != *self.request.series()
            || self.published.scope != *self.request.scope()
            || self.capability.series != *self.request.series()
            || self.capability.connection != self.request.scope().connection
            || self.capability.checked_at > self.at
        {
            return Err(CoverageError::InvalidSource);
        }
        if self.request.slots().len() > MAX_SLOTS {
            return Err(CoverageError::LimitsExceeded);
        }
        let delivery = self
            .capability
            .capabilities
            .iter()
            .find(|capability| capability.operation == requirement.operation)
            .map_or(Freshness::Unknown, |capability| capability.freshness);
        let range = self.request.range();
        let mut observations = self
            .published
            .versions
            .range(range.start()..range.end())
            .filter_map(|(_, versions)| versions.as_of(self.at))
            .peekable();
        let mut result = Readiness {
            reconstruction: InputStatus::Missing,
            current: InputStatus::Missing,
            delivery,
            as_of: None,
            expected_as_of: None,
            verified_bars: 0,
            expected_bars: 0,
            gaps: Vec::new(),
        };
        let mut latest_due = None;
        let mut latest_delivery = None;
        for &slot in self.request.slots() {
            while observations
                .peek()
                .is_some_and(|candle| candle.slot.start() < slot.start())
            {
                observations.next();
            }
            let observation = observations.next_if(|candle| candle.slot == slot);
            let final_candle = observation.filter(|candle| {
                candle.finality == Finality::Final && candle.slot.end() <= self.at
            });
            if final_candle.is_some() {
                result.as_of = Some(slot.end());
            }
            let Some(due) = self
                .finality
                .eligible_at(slot, delivery)
                .filter(|&due| due <= self.at)
            else {
                continue;
            };
            latest_due = Some(due);
            result.expected_as_of = Some(slot.end());
            result.expected_bars += 1;
            if let Some(candle) = final_candle.filter(|candle| candle.provenance.observed_at >= due)
            {
                latest_delivery = Some(candle.provenance.freshness);
                result.verified_bars += 1;
            } else {
                latest_delivery = None;
                let gap = if observation.is_some() {
                    GapKind::ProvisionalBar
                } else {
                    GapKind::MissingBar
                };
                result.gaps.push((slot, gap));
            }
        }

        result.reconstruction =
            match requirement.assess(self.capability, result.verified_bars, false) {
                InputStatus::Ready | InputStatus::WarmingUp
                    if result.expected_as_of.is_none() || !result.gaps.is_empty() =>
                {
                    InputStatus::Missing
                }
                status => status,
            };
        result.current = self.current(&result, latest_due, latest_delivery);
        Ok(result)
    }

    fn current(
        &self,
        input: &Readiness,
        due: Option<i64>,
        observed_delivery: Option<Freshness>,
    ) -> InputStatus {
        match input.reconstruction {
            InputStatus::Ready | InputStatus::Missing | InputStatus::WarmingUp => {}
            other => return other,
        }
        if input.delivery == Freshness::Historical {
            return InputStatus::NotApplicable;
        }
        let (Some(due), Some(sla)) = (due, self.sla_seconds) else {
            return InputStatus::AccessUnknown;
        };
        match observed_delivery {
            None if self.at > due.saturating_add(i64::from(sla)) => InputStatus::Stale,
            Some(delivery) if delivery != input.delivery => InputStatus::AccessUnknown,
            _ => input.reconstruction,
        }
    }
}

/// Diagnostics keep the status of every input, but only required inputs gate
/// the dependent output. The first failing requirement determines its status.
pub fn required_status(inputs: impl IntoIterator<Item = (bool, InputStatus)>) -> InputStatus {
    inputs
        .into_iter()
        .find_map(|(required, status)| (required && status != InputStatus::Ready).then_some(status))
        .unwrap_or(InputStatus::Ready)
}

//! R06/R07/R09: replay normalized records by their availability and revision.

use crate::Error;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Record<T> {
    /// Stable source-qualified event identity.
    pub id: String,
    pub revision: u32,
    pub event_at: i64,
    pub available_at: i64,
    pub expires_at: Option<i64>,
    pub payload: T,
}

/// Events can be known in advance. Apply supersession before the event window
/// and expiration filters so an older version cannot reappear.
pub fn known_in<T: PartialEq>(
    records: &[Record<T>],
    from_event: i64,
    through_event: i64,
    as_of: i64,
) -> Result<Vec<&Record<T>>, Error> {
    if from_event > through_event {
        return Err(Error::Invalid("event window reversed"));
    }
    let mut versions = BTreeMap::new();
    for r in records.iter().filter(|r| r.available_at <= as_of) {
        if r.id.is_empty() || r.expires_at.is_some_and(|end| end <= r.available_at) {
            return Err(Error::Invalid("invalid event id or expiry"));
        }
        if versions
            .insert((r.id.as_str(), r.revision), r)
            .is_some_and(|old| old != r)
        {
            return Err(Error::Invalid("conflicting event revision"));
        }
    }
    let mut latest = BTreeMap::new();
    for ((id, _), record) in versions {
        latest.insert(id, record);
    }
    let mut result: Vec<_> = latest
        .into_values()
        .filter(|r| {
            (from_event..=through_event).contains(&r.event_at)
                && r.expires_at.is_none_or(|end| as_of < end)
        })
        .collect();
    result.sort_unstable_by_key(|r| (r.event_at, r.id.as_str()));
    Ok(result)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivativeEvent {
    pub venue: String,
    pub product: String,
    pub contract: String,
    pub kind: DerivativeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DerivativeKind {
    Expiration,
    Rollover { next_contract: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    pub calendar: String,
    pub kind: CalendarKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarKind {
    Session,
    MonthEnd,
    QuarterEnd,
    YearEnd,
    Holiday,
    Reporting,
    Rebalance,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewsRelease {
    pub source: String,
    pub assets: Vec<String>,
    pub unit: String,
    pub actual: Option<f64>,
    pub consensus: Option<f64>,
}

impl Record<NewsRelease> {
    /// A known scheduled release is not proof its value has been published.
    pub fn surprise(&self, as_of: i64) -> Result<Option<f64>, Error> {
        if as_of < self.available_at
            || as_of < self.event_at
            || self.expires_at.is_some_and(|end| as_of >= end)
        {
            return Ok(None);
        }
        let release = &self.payload;
        if release.unit.is_empty()
            || [release.actual, release.consensus]
                .into_iter()
                .flatten()
                .any(|v| !v.is_finite())
        {
            return Err(Error::Invalid("invalid release value or unit"));
        }
        let diff = release.actual.zip(release.consensus).map(|(a, c)| a - c);
        if diff.is_some_and(|v| !v.is_finite()) {
            return Err(Error::Numerical("release surprise is not finite"));
        }
        Ok(diff)
    }
}

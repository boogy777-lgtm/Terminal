//! Portable predeclared hypothesis definitions and chronological evaluation.

pub mod evaluation;
pub mod hypotheses;
pub mod jobs;

use std::fmt;
use terminal_analytics::macro_context::SeriesKey;

#[derive(Debug)]
pub enum Error {
    Analytics(terminal_analytics::Error),
    Invalid(&'static str),
}

impl From<terminal_analytics::Error> for Error {
    fn from(value: terminal_analytics::Error) -> Self {
        Self::Analytics(value)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Analytics(err) => err.fmt(f),
            Self::Invalid(why) => write!(f, "invalid research input: {why}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Analytics(err) => Some(err),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Direction {
    Down,
    Flat,
    Up,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub target: SeriesKey,
    pub timeframe: String,
    pub calendar_revision: String,
    pub regime: String,
    pub definition: hypotheses::Definition,
}

impl Scope {
    fn valid(&self) -> bool {
        self.target.is_valid()
            && [&self.timeframe, &self.calendar_revision, &self.regime]
                .into_iter()
                .all(|s| !s.trim().is_empty())
            && self.definition.valid()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Feature {
    /// Origin timestamp of the last underlying fact.
    pub event_at: i64,
    /// Time the complete feature, including its inputs, was known.
    pub available_at: i64,
    pub decision_at: i64,
    pub signal: Direction,
    pub value: f64,
}

impl Feature {
    fn valid(self) -> bool {
        self.event_at <= self.available_at
            && self.available_at <= self.decision_at
            && self.value.is_finite()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Example {
    pub feature: Feature,
    pub target_at: i64,
    pub target_available_at: i64,
    pub outcome: Direction,
}

impl Example {
    fn valid(self) -> bool {
        self.feature.valid()
            && self.feature.decision_at < self.target_at
            && self.target_at <= self.target_available_at
    }
}

#[derive(Debug)]
pub struct Dataset {
    pub scope: Scope,
    /// Source snapshot identity, not a mutable "latest" alias.
    pub revision: String,
    /// Boundary of decision windows for which endpoint coverage was checked.
    /// This does not imply continuous quotes or a representative dataset.
    pub covered_until: Option<i64>,
    pub examples: Vec<Example>,
}

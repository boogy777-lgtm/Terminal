//! R05: independent state machine for normalized live/replay observations.

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Normal,
    Warning,
    Shock,
    Recovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Comparable,
    Rollover,
    CorporateAction,
    Correction,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct ShockInput {
    pub available_at: i64,
    pub origin: Origin,
    /// May be provisional; must be comparable to the prior confirmed reference.
    pub last: i64,
    pub confirmed_reference: i64,
    /// Prior confirmed scale (e.g. ATR) in the same scaled price units.
    pub prior_scale: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShockState {
    pub phase: Phase,
    pub direction: Option<Direction>,
    pub acknowledged: bool,
    /// Absent if there is no comparable observation or positive baseline.
    pub normalized_move: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct Detector {
    recovery: f64,
    warning: f64,
    shock: f64,
    cooldown: i64,
    last_seen: Option<i64>,
    recovered_since: Option<i64>,
    state: ShockState,
}

impl Detector {
    pub fn new(recovery: f64, warning: f64, shock: f64, cooldown: i64) -> Result<Self, Error> {
        if !shock.is_finite()
            || !(0.0 <= recovery && recovery < warning && warning < shock)
            || cooldown <= 0
        {
            return Err(Error::Invalid("shock thresholds or cooldown"));
        }
        Ok(Self {
            recovery,
            warning,
            shock,
            cooldown,
            last_seen: None,
            recovered_since: None,
            state: ShockState {
                phase: Phase::Normal,
                direction: None,
                acknowledged: false,
                normalized_move: None,
            },
        })
    }

    pub fn acknowledge(&mut self) -> ShockState {
        self.state.acknowledged = self.state.phase != Phase::Normal;
        self.state
    }

    /// Discard the current condition after an explicitly reported discontinuity.
    /// Keep chronology so that old observations cannot become new ones.
    pub fn reset(&mut self) {
        self.recovered_since = None;
        self.state = ShockState {
            phase: Phase::Normal,
            direction: None,
            acknowledged: false,
            normalized_move: None,
        };
    }

    pub fn observe(&mut self, input: ShockInput) -> Result<ShockState, Error> {
        if self.last_seen.is_some_and(|at| input.available_at < at)
            || input.prior_scale.is_some_and(|s| !s.is_finite() || s < 0.0)
        {
            return Err(Error::Invalid("shock chronology or baseline"));
        }
        let score = input
            .prior_scale
            .filter(|s| input.origin == Origin::Comparable && *s > 0.0)
            .map(|s| (i128::from(input.last) - i128::from(input.confirmed_reference)) as f64 / s);
        if score.is_some_and(|s| !s.is_finite()) {
            return Err(Error::Numerical("non-finite shock score"));
        }
        self.last_seen = Some(input.available_at);
        self.state.normalized_move = score;
        let Some(score) = score else {
            self.recovered_since = None;
            return Ok(self.state);
        };
        let direction = if score > 0.0 {
            Direction::Up
        } else {
            Direction::Down
        };
        let magnitude = score.abs();
        let prev = self.state.phase;
        let mut next = prev;
        if magnitude >= self.shock {
            next = Phase::Shock;
        } else if magnitude <= self.recovery && prev != Phase::Normal {
            let since = *self.recovered_since.get_or_insert(input.available_at);
            next = if input.available_at.saturating_sub(since) >= self.cooldown {
                Phase::Normal
            } else {
                Phase::Recovery
            };
        } else if magnitude >= self.warning && prev != Phase::Shock {
            next = Phase::Warning;
        }
        if magnitude > self.recovery || next == Phase::Normal {
            self.recovered_since = None;
        }
        if next == Phase::Normal {
            self.state.direction = None;
            self.state.acknowledged = false;
        } else if (next == Phase::Warning && magnitude >= self.warning)
            || (next == Phase::Shock && magnitude >= self.shock)
        {
            if prev != next || self.state.direction != Some(direction) {
                self.state.acknowledged = false;
            }
            self.state.direction = Some(direction);
        }
        self.state.phase = next;
        Ok(self.state)
    }
}

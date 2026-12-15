//! One-generation publication barrier for normalized, confirmed candle inputs.
//!
//! The caller owns the calendar, watermark/deadline, ordering and publication
//! lifecycle. Seal all dispositions for one logical step in a single `commit`.
//! This module starts no tasks and does not persist or infer candle finalization.

use crate::{change, journal::Finality, snapshot::Cursor, Ema};
use std::{error, fmt};
use terminal_domain::multiscale::{validate_periods, MultiscaleError, Source, TimedBar, Timeframe};

#[derive(Debug)]
pub struct FrameSpec {
    pub name: String,
    pub timeframe: Timeframe,
    pub ema_periods: Vec<i32>,
}

/// Resolve from the owning barrier once at composition time. Sort updates by
/// this ID (activation order); do not reuse IDs across configuration changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FrameId {
    revision: u64,
    slot: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    /// The caller's durable input cut. May be unchanged during a clock-only step.
    pub cursor: Cursor,
    /// Strictly increasing controlled time, with the same units as bar times.
    pub as_of: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Candle<'a> {
    pub timeframe: Timeframe,
    pub bar: &'a TimedBar,
    pub finality: Finality,
    /// Effective interval end; the TimedBar stamp alone does not encode this.
    pub event_at: i64,
    pub available_at: i64,
    /// Cursor of this input in the same source cut used by `Step`.
    pub source_seq: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum Disposition<'a> {
    /// Chronologically ordered confirmed bars. A batch can include initial
    /// history with different lengths for different frames.
    Confirmed(&'a [Candle<'a>]),
    /// A due close was not ready at the caller's deadline. Retain the old
    /// context and flag the missing close until new confirmed data arrives.
    AwaitingClose,
}

#[derive(Debug, Clone, Copy)]
pub struct Update<'a> {
    pub frame: FrameId,
    pub disposition: Disposition<'a>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    NoFrames,
    InvalidName {
        index: usize,
    },
    Periods {
        index: usize,
        cause: MultiscaleError,
    },
    Generation {
        expected: u64,
        actual: u64,
    },
    StepNotAscending,
    CursorRegressed,
    DueMismatch {
        index: usize,
        expected: Option<FrameId>,
        actual: Option<FrameId>,
    },
    UnknownFrame(FrameId),
    UpdateOrder(FrameId),
    EmptyCloseBatch(FrameId),
    CountOverflow(FrameId),
    InvalidCandle {
        frame: FrameId,
        index: usize,
        cause: CandleError,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum CandleError {
    WrongTimeframe,
    NotConfirmed,
    InvalidBar(MultiscaleError),
    MisalignedBar,
    InvalidAvailability,
    BeforePublishedCut,
    InvalidCursor,
    NonAscendingBar,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame publication: {self:?}")
    }
}

impl error::Error for Error {}

/// A calculation owner can read these views without copying unaffected frame state.
#[derive(Debug)]
pub struct Publication<'a> {
    step: Step,
    barrier: &'a Barrier,
}

impl<'a> Publication<'a> {
    pub fn step(&self) -> Step {
        self.step
    }

    pub fn frame(&self, id: FrameId) -> Option<FrameSnapshot<'a>> {
        let frame = (id.revision == self.step.cursor.config_revision)
            .then(|| self.barrier.frames.get(id.slot))
            .flatten()?;
        Some(frame.view(id, self.step.as_of))
    }

    pub fn frames(&self) -> impl ExactSizeIterator<Item = FrameSnapshot<'a>> + 'a {
        let step = self.step;
        self.barrier
            .frames
            .iter()
            .enumerate()
            .map(move |(slot, frame)| {
                frame.view(
                    FrameId {
                        revision: step.cursor.config_revision,
                        slot,
                    },
                    step.as_of,
                )
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSnapshot<'a> {
    pub id: FrameId,
    pub name: &'a str,
    pub timeframe: &'static str,
    /// True when a due close missed the deadline; the status still describes
    /// readiness of the latest confirmed context, if any.
    pub awaiting_close: bool,
    pub status: Status<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status<'a> {
    NotYetReady,
    Warmup {
        remaining: u64,
        latest: FrameValue<'a>,
    },
    Ready(FrameValue<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameValue<'a> {
    pub bar: &'a TimedBar,
    pub as_of: i64,
    pub available_at: i64,
    /// Publication time minus interval end, in the caller's clock units.
    pub age: u64,
    pub source_seq: u64,
    pub bar_count: u64,
    pub change_pct: Option<f64>,
    /// Exact configured order; values use the bar's normalized price units.
    pub ema: &'a [EmaValue],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmaValue {
    pub period: i32,
    pub value: Option<f64>,
}

#[derive(Debug)]
pub struct Barrier {
    revision: u64,
    validator: Source,
    frames: Vec<Frame>,
    published: Option<Step>,
}

impl Barrier {
    pub fn new(config_revision: u64, specs: Vec<FrameSpec>) -> Result<Self, Error> {
        if specs.is_empty() {
            return Err(Error::NoFrames);
        }
        for (index, spec) in specs.iter().enumerate() {
            if spec.name.trim().is_empty() || specs[..index].iter().any(|s| s.name == spec.name) {
                return Err(Error::InvalidName { index });
            }
            validate_periods(&spec.ema_periods).map_err(|cause| Error::Periods { index, cause })?;
        }
        Ok(Self {
            revision: config_revision,
            validator: Source::parse("m1").expect("domain's normalized minute source"),
            frames: specs.into_iter().map(Frame::new).collect(),
            published: None,
        })
    }

    pub fn frame_id(&self, name: &str) -> Option<FrameId> {
        self.frames
            .iter()
            .position(|f| f.name == name)
            .map(|slot| FrameId {
                revision: self.revision,
                slot,
            })
    }

    pub fn latest(&self) -> Option<Publication<'_>> {
        self.published.map(|step| Publication {
            step,
            barrier: self,
        })
    }

    /// `due` is the caller's sealed list of frames due for this step, in
    /// activation order. Every listed frame needs exactly one disposition.
    /// A frame with no due close is omitted; an overdue frame that missed
    /// the deadline is listed with `AwaitingClose`. This barrier is not a
    /// calendar and cannot discover due frames on its own.
    ///
    /// Advance the controlled step only after all inputs validate. History
    /// made available during this step may have older event times than other
    /// frames, but cannot go backwards within the same frame.
    pub fn commit(
        &mut self,
        step: Step,
        due: &[FrameId],
        updates: &[Update<'_>],
    ) -> Result<Publication<'_>, Error> {
        self.check_generation(step.cursor.config_revision)?;
        if let Some(last) = self.published {
            if step.as_of <= last.as_of {
                return Err(Error::StepNotAscending);
            }
            if step.cursor.seq < last.cursor.seq {
                return Err(Error::CursorRegressed);
            }
        }
        for index in 0..due.len().max(updates.len()) {
            let expected = due.get(index).copied();
            let actual = updates.get(index).map(|update| update.frame);
            if expected != actual {
                return Err(Error::DueMismatch {
                    index,
                    expected,
                    actual,
                });
            }
        }
        let mut previous = None;
        for update in updates {
            let id = update.frame;
            self.check_generation(id.revision)?;
            let frame = self.frames.get(id.slot).ok_or(Error::UnknownFrame(id))?;
            if previous.is_some_and(|earlier| id <= earlier) {
                return Err(Error::UpdateOrder(id));
            }
            previous = Some(id);
            if let Disposition::Confirmed(candles) = update.disposition {
                self.validate_candles(step, id, frame, candles)?;
            }
        }
        for update in updates {
            let frame = &mut self.frames[update.frame.slot];
            match update.disposition {
                Disposition::AwaitingClose => frame.awaiting_close = true,
                Disposition::Confirmed(candles) => frame.apply(candles),
            }
        }
        self.published = Some(step);
        Ok(Publication {
            step,
            barrier: self,
        })
    }

    fn check_generation(&self, actual: u64) -> Result<(), Error> {
        if actual != self.revision {
            return Err(Error::Generation {
                expected: self.revision,
                actual,
            });
        }
        Ok(())
    }

    fn validate_candles(
        &self,
        step: Step,
        id: FrameId,
        frame: &Frame,
        candles: &[Candle<'_>],
    ) -> Result<(), Error> {
        if candles.is_empty() {
            return Err(Error::EmptyCloseBatch(id));
        }
        let count = u64::try_from(candles.len()).map_err(|_| Error::CountOverflow(id))?;
        frame
            .count
            .checked_add(count)
            .ok_or(Error::CountOverflow(id))?;
        let mut previous = frame.latest.as_ref().map(Stamp::from);
        for (index, candle) in candles.iter().copied().enumerate() {
            let stamp = Stamp::from(candle);
            let validation = if candle.timeframe.id() != frame.timeframe.id() {
                Err(CandleError::WrongTimeframe)
            } else if candle.finality != Finality::Final {
                Err(CandleError::NotConfirmed)
            } else if candle.event_at > candle.available_at || candle.available_at > step.as_of {
                Err(CandleError::InvalidAvailability)
            } else if self
                .published
                .is_some_and(|p| candle.available_at <= p.as_of)
            {
                Err(CandleError::BeforePublishedCut)
            } else if candle.source_seq == 0
                || candle.source_seq > step.cursor.seq
                || previous.is_some_and(|p| p.source_seq > stamp.source_seq)
            {
                Err(CandleError::InvalidCursor)
            } else if previous.is_some_and(|p| {
                p.stamp >= stamp.stamp
                    || p.event_at >= stamp.event_at
                    || p.available_at > stamp.available_at
            }) {
                Err(CandleError::NonAscendingBar)
            } else {
                self.validator
                    .validate(std::slice::from_ref(candle.bar))
                    .map_err(CandleError::InvalidBar)
                    .and_then(|()| {
                        if frame.timeframe.bucket_start(candle.bar.minute) != candle.bar.minute {
                            Err(CandleError::MisalignedBar)
                        } else {
                            Ok(())
                        }
                    })
            };
            validation.map_err(|cause| Error::InvalidCandle {
                frame: id,
                index,
                cause,
            })?;
            previous = Some(stamp);
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Frame {
    name: String,
    timeframe: Timeframe,
    required: u64,
    count: u64,
    ema: Vec<Ema>,
    values: Vec<EmaValue>,
    latest: Option<Latest>,
    awaiting_close: bool,
}

#[derive(Debug)]
struct Latest {
    bar: TimedBar,
    event_at: i64,
    available_at: i64,
    source_seq: u64,
    change_pct: Option<f64>,
}

#[derive(Clone, Copy)]
struct Stamp<'a> {
    stamp: (&'a str, i32),
    event_at: i64,
    available_at: i64,
    source_seq: u64,
}

impl<'a> From<Candle<'a>> for Stamp<'a> {
    fn from(candle: Candle<'a>) -> Self {
        Self {
            stamp: stamp(candle.bar),
            event_at: candle.event_at,
            available_at: candle.available_at,
            source_seq: candle.source_seq,
        }
    }
}

impl<'a> From<&'a Latest> for Stamp<'a> {
    fn from(latest: &'a Latest) -> Self {
        Self {
            stamp: stamp(&latest.bar),
            event_at: latest.event_at,
            available_at: latest.available_at,
            source_seq: latest.source_seq,
        }
    }
}

fn stamp(bar: &TimedBar) -> (&str, i32) {
    (&bar.bar.date, bar.minute)
}

impl Frame {
    fn new(spec: FrameSpec) -> Self {
        let required = spec.ema_periods.iter().max().copied().unwrap_or_default() as u64;
        let ema = spec
            .ema_periods
            .iter()
            .map(|&period| Ema::new(period as usize))
            .collect();
        let values = spec
            .ema_periods
            .into_iter()
            .map(|period| EmaValue {
                period,
                value: None,
            })
            .collect();
        Self {
            name: spec.name,
            timeframe: spec.timeframe,
            required,
            count: 0,
            ema,
            values,
            latest: None,
            awaiting_close: false,
        }
    }

    fn apply(&mut self, candles: &[Candle<'_>]) {
        let mut previous = self.latest.as_ref().map(|latest| latest.bar.bar.close);
        let mut delta = None;
        for candle in candles {
            let close = candle.bar.bar.close;
            for (ema, value) in self.ema.iter_mut().zip(&mut self.values) {
                value.value = ema.update(close);
            }
            delta = change(&mut previous, close);
            self.count += 1;
        }
        let candle = candles[candles.len() - 1];
        if let Some(latest) = self.latest.as_mut() {
            latest.bar.clone_from(candle.bar);
            latest.event_at = candle.event_at;
            latest.available_at = candle.available_at;
            latest.source_seq = candle.source_seq;
            latest.change_pct = delta;
        } else {
            self.latest = Some(Latest {
                bar: candle.bar.clone(),
                event_at: candle.event_at,
                available_at: candle.available_at,
                source_seq: candle.source_seq,
                change_pct: delta,
            });
        }
        self.awaiting_close = false;
    }

    fn view(&self, id: FrameId, now: i64) -> FrameSnapshot<'_> {
        let status = self.latest.as_ref().map_or(Status::NotYetReady, |sample| {
            let latest = FrameValue {
                bar: &sample.bar,
                as_of: sample.event_at,
                available_at: sample.available_at,
                age: now.abs_diff(sample.event_at),
                source_seq: sample.source_seq,
                bar_count: self.count,
                change_pct: sample.change_pct,
                ema: &self.values,
            };
            if self.count < self.required {
                Status::Warmup {
                    remaining: self.required - self.count,
                    latest,
                }
            } else {
                Status::Ready(latest)
            }
        });
        FrameSnapshot {
            id,
            name: &self.name,
            timeframe: self.timeframe.id(),
            awaiting_close: self.awaiting_close,
            status,
        }
    }
}

use crate::crossing::{close_vs_ema, CrossingDirection};
use crate::{percent_move, MultiscalePoint, Series};
use std::cmp::Ordering::{Greater, Less};

pub const LOOKBACK: usize = 20;
pub const EVENT_BARS: usize = 20;

#[derive(Debug, PartialEq)]
pub struct ReviewedSeries {
    pub series: Series,
    pub brief: Option<Brief>,
}

#[derive(Debug, PartialEq)]
pub struct Brief {
    pub bias: Bias,
    pub upper: i64,
    pub lower: i64,
    pub position: RangePosition,
    pub events: Vec<Observation>,
    /// Signed percentage move from the latest close to the upper boundary.
    pub upper_move_pct: f64,
    /// Signed percentage move from the latest close to the lower boundary.
    pub lower_move_pct: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bias {
    Up,
    Down,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangePosition {
    Above,
    Below,
    Inside,
}

#[derive(Debug, PartialEq)]
pub struct Observation {
    /// Zero-based index in the retained series, not the input.
    pub index: usize,
    pub kind: ObservationKind,
    /// Scaled price for crosses and breaks; a volume ratio otherwise.
    pub reference: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationKind {
    CrossUp,
    CrossDown,
    BreakHigh,
    BreakLow,
    Volume,
}

/// Inputs for a decision on the next candle, in original scaled units.
pub struct PriorWindow {
    pub upper: i64,
    pub lower: i64,
    pub volume_sum: i128,
}

impl Series {
    /// `prior` receives the last *included* index and exactly LOOKBACK observations.
    /// The current bar is never part of its reference channel.
    pub fn review(
        self,
        periods: &[i32],
        prior: impl Fn(usize, &[MultiscalePoint]) -> PriorWindow,
    ) -> ReviewedSeries {
        let slots = periods
            .iter()
            .position(|&p| p == 21)
            .zip(periods.iter().position(|&p| p == 50));
        let brief = slots.and_then(|(fast, slow)| summarize(&self.points, fast, slow, prior));
        ReviewedSeries {
            series: self,
            brief,
        }
    }
}

fn summarize(
    points: &[MultiscalePoint],
    fast: usize,
    slow: usize,
    prior: impl Fn(usize, &[MultiscalePoint]) -> PriorWindow,
) -> Option<Brief> {
    let latest = points.last()?;
    let close = latest.bar.bar.close;
    let (ema21, ema50) = (latest.ema[fast]?, latest.ema[slow]?);
    let bias = match close_vs_ema(close, ema21) {
        Greater if ema21 > ema50 => Bias::Up,
        Less if ema21 < ema50 => Bias::Down,
        _ => Bias::Mixed,
    };

    let mut windows = points
        .windows(LOOKBACK + 1)
        .enumerate()
        .rev()
        .take(EVENT_BARS)
        .map(|(start, window)| {
            let index = start + LOOKBACK;
            Window::new(index, window, prior(index - 1, &window[..LOOKBACK]))
        });
    let newest = windows.next()?;
    let mut brief = Brief {
        bias,
        upper: newest.upper,
        lower: newest.lower,
        position: newest.position,
        events: Vec::new(),
        upper_move_pct: percent_move(close, newest.upper),
        lower_move_pct: percent_move(close, newest.lower),
    };
    for window in std::iter::once(newest).chain(windows) {
        window.observe(fast, &mut brief.events);
    }
    Some(brief)
}

struct Window<'a> {
    index: usize,
    current: &'a MultiscalePoint,
    previous: &'a MultiscalePoint,
    upper: i64,
    lower: i64,
    position: RangePosition,
    volume_sum: i128,
}

impl<'a> Window<'a> {
    fn new(index: usize, points: &'a [MultiscalePoint], prior: PriorWindow) -> Self {
        let current = &points[LOOKBACK];
        let PriorWindow {
            upper,
            lower,
            volume_sum,
        } = prior;
        let close = current.bar.bar.close;
        let position = if close > upper {
            RangePosition::Above
        } else if close < lower {
            RangePosition::Below
        } else {
            RangePosition::Inside
        };
        Self {
            index,
            current,
            previous: &points[LOOKBACK - 1],
            upper,
            lower,
            position,
            volume_sum,
        }
    }

    fn observe(&self, fast: usize, events: &mut Vec<Observation>) {
        let mut push = |kind, reference| {
            events.push(Observation {
                index: self.index,
                kind,
                reference,
            });
        };
        let bar = &self.current.bar.bar;
        if let Some((previous, current)) = self.previous.ema[fast].zip(self.current.ema[fast]) {
            match CrossingDirection::between(
                close_vs_ema(self.previous.bar.bar.close, previous),
                close_vs_ema(bar.close, current),
            ) {
                Some(CrossingDirection::Up) => push(ObservationKind::CrossUp, current),
                Some(CrossingDirection::Down) => push(ObservationKind::CrossDown, current),
                None => {}
            }
        }
        match self.position {
            RangePosition::Above => push(ObservationKind::BreakHigh, self.upper as f64),
            RangePosition::Below => push(ObservationKind::BreakLow, self.lower as f64),
            RangePosition::Inside => {}
        }
        // Cross-multiply the exact 3/2 threshold before rounding the observed ratio.
        let scaled_volume = i128::from(bar.volume) * LOOKBACK as i128;
        if self.volume_sum > 0 && 2 * scaled_volume >= 3 * self.volume_sum {
            push(
                ObservationKind::Volume,
                scaled_volume as f64 / self.volume_sum as f64,
            );
        }
    }
}

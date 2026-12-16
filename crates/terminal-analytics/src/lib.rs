//! Portable analytics over normalized inputs. No clocks, providers or persistence.

pub mod events;
pub mod ferro;
pub mod group;
pub mod macro_context;
pub mod positioning;
pub mod positioning_graph;
pub mod risk;
pub mod shock;
mod structure;

use std::fmt;
use terminal_application::Ema;
use terminal_domain::multiscale::{MultiscaleError, Source, TimedBar, MAX_PERIOD};

pub use structure::{
    confirmed_impulse, fibonacci_price, Breakout, FibLevel, Pivot, PivotKind, Regime, Structure,
    Zone, ZoneReaction,
};

pub const NUMERICAL_CONTRACT: &str = "terminal.context.ferrochart-0.8.0.v2";
pub const DEFAULT_EMA: &[usize] = &[9, 21, 50, 100, 200];
const MAX_EMAS: usize = 16;

#[derive(Debug)]
pub enum Error {
    Bars(MultiscaleError),
    Invalid(&'static str),
    Numerical(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bars(err) => err.fmt(f),
            Self::Invalid(why) => write!(f, "invalid analytics input: {why}"),
            Self::Numerical(why) => write!(f, "invalid numerical result: {why}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bars(err) => Some(err),
            _ => None,
        }
    }
}

/// A bar with finalization time provided by the caller, in the same integer
/// time units as the query. A TimedBar stamp alone is not a finalization time.
#[derive(Debug, Clone, Copy)]
pub struct Finalized<'a> {
    pub bar: &'a TimedBar,
    pub available_at: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Settings<'a> {
    pub ema_periods: &'a [usize],
    pub indicator_period: usize,
    /// Strict extrema with this many bars before and after each pivot.
    pub pivot_radius: usize,
    /// Absolute half-width of analytical price zones, in scaled price units.
    pub zone_half_width: i64,
}

impl Default for Settings<'_> {
    fn default() -> Self {
        Self {
            ema_periods: DEFAULT_EMA,
            indicator_period: 14,
            pivot_radius: 2,
            zone_half_width: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Context {
    pub bar_count: usize,
    pub candle: Option<CandleFacts>,
    /// FerroChart ATR in scaled price units (first true range needs two bars).
    pub atr: Option<f64>,
    /// FerroChart RSI on 0..=100. A fully flat warm window has RSI 50.
    pub rsi: Option<f64>,
    pub adx: Option<Adx>,
    pub ema: Vec<EmaContext>,
    /// Max minus min over all configured ready EMAs, in scaled units.
    pub ema_spread: Option<f64>,
    pub ema_spread_change: Option<f64>,
    pub structure: Structure,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CandleFacts {
    pub body: i64,
    pub range: i64,
    pub close_location: Option<f64>,
    pub close_to_close: Option<f64>,
    pub volume: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Adx {
    /// ADX and directional indices in fractions (0..=1), not percentages.
    pub value: f64,
    pub plus_di: f64,
    pub minus_di: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmaContext {
    pub period: usize,
    pub value: Option<f64>,
    pub close_distance: Option<f64>,
    /// EMA change relative to the preceding EMA, in fraction per bar.
    pub relative_slope: Option<f64>,
}

/// Reviews a single series of already-confirmed bars in time order.
pub fn review(bars: &[TimedBar]) -> Result<Context, Error> {
    review_with(bars, Settings::default())
}

/// Use when explicit finalization times are available. Earlier unknown bars
/// cannot be skipped when building a prefix. Corrections need a new snapshot.
pub fn review_as_of(
    bars: &[Finalized<'_>],
    as_of: i64,
    settings: Settings<'_>,
) -> Result<Context, Error> {
    if bars
        .windows(2)
        .any(|w| w[0].available_at > w[1].available_at)
    {
        return Err(Error::Invalid("finalization times must be nondecreasing"));
    }
    let prefix: Vec<_> = bars
        .iter()
        .take_while(|bar| bar.available_at <= as_of)
        .map(|bar| bar.bar.clone())
        .collect();
    review_with(&prefix, settings)
}

pub fn validate_bars(bars: &[TimedBar]) -> Result<(), Error> {
    Source::parse("m1")
        .and_then(|source| source.validate(bars))
        .map_err(Error::Bars)
}

pub fn review_with(bars: &[TimedBar], settings: Settings<'_>) -> Result<Context, Error> {
    validate_bars(bars)?;
    let Settings {
        ema_periods,
        indicator_period: period,
        pivot_radius,
        zone_half_width,
    } = settings;
    let max = MAX_PERIOD as usize;
    if !(2..=max).contains(&period)
        || !(1..=max).contains(&pivot_radius)
        || zone_half_width < 0
        || ema_periods.len() > MAX_EMAS
        || ema_periods
            .iter()
            .enumerate()
            .any(|(i, p)| !(1..=max).contains(p) || ema_periods[..i].contains(p))
    {
        return Err(Error::Invalid(
            "periods or zone width are outside the contract",
        ));
    }
    let mut study = ferro::Studies::new(bars.iter())?;
    let (atr, rsi, adx) = ferro::oscillators(&mut study, period)?;
    let mut states: Vec<_> = ema_periods.iter().map(|&p| Ema::new(p)).collect();
    let mut ema: Vec<_> = ema_periods
        .iter()
        .map(|&period| EmaContext {
            period,
            value: None,
            close_distance: None,
            relative_slope: None,
        })
        .collect();
    let candle = bars.last().map(|row| {
        let b = &row.bar;
        let range = b.high - b.low;
        let previous = bars.iter().rev().nth(1).map(|p| p.bar.close);
        CandleFacts {
            body: b.close - b.open,
            range,
            close_location: (range > 0).then(|| (b.close - b.low) as f64 / range as f64),
            close_to_close: previous.map(|p| (b.close - p) as f64 / p as f64),
            volume: b.volume,
        }
    });
    let (mut ema_spread, mut ema_spread_change) = (None, None);
    for row in bars {
        let b = &row.bar;
        for (item, state) in ema.iter_mut().zip(&mut states) {
            let next = state.update(b.close);
            item.relative_slope = next.zip(item.value).map(|(n, p)| (n - p) / p);
            item.close_distance = next.map(|n| b.close as f64 - n);
            item.value = next;
        }
        let next_spread = spread(ema.iter().map(|item| item.value));
        ema_spread_change = next_spread.zip(ema_spread).map(|(n, p)| n - p);
        ema_spread = next_spread;
    }
    let structure = structure::review(study, bars, pivot_radius, zone_half_width, &ema)?;
    Ok(Context {
        bar_count: bars.len(),
        candle,
        atr,
        rsi,
        adx,
        ema,
        ema_spread,
        ema_spread_change,
        structure,
    })
}

/// Max minus min for at least two finite, present values, if the result is finite.
pub fn spread(values: impl IntoIterator<Item = Option<f64>>) -> Option<f64> {
    let mut count = 0usize;
    let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
    for value in values {
        let value = value.filter(|value| value.is_finite())?;
        count = count.saturating_add(1);
        min = min.min(value);
        max = max.max(value);
    }
    let width = max - min;
    (count >= 2 && width.is_finite()).then_some(width)
}

#[cfg(test)]
mod spread_tests {
    use super::spread;

    #[test]
    fn requires_at_least_two_present_finite_values_and_a_finite_result() {
        assert_eq!(spread([]), None);
        assert_eq!(spread([Some(1.0)]), None);
        assert_eq!(spread([Some(1.0), None]), None);
        assert_eq!(spread([None, Some(1.0)]), None);
        assert_eq!(spread([Some(1.0), Some(2.0), None]), None);
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(spread([Some(value), Some(1.0)]), None);
            assert_eq!(spread([Some(1.0), Some(value)]), None);
            assert_eq!(spread([Some(1.0), Some(2.0), Some(value)]), None);
        }
        assert_eq!(spread([Some(-f64::MAX), Some(f64::MAX)]), None);
        assert_eq!(spread([Some(f64::MAX), Some(-f64::MAX)]), None);
    }

    #[test]
    fn computes_order_independent_width_for_two_or_more_values() {
        assert_eq!(spread([Some(3.0), Some(1.0)]), Some(2.0));
        assert_eq!(spread([Some(1.0), Some(3.0)]), Some(2.0));
        assert_eq!(spread([Some(2.0), Some(-1.0), Some(4.0)]), Some(5.0));
        assert_eq!(spread([Some(4.0), Some(4.0)]), Some(0.0));
        assert_eq!(spread([Some(0.0), Some(f64::MAX)]), Some(f64::MAX));
    }
}

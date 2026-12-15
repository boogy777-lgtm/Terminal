//! Portable analytics over normalized inputs. No clocks, providers or persistence.

pub mod events;
pub mod macro_context;
pub mod positioning;
pub mod positioning_graph;
pub mod risk;
pub mod shock;
mod structure;

use std::fmt;
use terminal_application::Ema;
use terminal_domain::multiscale::{MultiscaleError, Source, TimedBar, MAX_PERIOD};
use yata::core::{IndicatorConfig, IndicatorInstance};
use yata::helpers::MA;
use yata::indicators::AverageDirectionalIndex;

pub use structure::{
    confirmed_impulse, fibonacci_price, Breakout, FibLevel, Pivot, PivotKind, Regime, Structure,
    Zone, ZoneReaction,
};

pub const NUMERICAL_CONTRACT: &str = "terminal.context.v1";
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
    /// Wilder ATR in normalized (scaled) price units.
    pub atr: Option<f64>,
    /// Wilder RSI on 0..=100. A fully flat warm window has RSI 50.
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
    let config = AverageDirectionalIndex {
        method1: MA::RMA(period as u32),
        method2: MA::RMA(period as u32),
        ..AverageDirectionalIndex::default()
    };
    let origin = bars.first().map_or(0, |row| row.bar.close);
    let mut adx_instance = bars
        .first()
        .map(|row| config.init(&sample(row, origin)))
        .transpose()
        .map_err(|_| Error::Numerical("ADX initialization"))?;
    let mut atr = Wilder::new(period);
    let mut gains = Wilder::new(period);
    let mut losses = Wilder::new(period);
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
    let (mut previous, mut candle, mut adx) = (None::<i64>, None, None);
    let (mut ema_spread, mut ema_spread_change) = (None, None);
    for (i, row) in bars.iter().enumerate() {
        let b = &row.bar;
        let range = b.high - b.low;
        let delta = previous.map(|p| b.close - p);
        candle = Some(CandleFacts {
            body: b.close - b.open,
            range,
            close_location: (range > 0).then(|| (b.close - b.low) as f64 / range as f64),
            close_to_close: delta.zip(previous).map(|(d, p)| d as f64 / p as f64),
            volume: b.volume,
        });
        let tr = previous.map_or(range, |p| b.high.max(p) - b.low.min(p));
        atr.push(tr as f64);
        if let Some(d) = delta {
            gains.push(d.max(0) as f64);
            losses.push((-d).max(0) as f64);
        }
        previous = Some(b.close);
        if let Some(state) = adx_instance.as_mut().filter(|_| i > 0) {
            let result = state.next(&sample(row, origin));
            if i + 1 >= 2 * period {
                let [value, plus_di, minus_di] =
                    [result.value(0), result.value(1), result.value(2)];
                if [value, plus_di, minus_di]
                    .iter()
                    .any(|v| !v.is_finite() || !(-1e-12..=1.0 + 1e-12).contains(v))
                {
                    return Err(Error::Numerical("ADX or DI outside fractional scale"));
                }
                adx = Some(Adx {
                    value: value.clamp(0.0, 1.0),
                    plus_di: plus_di.clamp(0.0, 1.0),
                    minus_di: minus_di.clamp(0.0, 1.0),
                });
            }
        }
        for (item, state) in ema.iter_mut().zip(&mut states) {
            let next = state.update(b.close);
            item.relative_slope = next.zip(item.value).map(|(n, p)| (n - p) / p);
            item.close_distance = next.map(|n| b.close as f64 - n);
            item.value = next;
        }
        let next_spread = spread(&ema);
        ema_spread_change = next_spread.zip(ema_spread).map(|(n, p)| n - p);
        ema_spread = next_spread;
    }
    let rsi = gains.value.zip(losses.value).map(|(up, down)| {
        if up + down == 0.0 {
            50.0
        } else {
            100.0 * (up / (up + down))
        }
    });
    let structure = structure::review(bars, pivot_radius, zone_half_width, &ema);
    Ok(Context {
        bar_count: bars.len(),
        candle,
        atr: atr.value,
        rsi,
        adx,
        ema,
        ema_spread,
        ema_spread_change,
        structure,
    })
}

fn spread(ema: &[EmaContext]) -> Option<f64> {
    if ema.len() < 2 {
        return None;
    }
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for e in ema {
        let value = e.value?;
        min = min.min(value);
        max = max.max(value);
    }
    Some(max - min)
}

fn sample(row: &TimedBar, origin: i64) -> (f64, f64, f64, f64, f64) {
    let b = &row.bar;
    // Rebase before conversion to retain small movements near a large anchor.
    (
        (b.open - origin) as f64,
        (b.high - origin) as f64,
        (b.low - origin) as f64,
        (b.close - origin) as f64,
        b.volume as f64,
    )
}

struct Wilder {
    period: usize,
    count: usize,
    sum: f64,
    value: Option<f64>,
}

impl Wilder {
    fn new(period: usize) -> Self {
        Self {
            period,
            count: 0,
            sum: 0.0,
            value: None,
        }
    }

    fn push(&mut self, input: f64) {
        if let Some(prev) = self.value {
            self.value = Some(prev + (input - prev) / self.period as f64);
        } else {
            self.sum += input;
            self.count += 1;
            if self.count == self.period {
                self.value = Some(self.sum / self.period as f64);
            }
        }
    }
}

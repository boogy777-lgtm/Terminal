use terminal_domain::{validate_daily_bars, Bar, SeriesError};
pub mod archive;
pub mod crossing;
pub mod fixture;
pub mod frames;
pub mod journal;
pub mod navigation;
pub mod snapshot;

mod multiscale;
pub use multiscale::{aggregate, analyze_v2, MultiscalePoint, Series};
mod review;
pub use review::{
    Bias, Brief, Observation, ObservationKind, PriorWindow, RangePosition, ReviewedSeries,
    EVENT_BARS, LOOKBACK,
};

#[derive(Debug, PartialEq)]
pub struct Point {
    pub bar: Bar,
    /// Like the bar's prices, these are in units of 1/10,000 RUB.
    pub ema20: Option<f64>,
    pub ema50: Option<f64>,
    /// Percent versus the previous supplied close; absent on the first bar.
    pub change_pct: Option<f64>,
}

/// Replays exactly the supplied window, without state from earlier calls.
///
/// EMA(N) is absent for the first N-1 bars, seeded on bar N by the mean
/// of the first N closes, then updated with alpha = 2/(N+1).
pub fn analyze(bars: Vec<Bar>) -> Result<Vec<Point>, SeriesError> {
    validate_daily_bars(&bars)?;

    let mut ema20 = Ema::new(20);
    let mut ema50 = Ema::new(50);
    let mut previous_close = None;
    let mut points = Vec::with_capacity(bars.len());
    for bar in bars {
        let close = bar.close;
        let change_pct = change(&mut previous_close, close);
        points.push(Point {
            ema20: ema20.update(close),
            ema50: ema50.update(close),
            bar,
            change_pct,
        });
    }
    Ok(points)
}

fn change(previous_close: &mut Option<i64>, close: i64) -> Option<f64> {
    previous_close
        .replace(close)
        .map(|previous| percent_move(previous, close))
}

fn percent_move(from: i64, to: i64) -> f64 {
    // Validated positive prices give a nonzero denominator and a difference
    // that fits in i64. Subtract first to preserve small moves at large prices.
    (to - from) as f64 / from as f64 * 100.0
}

// ferrochart-indicators 0.8.0, src/kernel.rs:149–221, byte-for-byte, Apache-2.0.
// Smooth is private upstream. Its Copy state allows transactional graph steps
// without allocating a Chart or retaining the stream. See vendor/README.md.
#[path = "vendor/ferrochart_smooth.rs"]
#[rustfmt::skip]
#[allow(dead_code)]
mod ferrochart_smooth;

/// Streaming projection of FerroChart's SMA-seeded EMA.
#[derive(Debug, Clone, Copy)]
pub struct Ema(ferrochart_smooth::Smooth);

impl Ema {
    /// Callers must validate the configured period before preparing the plan.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "EMA requires a positive period");
        Self(ferrochart_smooth::Smooth::ema(period))
    }

    pub fn update(&mut self, close: i64) -> Option<f64> {
        // A rounded zero after catastrophic cancellation isn't a market price.
        self.update_scalar(close as f64).filter(|&value| value > 0.)
    }

    /// Signed scalar inputs use the same kernel and preserve zero as a result.
    pub fn update_scalar(&mut self, value: f64) -> Option<f64> {
        if !value.is_finite() {
            return None;
        }
        let current = self.0.peek(value);
        self.0.push(value);
        current.is_finite().then_some(current)
    }
}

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
    analyze_reviewed_v1, Bias, Brief, Observation, ObservationKind, RangePosition, ReviewedSeries,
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

/// Streaming and replay share the same scale, arithmetic and SMA seed.
#[derive(Debug, Clone, Copy)]
pub struct Ema {
    period: usize,
    alpha: f64,
    seed_count: usize,
    seed_sum: i128,
    value: Option<f64>,
}

impl Ema {
    /// Callers must validate the configured period before preparing the plan.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "EMA requires a positive period");
        Self {
            period,
            alpha: 2.0 / (period as f64 + 1.0),
            seed_count: 0,
            seed_sum: 0,
            value: None,
        }
    }

    pub fn update(&mut self, close: i64) -> Option<f64> {
        if self.period == 1 {
            // Alpha is exactly one: the previous value must cancel even when
            // the two closes are too far apart for floating-point subtraction.
            return Some(close as f64);
        }
        if let Some(previous) = self.value {
            self.value = Some(previous + self.alpha * (close as f64 - previous));
        } else {
            self.seed_count += 1;
            self.seed_sum += i128::from(close);
            if self.seed_count == self.period {
                self.value = Some(self.seed_sum as f64 / self.period as f64);
            }
        }
        self.value
    }
}

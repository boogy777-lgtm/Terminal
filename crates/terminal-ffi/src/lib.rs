use std::fmt;
use terminal_application::{MultiscalePoint, ReviewedSeries};
use terminal_domain::multiscale::{check_input_count, MultiscaleError, TimedBar};
use terminal_domain::{check_bar_count, Bar, SeriesError};

uniffi::setup_scaffolding!();

mod admission;
mod alerts;
mod chart;
mod owner_feed;
mod positioning;
mod review;
mod snapshot;
mod subscriptions;
mod workspace;
pub use admission::*;
pub use alerts::*;
pub use chart::*;
pub use owner_feed::*;
pub use positioning::*;
pub use review::{
    analyze_reviewed_v1, BiasV1, BriefV1, ObservationKindV1, ObservationV1, RangePositionV1,
    ReviewedSeriesV1,
};
pub use snapshot::{
    decode_snapshot_v1, encode_snapshot_v1, RemoteSnapshotV1, SnapshotBindingV1, SnapshotQualityV1,
    SnapshotReadingReasonV1, SnapshotReadingV1, SnapshotV1Error,
};
pub use subscriptions::{
    ReviewBatchV1, ReviewFacadeV1, ReviewJobV1, ReviewLimitsV1, ReviewSubscriptionErrorV1,
    ReviewSubscriptionV1, ReviewUpdateV1,
};
pub use workspace::*;

/// The deterministic shared review fixture used by client parity tests.
#[uniffi::export]
pub fn parity_fixture_v1() -> Result<Vec<ReviewedSeriesV1>, AnalyzeV2Error> {
    let bars = terminal_application::fixture::daily(1, 260);
    Ok(
        terminal_runtime::analyze_reviewed_v1("d1", &bars, &[9, 21, 50, 100, 200])?
            .into_iter()
            .map(ReviewedSeriesV1::from)
            .collect(),
    )
}

impl From<ReviewedSeries> for ReviewedSeriesV1 {
    fn from(reviewed: ReviewedSeries) -> Self {
        Self {
            timeframe: reviewed.series.timeframe.into(),
            points: reviewed
                .series
                .points
                .into_iter()
                .map(PointV2::from)
                .collect(),
            brief: reviewed.brief.map(BriefV1::from),
        }
    }
}

/// Daily OHLCV. Date is YYYY-MM-DD; price units are 1/10,000 RUB.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BarV1 {
    pub date: String,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: i64,
}

#[derive(Debug, PartialEq, uniffi::Record)]
pub struct PointV1 {
    pub bar: BarV1,
    /// EMA in scaled price units (1/10,000 RUB); absent before bar 20.
    pub ema20: Option<f64>,
    /// EMA in scaled price units (1/10,000 RUB); absent before bar 50.
    pub ema50: Option<f64>,
    /// Percent versus the previous supplied close; absent on the first bar.
    pub change_pct: Option<f64>,
}

/// Indices are zero-based. The first failing row is reported.
#[derive(Debug, PartialEq, Eq, uniffi::Error)]
pub enum AnalyzeError {
    TooManyBars { count: u64, limit: u32 },
    InvalidDate { index: u32 },
    DatesNotAscending { index: u32 },
    NonPositivePrice { index: u32 },
    InconsistentOhlc { index: u32 },
    NegativeVolume { index: u32 },
}

impl fmt::Display for AnalyzeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for AnalyzeError {}

/// Replays up to 600 daily bars in strictly increasing date order.
///
/// EMA(N) starts with the mean of the first N closes on the Nth bar.
/// Empty input returns an empty list; invalid input fails the whole batch.
#[uniffi::export]
pub fn analyze_v1(bars: Vec<BarV1>) -> Result<Vec<PointV1>, AnalyzeError> {
    // Check before allocating a second input buffer for the domain records.
    check_bar_count(bars.len())?;
    let points = terminal_application::analyze(bars.into_iter().map(Bar::from).collect())?;
    Ok(points
        .into_iter()
        .map(|point| PointV1 {
            bar: point.bar.into(),
            ema20: point.ema20,
            ema50: point.ema50,
            change_pct: point.change_pct,
        })
        .collect())
}

impl From<BarV1> for Bar {
    fn from(bar: BarV1) -> Self {
        Self {
            date: bar.date,
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            volume: bar.volume,
        }
    }
}

impl From<Bar> for BarV1 {
    fn from(bar: Bar) -> Self {
        Self {
            date: bar.date,
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            volume: bar.volume,
        }
    }
}

impl From<SeriesError> for AnalyzeError {
    fn from(error: SeriesError) -> Self {
        match error {
            SeriesError::TooManyBars { count, limit } => Self::TooManyBars { count, limit },
            SeriesError::InvalidDate { index } => Self::InvalidDate { index },
            SeriesError::DatesNotAscending { index } => Self::DatesNotAscending { index },
            SeriesError::NonPositivePrice { index } => Self::NonPositivePrice { index },
            SeriesError::InconsistentOhlc { index } => Self::InconsistentOhlc { index },
            SeriesError::NegativeVolume { index } => Self::NegativeVolume { index },
        }
    }
}

/// OHLCV in 1/10,000 RUB price units, with a Moscow-local YYYY-MM-DD date
/// and minute of day (0..=1439).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BarV2 {
    pub date: String,
    pub minute: i32,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: i64,
}

#[derive(Debug, PartialEq, uniffi::Record)]
pub struct PointV2 {
    pub bar: BarV2,
    /// One value per requested period, in request order and scaled price units.
    /// Each value is absent until that EMA has enough target bars to seed.
    pub ema: Vec<Option<f64>>,
    /// Percent versus the previous target close, absent on the first replayed point.
    pub change_pct: Option<f64>,
}

#[derive(Debug, PartialEq, uniffi::Record)]
pub struct SeriesV2 {
    pub timeframe: String,
    pub points: Vec<PointV2>,
}

/// All indices are zero-based, relative to the input bars or periods.
#[derive(Debug, PartialEq, Eq, uniffi::Error)]
pub enum AnalyzeV2Error {
    TooManyBars {
        count: u64,
        limit: u32,
    },
    UnknownSource {
        source: String,
    },
    InvalidPeriodCount {
        count: u64,
        limit: u32,
    },
    InvalidPeriod {
        index: u32,
        period: i32,
    },
    DuplicatePeriod {
        index: u32,
        period: i32,
    },
    InvalidDate {
        index: u32,
    },
    InvalidMinute {
        index: u32,
        minute: i32,
    },
    MisalignedMinute {
        index: u32,
        minute: i32,
        alignment: i32,
    },
    TimestampsNotAscending {
        index: u32,
    },
    NonPositivePrice {
        index: u32,
    },
    InconsistentOhlc {
        index: u32,
    },
    NegativeVolume {
        index: u32,
    },
    VolumeOverflow {
        index: u32,
        timeframe: String,
    },
    Calculation,
}

impl From<terminal_runtime::ReviewError> for AnalyzeV2Error {
    fn from(error: terminal_runtime::ReviewError) -> Self {
        match error {
            terminal_runtime::ReviewError::Bars(error) => error.into(),
            _ => Self::Calculation,
        }
    }
}

impl fmt::Display for AnalyzeV2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for AnalyzeV2Error {}

/// Replays up to 16,384 bars from the caller's completed-date window in
/// strictly increasing timestamp order. Accepts 1..=16 unique periods, each
/// in 1..=4096. Returns up to 600 points per target after full-history replay.
#[uniffi::export]
pub fn analyze_v2(
    source: String,
    bars: Vec<BarV2>,
    periods: Vec<i32>,
) -> Result<Vec<SeriesV2>, AnalyzeV2Error> {
    let bars = checked_v2_bars(bars)?;
    Ok(terminal_application::analyze_v2(&source, &bars, &periods)?
        .into_iter()
        .map(|series| SeriesV2 {
            timeframe: series.timeframe.into(),
            points: series.points.into_iter().map(PointV2::from).collect(),
        })
        .collect())
}

fn checked_v2_bars(bars: Vec<BarV2>) -> Result<Vec<TimedBar>, AnalyzeV2Error> {
    // Check before allocating a second input buffer for the domain records.
    check_input_count(bars.len())?;
    Ok(bars.into_iter().map(TimedBar::from).collect())
}

impl From<MultiscalePoint> for PointV2 {
    fn from(point: MultiscalePoint) -> Self {
        Self {
            bar: point.bar.into(),
            ema: point.ema,
            change_pct: point.change_pct,
        }
    }
}

impl From<BarV2> for TimedBar {
    fn from(bar: BarV2) -> Self {
        Self {
            minute: bar.minute,
            bar: Bar {
                date: bar.date,
                open: bar.open,
                high: bar.high,
                low: bar.low,
                close: bar.close,
                volume: bar.volume,
            },
        }
    }
}

impl From<TimedBar> for BarV2 {
    fn from(TimedBar { bar, minute }: TimedBar) -> Self {
        Self {
            date: bar.date,
            minute,
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            volume: bar.volume,
        }
    }
}

impl From<SeriesError> for AnalyzeV2Error {
    fn from(error: SeriesError) -> Self {
        match error {
            SeriesError::TooManyBars { count, limit } => Self::TooManyBars { count, limit },
            SeriesError::InvalidDate { index } => Self::InvalidDate { index },
            SeriesError::DatesNotAscending { index } => Self::TimestampsNotAscending { index },
            SeriesError::NonPositivePrice { index } => Self::NonPositivePrice { index },
            SeriesError::InconsistentOhlc { index } => Self::InconsistentOhlc { index },
            SeriesError::NegativeVolume { index } => Self::NegativeVolume { index },
        }
    }
}

impl From<MultiscaleError> for AnalyzeV2Error {
    fn from(error: MultiscaleError) -> Self {
        match error {
            MultiscaleError::Bar(error) => error.into(),
            MultiscaleError::UnknownSource { source } => Self::UnknownSource { source },
            MultiscaleError::InvalidPeriodCount { count, limit } => {
                Self::InvalidPeriodCount { count, limit }
            }
            MultiscaleError::InvalidPeriod { index, period } => {
                Self::InvalidPeriod { index, period }
            }
            MultiscaleError::DuplicatePeriod { index, period } => {
                Self::DuplicatePeriod { index, period }
            }
            MultiscaleError::InvalidMinute { index, minute } => {
                Self::InvalidMinute { index, minute }
            }
            MultiscaleError::MisalignedMinute {
                index,
                minute,
                alignment,
            } => Self::MisalignedMinute {
                index,
                minute,
                alignment,
            },
            MultiscaleError::TimestampsNotAscending { index } => {
                Self::TimestampsNotAscending { index }
            }
            MultiscaleError::VolumeOverflow { index, timeframe } => Self::VolumeOverflow {
                index,
                timeframe: timeframe.into(),
            },
        }
    }
}

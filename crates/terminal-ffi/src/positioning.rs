//! UniFFI boundary for the portable positioning report.
use terminal_runtime::positioning as runtime;

#[derive(Clone, Debug, uniffi::Record)]
pub struct PositionRowV1 {
    pub family: String,
    pub physical: bool,
    pub session: i64,
    pub sequence: i64,
    pub traded_at: i64,
    pub published_at: i64,
    pub session_date: Option<String>,
    pub received_at: i64,
    pub net: i64,
    pub long_contracts: i64,
    pub signed_short: i64,
    pub long_persons: i64,
    pub short_persons: i64,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PositionSideV1 {
    pub long_contracts: i64,
    pub short_contracts: i64,
    pub long_persons: i64,
    pub short_persons: i64,
    pub net: i64,
    pub delta: Option<i64>,
    pub imbalance: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PositionPointV1 {
    pub traded_at: i64,
    pub available_at: i64,
    pub session_date: String,
    pub gap_before: bool,
    pub physical: PositionSideV1,
    pub legal: PositionSideV1,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PositionSeriesV1 {
    pub family: String,
    pub points: Vec<PositionPointV1>,
    pub missing: i32,
    pub stale: bool,
}

#[derive(Debug, uniffi::Error)]
pub enum PositionErrorV1 {
    TooManyRows,
    InvalidFamily,
    FamilyMismatch,
    InvalidPolicy,
    InvalidClock,
    InvalidDate,
    MultipleTradingDays,
    InvalidPosition,
    Overflow,
    Graph,
}

impl std::fmt::Display for PositionErrorV1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for PositionErrorV1 {}

impl From<runtime::Error> for PositionErrorV1 {
    fn from(error: runtime::Error) -> Self {
        match error {
            runtime::Error::TooManyRows => Self::TooManyRows,
            runtime::Error::InvalidFamily => Self::InvalidFamily,
            runtime::Error::FamilyMismatch => Self::FamilyMismatch,
            runtime::Error::InvalidPolicy => Self::InvalidPolicy,
            runtime::Error::InvalidClock => Self::InvalidClock,
            runtime::Error::InvalidDate => Self::InvalidDate,
            runtime::Error::MultipleTradingDays => Self::MultipleTradingDays,
            runtime::Error::InvalidPosition => Self::InvalidPosition,
            runtime::Error::Overflow => Self::Overflow,
            runtime::Error::Graph => Self::Graph,
        }
    }
}

impl From<PositionRowV1> for runtime::InputRow {
    fn from(row: PositionRowV1) -> Self {
        let PositionRowV1 {
            family,
            physical,
            session,
            sequence,
            traded_at,
            published_at,
            session_date,
            received_at,
            net,
            long_contracts,
            signed_short,
            long_persons,
            short_persons,
        } = row;
        Self {
            family,
            physical,
            session,
            sequence,
            traded_at,
            published_at,
            session_date,
            received_at,
            net,
            long_contracts,
            signed_short,
            long_persons,
            short_persons,
        }
    }
}

impl From<runtime::Side> for PositionSideV1 {
    fn from(side: runtime::Side) -> Self {
        let runtime::Side {
            long_contracts,
            short_contracts,
            long_persons,
            short_persons,
            net,
            delta,
            imbalance,
        } = side;
        Self {
            long_contracts,
            short_contracts,
            long_persons,
            short_persons,
            net,
            delta,
            imbalance,
        }
    }
}

impl From<runtime::Point> for PositionPointV1 {
    fn from(point: runtime::Point) -> Self {
        let runtime::Point {
            traded_at,
            available_at,
            session_date,
            gap_before,
            physical,
            legal,
        } = point;
        Self {
            traded_at,
            available_at,
            session_date,
            gap_before,
            physical: physical.into(),
            legal: legal.into(),
        }
    }
}

/// One family and one civil date (possibly two sessions); at most 1000 rows.
/// All times and durations are UTC Unix seconds and seconds, respectively.
#[uniffi::export]
pub fn analyze_positions_v1(
    family: String,
    rows: Vec<PositionRowV1>,
    known_at: i64,
    delay_seconds: i64,
    max_age_seconds: i64,
) -> Result<PositionSeriesV1, PositionErrorV1> {
    if rows.len() > runtime::MAX_POSITION_ROWS {
        return Err(PositionErrorV1::TooManyRows);
    }
    let runtime::Series {
        family,
        points,
        missing,
        stale,
    } = runtime::analyze_positions(
        family,
        rows.into_iter().map(Into::into).collect(),
        known_at,
        delay_seconds,
        max_age_seconds,
    )?;
    Ok(PositionSeriesV1 {
        family,
        points: points.into_iter().map(Into::into).collect(),
        missing,
        stale,
    })
}

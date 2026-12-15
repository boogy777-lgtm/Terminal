use crate::{checked_v2_bars, AnalyzeV2Error, BarV2, PointV2};
use terminal_application::{Bias, Brief, Observation, ObservationKind, RangePosition};

#[derive(Debug, PartialEq, uniffi::Record)]
pub struct ReviewedSeriesV1 {
    pub timeframe: String,
    pub points: Vec<PointV2>,
    pub brief: Option<BriefV1>,
}

#[derive(Debug, PartialEq, uniffi::Record)]
pub struct BriefV1 {
    pub bias: BiasV1,
    /// Range of the preceding 20 bars, in scaled price units.
    pub upper: i64,
    pub lower: i64,
    pub position: RangePositionV1,
    /// Newest first, with crosses before breaks before volume at the same index.
    pub events: Vec<ObservationV1>,
    /// Signed percentage move from the latest close to the upper boundary.
    pub upper_move_pct: f64,
    /// Signed percentage move from the latest close to the lower boundary.
    pub lower_move_pct: f64,
}

#[derive(Debug, PartialEq, Eq, uniffi::Enum)]
pub enum BiasV1 {
    Up,
    Down,
    Mixed,
}

#[derive(Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RangePositionV1 {
    Above,
    Below,
    Inside,
}

#[derive(Debug, PartialEq, uniffi::Record)]
pub struct ObservationV1 {
    /// Zero-based index into `ReviewedSeriesV1.points`.
    pub index: i32,
    pub kind: ObservationKindV1,
    /// Scaled price for crosses and breaks; a volume ratio otherwise.
    pub reference: f64,
}

#[derive(Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ObservationKindV1 {
    CrossUp,
    CrossDown,
    BreakHigh,
    BreakLow,
    Volume,
}

/// Returns the same replay as V2 with an optional historical brief per timeframe.
#[uniffi::export]
pub fn analyze_reviewed_v1(
    source: String,
    bars: Vec<BarV2>,
    periods: Vec<i32>,
) -> Result<Vec<ReviewedSeriesV1>, AnalyzeV2Error> {
    let bars = checked_v2_bars(bars)?;
    let reviewed = terminal_application::analyze_reviewed_v1(&source, &bars, &periods)?;
    Ok(reviewed
        .into_iter()
        .map(|reviewed| ReviewedSeriesV1 {
            timeframe: reviewed.series.timeframe.into(),
            points: reviewed
                .series
                .points
                .into_iter()
                .map(PointV2::from)
                .collect(),
            brief: reviewed.brief.map(BriefV1::from),
        })
        .collect())
}

impl From<Brief> for BriefV1 {
    fn from(brief: Brief) -> Self {
        Self {
            bias: match brief.bias {
                Bias::Up => BiasV1::Up,
                Bias::Down => BiasV1::Down,
                Bias::Mixed => BiasV1::Mixed,
            },
            upper: brief.upper,
            lower: brief.lower,
            position: match brief.position {
                RangePosition::Above => RangePositionV1::Above,
                RangePosition::Below => RangePositionV1::Below,
                RangePosition::Inside => RangePositionV1::Inside,
            },
            events: brief.events.into_iter().map(ObservationV1::from).collect(),
            upper_move_pct: brief.upper_move_pct,
            lower_move_pct: brief.lower_move_pct,
        }
    }
}

impl From<Observation> for ObservationV1 {
    fn from(observation: Observation) -> Self {
        Self {
            index: observation.index as i32, // V2 retains at most 600 points.
            kind: match observation.kind {
                ObservationKind::CrossUp => ObservationKindV1::CrossUp,
                ObservationKind::CrossDown => ObservationKindV1::CrossDown,
                ObservationKind::BreakHigh => ObservationKindV1::BreakHigh,
                ObservationKind::BreakLow => ObservationKindV1::BreakLow,
                ObservationKind::Volume => ObservationKindV1::Volume,
            },
            reference: observation.reference,
        }
    }
}

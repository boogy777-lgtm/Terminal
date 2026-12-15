//! Close/EMA comparisons shared by historical review and observed alerts.
use std::cmp::Ordering::{self, Equal, Greater, Less};

/// Compares a validated positive close with a finite positive EMA in the same units.
pub fn close_vs_ema(close: i64, ema: f64) -> Ordering {
    // Keep integer close precision above 2^53. The rounded EMA can reach
    // 2^63, so compare its integral part in i128 to avoid i64 saturation.
    i128::from(close)
        .cmp(&(ema as i128))
        .then_with(|| if ema.fract() == 0.0 { Equal } else { Less })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossingDirection {
    Up,
    Down,
}

impl CrossingDirection {
    /// Each close is compared with its own EMA. Arriving on the line is not
    /// a crossing; leaving it toward either strict side is.
    pub fn between(previous: Ordering, current: Ordering) -> Option<Self> {
        match (previous, current) {
            (Less | Equal, Greater) => Some(Self::Up),
            (Greater | Equal, Less) => Some(Self::Down),
            (Less, Less) | (Greater, Greater) | (Less | Equal | Greater, Equal) => None,
        }
    }
}

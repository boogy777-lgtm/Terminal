use crate::{check_count, date_parts, gregorian_day, validate_ohlcv, Bar, SeriesError};
use std::fmt;

pub const MAX_INPUT_BARS: usize = 16_384;
pub const MAX_PERIODS: usize = 16;
pub const MAX_PERIOD: i32 = 4096;

const DAY: i32 = 1440;
const HOUR: u32 = 60;

/// Timestamp is the bar's local Moscow date and minute of day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedBar {
    pub bar: Bar,
    pub minute: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MultiscaleError {
    Bar(SeriesError),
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
    VolumeOverflow {
        index: u32,
        timeframe: &'static str,
    },
}

impl From<SeriesError> for MultiscaleError {
    fn from(error: SeriesError) -> Self {
        Self::Bar(error)
    }
}

impl fmt::Display for MultiscaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bar(error) => fmt::Display::fmt(error, f),
            _ => fmt::Debug::fmt(self, f),
        }
    }
}

impl std::error::Error for MultiscaleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bar(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Source {
    id: &'static str,
    interval: Interval,
    targets: &'static [Timeframe],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Interval {
    Minutes(u32),
    Day,
    Week,
    Month,
}

impl Interval {
    fn alignment(self) -> i32 {
        match self {
            Self::Minutes(size) => size as i32,
            Self::Day | Self::Week | Self::Month => DAY,
        }
    }

    fn date_key(self, date @ (year, month, day): (u16, u16, u16)) -> u32 {
        let (year, month, day) = (u32::from(year), u32::from(month), u32::from(day));
        match self {
            Self::Minutes(_) | Self::Day => year * 10_000 + month * 100 + day,
            Self::Month => year * 12 + month,
            Self::Week => gregorian_day(date) / 7,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Interval;
    use crate::date_parts;

    #[test]
    fn weekly_keys_start_on_monday_across_years_and_epoch() {
        let week = |date| Interval::Week.date_key(date_parts(date).unwrap());
        assert_eq!(week("0001-01-01"), week("0001-01-07"));
        assert_ne!(week("0001-01-07"), week("0001-01-08"));
        assert_eq!(week("1969-12-29"), week("1970-01-04"));
        assert_ne!(week("1970-01-04"), week("1970-01-05"));
        assert_eq!(week("2018-12-31"), week("2019-01-06"));
        assert_ne!(week("2019-01-06"), week("2019-01-07"));
        assert_eq!(week("9999-12-27"), week("9999-12-31"));
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timeframe {
    id: &'static str,
    interval: Interval,
}

impl Timeframe {
    const fn new(id: &'static str, interval: Interval) -> Self {
        Self { id, interval }
    }

    pub fn id(self) -> &'static str {
        self.id
    }

    pub fn interval(self) -> Interval {
        self.interval
    }

    pub fn bucket_start(self, minute: i32) -> i32 {
        self.bucket_start_from(minute, 0)
    }

    /// Completed local dates are independent cuts. A leading partial interval
    /// starts at midnight, never at an invented bar on the previous date.
    pub fn bucket_start_from(self, minute: i32, anchor: u16) -> i32 {
        let Interval::Minutes(size) = self.interval else {
            return 0;
        };
        let origin = i32::from(anchor);
        let size = size as i32;
        (origin + (minute - origin).div_euclid(size) * size).max(0)
    }
}

impl Source {
    pub const ALL: &'static [Self] = &[
        Self::native(&[Timeframe::new("mo1", Interval::Month)]),
        Self::native(&[Timeframe::new("w1", Interval::Week)]),
        Self::native(&[Timeframe::new("d1", Interval::Day)]),
        Self::new(
            "h1",
            Interval::Minutes(HOUR),
            &[
                Timeframe::new("h1", Interval::Minutes(HOUR)),
                Timeframe::new("h4", Interval::Minutes(240)),
                Timeframe::new("h12", Interval::Minutes(720)),
            ],
        ),
        Self::new(
            "m1",
            Interval::Minutes(1),
            &[
                Timeframe::new("m5", Interval::Minutes(5)),
                Timeframe::new("m15", Interval::Minutes(15)),
                Timeframe::new("m30", Interval::Minutes(30)),
            ],
        ),
    ];

    const fn native(targets: &'static [Timeframe; 1]) -> Self {
        let target = targets[0];
        Self::new(target.id, target.interval, targets)
    }

    const fn new(id: &'static str, interval: Interval, targets: &'static [Timeframe]) -> Self {
        Self {
            id,
            interval,
            targets,
        }
    }

    pub fn id(self) -> &'static str {
        self.id
    }

    pub fn parse(source: &str) -> Result<Self, MultiscaleError> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.id == source)
            .ok_or_else(|| MultiscaleError::UnknownSource {
                source: source.into(),
            })
    }

    pub fn targets(self) -> &'static [Timeframe] {
        self.targets
    }

    /// A native source bar cannot be split across an intraday boundary.
    pub fn for_target(id: &str, anchor: u16) -> Result<(Self, Timeframe), MultiscaleError> {
        let (source, target) = Self::ALL
            .iter()
            .find_map(|&source| {
                let target = source.targets.iter().find(|frame| frame.id == id)?;
                Some((source, *target))
            })
            .ok_or_else(|| MultiscaleError::UnknownSource { source: id.into() })?;
        let minute = i32::from(anchor);
        if minute >= DAY {
            return Err(MultiscaleError::InvalidMinute { index: 0, minute });
        }
        let alignment = source.interval.alignment();
        if matches!(target.interval, Interval::Minutes(_)) && minute % alignment != 0 {
            return Err(MultiscaleError::MisalignedMinute {
                index: 0,
                minute,
                alignment,
            });
        }
        Ok((source, target))
    }

    /// Validates timestamps, native cadence and OHLCV. Gaps are allowed;
    /// feed freshness and trading sessions are not checked.
    pub fn validate(self, bars: &[TimedBar]) -> Result<(), MultiscaleError> {
        check_input_count(bars.len())?;
        let alignment = self.interval.alignment();
        let mut previous = None;
        for (index, TimedBar { bar, minute }) in bars.iter().enumerate() {
            let index = index as u32; // Bounded by MAX_INPUT_BARS.
            let minute = *minute;
            let date = date_parts(&bar.date).ok_or(SeriesError::InvalidDate { index })?;
            if !(0..DAY).contains(&minute) {
                return Err(MultiscaleError::InvalidMinute { index, minute });
            }
            if minute % alignment != 0 {
                return Err(MultiscaleError::MisalignedMinute {
                    index,
                    minute,
                    alignment,
                });
            }
            // Week and month keys are monotone in date, and their minutes are
            // zero by alignment. A strict order also forbids duplicate periods.
            let stamp = (self.interval.date_key(date), minute);
            if previous.is_some_and(|earlier| stamp <= earlier) {
                return Err(MultiscaleError::TimestampsNotAscending { index });
            }
            validate_ohlcv(bar, index)?;
            previous = Some(stamp);
        }
        Ok(())
    }
}

pub fn check_input_count(count: usize) -> Result<(), SeriesError> {
    check_count(count, MAX_INPUT_BARS)
}

pub fn validate_periods(periods: &[i32]) -> Result<(), MultiscaleError> {
    if !(1..=MAX_PERIODS).contains(&periods.len()) {
        return Err(MultiscaleError::InvalidPeriodCount {
            count: periods.len() as u64,
            limit: MAX_PERIODS as u32,
        });
    }
    for (index, &period) in periods.iter().enumerate() {
        if !(1..=MAX_PERIOD).contains(&period) {
            return Err(MultiscaleError::InvalidPeriod {
                index: index as u32,
                period,
            });
        }
        if periods[..index].contains(&period) {
            return Err(MultiscaleError::DuplicatePeriod {
                index: index as u32,
                period,
            });
        }
    }
    Ok(())
}

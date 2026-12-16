use std::fmt;

pub mod identity;
pub mod multiscale;
pub mod positioning;

pub const MAX_BARS: usize = 600;

/// One daily bar. Prices are exact integers in units of 1/10,000 RUB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub date: String,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: i64,
}

/// Indices identify the first failing row, starting at zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesError {
    TooManyBars { count: u64, limit: u32 },
    InvalidDate { index: u32 },
    DatesNotAscending { index: u32 },
    NonPositivePrice { index: u32 },
    InconsistentOhlc { index: u32 },
    NegativeVolume { index: u32 },
}

impl fmt::Display for SeriesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyBars { count, limit } => {
                write!(f, "{count} bars exceeds the limit of {limit}")
            }
            Self::InvalidDate { index } => {
                write!(f, "bar {index}: expected a valid YYYY-MM-DD date")
            }
            Self::DatesNotAscending { index } => {
                write!(f, "bar {index}: date must be later than the previous bar")
            }
            Self::NonPositivePrice { index } => {
                write!(f, "bar {index}: all prices must be positive")
            }
            Self::InconsistentOhlc { index } => {
                write!(f, "bar {index}: low and high must enclose open and close")
            }
            Self::NegativeVolume { index } => write!(f, "bar {index}: volume must be nonnegative"),
        }
    }
}

impl std::error::Error for SeriesError {}

/// Can be called before copying inputs into domain records at a boundary.
pub fn check_bar_count(count: usize) -> Result<(), SeriesError> {
    check_count(count, MAX_BARS)
}

fn check_count(count: usize, limit: usize) -> Result<(), SeriesError> {
    if count > limit {
        Err(SeriesError::TooManyBars {
            count: count as u64,
            limit: limit as u32,
        })
    } else {
        Ok(())
    }
}

/// Empty input is valid. Missing calendar days are allowed; duplicates are not.
pub fn validate_daily_bars(bars: &[Bar]) -> Result<(), SeriesError> {
    check_bar_count(bars.len())?;
    let mut previous_date = None;
    for (index, bar) in bars.iter().enumerate() {
        let index = index as u32; // Bounded by MAX_BARS.
        let date = bar.date.as_str();
        validate_date(date, index)?;
        // Fixed-width Gregorian dates have chronological lexicographic order.
        if previous_date.is_some_and(|previous| date <= previous) {
            return Err(SeriesError::DatesNotAscending { index });
        }
        validate_ohlcv(bar, index)?;
        previous_date = Some(date);
    }
    Ok(())
}

pub fn validate_date(date: &str, index: u32) -> Result<(), SeriesError> {
    if valid_date(date) {
        Ok(())
    } else {
        Err(SeriesError::InvalidDate { index })
    }
}

/// Unix seconds at midnight UTC for a Gregorian date label, not a market time.
///
/// The label must be ASCII `YYYY-MM-DD` in years 0001 through 9999.
/// Invalid labels return `InvalidDate` with index zero.
pub fn date_label_unix_seconds(date: &str) -> Result<i64, SeriesError> {
    let parts = date_parts(date).ok_or(SeriesError::InvalidDate { index: 0 })?;
    Ok((i64::from(gregorian_day(parts)) - 719_162) * 86_400)
}

// Days since Monday 0001-01-01. The input has already passed date_parts.
fn gregorian_day((year, month, day): (u16, u16, u16)) -> u32 {
    let (year, month, day) = (u32::from(year), u32::from(month), u32::from(day));
    let year = year - u32::from(month <= 2);
    let month = (month + 9) % 12;
    365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day - 307
}

fn validate_ohlcv(bar: &Bar, index: u32) -> Result<(), SeriesError> {
    if [bar.open, bar.high, bar.low, bar.close]
        .iter()
        .any(|price| *price <= 0)
    {
        return Err(SeriesError::NonPositivePrice { index });
    }
    if bar.low > bar.open.min(bar.close) || bar.high < bar.open.max(bar.close) {
        return Err(SeriesError::InconsistentOhlc { index });
    }
    if bar.volume < 0 {
        return Err(SeriesError::NegativeVolume { index });
    }
    Ok(())
}

fn valid_date(date: &str) -> bool {
    date_parts(date).is_some()
}

fn date_parts(date: &str) -> Option<(u16, u16, u16)> {
    fn digits(bytes: &[u8]) -> Option<u16> {
        bytes.iter().try_fold(0, |value, &byte| {
            byte.is_ascii_digit()
                .then(|| value * 10 + u16::from(byte - b'0'))
        })
    }

    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = digits(&bytes[..4])?;
    let month = digits(&bytes[5..7])?;
    let day = digits(&bytes[8..])?;
    if year == 0 {
        return None;
    }

    // Proleptic Gregorian calendar.
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let last_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (1..=last_day).contains(&day).then_some((year, month, day))
}

#[cfg(test)]
mod tests {
    use super::{date_label_unix_seconds, SeriesError};

    #[test]
    fn date_labels_are_strict_and_use_proleptic_gregorian_midnights() {
        for (date, seconds) in [
            ("0001-01-01", -62_135_596_800),
            ("1969-12-31", -86_400),
            ("1970-01-01", 0),
            ("2000-02-29", 951_782_400),
            ("9999-12-31", 253_402_214_400),
        ] {
            assert_eq!(date_label_unix_seconds(date), Ok(seconds), "{date}");
        }
        for date in [
            "0000-01-01",
            "1900-02-29",
            "2000-02-30",
            "10000-01-01",
            "1970-1-01",
            "1970+01-01",
            "1970-01-+1",
            "1970-01-é",
            "２０２４-01-01",
        ] {
            assert_eq!(
                date_label_unix_seconds(date),
                Err(SeriesError::InvalidDate { index: 0 }),
                "{date}"
            );
        }
    }
}

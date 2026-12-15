//! R08/META. The caller supplies canonical return intervals and explicit lineage.

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Signed difference in the common input unit.
    Absolute,
    /// Dimensionless change of a nonnegative level from a strictly positive base.
    Fraction,
    /// Dimensionless log return between two strictly positive levels.
    Log,
}

impl Change {
    /// Endpoints must have the same unit and scale; no conversion is implied.
    pub fn apply(self, from: f64, to: f64) -> Result<f64, Error> {
        if !from.is_finite() || !to.is_finite() {
            return Err(Error::Invalid("change requires finite endpoints"));
        }
        self.compute(from, to, to - from)
    }

    pub fn scaled(self, from: i64, to: i64) -> Result<f64, Error> {
        self.compute(
            from as f64,
            to as f64,
            (i128::from(to) - i128::from(from)) as f64,
        )
    }

    /// Checks the range of an already transformed observation, not its provenance.
    pub fn accepts_output(self, value: f64) -> bool {
        value.is_finite()
            && match self {
                Self::Absolute | Self::Log => true,
                Self::Fraction => value >= -1.0,
            }
    }

    fn compute(self, from: f64, to: f64, delta: f64) -> Result<f64, Error> {
        let value = match self {
            Self::Absolute => delta,
            Self::Fraction => {
                if from <= 0.0 || to < 0.0 {
                    return Err(Error::Invalid(
                        "fractional change requires a positive base and nonnegative endpoint",
                    ));
                }
                delta / from
            }
            Self::Log => {
                if from <= 0.0 || to <= 0.0 {
                    return Err(Error::Invalid("log change requires two positive endpoints"));
                }
                let relative = delta / from;
                if (-0.5..=0.5).contains(&relative) {
                    relative.ln_1p()
                } else {
                    to.ln() - from.ln()
                }
            }
        };
        if !self.accepts_output(value) {
            return Err(Error::Numerical("change result outside its output domain"));
        }
        Ok(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesKey {
    pub instrument: String,
    pub series: String,
    /// Includes provider, policy revisions, and any declared proxy identity.
    pub lineage: String,
}

impl SeriesKey {
    pub fn is_valid(&self) -> bool {
        [&self.instrument, &self.series, &self.lineage]
            .into_iter()
            .all(|x| !x.trim().is_empty())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Interval {
    pub start: i64,
    pub end: i64,
    pub available_at: i64,
    pub from: i64,
    pub to: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Series<'a> {
    pub key: &'a SeriesKey,
    pub intervals: &'a [Interval],
    pub change: Change,
}

#[derive(Debug, Clone, Copy)]
pub struct Join<'a> {
    pub expected_factor: &'a SeriesKey,
    /// Factor leads by this many contiguous canonical intervals; 0 describes
    /// a contemporaneous association, never a forecast feature.
    pub lag: usize,
    /// Maximum age of the factor interval's end at the target decision.
    pub max_age: i64,
    pub as_of: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaggedPair {
    pub factor_event_at: i64,
    pub factor_available_at: i64,
    pub target_start: i64,
    pub target_end: i64,
    pub target_available_at: i64,
    pub factor: f64,
    pub target: f64,
}

#[derive(Debug, PartialEq)]
pub enum Association {
    Unavailable,
    OutOfDomain,
    Measured {
        pairs: usize,
        correlation: Option<f64>,
    },
}

pub fn correlation(
    target: Series<'_>,
    factor: Option<Series<'_>>,
    join: Join<'_>,
) -> Result<Association, Error> {
    let Some(factor) = factor else {
        return Ok(Association::Unavailable);
    };
    if factor.key != join.expected_factor {
        return Ok(Association::OutOfDomain);
    }
    let pairs = lagged_pairs(target, factor, join)?;
    let n = pairs.len();
    let sx = pairs.iter().map(|p| p.factor.abs()).fold(0.0, f64::max);
    let sy = pairs.iter().map(|p| p.target.abs()).fold(0.0, f64::max);
    let correlation = if n < 2 || sx == 0.0 || sy == 0.0 {
        None
    } else {
        let mx = pairs.iter().map(|p| p.factor / sx).sum::<f64>() / n as f64;
        let my = pairs.iter().map(|p| p.target / sy).sum::<f64>() / n as f64;
        let (xx, yy, xy) = pairs.iter().fold((0.0, 0.0, 0.0), |(xx, yy, xy), p| {
            let x = p.factor / sx - mx;
            let y = p.target / sy - my;
            (x.mul_add(x, xx), y.mul_add(y, yy), x.mul_add(y, xy))
        });
        (xx > 0.0 && yy > 0.0).then(|| (xy / (xx.sqrt() * yy.sqrt())).clamp(-1.0, 1.0))
    };
    Ok(Association::Measured {
        pairs: n,
        correlation,
    })
}

/// Exact match on canonical intervals. No carry-forward across a closure or
/// missing observation. Late factor values cannot become forecast features.
pub fn lagged_pairs(
    target: Series<'_>,
    factor: Series<'_>,
    join: Join<'_>,
) -> Result<Vec<LaggedPair>, Error> {
    if factor.key != join.expected_factor || join.max_age < 0 {
        return Err(Error::Invalid("factor identity or join age"));
    }
    let target = visible(target, join.as_of)?;
    let factor = visible(factor, join.as_of)?;
    let mut result = Vec::new();
    let (mut run_start, mut f) = (0, 0);
    for (i, &(target_point, target_return)) in target.iter().enumerate() {
        if i > 0 && target[i - 1].0.end != target_point.start {
            run_start = i;
        }
        if i - run_start < join.lag {
            continue;
        }
        let anchor = target[i - join.lag].0;
        let key = (anchor.start, anchor.end);
        while factor.get(f).is_some_and(|(b, _)| (b.start, b.end) < key) {
            f += 1;
        }
        let Some(&(factor_point, factor_return)) = factor.get(f) else {
            break;
        };
        if (factor_point.start, factor_point.end) != key {
            continue;
        }
        if join.lag > 0
            && (factor_point.available_at > target_point.start
                || target_point.start.saturating_sub(factor_point.end) > join.max_age)
        {
            continue;
        }
        result.push(LaggedPair {
            factor_event_at: factor_point.end,
            factor_available_at: factor_point.available_at,
            target_start: target_point.start,
            target_end: target_point.end,
            target_available_at: target_point.available_at,
            factor: factor_return,
            target: target_return,
        });
    }
    Ok(result)
}

fn visible(series: Series<'_>, as_of: i64) -> Result<Vec<(&Interval, f64)>, Error> {
    if !series.key.is_valid() {
        return Err(Error::Invalid("incomplete series lineage"));
    }
    let mut result = Vec::new();
    let mut last_end = None;
    for row in series.intervals.iter().filter(|r| r.available_at <= as_of) {
        if row.start >= row.end
            || row.end > row.available_at
            || last_end.is_some_and(|end| row.start < end)
        {
            return Err(Error::Invalid("invalid or overlapping return intervals"));
        }
        result.push((row, series.change.scaled(row.from, row.to)?));
        last_end = Some(row.end);
    }
    Ok(result)
}

use crate::{change, Ema};
use std::borrow::Cow;
use std::collections::VecDeque;
use terminal_domain::multiscale::{
    validate_periods, MultiscaleError, Source, TimedBar, Timeframe, MAX_PERIODS,
};
use terminal_domain::Bar;

const MAX_POINTS_PER_SERIES: usize = 600;

#[derive(Debug, PartialEq)]
pub struct Series {
    pub timeframe: &'static str,
    pub points: Vec<MultiscalePoint>,
}

#[derive(Debug, PartialEq)]
pub struct MultiscalePoint {
    pub bar: TimedBar,
    /// In requested period order; values use the bar's scaled price units.
    pub ema: Vec<Option<f64>>,
    pub change_pct: Option<f64>,
}

/// Deterministically replays supplied Moscow-local history. The caller selects
/// completed dates (through the previous Moscow day); replay has no clock.
pub fn analyze_v2(
    source: &str,
    bars: &[TimedBar],
    periods: &[i32],
) -> Result<Vec<Series>, MultiscaleError> {
    let source = Source::parse(source)?;
    validate_periods(periods)?;
    source.validate(bars)?;

    // Compile one stream per target, with all study state and output capacity
    // reserved up front. Replay borrows the inputs and never grows the buffers.
    let mut plan: Vec<_> = source
        .targets()
        .iter()
        .map(|&target| Stream::new(target, periods, bars.len().min(MAX_POINTS_PER_SERIES)))
        .collect();
    for (index, bar) in bars.iter().enumerate() {
        for stream in &mut plan {
            stream.push(bar, index as u32)?;
        }
    }
    Ok(plan.into_iter().map(Stream::finish).collect())
}

/// One configured target, before chart truncation. Native bars remain borrowed.
/// The caller supplies complete local dates, just as for `analyze_v2`.
pub fn aggregate<'a>(
    timeframe: &str,
    anchor: u16,
    bars: &'a [TimedBar],
) -> Result<Cow<'a, [TimedBar]>, MultiscaleError> {
    let (source, target) = Source::for_target(timeframe, anchor)?;
    source.validate(bars)?;
    if source.id() == target.id() {
        return Ok(Cow::Borrowed(bars));
    }
    let mut pending = None;
    let mut rows = Vec::with_capacity(bars.len());
    for (index, bar) in bars.iter().enumerate() {
        if let Some(bucket) = Bucket::push(&mut pending, target, anchor, bar, index as u32)? {
            rows.push(bucket.into_bar());
        }
    }
    if let Some(bucket) = pending {
        rows.push(bucket.into_bar());
    }
    Ok(Cow::Owned(rows))
}

struct Stream<'a> {
    timeframe: Timeframe,
    pending: Option<Bucket<'a>>,
    emas: Vec<Ema>,
    previous_close: Option<i64>,
    retained: VecDeque<Sample<'a>>,
}

impl<'a> Stream<'a> {
    fn new(timeframe: Timeframe, periods: &[i32], capacity: usize) -> Self {
        Self {
            timeframe,
            pending: None,
            emas: periods
                .iter()
                .map(|&period| Ema::new(period as usize))
                .collect(),
            previous_close: None,
            retained: VecDeque::with_capacity(capacity),
        }
    }

    fn push(&mut self, bar: &'a TimedBar, index: u32) -> Result<(), MultiscaleError> {
        if let Some(previous) = Bucket::push(&mut self.pending, self.timeframe, 0, bar, index)? {
            self.emit(previous);
        }
        Ok(())
    }

    fn emit(&mut self, bucket: Bucket<'a>) {
        let mut ema = [None; MAX_PERIODS];
        for (slot, study) in ema.iter_mut().zip(&mut self.emas) {
            *slot = study.update(bucket.close);
        }
        let change_pct = change(&mut self.previous_close, bucket.close);
        if self.retained.len() == MAX_POINTS_PER_SERIES {
            self.retained.pop_front();
        }
        self.retained.push_back(Sample {
            bucket,
            ema,
            change_pct,
        });
    }

    fn finish(mut self) -> Series {
        if let Some(bucket) = self.pending.take() {
            self.emit(bucket);
        }
        let period_count = self.emas.len();
        Series {
            timeframe: self.timeframe.id(),
            points: self
                .retained
                .into_iter()
                .map(|sample| MultiscalePoint {
                    bar: sample.bucket.into_bar(),
                    ema: sample.ema[..period_count].to_vec(),
                    change_pct: sample.change_pct,
                })
                .collect(),
        }
    }
}

struct Sample<'a> {
    bucket: Bucket<'a>,
    ema: [Option<f64>; MAX_PERIODS],
    change_pct: Option<f64>,
}

struct Bucket<'a> {
    first: &'a Bar,
    minute: i32,
    high: i64,
    low: i64,
    close: i64,
    volume: i64,
}

impl<'a> Bucket<'a> {
    fn push(
        pending: &mut Option<Self>,
        target: Timeframe,
        anchor: u16,
        row: &'a TimedBar,
        index: u32,
    ) -> Result<Option<Self>, MultiscaleError> {
        let minute = target.bucket_start_from(row.minute, anchor);
        let bar = &row.bar;
        if let Some(bucket) = pending {
            if bucket.minute == minute && bucket.first.date == bar.date {
                bucket.volume = bucket.volume.checked_add(bar.volume).ok_or(
                    MultiscaleError::VolumeOverflow {
                        index,
                        timeframe: target.id(),
                    },
                )?;
                bucket.high = bucket.high.max(bar.high);
                bucket.low = bucket.low.min(bar.low);
                bucket.close = bar.close;
                return Ok(None);
            }
        }
        Ok(pending.replace(Self {
            first: bar,
            minute,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            volume: bar.volume,
        }))
    }

    fn into_bar(self) -> TimedBar {
        TimedBar {
            minute: self.minute,
            bar: Bar {
                date: self.first.date.clone(),
                open: self.first.open,
                high: self.high,
                low: self.low,
                close: self.close,
                volume: self.volume,
            },
        }
    }
}

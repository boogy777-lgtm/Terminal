//! Native FerroChart indicators on original candle slots. No raster or resampling.
use crate::{validate_bars, Adx, Error, Settings};
use ferrochart_core::{
    chart::SeriesOptions,
    data::{OhlcColumns, SeriesId},
    frame::SeriesKind,
    plugin::Indicator,
    Chart, ChartOptions,
};
use ferrochart_indicators::{adx, atr, donchian, rsi, volume_ma, Builtin, Source};
use terminal_application::{analyze_v2, PriorWindow, ReviewedSeries, EVENT_BARS, LOOKBACK};
use terminal_domain::multiscale::TimedBar;

impl From<ferrochart_core::Error> for Error {
    fn from(_: ferrochart_core::Error) -> Self {
        Self::Numerical("FerroChart rejected series or indicator")
    }
}

pub(super) struct Studies {
    chart: Chart,
    source: SeriesId,
    count: usize,
    origin: i64,
    levels: Vec<i64>,
}

impl Studies {
    // Ordinal operators only. Rebasing in integer units before conversion
    // preserves small price movements even at large absolute prices.
    pub(super) fn new<'a>(
        rows: impl ExactSizeIterator<Item = &'a TimedBar> + Clone,
    ) -> Result<Self, Error> {
        let origin = rows.clone().next().map_or(0, |r| r.bar.close);
        Self::mapped(rows, origin, Vec::new())
    }

    fn mapped<'a>(
        rows: impl ExactSizeIterator<Item = &'a TimedBar> + Clone,
        origin: i64,
        levels: Vec<i64>,
    ) -> Result<Self, Error> {
        let encode = |price| {
            if levels.is_empty() {
                (price - origin) as f64
            } else {
                levels.partition_point(|&p| p < price) as f64
            }
        };
        let count = rows.len();
        let mut chart = Chart::new(ChartOptions::default());
        let source = chart.add_series(
            chart.main_pane(),
            SeriesKind::Candlestick,
            SeriesOptions::default(),
        )?;
        chart.set_data(
            source,
            OhlcColumns {
                time: (0..count as i64).collect(),
                open: rows.clone().map(|r| encode(r.bar.open)).collect(),
                high: rows.clone().map(|r| encode(r.bar.high)).collect(),
                low: rows.clone().map(|r| encode(r.bar.low)).collect(),
                close: rows.clone().map(|r| encode(r.bar.close)).collect(),
                volume: Some(rows.map(|r| r.bar.volume as f64).collect()),
            },
        )?;
        Ok(Self {
            chart,
            source,
            count,
            origin,
            levels,
        })
    }

    // Donchian requires order, not distance. Only for a span wider than
    // f64 integer precision, give it ranks so adjacent extremes stay distinct.
    pub(super) fn extrema<'a>(
        &mut self,
        rows: impl ExactSizeIterator<Item = &'a TimedBar> + Clone,
        period: usize,
    ) -> Result<[SeriesId; 3], Error> {
        if rows
            .clone()
            .any(|r| r.bar.high - self.origin > 1 << 53 || self.origin - r.bar.low > 1 << 53)
        {
            let mut levels: Vec<_> = rows.clone().flat_map(|r| [r.bar.low, r.bar.high]).collect();
            levels.sort_unstable();
            levels.dedup();
            *self = Self::mapped(rows, 0, levels)?;
        }
        self.add(donchian(period)?)
    }

    pub(super) fn channel(
        &self,
        [upper, _, lower]: [SeriesId; 3],
    ) -> Result<impl Fn(usize) -> (i64, i64) + '_, Error> {
        let (upper, lower) = (self.column(upper)?, self.column(lower)?);
        let price = |v: f64| {
            if self.levels.is_empty() {
                self.origin + v as i64
            } else {
                self.levels[v as usize]
            }
        };
        Ok(move |i| (price(upper[i]), price(lower[i])))
    }

    fn add<const N: usize>(&mut self, block: Builtin) -> Result<[SeriesId; N], Error> {
        let placement = block.default_placement();
        let id = self
            .chart
            .add_indicator(self.source, Box::new(block), placement)?;
        self.chart
            .indicator_series(id)
            .and_then(|s| s.try_into().ok())
            .ok_or(Error::Numerical("unexpected FerroChart output count"))
    }

    fn column(&self, id: SeriesId) -> Result<&[f64], Error> {
        use ferrochart_core::data::Column;
        match self
            .chart
            .data_view()
            .ohlc(id, 0)
            .filter(|c| c.first == 0 && c.len() == self.count)
            .map(|c| c.close)
        {
            Some(Column::F64(values)) => Ok(values),
            _ => Err(Error::Numerical("unaligned FerroChart output")),
        }
    }

    fn last<const N: usize>(&mut self, block: Builtin) -> Result<Option<[f64; N]>, Error> {
        if self.count <= block.warmup() {
            return Ok(None);
        }
        let mut values = [0.; N];
        for (value, id) in values.iter_mut().zip(self.add::<N>(block)?) {
            *value = self.column(id)?[self.count - 1];
            if !value.is_finite() {
                return Err(Error::Numerical("non-finite FerroChart result"));
            }
        }
        Ok(Some(values))
    }

    fn pair(&mut self, period: usize) -> Result<(Option<f64>, Option<f64>), Error> {
        let range = self.last(atr(period)?)?.map(|[v]| v);
        let strength = self.last(rsi(period, Source::Close)?)?.map(|[v]| v);
        Ok((range, strength))
    }
}

pub fn snapshot_indicators(rows: &[TimedBar]) -> Result<(Option<f64>, Option<f64>), Error> {
    validate_bars(rows)?;
    let n = Settings::default().indicator_period;
    if rows.len() <= n {
        return Ok((None, None));
    }
    Studies::new(rows.iter())?.pair(n)
}

pub(crate) type Oscillators = (Option<f64>, Option<f64>, Option<Adx>);

pub(super) fn oscillators(study: &mut Studies, period: usize) -> Result<Oscillators, Error> {
    let (atr, rsi) = study.pair(period)?;
    let adx = study
        .last(adx(period)?)?
        .map(|[value, plus_di, minus_di]| Adx {
            value: value / 100.,
            plus_di: plus_di / 100.,
            minus_di: minus_di / 100.,
        });
    Ok((atr, rsi, adx))
}

pub fn analyze_reviewed_v1(
    source: &str,
    bars: &[TimedBar],
    periods: &[i32],
) -> Result<Vec<ReviewedSeries>, Error> {
    // The full stream has already fed FerroChart Smooth before retention.
    // Donchian and Volume MA only need the history of the last EVENT_BARS.
    analyze_v2(source, bars, periods)
        .map_err(Error::Bars)?
        .into_iter()
        .map(|series| {
            let len = series.points.len();
            if len < 50 || !periods.contains(&21) || !periods.contains(&50) {
                return Ok(ReviewedSeries {
                    series,
                    brief: None,
                });
            }
            let start = len.saturating_sub(LOOKBACK + EVENT_BARS);
            let rows = &series.points[start..len - 1];
            let bars = rows.iter().map(|p| &p.bar);
            let mut study = Studies::new(bars.clone())?;
            let range = study.extrema(bars, LOOKBACK)?;
            let [volume] = study.add(volume_ma(LOOKBACK)?)?;
            let volume = study.column(volume)?;
            let bounds = study.channel(range)?;
            let large = rows
                .iter()
                .any(|r| r.bar.bar.volume > (1_i64 << 50) / LOOKBACK as i64);
            Ok(series.review(periods, |i, prior| {
                let j = i - start;
                let (upper, lower) = bounds(j);
                PriorWindow {
                    upper,
                    lower,
                    // Exact integer comparison at the 3/2 decision boundary.
                    volume_sum: if large {
                        prior.iter().map(|p| i128::from(p.bar.bar.volume)).sum()
                    } else {
                        (volume[j] * LOOKBACK as f64).round() as i128
                    },
                }
            }))
        })
        .collect()
}

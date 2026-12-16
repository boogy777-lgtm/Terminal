use crate::{ferro::Studies, Context, EmaContext, Error, Finalized, Settings};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use terminal_domain::identity::{Channel, Label, SeriesId};
use terminal_domain::multiscale::TimedBar;
use terminal_domain::Bar;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regime {
    Unknown,
    Up,
    Down,
    Flat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PivotKind {
    High,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pivot {
    pub kind: PivotKind,
    pub price: i64,
    pub index: usize,
    /// Index of the confirming bar, not the extremum bar.
    pub confirmed_at_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakout {
    UpperSweep,
    LowerSweep,
    Up { change_of_character: bool },
    Down { change_of_character: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneReaction {
    Touch,
    Bounce,
    Break,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Zone {
    pub pivot: Pivot,
    pub half_width: i64,
    pub currently_resistance: bool,
    pub touches: usize,
    pub flipped: bool,
    pub last_reaction: Option<ZoneReaction>,
}

impl Zone {
    fn new(pivot: Pivot, half_width: i64) -> Self {
        Self {
            pivot,
            half_width,
            currently_resistance: pivot.kind == PivotKind::High,
            touches: 0,
            flipped: false,
            last_reaction: None,
        }
    }

    fn observe(&mut self, bar: &Bar) {
        let center = i128::from(self.pivot.price);
        let width = i128::from(self.half_width);
        let (low, high) = (center - width, center + width);
        let close = i128::from(bar.close);
        let touched = i128::from(bar.high) >= low && i128::from(bar.low) <= high;
        if touched {
            self.touches += 1;
        }
        let broken = if self.currently_resistance {
            close > high
        } else {
            close < low
        };
        let bounced = if self.currently_resistance {
            close < low
        } else {
            close > high
        };
        self.last_reaction = if broken {
            self.currently_resistance = !self.currently_resistance;
            self.flipped = true;
            Some(ZoneReaction::Break)
        } else if touched && bounced {
            Some(ZoneReaction::Bounce)
        } else if touched {
            Some(ZoneReaction::Touch)
        } else {
            None
        };
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FibLevel {
    pub ratio: f64,
    pub price: f64,
    pub extension: bool,
    /// Shared price ancestry: these are matches, not independent votes.
    pub nearby_pivots: Vec<Pivot>,
    pub nearby_ema_periods: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Structure {
    pub regime: Regime,
    pub high: Option<Pivot>,
    pub low: Option<Pivot>,
    /// Previous-to-latest high/low comparison: HH/HL = Greater, LH/LL = Less.
    pub high_change: Option<std::cmp::Ordering>,
    pub low_change: Option<std::cmp::Ordering>,
    /// Closed-bar and wick-only observations are separate. A bar may sweep both sides.
    pub closed_breakout: Option<Breakout>,
    pub wick_sweeps: Vec<Breakout>,
    pub zones: Vec<Zone>,
    pub impulse: Option<(Pivot, Pivot)>,
    pub fibonacci: Vec<FibLevel>,
}

type Facts<'a> = HashSet<(&'a SeriesId, &'a Label)>;

/// One review of an input series at an immutable source revision and cutoff.
#[derive(Debug, PartialEq)]
pub struct ConfluenceInput<'a> {
    origin: (&'a SeriesId, &'a Label, i64),
    facts: Facts<'a>,
    context: Context,
}

impl ConfluenceInput<'_> {
    /// Input series (including resolution), source revision, and snapshot availability.
    pub fn origin(&self) -> (&SeriesId, &Label, i64) {
        self.origin
    }

    /// Canonical source series and logical record ID, stable across rollups and corrections.
    pub fn facts(&self) -> impl Iterator<Item = (&SeriesId, &Label)> {
        self.facts.iter().copied()
    }
}

#[derive(Debug)]
pub struct ConfluenceMatch<'a> {
    pub input: &'a ConfluenceInput<'a>,
    pub ema: Vec<EmaContext>,
    pub fibonacci: Vec<FibLevel>,
    pub impulse: Option<(Pivot, Pivot)>,
    pub historical: Vec<Zone>,
}

/// Price matches connected by shared facts. Separate groups are not evidence of independence.
#[derive(Debug)]
pub struct ConfluenceGroup<'a> {
    pub contexts: Vec<ConfluenceMatch<'a>>,
}

impl ConfluenceGroup<'_> {
    pub fn has_all_kinds(&self) -> bool {
        self.contexts.iter().any(|m| !m.ema.is_empty())
            && self.contexts.iter().any(|m| !m.fibonacci.is_empty())
            && self.contexts.iter().any(|m| !m.historical.is_empty())
    }
}

impl Structure {
    /// The caller attests when this revision was knowable and supplies each bar's
    /// complete underlying facts. A rollup names its source records, not itself.
    /// Bar finalization must include the availability of its underlying facts.
    pub fn confluence_input<'a>(
        origin: (&'a SeriesId, &'a Label, i64),
        bars: &[(Finalized<'_>, &[(&'a SeriesId, &'a Label)])],
        settings: Settings<'_>,
    ) -> Result<ConfluenceInput<'a>, Error> {
        if origin.0.shape.channel != Channel::Candles || !origin.0.shape.is_explicit() {
            return Err(Error::Invalid("confluence requires explicit candle series"));
        }
        let finalized: Vec<_> = bars.iter().map(|(bar, _)| *bar).collect();
        let context = crate::review_as_of(&finalized, origin.2, settings)?;
        let mut facts = HashSet::new();
        for (_, roots) in &bars[..context.bar_count] {
            if roots.is_empty() || roots.iter().any(|(series, _)| !series.shape.is_explicit()) {
                return Err(Error::Invalid(
                    "confluence bar missing explicit source facts",
                ));
            }
            facts.extend(roots.iter().copied());
        }
        Ok(ConfluenceInput {
            origin,
            facts,
            context,
        })
    }

    /// Match level centers in an explicit scaled-price band. The latest visible
    /// snapshot per input series supersedes earlier reviews; an ambiguous tie
    /// is an error. Timeframe describes context only. No weights are assigned.
    pub fn confluence<'a>(
        decision_at: i64,
        band: RangeInclusive<f64>,
        inputs: &'a [ConfluenceInput<'a>],
    ) -> Result<Vec<ConfluenceGroup<'a>>, Error> {
        if !band.start().is_finite() || !band.end().is_finite() || band.is_empty() {
            return Err(Error::Invalid("confluence band must be finite and ordered"));
        }
        let mut visible: Vec<_> = inputs
            .iter()
            .filter(|i| i.origin.2 <= decision_at)
            .collect();
        visible.sort_by_key(|i| Reverse(i.origin.2));
        let Some(first) = visible.first() else {
            return Ok(Vec::new());
        };
        let shape = &first.origin.0.shape;
        let mut latest = HashMap::<_, &ConfluenceInput<'_>>::new();
        let mut groups: Vec<(Facts<'a>, ConfluenceGroup<'a>)> = Vec::new();
        for input in visible {
            let (series, _, as_of) = input.origin;
            if let Some(previous) = latest.get(series) {
                if previous.origin.2 == as_of && *previous != input {
                    return Err(Error::Invalid("conflicting confluence snapshots"));
                }
                continue;
            }
            latest.insert(series, input);
            let other = &series.shape;
            if shape.instrument != other.instrument
                || shape.price_basis != other.price_basis
                || shape.price_unit != other.price_unit
                || shape.adjustment != other.adjustment
            {
                return Err(Error::Invalid("incomparable confluence price series"));
            }
            let ctx = &input.context;
            let mut matched = ConfluenceMatch {
                input,
                ema: ctx
                    .ema
                    .iter()
                    .copied()
                    .filter(|e| e.value.is_some_and(|p| band.contains(&p)))
                    .collect(),
                fibonacci: ctx
                    .structure
                    .fibonacci
                    .iter()
                    .filter(|f| band.contains(&f.price))
                    .cloned()
                    .collect(),
                impulse: ctx.structure.impulse,
                historical: ctx
                    .structure
                    .zones
                    .iter()
                    .copied()
                    .filter(|z| band.contains(&(z.pivot.price as f64)))
                    .collect(),
            };
            if matched.fibonacci.is_empty() {
                matched.impulse = None;
                if matched.ema.is_empty() && matched.historical.is_empty() {
                    continue;
                }
            }
            let mut group = ConfluenceGroup {
                contexts: vec![matched],
            };
            let mut facts = input.facts.clone();
            let mut i = 0;
            while i < groups.len() {
                if groups[i].0.is_disjoint(&facts) {
                    i += 1;
                } else {
                    let (shared, merged) = groups.remove(i);
                    facts.extend(shared);
                    group.contexts.extend(merged.contexts);
                }
            }
            groups.push((facts, group));
        }
        Ok(groups.into_iter().map(|(_, group)| group).collect())
    }
}

/// Price of a retracement (through 1) or extension (above 1) of a confirmed leg.
pub fn fibonacci_price((from, to): (Pivot, Pivot), ratio: f64) -> f64 {
    fibonacci_price_endpoints(from.price, to.price, ratio)
}

pub(crate) fn fibonacci_price_endpoints(from: i64, to: i64, ratio: f64) -> f64 {
    let leg = (i128::from(to) - i128::from(from)) as f64;
    if ratio > 1.0 {
        from as f64 + leg * ratio
    } else {
        to as f64 - leg * ratio
    }
}

/// One shared set of causal anchors for all enabled Fibonacci regions.
pub fn confirmed_impulse(bars: &[TimedBar]) -> Result<Option<(Pivot, Pivot)>, crate::Error> {
    crate::validate_bars(bars)?;
    let settings = crate::Settings::default();
    let study = Studies::new(bars.iter())?;
    Ok(detect(study, bars, settings.pivot_radius, settings.zone_half_width)?.impulse)
}

fn detect(
    mut study: Studies,
    bars: &[TimedBar],
    radius: usize,
    width: i64,
) -> Result<Structure, Error> {
    let range = study.extrema(bars.iter(), radius)?;
    let bounds = study.channel(range)?;
    let (mut high, mut low): (Option<Zone>, Option<Zone>) = (None, None);
    let (mut high_change, mut low_change) = (None, None);
    let mut regime = Regime::Unknown;
    let mut closed_breakout = None;
    let (mut upper_sweep, mut lower_sweep) = (false, false);
    for (i, row) in bars.iter().enumerate() {
        let b = &row.bar;
        closed_breakout = None;
        upper_sweep = false;
        lower_sweep = false;
        if i > 0 {
            let prev = bars[i - 1].bar.close;
            if let Some(zone) = high {
                let edge = i128::from(zone.pivot.price) + i128::from(width);
                if i128::from(prev) <= edge && i128::from(b.high) > edge {
                    if i128::from(b.close) > edge {
                        closed_breakout = Some(Breakout::Up {
                            change_of_character: regime == Regime::Down,
                        });
                    } else {
                        upper_sweep = true;
                    }
                }
            }
            if let Some(zone) = low {
                let edge = i128::from(zone.pivot.price) - i128::from(width);
                if i128::from(prev) >= edge && i128::from(b.low) < edge {
                    if i128::from(b.close) < edge {
                        closed_breakout = Some(Breakout::Down {
                            change_of_character: regime == Regime::Up,
                        });
                    } else {
                        lower_sweep = true;
                    }
                }
            }
        }
        for zone in [&mut high, &mut low].into_iter().flatten() {
            zone.observe(b);
        }
        // The current close can only break formerly known pivots.
        if i >= 2 * radius {
            let center = i - radius;
            let pivot = &bars[center].bar;
            // Two disjoint Donchian windows exclude the candidate. At i
            // the right window has just closed; ties are not pivots.
            let (left_high, left_low) = bounds(center - 1);
            let (right_high, right_low) = bounds(i);
            let is_high = pivot.high > left_high.max(right_high);
            let is_low = pivot.low < left_low.min(right_low);
            let (kind, price, zone, change) = match (is_high, is_low) {
                (true, false) => (PivotKind::High, pivot.high, &mut high, &mut high_change),
                (false, true) => (PivotKind::Low, pivot.low, &mut low, &mut low_change),
                // OHLC alone cannot establish the path through an outside bar.
                _ => continue,
            };
            *change = zone.map(|old| price.cmp(&old.pivot.price));
            *zone = Some(Zone::new(
                Pivot {
                    kind,
                    price,
                    index: center,
                    confirmed_at_index: i,
                },
                width,
            ));
            regime = match (high_change, low_change) {
                (Some(a), Some(b)) if a.is_gt() && b.is_gt() => Regime::Up,
                (Some(a), Some(b)) if a.is_lt() && b.is_lt() => Regime::Down,
                (Some(_), Some(_)) => Regime::Flat,
                _ => Regime::Unknown,
            };
        }
    }
    let impulse = high.zip(low).and_then(|(h, l)| {
        let (h, l) = (h.pivot, l.pivot);
        (h.price > l.price).then_some(if h.index < l.index { (h, l) } else { (l, h) })
    });
    Ok(Structure {
        regime,
        high: high.map(|z| z.pivot),
        low: low.map(|z| z.pivot),
        high_change,
        low_change,
        closed_breakout,
        wick_sweeps: [
            upper_sweep.then_some(Breakout::UpperSweep),
            lower_sweep.then_some(Breakout::LowerSweep),
        ]
        .into_iter()
        .flatten()
        .collect(),
        zones: [high, low].into_iter().flatten().collect(),
        impulse,
        fibonacci: Vec::new(),
    })
}

pub(super) fn review(
    study: Studies,
    bars: &[TimedBar],
    radius: usize,
    width: i64,
    ema: &[EmaContext],
) -> Result<Structure, Error> {
    let mut structure = detect(study, bars, radius, width)?;
    structure.fibonacci = structure
        .impulse
        .map(|impulse| {
            [0.236, 0.382, 0.5, 0.618, 0.786, 1.272, 1.618]
                .into_iter()
                .map(|ratio| {
                    let extension = ratio > 1.0;
                    let price = fibonacci_price(impulse, ratio);
                    FibLevel {
                        ratio,
                        price,
                        extension,
                        nearby_pivots: structure
                            .zones
                            .iter()
                            .filter(|z| (price - z.pivot.price as f64).abs() <= width as f64)
                            .map(|z| z.pivot)
                            .collect(),
                        nearby_ema_periods: ema
                            .iter()
                            .filter(|e| e.value.is_some_and(|v| (price - v).abs() <= width as f64))
                            .map(|e| e.period)
                            .collect(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(structure)
}

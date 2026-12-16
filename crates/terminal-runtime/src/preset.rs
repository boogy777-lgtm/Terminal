//! A read-only replay over one immutable cut of normalized, completed local dates.
//! The caller selects the calendar cut. This owner has no live input or outbox port.
use crate::{computation, Error, MAX_PLANS};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};
use terminal_analytics::{confirmed_impulse, fibonacci_price};
use terminal_application::aggregate;
use terminal_config::{RegionParameters, ResolvedInstance};
use terminal_domain::multiscale::{Source, TimedBar, MAX_INPUT_BARS};
use terminal_graph::{CandlePlan, Mode};

pub struct History {
    pub instrument: String,
    pub series_ref: Option<String>,
    pub calendar: String,
    pub sources: BTreeMap<String, Vec<TimedBar>>,
}

impl History {
    /// Prepend earlier inputs from the same declared series. No inferred join,
    /// overlap resolution, synthetic fill or flag that forces EMA readiness.
    pub fn with_seed(mut self, seed: Self) -> Result<Self, Error> {
        if self.series_ref.as_deref().is_none_or(str::is_empty)
            || self.series_ref != seed.series_ref
            || self.instrument != seed.instrument
            || self.calendar != seed.calendar
        {
            return Err(Error::Invalid("seed binding mismatch"));
        }
        if seed.sources.is_empty() {
            return Err(Error::Invalid("empty seed"));
        }
        for (name, mut earlier) in seed.sources {
            let source = Source::parse(&name).map_err(computation)?;
            let recent = self
                .sources
                .get_mut(&name)
                .ok_or(Error::Invalid("unexpected seed source"))?;
            if earlier.is_empty() || earlier.len() > MAX_INPUT_BARS.saturating_sub(recent.len()) {
                return Err(Error::Invalid("empty or oversized seed history"));
            }
            earlier.append(recent);
            source.validate(&earlier).map_err(computation)?;
            *recent = earlier;
        }
        Ok(self)
    }
}

#[derive(Debug, Serialize)]
pub struct Matrix {
    pub instance: String,
    pub instrument: String,
    pub namespace: String,
    pub semantic_hash: String,
    pub revision: u64,
    pub periods: Vec<i32>,
    pub frames: Vec<Frame>,
}

#[derive(Debug, Serialize)]
pub struct Frame {
    pub timeframe: &'static str,
    pub source: &'static str,
    pub bars: usize,
    pub last_date: Option<String>,
    pub last_minute: Option<i32>,
    pub status: Readiness,
    pub remaining: Vec<usize>,
    /// One slot per period, including None during warmup.
    pub ema: Vec<Option<f64>>,
    /// Enabled region ID → levels in declared ratio order. None means no confirmed leg.
    pub fibonacci: BTreeMap<String, Option<Vec<f64>>>,
}

/// Readiness of the configured EMA stack, independent of optional regions.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Readiness {
    Missing,
    WarmingUp,
    Ready,
}

pub struct Preset<'a> {
    history: &'a History,
    config: ResolvedInstance,
    current: Arc<Matrix>,
}

impl<'a> Preset<'a> {
    pub fn new(config: ResolvedInstance, history: &'a History) -> Result<Self, Error> {
        config.verify().map_err(computation)?;
        for id in history.sources.keys() {
            Source::parse(id).map_err(computation)?;
        }
        let current = Arc::new(replay(&config, history)?);
        Ok(Self {
            history,
            config,
            current,
        })
    }

    pub fn config(&self) -> &ResolvedInstance {
        &self.config
    }

    pub fn snapshot(&self) -> Arc<Matrix> {
        Arc::clone(&self.current)
    }

    /// Prepare all affected outputs before replacing the sole published handle.
    /// UI/provenance-only edits retain the graph generation and all its readers.
    pub fn activate(&mut self, next: ResolvedInstance) -> Result<(), Error> {
        next.verify().map_err(computation)?;
        if next.id != self.config.id || next.namespace() != self.config.namespace() {
            return Err(Error::Invalid("preset owner mismatch"));
        }
        if next.ui_revision() < self.config.ui_revision() {
            return Err(Error::Invalid("stale UI revision"));
        }
        if next.semantic_hash() == self.config.semantic_hash() {
            if next.revision != self.config.revision {
                return Err(Error::Invalid(
                    "unchanged analysis requires the current revision",
                ));
            }
        } else {
            if self.config.revision.checked_add(1) != Some(next.revision) {
                return Err(Error::Invalid("expected next analysis revision"));
            }
            self.current = Arc::new(replay(&next, self.history)?);
        }
        self.config = next;
        Ok(())
    }
}

fn replay(config: &ResolvedInstance, history: &History) -> Result<Matrix, Error> {
    if config.instrument != history.instrument
        || config.series_ref() != history.series_ref.as_deref()
        || config.calendar() != history.calendar
    {
        return Err(Error::Invalid("history binding mismatch"));
    }
    let mut fibonacci = Vec::new();
    for (id, region) in config.regions().iter().filter(|(_, region)| region.enabled) {
        match &region.params {
            RegionParameters::Ema { .. } => {}
            RegionParameters::Fibonacci { ratios } => fibonacci.push((id, ratios)),
            RegionParameters::Context {} => return Err(Error::Invalid("context input required")),
        }
    }
    let mut frames = Vec::with_capacity(config.frames.len());
    let anchor = config.intraday_anchor_minutes();
    for id in &config.frames {
        let (source, target) = Source::for_target(id, anchor).map_err(computation)?;
        let input = history
            .sources
            .get(source.id())
            .ok_or_else(|| Error::Conflict(format!("missing {} history for {id}", source.id())))?;
        let bars = aggregate(id, anchor, input).map_err(computation)?;
        let mut plan = crate::graph_call(|| {
            CandlePlan::for_frame(
                &config.periods,
                MAX_PLANS,
                target.interval(),
                config.revision,
            )
        })?;
        for (index, row) in bars.iter().enumerate() {
            crate::graph_call(|| {
                plan.step(index as u64 + 1, row.bar.close, Mode::Replay)
                    .map(|_| ())
            })?;
        }
        let mut levels = BTreeMap::new();
        if !fibonacci.is_empty() {
            let impulse = confirmed_impulse(&bars).map_err(computation)?;
            for &(id, ratios) in &fibonacci {
                let values = impulse.map(|leg| {
                    ratios
                        .iter()
                        .map(|&r| fibonacci_price(leg, r))
                        .collect::<Vec<_>>()
                });
                if values.iter().flatten().any(|value| !value.is_finite()) {
                    return Err(Error::Invalid("non-finite Fibonacci level"));
                }
                levels.insert(id.clone(), values);
            }
        }
        frames.push(Frame {
            timeframe: target.id(),
            source: source.id(),
            bars: bars.len(),
            last_date: bars.last().map(|row| row.bar.date.clone()),
            last_minute: bars.last().map(|row| row.minute),
            status: if bars.is_empty() {
                Readiness::Missing
            } else if plan.values().iter().any(Option::is_none) {
                Readiness::WarmingUp
            } else {
                Readiness::Ready
            },
            remaining: config
                .periods
                .iter()
                .map(|&period| (period as usize).saturating_sub(bars.len()))
                .collect(),
            ema: plan.values().to_vec(),
            fibonacci: levels,
        });
    }
    Ok(Matrix {
        instance: config.id.clone(),
        instrument: config.instrument.clone(),
        namespace: config.namespace().to_owned(),
        semantic_hash: config.semantic_hash().to_owned(),
        revision: config.revision,
        periods: config.periods.clone(),
        frames,
    })
}

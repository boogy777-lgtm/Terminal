//! Immutable daily forecast history, separate from candle ingestion and alerts.
use crate::{news, persistence, replay, storage, Error, Event, Runtime, BATCH, MAX_RECORD_BYTES};
use serde::{Deserialize, Serialize};
use terminal_analytics::macro_context::Change;
pub use terminal_analytics::macro_context::SeriesKey as TargetSeries;
use terminal_application::{
    journal::{Finality, Record, RecoveryJournal},
    snapshot::Snapshot,
};
use terminal_research::{
    evaluation::{self, Forecast, Model, Probabilities},
    hypotheses::Definition,
    Direction, Feature, Scope,
};

const FORMAT: u32 = 1;
const MAX_REVISIONS: u32 = 128;
const MAX_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Horizon {
    TradingBars(usize),
    Seconds(i64),
}

/// The runtime binding supplies the instrument, series, timeframe, namespace
/// and instance; lineage names the target and outcome contract within it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub as_of: String,
    pub target_lineage: String,
    pub horizon: Horizon,
}

impl Key {
    pub fn from_scope(as_of: &str, scope: &Scope) -> Self {
        Self {
            as_of: as_of.into(),
            target_lineage: scope.target.lineage.clone(),
            horizon: match &scope.definition {
                Definition::EmaTest(rule) => Horizon::TradingBars(rule.horizon_bars),
                Definition::MacroLeadLag(rule) => Horizon::Seconds(rule.target_span),
                Definition::Positioning(rule) => Horizon::Seconds(rule.target_span),
                Definition::PositioningStudy(rule) => {
                    Horizon::Seconds(rule.positioning.target_span)
                }
            },
        }
    }
}

pub struct Inputs<'a> {
    /// Pin the feature to the exact snapshot read by the caller, including
    /// source quality (which is not encoded in `Snapshot::id()`).
    pub snapshot: &'a Snapshot,
    /// Immutable version of the complete caller-supplied feature inputs.
    pub input_revision: &'a str,
    /// Actual publication time on the caller's Unix-second clock. Reuse it
    /// for retries; it must not predate the decision.
    pub published_at: i64,
    pub scope: &'a Scope,
    pub model: Option<&'a Model>,
    /// Research times are expressed here in Unix seconds.
    pub feature: Option<Feature>,
}

#[derive(Debug)]
pub struct CorrectedSnapshot {
    /// The original date and configuration, with changed bar inputs and with
    /// later daily bars excluded.
    pub snapshot: Snapshot,
    pub id: String,
    pub decision_at: i64,
}

#[derive(Debug, Clone, Copy)]
pub enum View {
    Original,
    /// Only the record actually issued for this close, never a hindsight substitute.
    KnownAt(i64),
    Corrected,
    Revision(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventReceipt {
    News(news::Receipt),
    Macro(news::MacroReceipt),
    MacroPair {
        previous: news::MacroReceipt,
        current: news::MacroReceipt,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    News,
    Macro,
}

/// The trusted owner supplies its approved policy; a revision identifies it in
/// the durable publication. This is not an authentication boundary.
pub struct EventPolicy {
    pub revision: String,
    pub permissions: Vec<EventPermission>,
}

pub struct EventPermission {
    pub kind: EventKind,
    pub namespace: news::Namespace,
    pub source: String,
}

pub struct EventDispatch<'a> {
    pub source: &'a str,
    pub policy: &'a EventPolicy,
    pub scope: &'a Scope,
    pub model: Option<&'a Model>,
    pub input_revision: &'a str,
    pub decision_at: i64,
    pub published_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Origin {
    Observed,
    /// The caller authorizes this exact source and pins the recorded extraction.
    Event {
        previous: u32,
        receipt: EventReceipt,
        source: String,
        policy_revision: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feature_contract: Option<String>,
    },
    /// Revision references are relative to the record's binding and key.
    Retrospective {
        original: u32,
        previous: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Outcome {
    Ready(#[serde(with = "probability_bits")] Probabilities),
    Uncalibrated(String),
    OutOfDomain(String),
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calibration {
    pub model_version: String,
    pub dataset_revision: String,
    pub validated_at: i64,
    /// Training, calibration, test start and test end in order.
    pub fitted_fold: [i64; 4],
    weight_bits: u64,
}

impl Calibration {
    pub fn weight(&self) -> f64 {
        f64::from_bits(self.weight_bits)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub key: Key,
    pub revision: u32,
    pub origin: Origin,
    pub snapshot_id: String,
    pub snapshot_seq: u64,
    pub config_revision: u64,
    pub decision_at: i64,
    pub published_at: i64,
    pub input_revision: String,
    pub calibration: Option<Calibration>,
    pub outcome: Outcome,
    context: Context,
    feature: Option<FeatureEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    calendar_revision: String,
    regime: String,
    definition_version: u32,
    settings: Settings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Settings {
    EmaTest {
        period: usize,
        zone: i64,
        rearm_bars: usize,
    },
    MacroLeadLag {
        factor: [String; 3],
        changes: [ChangeCode; 2],
        lag: usize,
        max_age: i64,
        threshold_bits: u64,
        inverse: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum ChangeCode {
    Absolute,
    Fraction,
    Log,
}

impl From<Change> for ChangeCode {
    fn from(change: Change) -> Self {
        match change {
            Change::Absolute => Self::Absolute,
            Change::Fraction => Self::Fraction,
            Change::Log => Self::Log,
        }
    }
}

impl From<ChangeCode> for Change {
    fn from(change: ChangeCode) -> Self {
        match change {
            ChangeCode::Absolute => Self::Absolute,
            ChangeCode::Fraction => Self::Fraction,
            ChangeCode::Log => Self::Log,
        }
    }
}

/// A news extractor may explicitly supply two observations of a named
/// macro factor. Other news output is valid but cannot become a feature.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewsFactor {
    instrument: String,
    series: String,
    lineage: String,
    start_at: i64,
    end_at: i64,
    from: f64,
    to: f64,
}

struct FactorEvidence {
    identity: [String; 3],
    start_at: i64,
    end_at: i64,
    available_at: i64,
    from: f64,
    to: f64,
}

impl TryFrom<&Scope> for Context {
    type Error = Error;

    fn try_from(scope: &Scope) -> Result<Self, Error> {
        let settings = match &scope.definition {
            Definition::EmaTest(rule) => Settings::EmaTest {
                period: rule.period,
                zone: rule.zone,
                rearm_bars: rule.rearm_bars,
            },
            Definition::MacroLeadLag(rule) => Settings::MacroLeadLag {
                factor: [
                    rule.factor.instrument.clone(),
                    rule.factor.series.clone(),
                    rule.factor.lineage.clone(),
                ],
                changes: [rule.factor_change.into(), rule.target_change.into()],
                lag: rule.lag,
                max_age: rule.max_age,
                threshold_bits: rule.threshold.to_bits(),
                inverse: rule.inverse,
            },
            // A research fold is not a calibrated production forecast profile.
            Definition::Positioning(_) | Definition::PositioningStudy(_) => {
                return Err(Error::Invalid("research-only hypothesis"))
            }
        };
        Ok(Self {
            calendar_revision: scope.calendar_revision.clone(),
            regime: scope.regime.clone(),
            definition_version: scope.definition.version(),
            settings,
        })
    }
}

impl Context {
    fn valid(&self, horizon: Horizon) -> bool {
        label(&self.calendar_revision)
            && label(&self.regime)
            && match (&self.settings, horizon) {
                (
                    Settings::EmaTest {
                        period,
                        zone,
                        rearm_bars,
                    },
                    Horizon::TradingBars(_),
                ) => {
                    matches!(self.definition_version, 1 | Definition::EMA_VERSION)
                        && (1..=terminal_domain::multiscale::MAX_PERIOD as usize).contains(period)
                        && *zone >= 0
                        && *rearm_bars > 0
                }
                (
                    Settings::MacroLeadLag {
                        factor,
                        lag,
                        max_age,
                        threshold_bits,
                        ..
                    },
                    Horizon::Seconds(_),
                ) => {
                    self.definition_version == Definition::VERSION
                        && factor.iter().all(|field| label(field))
                        && *lag > 0
                        && *max_age >= 0
                        && (0.0..=f64::MAX).contains(&f64::from_bits(*threshold_bits))
                }
                _ => false,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FeatureEvidence {
    event_at: i64,
    available_at: i64,
    decision_at: i64,
    signal: u8,
    value_bits: u64,
}

impl From<Feature> for FeatureEvidence {
    fn from(feature: Feature) -> Self {
        Self {
            event_at: feature.event_at,
            available_at: feature.available_at,
            decision_at: feature.decision_at,
            signal: match feature.signal {
                Direction::Down => 0,
                Direction::Flat => 1,
                Direction::Up => 2,
            },
            value_bits: feature.value.to_bits(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: u32,
    binding: String,
    publication: Publication,
}

struct SourceCandle {
    date: String,
    available_at: i64,
    origin: SourceOrigin,
}

enum SourceOrigin {
    Observed { detected_at_ms: i64 },
    Backfill,
    Corrected,
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

fn same_trigger(left: &EventReceipt, right: &EventReceipt) -> bool {
    fn macro_current(receipt: &EventReceipt) -> Option<&news::MacroReceipt> {
        match receipt {
            EventReceipt::Macro(current) | EventReceipt::MacroPair { current, .. } => Some(current),
            EventReceipt::News(_) => None,
        }
    }
    match (left, right) {
        (EventReceipt::News(a), EventReceipt::News(b)) => a == b,
        _ => match (macro_current(left), macro_current(right)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        },
    }
}

impl<J: RecoveryJournal> Runtime<J> {
    /// Rebuild the existing bar-confirmed technical structure from the
    /// committed candle state; event dispatch never advances that state.
    pub fn review_technical_structure(
        &self,
        settings: terminal_analytics::Settings<'_>,
    ) -> Result<terminal_analytics::Structure, Error> {
        self.committed_snapshot()?;
        terminal_analytics::review_with(&self.state.bars, settings)
            .map(|context| context.structure)
            .map_err(crate::computation)
    }

    /// Deliberate, independent publication step. Backfill, corrections and
    /// config activations cannot manufacture an original forecast.
    pub fn publish_forecast(&mut self, inputs: Inputs<'_>) -> Result<Publication, Error> {
        let snapshot = self.committed_snapshot()?;
        let decision_at = self.observed_at(&snapshot)?;
        let key = Key::from_scope(&snapshot.as_of, inputs.scope);
        let stream = self.forecast_stream(&key)?;
        let publication = self.evaluate(inputs, &snapshot, snapshot.id(), decision_at, None)?;
        let history = self.forecast_history(&key, &stream)?;
        self.append_forecast(&stream, &history, publication)
    }

    /// Record first, then dispatch. If dispatch fails or the process stops
    /// between the two writes, retrying the same sequence is safe.
    pub fn receive_news(
        &mut self,
        namespace: news::Namespace,
        sequence: u64,
        extraction: &news::Extraction,
        request: EventDispatch<'_>,
    ) -> Result<Publication, Error> {
        let receipt = news::NewsLog::new(&self.journal, namespace)?.record(sequence, extraction)?;
        self.dispatch_receipt(EventReceipt::News(receipt), request)
    }

    pub fn receive_macro(
        &mut self,
        namespace: news::Namespace,
        sequence: u64,
        vintage: &news::MacroVintage,
        baseline: Option<news::MacroReceipt>,
        request: EventDispatch<'_>,
    ) -> Result<Publication, Error> {
        let current = news::MacroLog::new(&self.journal, namespace)?.record(sequence, vintage)?;
        let receipt = match baseline {
            Some(previous) => EventReceipt::MacroPair { previous, current },
            None => EventReceipt::Macro(current),
        };
        self.dispatch_receipt(receipt, request)
    }

    /// Dispatch an already persisted input, including after a crash between
    /// receipt and forecast publication.
    pub fn dispatch_receipt(
        &mut self,
        receipt: EventReceipt,
        request: EventDispatch<'_>,
    ) -> Result<Publication, Error> {
        let snapshot = self.committed_snapshot()?;
        let key = Key::from_scope(&snapshot.as_of, request.scope);
        let stream = self.forecast_stream(&key)?;
        let history = self.forecast_history(&key, &stream)?;
        if let Some(recorded) = history.iter().find(|row| {
            matches!(&row.origin, Origin::Event { receipt: used, .. } if same_trigger(used, &receipt))
        }) {
            let (kind, namespace) = match &receipt {
                EventReceipt::News(r) => (EventKind::News, r.namespace()),
                EventReceipt::Macro(r) | EventReceipt::MacroPair { current: r, .. } => (EventKind::Macro, r.namespace()),
            };
            let authorized = request.policy.permissions.iter().any(|p| {
                p.kind == kind && &p.namespace == namespace && p.source == request.source
            });
            let model_matches = match (request.model, &recorded.calibration) {
                (None, None) => true,
                (Some(model), Some(calibration)) => model.dataset_revision == calibration.dataset_revision
                    && (!matches!(&recorded.outcome, Outcome::Ready(_))
                        || model.model_version() == calibration.model_version)
                    && model.usable_at() == calibration.validated_at
                    && model.calibration_weight().to_bits() == calibration.weight_bits
                    && [model.fitted_fold.train_from, model.fitted_fold.calibrate_from,
                        model.fitted_fold.test_from, model.fitted_fold.test_until] == calibration.fitted_fold,
                _ => false,
            };
            if authorized
                && matches!(&recorded.origin, Origin::Event { receipt: stored, source, policy_revision, .. }
                    if stored == &receipt && source == request.source && policy_revision == &request.policy.revision)
                && recorded.context == Context::try_from(request.scope)?
                && recorded.input_revision == request.input_revision
                && recorded.decision_at == request.decision_at
                && recorded.published_at == request.published_at
                && model_matches
            {
                return Ok(recorded.clone());
            }
            return Err(Error::Conflict("conflicting event dispatch retry".into()));
        }
        let previous = history
            .last()
            .ok_or(Error::Invalid("missing original forecast"))?
            .revision;
        self.publish_event_forecast(
            previous,
            receipt,
            request.source,
            request.policy,
            request.decision_at,
            Inputs {
                snapshot: &snapshot,
                input_revision: request.input_revision,
                published_at: request.published_at,
                scope: request.scope,
                model: request.model,
                feature: None,
            },
        )
    }

    /// Publish an authorized live event reforecast without applying a technical
    /// transition. The owner supplies an approved policy; receipt evidence is
    /// independently checked against the journal.
    pub fn publish_event_forecast(
        &mut self,
        previous: u32,
        receipt: EventReceipt,
        source: &str,
        policy: &EventPolicy,
        decision_at: i64,
        inputs: Inputs<'_>,
    ) -> Result<Publication, Error> {
        let snapshot = self.committed_snapshot()?;
        let key = Key::from_scope(&snapshot.as_of, inputs.scope);
        let stream = self.forecast_stream(&key)?;
        let history = self.forecast_history(&key, &stream)?;
        let prior = previous
            .checked_sub(1)
            .and_then(|index| history.get(index as usize))
            .ok_or(Error::Invalid("missing previous forecast"))?;
        if snapshot.seq < prior.snapshot_seq
            || snapshot.available_at > decision_at
            || decision_at < prior.published_at
        {
            return Err(Error::Invalid("event forecast live predecessor"));
        }
        if history.iter().any(|row| {
            matches!(&row.origin, Origin::Event { receipt: used, .. } if same_trigger(used, &receipt))
                && row.revision != previous.saturating_add(1)
        }) {
            return Err(Error::Invalid("event receipt already consumed"));
        }
        let (kind, namespace) = match &receipt {
            EventReceipt::News(receipt) => (EventKind::News, receipt.namespace()),
            EventReceipt::Macro(receipt) => (EventKind::Macro, receipt.namespace()),
            EventReceipt::MacroPair { current, .. } => (EventKind::Macro, current.namespace()),
        };
        if !policy.permissions.iter().any(|permission| {
            permission.kind == kind
                && &permission.namespace == namespace
                && permission.source == source
        }) {
            return Err(Error::Invalid("event trigger not authorized"));
        }
        if inputs.feature.is_some() {
            return Err(Error::Invalid(
                "event feature must come from recorded evidence",
            ));
        }
        let context = Context::try_from(inputs.scope)?;
        let feature = self.event_feature(
            &receipt,
            source,
            &policy.revision,
            decision_at,
            (&context, key.horizon),
            true,
        )?;
        let mut publication = self.evaluate(
            Inputs { feature, ..inputs },
            &snapshot,
            snapshot.id(),
            decision_at,
            None,
        )?;
        publication.revision = previous
            .checked_add(1)
            .ok_or(Error::Capacity("forecast revisions per close and target"))?;
        publication.origin = Origin::Event {
            previous,
            receipt,
            source: source.into(),
            policy_revision: policy.revision.clone(),
            feature_contract: Some("macro-factor.v1".into()),
        };
        publication.check_event_revision(&history[0], prior)?;
        self.append_forecast(&stream, &history, publication)
    }

    fn event_feature(
        &self,
        receipt: &EventReceipt,
        source: &str,
        policy_revision: &str,
        decision_at: i64,
        target: (&Context, Horizon),
        derive: bool,
    ) -> Result<Option<Feature>, Error> {
        let (context, horizon) = target;
        if !label(source) || !label(policy_revision) {
            return Err(Error::Invalid("event trigger authorization"));
        }
        let (actual_source, factor) = match receipt {
            EventReceipt::News(receipt) => {
                if !matches!(receipt.namespace(), news::Namespace::Live(_)) {
                    return Err(Error::Invalid("event trigger namespace"));
                }
                let log = news::NewsLog::new(&self.journal, receipt.namespace().clone())?;
                let point = log.pin(decision_at)?;
                let extraction = log
                    .replay(&point, receipt)?
                    .ok_or(Error::Invalid("news trigger not available"))?;
                let output: serde_json::Value = serde_json::from_str(&extraction.output)
                    .map_err(|_| Error::Invalid("news feature output"))?;
                let factor = output
                    .get("macro_factor")
                    .filter(|_| derive)
                    .map(|value| {
                        let f: NewsFactor = serde_json::from_value(value.clone())
                            .map_err(|_| Error::Invalid("news factor schema"))?;
                        if f.end_at > extraction.input_available_at {
                            return Err(Error::Invalid("news factor postdates input"));
                        }
                        Ok(FactorEvidence {
                            identity: [f.instrument, f.series, f.lineage],
                            start_at: f.start_at,
                            end_at: f.end_at,
                            available_at: extraction.available_at,
                            from: f.from,
                            to: f.to,
                        })
                    })
                    .transpose()?;
                (extraction.source, factor)
            }
            EventReceipt::Macro(receipt) => {
                if !matches!(receipt.namespace(), news::Namespace::Live(_)) {
                    return Err(Error::Invalid("event trigger namespace"));
                }
                let log = news::MacroLog::new(&self.journal, receipt.namespace().clone())?;
                let point = log.pin(decision_at)?;
                let vintage = log
                    .replay(&point, receipt)?
                    .ok_or(Error::Invalid("macro trigger not available"))?;
                (vintage.source, None)
            }
            EventReceipt::MacroPair { previous, current } => {
                if previous.namespace() != current.namespace()
                    || !matches!(current.namespace(), news::Namespace::Live(_))
                {
                    return Err(Error::Invalid("macro pair namespace"));
                }
                let log = news::MacroLog::new(&self.journal, current.namespace().clone())?;
                let point = log.pin(decision_at)?;
                let from = log
                    .replay(&point, previous)?
                    .ok_or(Error::Invalid("macro baseline not available"))?;
                let to = log
                    .replay(&point, current)?
                    .ok_or(Error::Invalid("macro trigger not available"))?;
                if from.source != to.source
                    || from.instrument != to.instrument
                    || from.series != to.series
                    || from.lineage != to.lineage
                {
                    return Err(Error::Invalid("macro pair identity"));
                }
                let factor = FactorEvidence {
                    identity: [to.instrument, to.series, to.lineage],
                    start_at: from.observation_at,
                    end_at: to.observation_at,
                    available_at: from.received_at.max(to.received_at),
                    from: from
                        .value
                        .parse()
                        .map_err(|_| Error::Invalid("macro baseline value"))?,
                    to: to
                        .value
                        .parse()
                        .map_err(|_| Error::Invalid("macro current value"))?,
                };
                (to.source, Some(factor))
            }
        };
        if actual_source != source {
            return Err(Error::Invalid("event trigger source"));
        }
        let Some(factor) = factor else {
            return Ok(None);
        };
        if factor.start_at <= 0
            || factor.end_at <= factor.start_at
            || factor.end_at > factor.available_at
            || factor.available_at > decision_at
            || !factor.from.is_finite()
            || !factor.to.is_finite()
            || !factor.identity.iter().all(|field| label(field))
        {
            return Err(Error::Invalid("event factor evidence"));
        }
        let Settings::MacroLeadLag {
            factor: expected,
            changes,
            inverse,
            lag,
            ..
        } = &context.settings
        else {
            return Ok(None);
        };
        if &factor.identity != expected {
            return Err(Error::Invalid("event factor identity"));
        }
        // The research model joins the immediately preceding canonical
        // interval to a target interval. A late revision is not a new
        // on-boundary feature; without the full calendar join, fail closed.
        if *lag != 1
            || factor.end_at != decision_at
            || !matches!(horizon, Horizon::Seconds(span) if factor.end_at.checked_sub(factor.start_at) == Some(span))
        {
            return Ok(None);
        }
        let value = Change::from(changes[0])
            .apply(factor.from, factor.to)
            .map_err(|_| Error::Invalid("event factor transformation"))?;
        let score = if *inverse { -value } else { value };
        let signal = if score > 0.0 {
            Direction::Up
        } else if score < 0.0 {
            Direction::Down
        } else {
            Direction::Flat
        };
        Ok(Some(Feature {
            event_at: factor.end_at,
            available_at: factor.available_at,
            decision_at,
            signal,
            value,
        }))
    }

    /// Obtain the input view for one committed correction or late insert. The
    /// returned snapshot must be supplied with the features used for recomputation.
    pub fn corrected_forecast_snapshot(
        &self,
        key: &Key,
        change_sequence: u64,
    ) -> Result<CorrectedSnapshot, Error> {
        self.committed_snapshot()?;
        let stream = self.forecast_stream(key)?;
        let history = self.forecast_history(key, &stream)?;
        let original = history
            .first()
            .ok_or(Error::Invalid("missing original forecast"))?;
        self.corrected_snapshot(original, change_sequence)
    }

    /// Append the next revision of the same target/date, naming both the
    /// preceding revision and the committed market change. An exact retry is
    /// harmless, even after later revisions have been appended.
    pub fn recompute_forecast(
        &mut self,
        key: &Key,
        previous: u32,
        change_sequence: u64,
        inputs: Inputs<'_>,
    ) -> Result<Publication, Error> {
        self.committed_snapshot()?;
        let stream = self.forecast_stream(key)?;
        let history = self.forecast_history(key, &stream)?;
        let prior = previous
            .checked_sub(1)
            .and_then(|index| history.get(index as usize))
            .ok_or(Error::Invalid("missing previous forecast"))?;
        if change_sequence <= prior.snapshot_seq
            || &Key::from_scope(&key.as_of, inputs.scope) != key
        {
            return Err(Error::Invalid("forecast correction identity"));
        }
        let original = &history[0];
        let corrected = self.corrected_snapshot(original, change_sequence)?;
        let publication = self.evaluate(
            inputs,
            &corrected.snapshot,
            corrected.id,
            corrected.decision_at,
            Some((original, prior)),
        )?;
        self.append_forecast(&stream, &history, publication)
    }

    /// Select durable evidence; this never runs a model or creates a forecast.
    pub fn replay_forecast(&self, key: &Key, view: View) -> Result<Option<Publication>, Error> {
        let stream = self.forecast_stream(key)?;
        let mut history = self.forecast_history(key, &stream)?.into_iter();
        Ok(match view {
            View::Original => history.next(),
            View::KnownAt(at) if at > 0 => history.rfind(|row| {
                !matches!(row.origin, Origin::Retrospective { .. }) && row.published_at <= at
            }),
            View::Corrected => history
                .clone()
                .rfind(|row| matches!(row.origin, Origin::Retrospective { .. }))
                .or_else(|| history.next_back()),
            View::Revision(n) if n > 0 => history.nth((n - 1) as usize),
            _ => return Err(Error::Invalid("forecast replay position")),
        })
    }

    fn committed_snapshot(&self) -> Result<std::sync::Arc<Snapshot>, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        self.channel
            .snapshot()
            .filter(|snapshot| snapshot.seq == self.applied)
            .ok_or(Error::Invalid("no committed daily snapshot"))
    }

    fn forecast_stream(&self, key: &Key) -> Result<String, Error> {
        terminal_domain::validate_date(&key.as_of, 0).map_err(crate::computation)?;
        if !label(&key.target_lineage) {
            return Err(Error::Invalid("forecast target lineage"));
        }
        let horizon = match key.horizon {
            Horizon::TradingBars(n) if n > 0 => format!("bars:{n}"),
            Horizon::Seconds(n) if n > 0 => format!("seconds:{n}"),
            _ => return Err(Error::Invalid("forecast horizon")),
        };
        let partition = &self.key.stream;
        Ok(format!(
            "forecast.v{FORMAT}:graph.v{}:{}:{partition}:{}:{}:{}",
            terminal_application::snapshot::GRAPH_VERSION,
            partition.len(),
            key.as_of,
            horizon,
            key.target_lineage
        ))
    }

    fn source_candle(&self, seq: u64) -> Result<SourceCandle, Error> {
        if seq == 0 || seq > self.applied {
            return Err(Error::Invalid("uncommitted forecast source"));
        }
        let mut entries = Vec::new();
        self.journal
            .read_events_into(&self.key.stream, seq - 1, 1, &mut entries)
            .map_err(storage)?;
        let [entry] = entries.as_slice() else {
            return Err(Error::Invalid("missing forecast source"));
        };
        let available = persistence::availability(entry)?;
        let meta = entry
            .metadata
            .as_ref()
            .ok_or(Error::Invalid("forecast source metadata"))?;
        if entry.record.sequence != seq
            || entry.record.revision == 0
            || entry.record.payload.len() > MAX_RECORD_BYTES
            || meta.finality != Finality::Final
            || meta.quality != format!("{:?}", self.profile.quality)
            || meta.received_at != available
            || available <= 0
            || entry.record.timestamp > available
        {
            return Err(Error::Invalid("forecast source envelope"));
        }
        let event = serde_json::from_slice(&entry.record.payload)
            .map_err(|_| Error::Invalid("forecast source schema"))?;
        let Event::CandleClosed {
            date, detected_at, ..
        } = event
        else {
            return Err(Error::Invalid("forecast source is not a close"));
        };
        let origin = match (meta.event_type.as_str(), detected_at) {
            ("CandleClosed", Some(detected_at_ms)) if detected_at_ms > 0 => {
                SourceOrigin::Observed { detected_at_ms }
            }
            ("CandleClosed", None) => SourceOrigin::Backfill,
            ("DataCorrected", None) => SourceOrigin::Corrected,
            _ => return Err(Error::Invalid("forecast source event type")),
        };
        if meta.event_id != format!("daily:{date}") {
            return Err(Error::Invalid("forecast source event identity"));
        }
        Ok(SourceCandle {
            date,
            available_at: available,
            origin,
        })
    }

    fn observed_at(&self, snapshot: &Snapshot) -> Result<i64, Error> {
        let source = self.source_candle(snapshot.seq)?;
        match source.origin {
            SourceOrigin::Observed { detected_at_ms }
                if source.date == snapshot.as_of
                    && source.available_at == snapshot.available_at =>
            {
                Ok(source.available_at.max(detected_at_ms.div_euclid(1_000)))
            }
            _ => Err(Error::Invalid("forecast requires an observed close")),
        }
    }

    fn corrected_snapshot(
        &self,
        original: &Publication,
        through: u64,
    ) -> Result<CorrectedSnapshot, Error> {
        let as_of = &original.key.as_of;
        let source = self.source_candle(through)?;
        if through <= original.snapshot_seq
            || source.available_at < original.decision_at
            || !match source.origin {
                SourceOrigin::Corrected => source.date <= *as_of,
                SourceOrigin::Backfill => source.date < *as_of,
                SourceOrigin::Observed { .. } => false,
            }
        {
            return Err(Error::Invalid(
                "forecast requires a correction or late insert at or before as_of",
            ));
        }
        let (mut state, _) = replay(
            &self.journal,
            &self.profile,
            self.state.series.as_ref(),
            &self.key,
            through,
            None,
        )?;
        let index = state
            .lookup(as_of)
            .map_err(|_| Error::Invalid("forecast as_of missing from history"))?;
        let trimmed = index + 1 != state.bars.len();
        if trimmed || state.revision != original.config_revision {
            state.bars.truncate(index + 1);
            state.metadata.truncate(index + 1);
            let original_snapshot = self
                .historical(original.snapshot_seq)?
                .ok_or(Error::Invalid("missing original forecast snapshot"))?;
            let periods = original_snapshot
                .ema
                .into_iter()
                .map(|(period, _)| period)
                .collect::<Vec<_>>();
            state.plan = state.prepare(
                &periods,
                original.config_revision,
                crate::plan_budget(self.profile.budget),
            )?;
            state.periods = periods;
            state.revision = original.config_revision;
        }
        let snapshot = state
            .snapshot(&self.profile)?
            .ok_or(Error::Invalid("missing corrected snapshot"))?;
        if snapshot.available_at != source.available_at {
            return Err(Error::Invalid("corrected snapshot availability"));
        }
        let mut id = snapshot.id();
        if trimmed {
            // A sequence can supply corrected prefixes for multiple older closes.
            id.push_str(&format!(":as-of:{as_of}"));
        }
        Ok(CorrectedSnapshot {
            snapshot,
            id,
            decision_at: source.available_at,
        })
    }

    fn evaluate(
        &self,
        inputs: Inputs<'_>,
        snapshot: &Snapshot,
        snapshot_id: String,
        decision_at: i64,
        links: Option<(&Publication, &Publication)>,
    ) -> Result<Publication, Error> {
        let scope = inputs.scope;
        let binding = &snapshot.binding;
        if inputs.snapshot != snapshot
            || scope.target.instrument != binding.instrument
            || scope.target.series != binding.series
            || scope.timeframe != binding.timeframe
        {
            return Err(Error::Invalid(
                "forecast input binding or snapshot mismatch",
            ));
        }
        let context = Context::try_from(scope)?;
        let (revision, origin, original_at) = match links {
            None => (1, Origin::Observed, decision_at),
            Some((original, previous)) => (
                previous.revision + 1,
                Origin::Retrospective {
                    original: original.revision,
                    previous: previous.revision,
                },
                original.decision_at,
            ),
        };
        let calibration = inputs.model.map(|model| {
            let fold = model.fitted_fold;
            Calibration {
                model_version: model.model_version().into(),
                dataset_revision: model.dataset_revision.clone(),
                validated_at: model.usable_at(),
                fitted_fold: [
                    fold.train_from,
                    fold.calibrate_from,
                    fold.test_from,
                    fold.test_until,
                ],
                weight_bits: model.calibration_weight().to_bits(),
            }
        });
        let mut publication = Publication {
            key: Key::from_scope(&snapshot.as_of, scope),
            revision,
            origin,
            snapshot_id,
            snapshot_seq: snapshot.seq,
            config_revision: snapshot.config_revision,
            decision_at,
            published_at: inputs.published_at,
            input_revision: inputs.input_revision.into(),
            context,
            feature: inputs.feature.map(Into::into),
            calibration,
            outcome: Outcome::Unavailable("not evaluated".into()),
        };
        publication.validate_inputs(original_at)?;
        if let Some((original, previous)) = links {
            publication.check_revision(original, previous)?;
        }
        publication.outcome = match evaluation::forecast(inputs.model, scope, inputs.feature) {
            Forecast::Ready { probabilities, .. } => Outcome::Ready(probabilities),
            Forecast::Uncalibrated(reason) => Outcome::Uncalibrated(reason.into()),
            Forecast::OutOfDomain(reason) => Outcome::OutOfDomain(reason.into()),
            Forecast::Unavailable(reason) => Outcome::Unavailable(reason.into()),
        };
        Ok(publication)
    }

    fn append_forecast(
        &self,
        stream: &str,
        history: &[Publication],
        publication: Publication,
    ) -> Result<Publication, Error> {
        let sequence = u64::from(publication.revision);
        if let Some(recorded) = history.get((sequence - 1) as usize) {
            return if recorded == &publication {
                Ok(recorded.clone())
            } else {
                Err(Error::Conflict("conflicting forecast retry".into()))
            };
        }
        if publication.revision > MAX_REVISIONS {
            return Err(Error::Capacity("forecast revisions per close and target"));
        }
        let timestamp = publication.published_at;
        let revision = publication.revision;
        let payload = serde_json::to_vec(&Envelope {
            format: FORMAT,
            binding: self.key.stream.clone(),
            publication: publication.clone(),
        })
        .map_err(|_| Error::Invalid("forecast encoding"))?;
        if payload.len() > MAX_BYTES {
            return Err(Error::Capacity("forecast record bytes"));
        }
        self.journal
            .append(
                stream,
                &[Record {
                    sequence,
                    timestamp,
                    revision,
                    payload,
                }],
            )
            .map_err(storage)?;
        Ok(publication)
    }

    fn forecast_history(&self, key: &Key, stream: &str) -> Result<Vec<Publication>, Error> {
        let through = self.journal.cursor(stream).map_err(storage)?;
        if through > u64::from(MAX_REVISIONS) {
            return Err(Error::Invalid("forecast history exceeds revision limit"));
        }
        let mut history: Vec<Publication> = Vec::new();
        while (history.len() as u64) < through {
            let after = history.len() as u64;
            let limit = (through - after).min(BATCH as u64) as usize;
            let records = self.journal.read(stream, after, limit).map_err(storage)?;
            if records.is_empty() || records.len() > limit {
                return Err(Error::Invalid("missing forecast history page"));
            }
            for record in records {
                if record.sequence != history.len() as u64 + 1 || record.payload.len() > MAX_BYTES {
                    return Err(Error::Invalid("forecast history continuity"));
                }
                let Envelope {
                    format,
                    binding,
                    publication,
                } = serde_json::from_slice(&record.payload)
                    .map_err(|_| Error::Invalid("forecast record schema or probabilities"))?;
                if format != FORMAT
                    || binding != self.key.stream
                    || &publication.key != key
                    || u64::from(record.revision) != record.sequence
                    || record.revision != publication.revision
                    || record.timestamp != publication.published_at
                {
                    return Err(Error::Invalid("forecast record binding or envelope"));
                }
                let original_at = if let (Some(original), Some(previous)) =
                    (history.first(), history.last())
                {
                    match &publication.origin {
                        Origin::Event {
                            receipt,
                            source,
                            policy_revision,
                            feature_contract,
                            ..
                        } => {
                            publication.check_event_revision(original, previous)?;
                            if history.iter().any(|row| {
                                matches!(&row.origin, Origin::Event { receipt: used, .. } if same_trigger(used, receipt))
                            }) {
                                return Err(Error::Invalid("event receipt already consumed"));
                            }
                            let snapshot = self
                                .historical(publication.snapshot_seq)?
                                .ok_or(Error::Invalid("missing event snapshot"))?;
                            if snapshot.id() != publication.snapshot_id
                                || snapshot.as_of != publication.key.as_of
                                || snapshot.config_revision != publication.config_revision
                                || snapshot.available_at > publication.decision_at
                            {
                                return Err(Error::Invalid("event snapshot provenance"));
                            }
                            let derive = match feature_contract.as_deref() {
                                None => false,
                                Some("macro-factor.v1") => true,
                                Some(_) => return Err(Error::Invalid("event feature contract")),
                            };
                            let feature = self.event_feature(
                                receipt,
                                source,
                                policy_revision,
                                publication.decision_at,
                                (&publication.context, publication.key.horizon),
                                derive,
                            )?;
                            if derive && feature.map(FeatureEvidence::from) != publication.feature {
                                return Err(Error::Invalid("event feature provenance"));
                            }
                            publication.decision_at
                        }
                        _ => {
                            publication.check_revision(original, previous)?;
                            let corrected =
                                self.corrected_snapshot(original, publication.snapshot_seq)?;
                            publication.check_snapshot(
                                &corrected.snapshot,
                                &corrected.id,
                                corrected.decision_at,
                            )?;
                            original.decision_at
                        }
                    }
                } else {
                    if publication.origin != Origin::Observed
                        || publication.snapshot_seq > self.applied
                    {
                        return Err(Error::Invalid("forecast original link"));
                    }
                    let original = self
                        .historical(publication.snapshot_seq)?
                        .ok_or(Error::Invalid("missing original snapshot"))?;
                    publication.check_snapshot(
                        &original,
                        &original.id(),
                        self.observed_at(&original)?,
                    )?;
                    publication.decision_at
                };
                publication.validate_inputs(original_at)?;
                match &publication.outcome {
                    Outcome::Ready(_)
                        if publication.calibration.is_some() && publication.feature.is_some() => {}
                    Outcome::Uncalibrated(reason)
                    | Outcome::OutOfDomain(reason)
                    | Outcome::Unavailable(reason)
                        if label(reason) => {}
                    _ => return Err(Error::Invalid("forecast suitability")),
                }
                history.push(publication);
            }
        }
        Ok(history)
    }
}

impl Publication {
    fn check_event_revision(&self, original: &Self, previous: &Self) -> Result<(), Error> {
        if !matches!(&self.origin, Origin::Event { previous: n, .. } if *n == previous.revision)
            || self.snapshot_seq < previous.snapshot_seq
            || self.decision_at < previous.published_at
            || self.published_at < self.decision_at
            || self.context != original.context
        {
            return Err(Error::Invalid("forecast event revision link"));
        }
        Ok(())
    }

    fn check_revision(&self, original: &Self, previous: &Self) -> Result<(), Error> {
        if self.origin
            != (Origin::Retrospective {
                original: original.revision,
                previous: previous.revision,
            })
            || self.snapshot_seq <= previous.snapshot_seq
            || self.decision_at < previous.decision_at
            || self.published_at < previous.published_at
        {
            return Err(Error::Invalid("forecast revision link"));
        }
        let current = &self.context;
        let original = &original.context;
        if current.definition_version != original.definition_version
            || current.settings != original.settings
            || current.calendar_revision != original.calendar_revision
        {
            return Err(Error::Invalid("forecast target definition changed"));
        }
        Ok(())
    }

    fn check_snapshot(&self, snapshot: &Snapshot, id: &str, decision_at: i64) -> Result<(), Error> {
        if self.snapshot_id != id
            || self.key.as_of != snapshot.as_of
            || self.config_revision != snapshot.config_revision
            || self.decision_at != decision_at
        {
            return Err(Error::Invalid("forecast snapshot provenance"));
        }
        Ok(())
    }

    fn validate_inputs(&self, original_at: i64) -> Result<(), Error> {
        if self.published_at < self.decision_at {
            return Err(Error::Invalid("forecast publication predates decision"));
        }
        if !label(&self.input_revision) || !self.context.valid(self.key.horizon) {
            return Err(Error::Invalid("forecast input revision or scope"));
        }
        if let Some(feature) = &self.feature {
            if feature.event_at <= 0
                || feature.event_at > original_at
                || feature.event_at > feature.available_at
                || feature.available_at > feature.decision_at
                || feature.decision_at != self.decision_at
                || feature.signal > 2
                || !f64::from_bits(feature.value_bits).is_finite()
            {
                return Err(Error::Invalid("forecast feature timing or value"));
            }
        }
        if let Some(calibration) = &self.calibration {
            let fold = calibration.fitted_fold;
            if !label(&calibration.model_version)
                || !label(&calibration.dataset_revision)
                || !(0.0..=1.0).contains(&calibration.weight())
                || !fold.windows(2).all(|p| p[0] < p[1])
                || fold[3] > calibration.validated_at
                || calibration.validated_at > original_at
            {
                return Err(Error::Invalid("forecast calibration timing or provenance"));
            }
        }
        Ok(())
    }
}

mod probability_bits {
    use super::*;

    pub fn serialize<S: serde::Serializer>(value: &Probabilities, s: S) -> Result<S::Ok, S::Error> {
        [value.down, value.flat, value.up]
            .map(f64::to_bits)
            .serialize(s)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Probabilities, D::Error> {
        let bits = <[u64; 3]>::deserialize(d)?;
        Probabilities::checked(bits.map(f64::from_bits))
            .ok_or_else(|| serde::de::Error::custom("invalid forecast distribution"))
    }
}

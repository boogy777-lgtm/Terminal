use crate::{Dataset, Direction, Error, Example, Feature, Scope};

pub const MODEL_VERSION: &str = "terminal.frequency-shrinkage.v1";

const CLASS_COUNT: usize = 3;
const SHRINKAGE: f64 = 6.0;
const CALIBRATION_WEIGHTS: [f64; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];
const BIN_COUNT: usize = 5;
const PROBABILITY_SUM_TOLERANCE: f64 = 1e-12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fold {
    pub train_from: i64,
    pub calibrate_from: i64,
    pub test_from: i64,
    pub test_until: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Plan<'a> {
    pub folds: &'a [Fold],
    pub gap: i64,
    pub as_of: i64,
    pub min_train: usize,
    pub min_calibration: usize,
    pub min_test: usize,
    pub min_test_per_direction: usize,
    pub min_brier_gain: f64,
    pub min_effect: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Insufficient,
    Tested,
    Supported,
    Rejected,
}

#[derive(Debug, PartialEq)]
pub struct Report {
    pub model_version: &'static str,
    /// Implemented definition at evaluation, not validation of caller-provided data.
    pub definition_version: u32,
    pub dataset_revision: String,
    pub scope: Scope,
    pub as_of: i64,
    pub gap: i64,
    pub status: Status,
    pub folds: Vec<FoldReport>,
    /// Range of held-out effects across sufficiently populated folds.
    /// This describes temporal stability, not a confidence interval.
    pub effect_range: Option<(f64, f64)>,
    /// Only present when all predeclared fold gates pass. No auto-retraining.
    pub model: Option<Model>,
}

#[derive(Debug, PartialEq)]
pub struct FoldReport {
    pub fold: Fold,
    pub status: Status,
    pub train: usize,
    pub calibration: usize,
    pub test: usize,
    pub purged: usize,
    pub pending_test: usize,
    pub effect: Option<f64>,
    pub calibration_weight: Option<f64>,
    /// Empirical frequencies from the training window; also the full-feature
    /// ablation since this model has exactly one categorical feature.
    pub baseline: Option<Metrics>,
    pub candidate: Option<Metrics>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Metrics {
    pub n: usize,
    pub log_loss: f64,
    /// Average sum of squared errors across the three outputs (range 0..=2).
    pub brier: f64,
    /// Five equal-width bins per outcome class, in Down/Flat/Up order.
    pub reliability: [[Reliability; BIN_COUNT]; CLASS_COUNT],
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reliability {
    pub count: usize,
    pub mean_probability: f64,
    pub observed_frequency: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probabilities {
    pub down: f64,
    pub flat: f64,
    pub up: f64,
}

impl Probabilities {
    pub fn checked(values: [f64; CLASS_COUNT]) -> Option<Self> {
        let [down, flat, up] = values;
        (values.into_iter().all(|p| (0.0..=1.0).contains(&p))
            && (down + flat + up - 1.0).abs() <= PROBABILITY_SUM_TOLERANCE)
            .then_some(Self { down, flat, up })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Forecast {
    Uncalibrated(&'static str),
    OutOfDomain(&'static str),
    Unavailable(&'static str),
    Ready {
        probabilities: Probabilities,
        model_version: &'static str,
        validated_at: i64,
    },
}

#[derive(Debug, PartialEq)]
pub struct Model {
    scope: Scope,
    model_version: &'static str,
    definition_version: u32,
    pub dataset_revision: String,
    pub fitted_fold: Fold,
    usable_at: i64,
    frequencies: Frequencies,
    weight: f64,
}

impl Model {
    pub fn model_version(&self) -> &'static str {
        self.model_version
    }

    /// Formula version recorded at fitting, distinct from the model algorithm.
    pub fn definition_version(&self) -> u32 {
        self.definition_version
    }

    pub fn usable_at(&self) -> i64 {
        self.usable_at
    }

    pub fn calibration_weight(&self) -> f64 {
        self.weight
    }
}

pub fn forecast(model: Option<&Model>, expected: &Scope, feature: Option<Feature>) -> Forecast {
    let Some(model) = model else {
        return Forecast::Uncalibrated("no model passed the held-out acceptance gates");
    };
    if model.scope != *expected || model.definition_version != expected.definition.version() {
        return Forecast::OutOfDomain("scope, hypothesis settings or lineage has changed");
    }
    let Some(feature) = feature.filter(|f| f.valid() && expected.definition.accepts_feature(*f))
    else {
        return Forecast::Unavailable("missing, stale, invalid or not-yet-known feature");
    };
    if feature.decision_at < model.usable_at {
        return Forecast::Uncalibrated("acceptance results were not yet known at decision time");
    }
    let Some(probabilities) =
        Probabilities::checked(model.frequencies.predict(feature.signal, model.weight))
    else {
        return Forecast::Unavailable("model produced an invalid probability distribution");
    };
    Forecast::Ready {
        probabilities,
        model_version: model.model_version,
        validated_at: model.usable_at,
    }
}

pub fn walk_forward(data: &Dataset, plan: Plan<'_>) -> Result<Report, Error> {
    let mut evaluation = WalkForward::start(data, plan)?;
    for &fold in plan.folds {
        evaluation.advance(data, fold);
    }
    Ok(evaluation.finish(data))
}

/// Validated run state. The drivers keep the input dataset and fold order fixed.
pub(crate) struct WalkForward {
    gap: i64,
    as_of: i64,
    min_train: usize,
    min_calibration: usize,
    min_test: usize,
    min_test_per_direction: usize,
    min_brier_gain: f64,
    min_effect: f64,
    reports: Vec<FoldReport>,
    fitted: Option<(Frequencies, f64)>,
}

impl WalkForward {
    pub(crate) fn start(data: &Dataset, plan: Plan<'_>) -> Result<Self, Error> {
        validate(data, plan)?;
        let Plan {
            folds,
            gap,
            as_of,
            min_train,
            min_calibration,
            min_test,
            min_test_per_direction,
            min_brier_gain,
            min_effect,
        } = plan;
        Ok(Self {
            gap,
            as_of,
            min_train,
            min_calibration,
            min_test,
            min_test_per_direction,
            min_brier_gain,
            min_effect,
            reports: Vec::with_capacity(folds.len()),
            fitted: None,
        })
    }

    pub(crate) fn completed_folds(&self) -> usize {
        self.reports.len()
    }

    pub(crate) fn advance(&mut self, data: &Dataset, fold: Fold) {
        let (report, fitted) = evaluate_fold(data, self, fold);
        self.reports.push(report);
        self.fitted = fitted;
    }

    pub(crate) fn finish(self, data: &Dataset) -> Report {
        let status = if self.reports.iter().any(|r| r.status == Status::Rejected) {
            Status::Rejected
        } else if self.reports.iter().all(|r| r.status == Status::Supported) {
            Status::Supported
        } else if self
            .reports
            .iter()
            .any(|r| r.status == Status::Insufficient)
        {
            Status::Insufficient
        } else {
            Status::Tested
        };
        let mut effects = self.reports.iter().filter_map(|r| r.effect);
        let effect_range = effects
            .next()
            .map(|first| effects.fold((first, first), |(lo, hi), x| (lo.min(x), hi.max(x))));
        let model = self
            .fitted
            .filter(|_| status == Status::Supported)
            .zip(self.reports.last())
            .map(|((frequencies, weight), last)| Model {
                scope: data.scope.clone(),
                model_version: MODEL_VERSION,
                definition_version: data.scope.definition.version(),
                dataset_revision: data.revision.clone(),
                fitted_fold: last.fold,
                usable_at: self.as_of,
                frequencies,
                weight,
            });
        Report {
            model_version: MODEL_VERSION,
            definition_version: data.scope.definition.version(),
            dataset_revision: data.revision.clone(),
            scope: data.scope.clone(),
            as_of: self.as_of,
            gap: self.gap,
            status,
            folds: self.reports,
            effect_range,
            model,
        }
    }
}

fn validate(data: &Dataset, plan: Plan<'_>) -> Result<(), Error> {
    let [minimum, _, maximum] = data.scope.definition.effect_weights();
    if !data.scope.valid()
        || data.revision.trim().is_empty()
        || data
            .examples
            .iter()
            .any(|x| !x.valid() || !data.scope.definition.accepts_feature(x.feature))
        || data
            .examples
            .windows(2)
            .any(|w| w[0].feature.decision_at >= w[1].feature.decision_at)
    {
        return Err(Error::Invalid(
            "incomplete scope or noncausal/unsorted evidence",
        ));
    }
    if plan.folds.is_empty()
        || plan.gap < 0
        || [
            plan.min_train,
            plan.min_calibration,
            plan.min_test,
            plan.min_test_per_direction,
        ]
        .contains(&0)
        || !plan.min_brier_gain.is_finite()
        || !(0.0 < plan.min_brier_gain && plan.min_brier_gain <= 2.0)
        || !plan.min_effect.is_finite()
        || !(0.0 < plan.min_effect && plan.min_effect <= maximum - minimum)
        || plan.folds.iter().any(|f| {
            !(f.train_from < f.calibrate_from
                && f.calibrate_from < f.test_from
                && f.test_from < f.test_until
                && f.test_until <= plan.as_of)
        })
        || plan
            .folds
            .windows(2)
            .any(|w| w[0].test_until > w[1].test_from)
    {
        return Err(Error::Invalid(
            "invalid or overlapping fold boundaries/gates",
        ));
    }
    Ok(())
}

fn evaluate_fold(
    dataset: &Dataset,
    plan: &WalkForward,
    fold: Fold,
) -> (FoldReport, Option<(Frequencies, f64)>) {
    let mut report = FoldReport {
        fold,
        status: Status::Insufficient,
        train: 0,
        calibration: 0,
        test: 0,
        purged: 0,
        pending_test: 0,
        effect: None,
        calibration_weight: None,
        baseline: None,
        candidate: None,
    };
    let mut training = Counts::default();
    let mut calibration = Counts::default();
    let mut test = Counts::default();
    for r in &dataset.examples {
        let at = r.feature.decision_at;
        if at < fold.train_from || at >= fold.test_until {
            continue;
        }
        let (end, counts, n, testing) = if at < fold.calibrate_from {
            (fold.calibrate_from, &mut training, &mut report.train, false)
        } else if at < fold.test_from {
            (
                fold.test_from,
                &mut calibration,
                &mut report.calibration,
                false,
            )
        } else {
            (fold.test_until, &mut test, &mut report.test, true)
        };
        if r.target_at >= end.saturating_sub(plan.gap) || (!testing && r.target_available_at >= end)
        {
            report.purged += 1;
            continue;
        }
        if testing && r.target_available_at > plan.as_of {
            report.pending_test += 1;
            continue;
        }
        *n += 1;
        counts.record(*r);
    }
    if report.train < plan.min_train
        || report.calibration < plan.min_calibration
        || report.test < plan.min_test
        || report.pending_test != 0
        || dataset.covered_until.is_none_or(|at| at < fold.test_until)
    {
        return (report, None);
    }
    let frequencies = Frequencies::fit(training);
    let mut best = (f64::INFINITY, 0.0);
    for weight in CALIBRATION_WEIGHTS {
        let score = calibration.metrics(&frequencies, weight).brier;
        if score < best.0 {
            best = (score, weight);
        }
    }
    let weight = best.1;
    let baseline = test.metrics(&frequencies, 0.0);
    let candidate = test.metrics(&frequencies, weight);
    let gain = baseline.brier - candidate.brier;
    let effect_weights = dataset.scope.definition.effect_weights();
    report.effect = test
        .mean_outcome(Direction::Up, plan.min_test_per_direction, effect_weights)
        .zip(test.mean_outcome(Direction::Down, plan.min_test_per_direction, effect_weights))
        .map(|(up, down)| up - down);
    report.status = match report.effect {
        None => Status::Insufficient,
        Some(effect) if effect <= -plan.min_effect => Status::Rejected,
        Some(effect) if effect >= plan.min_effect && gain >= plan.min_brier_gain => {
            Status::Supported
        }
        Some(_) if gain <= -plan.min_brier_gain => Status::Rejected,
        Some(_) => Status::Tested,
    };
    report.baseline = Some(baseline);
    report.candidate = Some(candidate);
    report.calibration_weight = Some(weight);
    (report, Some((frequencies, weight)))
}

#[derive(Default)]
struct Counts([[usize; CLASS_COUNT]; CLASS_COUNT]);

impl Counts {
    fn record(&mut self, r: Example) {
        self.0[r.feature.signal as usize][r.outcome as usize] += 1;
    }

    fn mean_outcome(
        &self,
        s: Direction,
        minimum: usize,
        weights: [f64; CLASS_COUNT],
    ) -> Option<f64> {
        let row = self.0[s as usize];
        let n = row.iter().sum::<usize>();
        (n >= minimum).then(|| {
            row.into_iter()
                .zip(weights)
                .map(|(count, score)| count as f64 * score)
                .sum::<f64>()
                / n as f64
        })
    }

    fn metrics(&self, model: &Frequencies, weight: f64) -> Metrics {
        let mut m = Metrics {
            n: 0,
            log_loss: 0.0,
            brier: 0.0,
            reliability: [[Reliability::default(); BIN_COUNT]; CLASS_COUNT],
        };
        for (signal, counts) in [Direction::Down, Direction::Flat, Direction::Up]
            .into_iter()
            .zip(&self.0)
        {
            let p = model.predict(signal, weight);
            for (outcome, &count) in counts.iter().enumerate() {
                if count == 0 {
                    continue;
                }
                m.n += count;
                let n = count as f64;
                m.log_loss -= n * p[outcome].ln();
                for (i, prob) in p.into_iter().enumerate() {
                    let y = f64::from(i == outcome);
                    m.brier += n * (prob - y).powi(2);
                    let bin = ((prob * BIN_COUNT as f64) as usize).min(BIN_COUNT - 1);
                    let b = &mut m.reliability[i][bin];
                    b.count += count;
                    b.mean_probability += prob * n;
                    b.observed_frequency += y * n;
                }
            }
        }
        m.log_loss /= m.n as f64;
        m.brier /= m.n as f64;
        for b in m.reliability.iter_mut().flatten().filter(|b| b.count > 0) {
            b.mean_probability /= b.count as f64;
            b.observed_frequency /= b.count as f64;
        }
        m
    }
}

#[derive(Debug, PartialEq)]
struct Frequencies {
    baseline: [f64; CLASS_COUNT],
    conditional: [[f64; CLASS_COUNT]; CLASS_COUNT],
}

impl Frequencies {
    fn fit(counts: Counts) -> Self {
        let total = counts.0.iter().flatten().sum::<usize>() as f64;
        let baseline = std::array::from_fn(|i| {
            (counts.0.iter().map(|r| r[i]).sum::<usize>() as f64 + 1.0)
                / (total + CLASS_COUNT as f64)
        });
        let conditional = counts.0.map(|row| {
            let total = row.iter().sum::<usize>() as f64;
            std::array::from_fn(|i| (row[i] as f64 + SHRINKAGE * baseline[i]) / (total + SHRINKAGE))
        });
        Self {
            baseline,
            conditional,
        }
    }

    fn predict(&self, signal: Direction, weight: f64) -> [f64; CLASS_COUNT] {
        std::array::from_fn(|i| {
            self.baseline[i] * (1.0 - weight) + self.conditional[signal as usize][i] * weight
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Probabilities;

    #[test]
    fn probability_gate_rejects_nonfinite_out_of_bounds_or_wrong_total() {
        for values in [
            [f64::NAN, 0.5, 0.5],
            [f64::INFINITY, 0.5, 0.5],
            [-0.25, 0.0, 1.25],
            [0.2, 0.3, 0.4],
        ] {
            assert!(Probabilities::checked(values).is_none());
        }
        assert_eq!(
            Probabilities::checked([0.2, 0.3, 0.5]),
            Some(Probabilities {
                down: 0.2,
                flat: 0.3,
                up: 0.5
            })
        );
    }
}

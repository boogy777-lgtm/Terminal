# Frequency-shrinkage model — v1

`terminal-research::evaluation` compares one predeclared categorical feature
with a no-feature empirical baseline. The baseline uses one pseudocount per
class. The candidate shrinks each conditional distribution toward that baseline
with prior weight six. A separate forward calibration window chooses a
baseline/conditional mixture from `{0, .25, .5, .75, 1}` by multiclass Brier.
Ties leave more weight with the baseline. The test period does not choose the
weight or train the conditional frequencies.

An eligible label must end strictly before the next partition minus the gap.
For training and calibration, it must also be known before the next partition.
Nonoverlapping test windows report baseline and candidate log loss, multiclass
Brier (sum over classes per example), and classwise reliability counts/means.
The feature ablation is the baseline; the reported effect range describes
cross-fold stability and is not a confidence interval. Unobserved bins have
count zero. Use point-in-time datasets; a coverage boundary is not a promise
of representative or uninterrupted observations.

Inference requires all predeclared test folds to pass. The final fold's fitted
artifact is used without refitting on its test labels; it is unavailable before
validation time. A different target, timeframe, regime, calendar, hypothesis
or factor provenance cannot receive this model's probabilities. Missing,
late, stale or non-finite features do not yield percentages.

No market model artifact is shipped. The Rust fixtures are synthetic and
verify mechanics only. Production applicability thresholds, uncertainty
under time dependence, multiple search correction, artifact persistence and
forecast auditing/snapshot integration remain open. No execution or P&L
claim follows from the reported scores.

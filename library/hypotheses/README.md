# Research definitions

The executable contracts are in
[`terminal-research::hypotheses`](../../crates/terminal-research/src/hypotheses.rs).
Both definitions use version 1. The dataset carries exact instrument/series,
factor lineage when applicable, timeframe, calendar revision, regime,
hypothesis parameters and dataset revision. Each sample has an observed
feature, its event/availability/decision times, and a separately timed target.
These are research evidence, not live model endorsements.

| Definition | Predeclared rule and outcome | Comparison |
|---|---|---|
| `H-EMA-TEST` | Freeze the previously known EMA zone at contact. Require `rearm_bars` completely clear of the zone. Changing approach side resets the attempt count. At `horizon_bars`, same side is held, opposite is broken, inside is neutral. Record a close-through at first contact separately; do not assume holds. | Difference in hold frequencies: first attempts minus repeats. The EMA200 preset chooses `period=200`; other periods use the same contract. |
| `H-MacroLeadLag` | Before the target interval starts, require a known, exact aligned factor observation at predeclared lag and age. Use the specified direct or inverse sign and a neutral band on the target endpoint change. | Difference in mean signed outcomes for positive vs negative oriented factor moves. A different factor or origin lineage requires another scope. |

Per hypothesis/run, set time splits, purge gap, sample floors and minimum
comparative effect before inspecting test labels. An opposite held-out effect
can reject the hypothesis even if a fitted classifier learns the reverse
relationship. Sparse, right-censored or unavailable inputs are not support.
The effect is an observed difference, not a test of statistical significance.
No live data, search correction, deployment endorsement, or causal
identification is bundled.

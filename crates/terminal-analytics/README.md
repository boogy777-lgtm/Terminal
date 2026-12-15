# Portable analytics

`review(&[TimedBar])` returns the last confirmed snapshot of one normalized
series. It requires strictly ordered normalized bars, not open candles or a
mix of timeframes. `review_as_of` takes explicit, nondecreasing finalization
times. Neither API guesses finalization from a bar stamp. Revisions must
be supplied as a new point-in-time snapshot.

| Region | Shipped calculations / input |
|---|---|
| R01 | Candle body/range/close location/return; strict delayed pivots; higher/lower comparison; close break versus wick sweep; confirmed regime separate from break |
| R02 | Terminal EMA seed and update, per-period distance and slope, spread and change; contact/attempt research in `terminal-research` |
| R03–04 | Latest high/low zones, touch/reaction/role, confirmed impulse and Fibonacci levels with price-derived confluence (not independent evidence) |
| R05 | Separate detector using provisional observations and a prior confirmed scale; direct shock, hysteresis, acknowledgment, and explicit technical-gap origin |
| R06–07 | Product/contract expiration and roll records, and explicit exchange calendar events, selected by release time and event window |
| R08 | Timestamp-/interval-aligned return correlation, historical lead/lag evidence and explicit factor lineage; share input series between instruments, never silently proxy |
| R09 | Known-in-window news vintages, revision deduplication and finite actual-minus-consensus surprise in published units |

## Numerical contract `terminal.context.v1`

- EMA uses `terminal_application::Ema`: arithmetic-mean seed at N bars, then
  `2/(N+1)` smoothing. Periods 1–4096; at most 16 distinct periods.
- ATR first true range is `high-low`; following ranges include gaps to the
  prior close. Seed at N bars, Wilder update thereafter, in original scaled
  price units. RSI seeds the first N close-to-close deltas, so first appears
  on bar N+1, in 0–100; no gains or losses gives 50.
- ADX uses [Yata 0.7.0 `AverageDirectionalIndex`][adx], restricted to safe
  `period_type_u32` with default features off. Yata RMA seeds TR from the
  first candle and both DMs and ADX from zero. The first public sample is
  bar 2N; values are fractional, e.g. UI percentage threshold 25 is 0.25.
  Rebase exact integers before converting for ADX, to retain small movements
  near the anchor. ATR and RSI use Terminal's named seed, not Yata's seed.
- For candle OHLC, nonpositive prices fail the existing domain validator.
  `macro_context::Change` separately accepts signed/zero values for absolute
  differences and rejects invalid log inputs or non-finite arithmetic.
- `tests/context.rs` pins warmup, scaling, long periods, gap handling, zero
  volume, known-at behavior, and inputs that must not produce percentages.

## Boundaries still open

No persistent indicator checkpoint/restore envelope, streaming candle
registry, late-correction engine, calendar generator, or resource/ABI
measurements. Swing zones are the latest two confirmed anchors, not a
long-history clustering/aging engine; an ambiguous outside bar is not both
pivots. Shock uses normalized price only: no volume, liquidity, liquidation
inference or runtime scheduling/notification proof. Products, calendars and
news arrive normalized; no live feeds, option-chain/OI/basis/gamma metrics,
news extraction or post-release response service. Exact aligned macro returns
do not infer relationships through nonmatching schedules or estimate causation.

[adx]: https://docs.rs/yata/0.7.0/src/yata/indicators/average_directional_index.rs.html

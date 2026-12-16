# Portable analytics

`review(&[TimedBar])` returns the last confirmed snapshot of one normalized
series. It requires strictly ordered normalized bars, not open candles or a
mix of timeframes. `review_as_of` takes explicit, nondecreasing finalization
times. Neither API guesses finalization from a bar stamp. Revisions must
be supplied as a new point-in-time snapshot.

| Region | Shipped calculations / input |
|---|---|
| R01 | Candle body/range/close location/return; strict delayed pivots; higher/lower comparison; close break versus wick sweep; confirmed regime separate from break |
| R02 | FerroChart EMA, per-period distance and slope, spread and change; contact/attempt research in `terminal-research` |
| R03–04 | Latest high/low zones, touch/reaction/role, confirmed impulse and Fibonacci levels with price-derived confluence (not independent evidence) |
| R05 | Separate detector using provisional observations and a prior confirmed scale; direct shock, hysteresis, acknowledgment, and explicit technical-gap origin |
| R06–07 | Product/contract expiration and roll records, and explicit exchange calendar events, selected by release time and event window |
| R08 | Timestamp-/interval-aligned return correlation, historical lead/lag evidence and explicit factor lineage; share input series between instruments, never silently proxy |
| R09 | Known-in-window news vintages, revision deduplication and finite actual-minus-consensus surprise in published units |

## Numerical contract `terminal.context.ferrochart-0.8.0.v2`

- EMA uses FerroChart's [streaming Smooth kernel](../terminal-application/src/vendor/README.md).
  It sums `f64` inputs, first emits at N and uses the same update for N=1.
  A nonpositive result is unavailable as a price. Periods 1–4096, up to 16.
- Native ATR and RSI first emit at N+1; the first true range needs the prior
  close. Prices are in scaled units, flat RSI is 50. Native ADX and both DI
  are exposed together at 2N, divided by 100 (25% → 0.25). Subtract the
  first close in integer units before these translation-invariant studies.
- Confirm pivots against strict left and right Donchian windows excluding
  the candidate. A radius R needs R more bars. For a price range beyond
  exact `f64` integers, Donchian uses ordered levels, never rounded prices.
- Daily graph 2 replays raw candles. Its snapshot, alert and forecast
  identities are separate from v1. The [audit](../../docs/research/FerroChart_Audit.md)
  documents the numerical differences and migration boundary.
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

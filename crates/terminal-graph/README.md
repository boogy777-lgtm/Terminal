# terminal-graph

The composition root registers Rust factories by exact module ID and
implementation version, and compiles a decoded `GraphSpec`. The compiler
checks API versions, capabilities, named bindings, scalar types, units,
timeframes (including bar confirmation), cycles and heap admission. It
resolves these once into dense slot tables and per-trigger schedules.
Graph definitions can change without rebuilding; registering new Rust code
requires rebuilding the composition root, not editing the engine.

Use `compile_bound` for external series. Supply a `BoundIdentity` and one
`SeriesBinding` per input, after catalog validation and calendar resolution.
The compiler checks the resolved interval against the port; the caller owns
the calendar rule and its versioned time policy. Keep the returned handles in
binding order, then assemble `SeriesValue` inputs in **trigger declaration
order** for `Plan::step_series`. A handle from a previous build is invalid even
when the two plans can share a checkpoint. `Plan::state_compatible` compares
the exact bound definition, generation and seed, never `plan_hash()`. Legacy
positional `compile` does not authorize cross-series state sharing.

`region::compile_bound_regions` expands reusable `Region` definitions before
the same binding pass. Bind local inputs to graph inputs or another instance's
declared exports. Snapshot values contain requested outputs followed by the
exports in instance/declaration order. Instance and node IDs are length-framed
to preserve ownership through expansion. Reserve temporary expansion bytes
separately from retained-plan admission. `region::compile_regions` is the
positional equivalent for isolated computations.

`Plan::step` accepts a generation, positive increasing sequence, trigger,
controlled time, revision and execution mode. Inputs follow declaration
order within the trigger. An instant node evaluates when a dependency is
updated or its additional explicit trigger fires. A registered `Delay`
instead publishes its previous value on its explicit clock and captures its
next value after all instantaneous work finishes. A new event with the same
price is still evaluated. Reading a borrowed snapshot does not run the graph.

The compiler resolves each trigger's exported positions from the same
dependencies as its node schedule. A partial step copies only those positions,
including every alias of a changed slot. A complete step can use a single
contiguous pass. `Plan::last_work` reports committed node evaluations, input
rows, full export scans and `Value` copies. Failure preserves the prior
receipt. Restoring a checkpoint rebuilds all outputs and clears the receipt.

Kernels stage a fixed-size change against borrowed committed state.
Successful steps apply all changes and expose a borrowed value/event
snapshot; kernel faults, output overflow or sink backpressure leave the
previous snapshot and cursor intact. The caller reserves sink capacity
before the call and retains input until accepted. Graphs have no internal
input queue or durable journal. Plugin callbacks are trusted Rust code:
their preparation describes actual heap capacities, and `process`/`commit`
must not grow them, panic or perform external side effects. Durable
checkpoints and crash recovery are outside this crate; the same prepared
kernels can replay from initialization into an isolated candidate.

Admission includes the candidate's owned Rust heap and caller-reported
active-plan, replay-buffer and held-snapshot bytes. Compiler temporaries,
allocator metadata and external runtimes are not included. Candidate
compilation cannot mutate a running plan; the owner swaps at a consistent
step boundary after replay. `CandlePlan` is the ready-made close-to-EMA
profile. Use `Plan` directly for multi-trigger graphs.

```shell
cargo test -p terminal-graph
cargo run --release -p terminal-graph --example candle_profile
cargo run --release -p terminal-graph --example sparse_profile
```

The candle example measures cold compilation, two steady-state passes of
1,000,000 prebuilt closes after warmup, and 100 prepare/activate-or-discard
cycles. Each pass checks all outputs against direct `Ema`, checks actual Rust
allocator calls/bytes and retained bytes, and samples step p95/p99. The
profile-local budgets are zero steady-state Rust allocations/reallocations
and 100 μs sampled p99; these are not device SLAs or whole-process memory
measurements. The direct baseline includes writing reference results; graph
throughput includes equivalence checks and sampling. I/O, FFI and UI are not
part of the benchmark.

`sparse_profile` compares 64 independent EMA clocks with one clock driving
all 64 inputs. Before timing it verifies all 192 exported positions against
direct EMA calculations on every step. Throughput includes row construction,
work accounting and the checksum; latency samples include one output read.
Sampling every 31 steps covers every clock. The counters cover graph work
and copies of plain values, not the internals of arbitrary kernels.

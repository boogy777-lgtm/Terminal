//! Release profile: cargo run --offline --locked --release -p terminal-runtime --example activation_profile
//! Requested Rust heap bytes only, not allocator overhead, RSS or foreign heaps.
use terminal_application::Ema;
use terminal_domain::identity::{Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned};
use terminal_graph::{
    BoundIdentity, Interval, PortType, Scalar, SeriesBinding, Timeframe, Unit, Value,
};
use terminal_runtime::declarative::{registry, BoundGraph};

#[path = "activation_profile/mod.rs"]
mod group_profile;
#[path = "../../../TESTS/performance/meter.rs"]
mod meter;
use meter::Counts;

const CAPACITY: usize = 4096;
const BUDGET: usize = 8 * 1024 * 1024;
const SPREAD: &[u8] = include_bytes!("../../../instances/graphs/spread.json");

fn document(generation: u64, slow: u64) -> Vec<u8> {
    let mut doc: serde_json::Value = serde_json::from_slice(SPREAD).unwrap();
    doc["generation"] = generation.to_string().into();
    doc["nodes"][1]["parameters"][0]["value"]["int"] = slow.to_string().into();
    serde_json::to_vec(&doc).unwrap()
}

fn width(fast: Option<f64>, slow: Option<f64>) -> Value {
    match (fast, slow) {
        (Some(a), Some(b))
            if a.is_finite() && b.is_finite() && (a.max(b) - a.min(b)).is_finite() =>
        {
            Value::F64(a.max(b) - a.min(b))
        }
        _ => Value::Missing,
    }
}

fn check(graph: &BoundGraph<'_>, generation: u64, sequence: usize, expected: Value) {
    let snapshot = graph.snapshot();
    let context = snapshot.context.unwrap();
    assert_eq!(
        (graph.generation(), context.generation, context.sequence),
        (generation, generation, sequence as u64)
    );
    assert_eq!(snapshot.values, &[expected], "sequence {sequence}");
    assert!(snapshot.events.is_empty());
}

// Each non-nested peak is relative to the common pre-owner baseline. The
// retained comparison excludes external documents, registry and fixture.
fn phase(mark: Counts, baseline: Counts, graph: &BoundGraph<'_>) -> (Counts, usize, usize) {
    let delta = mark.since();
    let retained = baseline.since().retained_delta;
    let peak = (mark.retained_delta - baseline.retained_delta) as usize + mark.peak_since();
    let owned = graph.allocated_bytes();
    assert_eq!(retained, owned as isize, "allocator retained versus owner");
    (delta, peak, owned)
}

fn main() {
    if cfg!(debug_assertions) {
        panic!("run this profile in release mode");
    }
    // Initialize stdout and all external inputs before taking the baseline.
    println!("activation profile: requested Rust heap bytes; peak is actual live high-water");
    let registry = registry().unwrap();
    let docs = [document(1, 200), document(2, 233)];
    let candles: Vec<_> = (0..CAPACITY)
        .map(|i| 2_500_000 + ((i as i64 / 3) * 97 % 123_457) - (i as i64 / 23 % 101))
        .collect();
    let mut emas = [Ema::new(21), Ema::new(200), Ema::new(233)];
    let expected: Vec<_> = candles
        .iter()
        .map(|&close| {
            let [fast, old, new] = emas.each_mut().map(|ema| ema.update(close));
            [width(fast, old), width(fast, new)]
        })
        .collect();
    let mut series = SeriesId::stock(
        "profile-venue",
        "profile-board",
        "profile-symbol",
        "profile-provider",
    )
    .unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: Label::new("profile-calendar").unwrap(),
        version: 1,
    });
    let bindings = [SeriesBinding {
        input: "close",
        series: &series,
        ty: PortType {
            scalar: Scalar::I64,
            unit: Unit::FixedPrice {
                currency: *b"RUB",
                scale: 4,
            },
            timeframe: Timeframe::Bars {
                interval: Interval::Day,
                confirmed: true,
            },
        },
        calendar_interval: Some(Interval::Day),
        time_policy: "profile-daily/v1",
    }];

    let base = Counts::begin_peak();
    let mut graph = BoundGraph::open(
        &registry,
        BoundIdentity {
            namespace: "profile",
            instance: "daily",
        },
        &bindings,
        &[],
        &docs[0],
        CAPACITY,
        BUDGET,
    )
    .unwrap();
    let tick = graph.trigger_id("tick").unwrap();
    let push = |graph: &mut BoundGraph<'_>, i: usize, generation: u64, oracle: usize| {
        graph
            .push(
                tick,
                i as u64 + 1,
                i as i64 + 1,
                1,
                &[Value::I64(candles[i])],
            )
            .unwrap();
        check(graph, generation, i + 1, expected[i][oracle]);
    };
    let hot = Counts::read();
    for i in 0..2048 {
        push(&mut graph, i, 1, 0);
    }
    assert_eq!(hot.since(), Counts::default(), "single hot push");
    let single = phase(base, base, &graph);

    let mark = Counts::begin_peak();
    graph.prepare(1, &docs[1]).unwrap();
    let hot = Counts::read();
    for i in 2048..3072 {
        graph.catch_up(3).unwrap();
        push(&mut graph, i, 1, 0);
    }
    while graph.catch_up(32).unwrap() != 0 {}
    assert_eq!(hot.since(), Counts::default(), "dual hot push and replay");
    let dual = phase(mark, base, &graph);
    // One externally retained Value, on the stack, is not owner allocation.
    let old_snapshot = [graph.snapshot().values[0]];
    let mark = Counts::begin_peak();
    let activation = graph.activate(1).unwrap();
    let commit = mark.since();
    assert_eq!((commit.alloc, commit.realloc), (0, 0), "commit allocation");
    assert_eq!(
        (
            activation.previous,
            activation.generation,
            activation.through
        ),
        (1, 2, Some(3072))
    );
    check(&graph, 2, 3072, expected[3071][1]);
    assert_eq!(old_snapshot, [expected[3071][0]]);
    let swapped = phase(mark, base, &graph);

    let hot = Counts::read();
    push(&mut graph, 3072, 2, 1);
    assert_eq!(hot.since(), Counts::default(), "post-swap push");
    let mark = Counts::begin_peak();
    graph.prepare_rollback(2).unwrap();
    let hot = Counts::read();
    for i in 3073..CAPACITY {
        graph.catch_up(5).unwrap();
        push(&mut graph, i, 2, 1);
    }
    while graph.catch_up(32).unwrap() != 0 {}
    assert_eq!(
        hot.since(),
        Counts::default(),
        "rollback hot push and replay"
    );
    let rollback = phase(mark, base, &graph);
    let mark = Counts::begin_peak();
    let activation = graph.activate(2).unwrap();
    let commit = mark.since();
    assert_eq!(
        (commit.alloc, commit.realloc),
        (0, 0),
        "rollback commit allocation"
    );
    assert_eq!(
        (
            activation.previous,
            activation.generation,
            activation.through
        ),
        (2, 3, Some(4096))
    );
    check(&graph, 3, CAPACITY, expected[CAPACITY - 1][0]);
    let restored = phase(mark, base, &graph);
    drop(graph);
    assert_eq!(base.since().retained_delta, 0, "owner released after drop");
    for (name, (delta, peak, owned)) in [
        ("single", single),
        ("dual", dual),
        ("swap", swapped),
        ("rollback candidate", rollback),
        ("rollback swap", restored),
    ] {
        println!(
            "{name}: phase {delta:?}; owner retained {owned} bytes; owner-scope peak {peak} bytes"
        );
    }
    println!("external fixture, registry and documents excluded; retained snapshot: one stack Value; owner fully released");
    group_profile::group();
}

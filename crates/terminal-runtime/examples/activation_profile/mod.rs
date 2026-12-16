//! Group owner and recorded-wrapper allocations; the reader and journal are external.
use super::{meter::Counts, phase, BUDGET, CAPACITY};
use serde_json::{json, Value as Json};
use terminal_domain::identity::{Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned};
use terminal_graph::{Admission, BoundIdentity, EmaFactory, Interval, Mode, SeriesBinding, Value};
use terminal_runtime::declarative::{registry, BoundGraph, RecordedGraph};
use terminal_storage::memory::MemoryJournal;

const GROUP: &[u8] = include_bytes!("../../../../instances/graphs/group.json");
const READER: usize = 5 * std::mem::size_of::<Value>();

fn candidate() -> Vec<u8> {
    let mut doc: Json = serde_json::from_slice(GROUP).unwrap();
    doc["generation"] = json!("2");
    for instance in doc["configuration"]["instances"].as_array_mut().unwrap() {
        instance["revision"] = json!(2);
    }
    doc["anchors"][0]["from"] = json!("2");
    doc["anchors"][0]["to"] = json!("4");
    doc["configuration"]["instances"][1]["model_refs"] = json!(["fair@5.0.0"]);
    doc["models"][0]["reference"] = json!("fair@5.0.0");
    doc["models"][0]["input_contract"]["features"][0]["producer"]["from"] = json!("2");
    doc["models"][0]["input_contract"]["features"][0]["producer"]["to"] = json!("4");
    doc["models"][0]["weights"] = json!([0.5, 0.75]);
    let hash = terminal_config::content_hash(&doc["models"][0]).unwrap();
    doc["configuration"]["lockfile"]["models"] = json!({"fair@5.0.0": hash});
    serde_json::to_vec(&doc).unwrap()
}

fn values(n: u64, new: bool) -> [Value; 5] {
    // The seeded EMA on this ramp is exactly 10000+4n-2(p-1).
    let ema2 = 10_000.0 + 4.0 * n as f64 - 2.0;
    let ema3 = ema2 - 2.0;
    let fib = if new { 10_012.0 } else { 10_008.0 };
    let estimate = fib * if new { 0.5 } else { 0.25 } + ema3 * 0.75 + 1.0;
    [
        Value::F64(fib),
        Value::F64(ema3),
        Value::F64(estimate),
        Value::F64(ema2),
        Value::F64(fib),
    ]
}

fn check(graph: &BoundGraph<'_>, n: u64, generation: u64, mode: Mode) {
    let snapshot = graph.snapshot();
    let context = snapshot.context.unwrap();
    assert_eq!(
        (context.sequence, context.generation, context.mode),
        (n, generation, mode)
    );
    assert_eq!(snapshot.values, &values(n, generation == 2));
    assert!(snapshot.events.is_empty());
}

fn push(graph: &mut BoundGraph<'_>, n: u64) {
    graph
        .push(
            graph.trigger_id("bar").unwrap(),
            n,
            n as i64,
            1,
            &[Value::I64(10_000 + 4 * n as i64)],
        )
        .unwrap();
}

// Total live requested bytes relative to the fixture baseline; the peak includes
// existing owner/journal bytes plus temporary allocations in this operation.
fn sample(mark: Counts, base: Counts, owned: usize) -> (isize, isize) {
    let retained = base.since().retained_delta;
    assert!(retained >= owned as isize);
    let peak = mark.retained_delta - base.retained_delta + mark.peak_since() as isize;
    (retained, peak)
}

pub(super) fn group() {
    let registry = registry().unwrap();
    let docs = [GROUP.to_vec(), candidate()];
    let mut series = SeriesId::stock("LOCAL", "DAILY", "SBER", "local.owner").unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: Label::new("moex").unwrap(),
        version: 1,
    });
    assert!(series.is_explicit());
    let bindings = [SeriesBinding {
        input: "demo.sber.daily",
        series: &series,
        ty: EmaFactory::DEFAULT_CLOSE,
        calendar_interval: Some(Interval::Day),
        time_policy: "owner.daily.v1",
    }];
    let admission = Admission {
        retained_snapshot_bytes: READER,
        ..Admission::new(BUDGET)
    };
    let open = || {
        BoundGraph::open(
            &registry,
            BoundIdentity {
                namespace: "demo",
                instance: "desk",
            },
            &bindings,
            &["model.linear"],
            &docs[0],
            CAPACITY,
            admission.remaining().unwrap(),
        )
        .unwrap()
    };

    // Allocate before the owner baseline, reserve its exact payload from budget,
    // populate at the swap, then keep the reader immutable through rollback.
    let reader_base = Counts::read();
    let mut reader = Box::new([Value::Missing; 5]);
    assert_eq!(reader_base.since().retained_delta, READER as isize);
    let base = Counts::begin_peak();
    let mut graph = open();
    let opened = phase(base, base, &graph);
    let bound_open = (opened.2 as isize, opened.1 as isize);
    let mark = Counts::begin_peak();
    let hot = Counts::read();
    for n in 1..=2048 {
        push(&mut graph, n);
    }
    assert_eq!(hot.since(), Counts::default(), "group single hot push");
    check(&graph, 2048, 1, Mode::Live);
    let single = phase(mark, base, &graph);
    let bound_push = (single.2 as isize, single.1 as isize);

    let mark = Counts::begin_peak();
    graph.prepare(1, &docs[1]).unwrap();
    let hot = Counts::read();
    for n in 2049..=3072 {
        graph.catch_up(3).unwrap();
        push(&mut graph, n);
    }
    while graph.catch_up(32).unwrap() != 0 {}
    assert_eq!(
        hot.since(),
        Counts::default(),
        "group dual hot push/catch_up"
    );
    check(&graph, 3072, 1, Mode::Live);
    let dual = phase(mark, base, &graph);
    reader.copy_from_slice(graph.snapshot().values);
    let reader = reader;
    assert_eq!(*reader, values(3072, false));
    let mark = Counts::begin_peak();
    let receipt = graph.activate(1).unwrap();
    let commit = mark.since();
    assert_eq!((commit.alloc, commit.realloc), (0, 0));
    assert_eq!(
        (receipt.previous, receipt.generation, receipt.through),
        (1, 2, Some(3072))
    );
    check(&graph, 3072, 2, Mode::Replay);
    assert_eq!(*reader, values(3072, false));
    let swapped = phase(mark, base, &graph);
    let bound_activate = (swapped.2 as isize, swapped.1 as isize);

    let mark = Counts::begin_peak();
    graph.prepare_rollback(2).unwrap();
    let hot = Counts::read();
    for n in 3073..=4096 {
        graph.catch_up(5).unwrap();
        push(&mut graph, n);
    }
    while graph.catch_up(32).unwrap() != 0 {}
    assert_eq!(
        hot.since(),
        Counts::default(),
        "group rollback hot push/catch_up"
    );
    let rollback = phase(mark, base, &graph);
    let mark = Counts::begin_peak();
    let receipt = graph.activate(2).unwrap();
    let commit = mark.since();
    assert_eq!((commit.alloc, commit.realloc), (0, 0));
    assert_eq!(
        (receipt.previous, receipt.generation, receipt.through),
        (2, 3, Some(4096))
    );
    check(&graph, 4096, 3, Mode::Replay);
    assert_eq!(*reader, values(3072, false));
    let restored = phase(mark, base, &graph);
    drop(graph);
    assert_eq!(base.since().retained_delta, 0, "group owner released");

    // Equivalent non-recorded reconstruction for a like-for-like reopen peak.
    let mark = Counts::begin_peak();
    let mut reconstructed = open();
    for n in 1..=3072 {
        push(&mut reconstructed, n);
    }
    reconstructed.prepare(1, &docs[1]).unwrap();
    while reconstructed.catch_up(128).unwrap() != 0 {}
    reconstructed.activate(1).unwrap();
    check(&reconstructed, 3072, 2, Mode::Replay);
    let direct_reopen = phase(mark, base, &reconstructed);
    let bound_reopen = (direct_reopen.2 as isize, direct_reopen.1 as isize);
    drop(reconstructed);
    assert_eq!(base.since().retained_delta, 0);

    // SqliteJournal explicitly rejects ":memory:"; MemoryJournal is the
    // process-local adapter. Its retained and transient bytes are included.
    let mark = Counts::begin_peak();
    let journal = MemoryJournal::default();
    let mut recorded = RecordedGraph::open(&journal, open()).unwrap();
    let recorded_open = sample(mark, base, recorded.graph().unwrap().allocated_bytes());
    let mark = Counts::begin_peak();
    for n in 1..=2048 {
        let trigger = recorded.graph().unwrap().trigger_id("bar").unwrap();
        recorded
            .push(
                trigger,
                n,
                n as i64,
                1,
                &[Value::I64(10_000 + 4 * n as i64)],
            )
            .unwrap();
    }
    check(recorded.graph().unwrap(), 2048, 1, Mode::Live);
    let recorded_push = sample(mark, base, recorded.graph().unwrap().allocated_bytes());
    recorded.prepare(1, &docs[1]).unwrap();
    for n in 2049..=3072 {
        recorded.catch_up(3).unwrap();
        let trigger = recorded.graph().unwrap().trigger_id("bar").unwrap();
        recorded
            .push(
                trigger,
                n,
                n as i64,
                1,
                &[Value::I64(10_000 + 4 * n as i64)],
            )
            .unwrap();
    }
    while recorded.catch_up(32).unwrap() != 0 {}
    let mark = Counts::begin_peak();
    recorded.activate(1).unwrap();
    check(recorded.graph().unwrap(), 3072, 2, Mode::Replay);
    let recorded_activate = sample(mark, base, recorded.graph().unwrap().allocated_bytes());
    drop(recorded);
    let mark = Counts::begin_peak();
    let reopened = RecordedGraph::open(&journal, open()).unwrap();
    check(reopened.graph().unwrap(), 3072, 2, Mode::Replay);
    let recorded_reopen = sample(mark, base, reopened.graph().unwrap().allocated_bytes());
    drop(reopened);
    drop(journal);
    assert_eq!(
        base.since().retained_delta,
        0,
        "recorded owner and journal released"
    );
    assert_eq!(*reader, values(3072, false));
    drop(reader);
    assert_eq!(reader_base.since().retained_delta, 0, "reader released");

    for (name, (_, peak, owned)) in [
        ("open", opened),
        ("single", single),
        ("dual", dual),
        ("swap", swapped),
        ("rollback candidate", rollback),
        ("rollback swap", restored),
    ] {
        assert!(
            peak <= admission.remaining().unwrap(),
            "{name} peak + reader"
        );
        println!("group {name}: owner retained {owned} bytes; owner-scope peak {peak} bytes");
    }
    println!("group external reader: {READER} bytes reserved separately from owner budget");
    for (name, bound, recorded) in [
        ("open", bound_open, recorded_open),
        ("push 2048", bound_push, recorded_push),
        ("activate 3072", bound_activate, recorded_activate),
        ("reopen 3072", bound_reopen, recorded_reopen),
    ] {
        assert!(
            recorded.1 <= admission.remaining().unwrap() as isize,
            "{name} journal peak + reader"
        );
        println!("group recorded {name} (MemoryJournal included): retained extra {} bytes; difference of peaks {} bytes (recorded {} / bound {})",
            recorded.0 - bound.0, recorded.1 - bound.1, recorded.1, bound.1);
    }
}

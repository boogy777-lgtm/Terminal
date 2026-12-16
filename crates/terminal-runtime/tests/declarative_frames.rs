use serde_json::json;
use terminal_application::{
    frames::{Barrier, Candle, Disposition, FrameId, FrameSpec, Publication, Step, Update},
    journal::Finality,
    snapshot::Cursor,
};
use terminal_domain::{
    identity::{Adjustment, Label, PriceUnit, QuantityUnit, Resolution, SeriesId, Versioned},
    multiscale::{Interval, Source, TimedBar, Timeframe},
    Bar,
};
use terminal_graph::{
    BoundIdentity, PortType, Registry, Scalar, SeriesBinding, Timeframe as PortTimeframe, Unit,
    Value,
};
use terminal_runtime::declarative::{registry, BoundGraph};
use terminal_runtime::Error;

const REV: u64 = 27;

fn tf(id: &str) -> Timeframe {
    let source = if id == "mo1" { "mo1" } else { "m1" };
    *Source::parse(source)
        .unwrap()
        .targets()
        .iter()
        .find(|t| t.id() == id)
        .unwrap()
}

fn series(resolution: Resolution) -> SeriesId {
    let mut s = SeriesId::stock("venue", "board", "symbol", "provider").unwrap();
    s.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    s.shape.quantity_unit = QuantityUnit::Shares;
    s.shape.adjustment = Adjustment::Raw;
    s.shape.calendar = Some(Versioned {
        id: Label::new("calendar").unwrap(),
        version: 1,
    });
    s.shape.resolution = resolution;
    s
}

fn bar(date: &str, minute: i32, close: i64) -> TimedBar {
    TimedBar {
        minute,
        bar: Bar {
            date: date.into(),
            open: close,
            close,
            high: close + 2,
            low: close - 2,
            volume: 5,
        },
    }
}

fn candle<'a>(
    id: &str,
    bar: &'a TimedBar,
    event_at: i64,
    available_at: i64,
    source_seq: u64,
) -> Candle<'a> {
    Candle {
        timeframe: tf(id),
        bar,
        finality: Finality::Final,
        event_at,
        available_at,
        source_seq,
    }
}

fn confirmed<'a>(frame: FrameId, bars: &'a [Candle<'a>]) -> Update<'a> {
    Update {
        frame,
        disposition: Disposition::Confirmed(bars),
    }
}

fn step(as_of: i64, seq: u64) -> Step {
    Step {
        as_of,
        cursor: Cursor {
            seq,
            config_revision: REV,
        },
    }
}

fn open<'a>(
    reg: &'a Registry,
    bindings: &'a [SeriesBinding<'a>],
    doc: &[u8],
) -> Result<BoundGraph<'a>, Error> {
    BoundGraph::open(
        reg,
        BoundIdentity {
            namespace: "test",
            instance: "frames",
        },
        bindings,
        &[],
        doc,
        32,
        8 * 1024 * 1024,
    )
}

// Each output receives its own explicitly matched interval and freshness policy.
fn publish(graph: &mut BoundGraph<'_>, p: &Publication<'_>, ids: [FrameId; 3]) {
    let values: Vec<_> = ids
        .into_iter()
        .zip([
            (Interval::Minutes(5), 10),
            (Interval::Minutes(15), 10),
            (Interval::Month, 40),
        ])
        .map(|(id, (interval, age))| {
            p.aligned(id, interval, age)
                .unwrap()
                .map_or(Value::Missing, |v| Value::I64(v.bar.bar.close))
        })
        .collect();
    let s = p.step();
    graph
        .push(
            graph.trigger_id("tick").unwrap(),
            s.cursor.seq,
            s.as_of,
            s.cursor.config_revision,
            &values,
        )
        .unwrap();
}

#[test]
fn sealed_frames_feed_one_atomic_graph_step() {
    let reg = registry().unwrap();
    let series = [
        series(Resolution::Seconds(300_u32.try_into().unwrap())),
        series(Resolution::Seconds(900_u32.try_into().unwrap())),
        series(Resolution::Calendar(Versioned {
            id: Label::new("month").unwrap(),
            version: 1,
        })),
    ];
    let intervals = [Interval::Minutes(5), Interval::Minutes(15), Interval::Month];
    let names = ["fast", "mid", "month"];
    let bindings: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, &input)| SeriesBinding {
            input,
            series: &series[i],
            ty: PortType {
                scalar: Scalar::I64,
                unit: Unit::FixedPrice {
                    currency: *b"RUB",
                    scale: 4,
                },
                timeframe: PortTimeframe::Bars {
                    interval: intervals[i],
                    confirmed: true,
                },
            },
            calendar_interval: (i == 2).then_some(Interval::Month),
            time_policy: "caller-watermark/v1",
        })
        .collect();
    let inputs: Vec<_> = names
        .iter()
        .zip([
            json!({"minutes": 5}),
            json!({"minutes": 15}),
            json!("month"),
        ])
        .map(|(id, interval)| {
            json!({"id": id, "trigger": "tick", "type": {
                "scalar": "i64", "unit": {"fixed_price": {"currency": "RUB", "scale": 4}},
                "timeframe": {"bars": {"interval": interval, "confirmed": true}}
            }})
        })
        .collect();
    let doc = serde_json::to_vec(&json!({
        "schema": "terminal.graph.v1", "generation": "1",
        "triggers": [{"id": "tick", "kind": "bar_close"}], "inputs": inputs,
        "nodes": [], "outputs": [{"input": "fast"}, {"input": "mid"}, {"input": "month"}]
    }))
    .unwrap();
    let mut wrong = bindings.clone();
    wrong[0].ty.timeframe = PortTimeframe::Bars {
        interval: intervals[0],
        confirmed: false,
    };
    assert!(open(&reg, &wrong, &doc).is_err());
    wrong = bindings.clone();
    wrong[2].calendar_interval = Some(Interval::Day);
    assert!(open(&reg, &wrong, &doc).is_err());
    let mut graph = open(&reg, &bindings, &doc).unwrap();

    let mut barrier = Barrier::new(
        REV,
        names
            .iter()
            .zip(["m5", "m15", "mo1"])
            .map(|(&name, id)| FrameSpec {
                name: name.into(),
                timeframe: tf(id),
                ema_periods: vec![1],
            })
            .collect(),
    )
    .unwrap();
    let ids = names.map(|name| barrier.frame_id(name).unwrap());
    let [fast, mid, month] = ids;
    // Controlled clock: minutes since 2026-03-01 00:00 local time.
    let (a, b, m) = (
        bar("2026-03-01", 10, 100),
        bar("2026-03-01", 0, 200),
        bar("2026-02-01", 0, 300),
    );
    let (ca, cb, cm) = (
        [candle("m5", &a, 15, 15, 2)],
        [candle("m15", &b, 15, 15, 2)],
        [candle("mo1", &m, 0, 0, 1)],
    );
    let p = barrier
        .commit(
            step(15, 2),
            &ids,
            &[
                confirmed(fast, &ca),
                confirmed(mid, &cb),
                confirmed(month, &cm),
            ],
        )
        .unwrap();
    assert!(p.aligned(mid, Interval::Minutes(5), 100).is_err());
    publish(&mut graph, &p, ids);
    assert_eq!(
        graph.snapshot().values,
        &[Value::I64(100), Value::I64(200), Value::I64(300)]
    );

    let (a, b) = (bar("2026-03-01", 25, 110), bar("2026-03-01", 15, 210));
    let (ca, cb) = (
        [candle("m5", &a, 30, 31, 3)],
        [candle("m15", &b, 30, 32, 3)],
    );
    let due = [fast, mid];
    let pending = [
        confirmed(fast, &ca),
        Update {
            frame: mid,
            disposition: Disposition::AwaitingClose,
        },
    ];
    let mut window = barrier.close_window(30, 3, &due).unwrap();
    assert_eq!(window.deadline(), 33);
    assert!(window.try_commit(step(31, 3), &pending).unwrap().is_none());
    assert_eq!(
        graph.snapshot().values,
        &[Value::I64(100), Value::I64(200), Value::I64(300)]
    );
    assert_eq!(graph.snapshot().context.unwrap().sequence, 2);
    let p = window
        .try_commit(step(32, 3), &[confirmed(fast, &ca), confirmed(mid, &cb)])
        .unwrap()
        .unwrap();
    let month_value = p.aligned(month, Interval::Month, 40).unwrap().unwrap();
    assert_eq!(
        (
            month_value.bar_count,
            month_value.source_seq,
            month_value.as_of
        ),
        (1, 1, 0)
    );
    publish(&mut graph, &p, ids);
    assert_eq!(
        graph.snapshot().values,
        &[Value::I64(110), Value::I64(210), Value::I64(300)]
    );
    let context = graph.snapshot().context.unwrap();
    assert_eq!(
        (context.sequence, context.time, context.revision),
        (3, 32, REV)
    );

    let a = bar("2026-03-01", 40, 120);
    let ca = [candle("m5", &a, 45, 46, 4)];
    let pending = [
        confirmed(fast, &ca),
        Update {
            frame: mid,
            disposition: Disposition::AwaitingClose,
        },
    ];
    let mut window = barrier.close_window(45, 3, &due).unwrap();
    assert!(window.try_commit(step(46, 4), &pending).unwrap().is_none());
    assert_eq!(
        graph.snapshot().values,
        &[Value::I64(110), Value::I64(210), Value::I64(300)]
    );
    let p = window.try_commit(step(48, 4), &pending).unwrap().unwrap();
    assert!(p
        .aligned(mid, Interval::Minutes(15), 100)
        .unwrap()
        .is_none());
    assert!(p.aligned(month, Interval::Month, 40).unwrap().is_none());
    publish(&mut graph, &p, ids);
    assert_eq!(
        graph.snapshot().values,
        &[Value::I64(120), Value::Missing, Value::Missing]
    );
    let context = graph.snapshot().context.unwrap();
    assert_eq!(
        (context.sequence, context.time, context.revision),
        (4, 48, REV)
    );

    let no_inputs = [
        Update {
            frame: fast,
            disposition: Disposition::AwaitingClose,
        },
        Update {
            frame: mid,
            disposition: Disposition::AwaitingClose,
        },
    ];
    let mut window = barrier.close_window(60, 3, &due).unwrap();
    assert!(window
        .try_commit(step(62, 5), &no_inputs)
        .unwrap()
        .is_none());
    assert_eq!(
        graph.snapshot().values,
        &[Value::I64(120), Value::Missing, Value::Missing]
    );
    let p = window.try_commit(step(63, 5), &no_inputs).unwrap().unwrap();
    publish(&mut graph, &p, ids);
    assert_eq!(graph.snapshot().values, &[Value::Missing; 3]);
    let context = graph.snapshot().context.unwrap();
    assert_eq!(
        (context.sequence, context.time, context.revision),
        (5, 63, REV)
    );
}

//! Round 8, AT-80. Run: cargo run --release -p terminal-daemon --example lifecycle
//!
//! Fixed synthetic working set; no Tokio, SQLite, OS telemetry or external I/O
//! in the measured scope. Compile/replay, snapshots, journals and handles are
//! charged to the peak of successfully requested live Rust heap bytes.
use std::{sync::Arc, time::Instant};
use terminal_application::{
    fixture,
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality, Snapshot},
};
use terminal_runtime::{ClosedBar, Error, Profile, Runtime, Subscription, BATCH};
use terminal_storage::memory::MemoryJournal;

#[path = "../../../TESTS/performance/meter.rs"]
mod meter;
use meter::Counts;

const CYCLES: usize = 100;
const DAYS: usize = 260;
const SUBSCRIPTIONS: usize = 64;
const PEAK_BUDGET: usize = 4 * 1024 * 1024;
const PLAN_ADMISSION: usize = 64 * 1024;
const INITIAL: &[i32] = &[20, 50, 200];
const REPLACEMENT: [i32; 4] = [7, 21, 50, 260];
const DAY_SECONDS: i64 = 86_400;
const FIXTURE_EPOCH: i64 = 1_704_067_200;

type Engine = Runtime<MemoryJournal>;

fn seeded(instance: &str, periods: &[i32], input: &[ClosedBar]) -> Engine {
    let profile = Profile {
        binding: Binding {
            namespace: "at80".into(),
            instance: instance.into(),
            instrument: "synthetic".into(),
            series: "fixture.daily.v1".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: periods.to_vec(),
        quality: Quality::Demo,
        budget: PLAN_ADMISSION,
    };
    let mut engine = Runtime::open(MemoryJournal::default(), profile).expect("open fixture");
    for batch in input.chunks(BATCH) {
        assert_eq!(engine.ingest(batch).expect("fixture ingest"), batch.len());
    }
    assert_eq!(engine.bar_count(), DAYS);
    engine
}

fn resync(handle: &mut Subscription, expected: &Arc<Snapshot>) {
    assert!(
        matches!(handle.poll(), Ok(Delivery::Resync(snapshot)) if Arc::ptr_eq(&snapshot, expected)),
        "expected the latest immutable snapshot via resync"
    );
    assert!(matches!(handle.poll(), Ok(Delivery::Unchanged)));
}

fn saturated(engine: &Engine) {
    assert!(matches!(
        engine.subscribe(),
        Err(Error::Capacity("subscriptions"))
    ));
}

fn exercise(input: &[ClosedBar]) {
    // Each cycle has a private journal: durable generation records cannot grow
    // across iterations. The separately held owner and observer stay live.
    let mut engine = seeded("working", INITIAL, input);
    let original = engine.snapshot().expect("working projection");
    assert_eq!(original.seq, DAYS as u64);

    // Prepare a full detached generation without publishing to the working
    // owner's subscription channel. Cancelling it is dropping its runtime.
    let before_candidate = Counts::read();
    let detached = seeded("detached", &REPLACEMENT, input);
    let mut abandoned = detached.subscribe().expect("candidate subscription");
    let expected = {
        let snapshot = detached.snapshot().expect("detached projection");
        resync(&mut abandoned, &snapshot);
        assert!(snapshot.ema.iter().all(|(_, value)| value.is_some()));
        <[_; REPLACEMENT.len()]>::try_from(snapshot.ema.as_slice()).expect("candidate EMA schema")
    };
    drop(detached);
    assert!(matches!(abandoned.poll(), Err(Error::Closed)));
    drop(abandoned);
    assert_eq!(
        before_candidate.since().retained_delta,
        0,
        "cancel retained heap"
    );
    assert!(Arc::ptr_eq(&engine.snapshot().unwrap(), &original));

    let mut cursor = engine.subscribe().expect("working observer");
    {
        resync(&mut cursor, &original);
        let mut slots: Vec<_> = (1..SUBSCRIPTIONS)
            .map(|_| engine.subscribe().expect("remaining subscription slots"))
            .collect();
        saturated(&engine);

        slots[0].stop();
        slots[0].stop(); // Explicit close is idempotent.
        assert!(matches!(slots[0].poll(), Err(Error::Closed)));
        slots[0] = engine.subscribe().expect("slot reclaimed after stop");
        saturated(&engine);
        {
            let _implicit = slots.pop().expect("slot to release by scope exit");
            saturated(&engine);
        }
        slots.push(
            engine
                .subscribe()
                .expect("slot reclaimed after implicit drop"),
        );
        saturated(&engine);

        let at = original.available_at;
        assert_eq!(
            engine.configure(1, REPLACEMENT.to_vec(), at + 1).unwrap(),
            2
        );
        let activated = engine.snapshot().unwrap();
        assert_eq!(activated.seq, original.seq + 1);
        assert_eq!(activated.config_revision, 2);
        assert_eq!(activated.ema, expected);
        resync(&mut cursor, &activated);

        assert_eq!(engine.rollback(2, at + 2).unwrap(), 3);
        let restored = engine.snapshot().unwrap();
        assert_eq!(restored.seq, original.seq + 2);
        assert_eq!(restored.config_revision, 3);
        assert_eq!(restored.as_of, original.as_of);
        assert_eq!(restored.ema, original.ema);
        resync(&mut cursor, &restored);
    }
    cursor.stop();
    assert!(matches!(cursor.poll(), Err(Error::Closed)));

    // Prove all 64 slots are reusable on the same runtime before it drops.
    let mut reopened: Vec<_> = (0..SUBSCRIPTIONS)
        .map(|_| engine.subscribe().expect("all slots reclaimed"))
        .collect();
    saturated(&engine);
    resync(&mut reopened[0], &engine.snapshot().unwrap());
}

fn pinned_snapshot(input: &[ClosedBar]) -> (isize, usize) {
    // This profile is isolated from other owners and observers. Only the
    // published snapshot should remain after its owner and codec temporaries go.
    let before = Counts::read();
    let owner = seeded("snapshot-pin", INITIAL, input);
    let snapshot = owner.snapshot().expect("warmed projection");
    assert_eq!(terminal_protocol::GRAPH_VERSION, "2");
    assert_eq!(terminal_graph::EmaFactory::MODULE.id, "indicator.ema");
    assert_eq!(terminal_graph::EmaFactory::MODULE.version, 1);
    assert_eq!(
        terminal_analytics::NUMERICAL_CONTRACT,
        "terminal.context.ferrochart-0.8.0.v2"
    );
    assert_eq!(snapshot.binding.timeframe, "d1");
    assert!(snapshot.ema.iter().all(|(_, value)| value.is_some()));
    assert!(snapshot.atr.is_some());
    assert!(snapshot.rsi.is_some());
    let encoded_len = {
        let encoded = terminal_protocol::encode(&snapshot).expect("encode warmed snapshot");
        let decoded = terminal_protocol::decode(&encoded).expect("decode warmed snapshot");
        assert_eq!(&decoded, snapshot.as_ref(), "exact v1 roundtrip");
        encoded.len()
    };

    let before_readers = Counts::read();
    let first = owner.snapshot().unwrap();
    let second = owner.snapshot().unwrap();
    assert!(Arc::ptr_eq(&snapshot, &first));
    assert!(Arc::ptr_eq(&snapshot, &second));
    let reader_cost = before_readers.since();
    assert_eq!(reader_cost.alloc, 0);
    assert_eq!(reader_cost.realloc, 0);
    assert_eq!(reader_cost.retained_delta, 0);
    drop(owner);
    assert!(Arc::ptr_eq(&first, &second));
    let retained = before.since().retained_delta;
    assert!(retained > 0, "snapshot must retain its allocation");
    drop(snapshot);
    assert_eq!(before.since().retained_delta, retained);
    drop(first);
    assert_eq!(before.since().retained_delta, retained);
    drop(second);
    assert_eq!(
        before.since().retained_delta,
        0,
        "last reader releases snapshot"
    );
    (retained, encoded_len)
}

fn main() {
    if cfg!(debug_assertions) {
        panic!("use cargo run --release -p terminal-daemon --example lifecycle");
    }
    let input: Vec<_> = fixture::daily(17, DAYS)
        .into_iter()
        .enumerate()
        .map(|(i, entry)| ClosedBar {
            bar: entry.bar,
            revision: 1,
            available_at: FIXTURE_EPOCH + (i as i64 + 1) * DAY_SECONDS,
        })
        .collect();
    let (snapshot_bytes, encoded_len) = pinned_snapshot(&input);
    let before_owner = Counts::read();
    let active = seeded("active", INITIAL, &input);
    let mut observer = active.subscribe().unwrap();
    resync(&mut observer, &active.snapshot().unwrap());

    let baseline = Counts::read();
    let mut max_peak = 0;
    let start = Instant::now();
    for cycle in 1..=CYCLES {
        let meter = Counts::begin_peak();
        exercise(&input);
        assert!(matches!(observer.poll(), Ok(Delivery::Unchanged)));
        let peak = meter.peak_since();
        assert!(
            (1..=PEAK_BUDGET).contains(&peak),
            "cycle {cycle}: peak {peak}, budget {PEAK_BUDGET} bytes"
        );
        assert_eq!(
            baseline.since().retained_delta,
            0,
            "cycle {cycle}: retained heap drift"
        );
        max_peak = max_peak.max(peak);
    }
    let elapsed = start.elapsed();
    let counts = baseline.since();
    drop(active);
    assert!(matches!(observer.poll(), Err(Error::Closed)));
    drop(observer);
    assert_eq!(before_owner.since().retained_delta, 0);

    println!(
        "AT-80: {CYCLES} cycles / {DAYS} days / {SUBSCRIPTIONS} subscriptions; \
         peak +{max_peak} of {PEAK_BUDGET} bytes; {counts:?}; {elapsed:?}"
    );
    println!(
        "LIB-03: warmed graph 2 snapshot retained {snapshot_bytes} Rust heap bytes; \
         encoded {encoded_len} bytes; last reader released all retained bytes"
    );
}

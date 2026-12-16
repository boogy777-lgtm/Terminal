//! C20 PERF-02/04: cargo run --offline --locked --release -p terminal-graph --example sparse_profile
//! Requested Rust heap bytes only; not allocator overhead, RSS or foreign heaps.
use std::{hint::black_box, time::Instant};
use terminal_application::Ema;
use terminal_graph::{
    compile, Admission, Binding, EmaFactory, GraphSpec, InputSpec, Mode, NodeSpec, Param,
    Parameter, Plan, Registry, Source, StepContext, TriggerId, TriggerKind, TriggerSpec, Value,
};

#[path = "../../../TESTS/performance/meter.rs"]
mod meter;
use meter::Counts;

const WIDTH: usize = 64;
const WARMUP: usize = 1024;
const SPARSE: usize = 256_000;
const DENSE: usize = 32_000;
// Coprime to WIDTH so every sparse trigger contributes latency samples.
const STRIDE: usize = 31;
const BUDGET: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Totals {
    nodes: usize,
    inputs: usize,
    output_writes: usize,
    output_scans: usize,
}

impl Totals {
    fn add(&mut self, plan: &Plan) {
        let work = plan.last_work().expect("successful step work");
        self.nodes += work.nodes;
        self.inputs += work.inputs;
        self.output_writes += work.output_writes;
        self.output_scans += work.output_scans;
    }
}

fn checksum(hash: u64, value: Value) -> u64 {
    let bits = match value {
        Value::Missing => 0,
        Value::I64(n) => n as u64,
        Value::F64(n) => n.to_bits(),
        Value::Bool(n) => u64::from(n),
    };
    (hash ^ black_box(bits)).wrapping_mul(0x100000001b3)
}

fn context(index: usize, dense: bool) -> StepContext {
    StepContext {
        trigger: TriggerId(if dense { 0 } else { index % WIDTH }),
        sequence: index as u64 + 1,
        journal_record: None,
        time: index as i64 + 1,
        revision: 1,
        generation: 1,
        mode: Mode::Live,
    }
}

fn row(base: i64, input: usize) -> Value {
    Value::I64(base + input as i64 * 11)
}

fn run(dense: bool) {
    let steps = if dense { DENSE } else { SPARSE };
    let mode = if dense { "dense" } else { "sparse" };
    // Repeated closes and a deterministic varying envelope, shared by the
    // correctness replay and both timed passes.
    let prices: Vec<_> = (0..WARMUP + steps)
        .map(|i| 2_500_000 + ((i as i64 / 3) * 97 % 123_457) - (i as i64 / 23 % 101))
        .collect();
    let mut samples = Vec::with_capacity(steps.div_ceil(STRIDE));
    let ids: Vec<_> = (0..WIDTH).map(|i| format!("id{i:02}")).collect();
    let triggers: Vec<_> = ids[..if dense { 1 } else { WIDTH }]
        .iter()
        .map(|id| TriggerSpec {
            id,
            kind: TriggerKind::BarClose,
        })
        .collect();
    let inputs: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| InputSpec {
            id,
            trigger: &ids[if dense { 0 } else { i }],
            ty: EmaFactory::DEFAULT_CLOSE,
        })
        .collect();
    let parameters = [Parameter {
        name: "period",
        value: Param::Int(2),
    }];
    let bindings: Vec<_> = ids
        .iter()
        .map(|id| {
            [Binding {
                port: "close",
                source: Source::Input(id),
            }]
        })
        .collect();
    let nodes: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| NodeSpec {
            id,
            module: EmaFactory::MODULE,
            parameters: &parameters,
            bindings: &bindings[i],
            trigger: None,
        })
        .collect();
    let mut outputs = Vec::with_capacity(WIDTH * 3);
    for id in &ids {
        outputs.push(Source::Input(id));
        let ema = Source::Node { id, port: "ema" };
        outputs.extend([ema, ema]);
    }
    let spec = GraphSpec {
        generation: 1,
        triggers: &triggers,
        inputs: &inputs,
        nodes: &nodes,
        outputs: &outputs,
        capabilities: &[],
    };
    let mut registry = Registry::new();
    registry.register(EmaFactory).unwrap();
    let make = || compile(&registry, &spec, Admission::new(BUDGET)).unwrap();

    // The complete reference pass is outside timing. It checks every export
    // after every step, including inactive inputs and duplicate EMA exports.
    let base = Counts::begin_peak();
    let started = Instant::now();
    let mut plan = make();
    let cold_time = started.elapsed();
    let cold = base.since();
    let cold_peak = base.peak_since();
    let owned = plan.allocated_bytes();
    assert_eq!(cold.retained_delta, owned as isize);
    assert!(owned <= BUDGET);
    let mut reference: [Ema; WIDTH] = std::array::from_fn(|_| Ema::new(2));
    let mut expected = [Value::Missing; WIDTH * 3];
    let mut expected_hash = 0xcbf29ce484222325;
    let mut expected_work = Totals::default();
    let mut row_values = [Value::Missing; WIDTH];
    for (index, &price) in prices.iter().enumerate() {
        let selected = index % WIDTH;
        let range = if dense {
            0..WIDTH
        } else {
            selected..selected + 1
        };
        for i in range {
            let value = row(price, i);
            row_values[i] = value;
            let Value::I64(close) = value else {
                unreachable!()
            };
            let ema = reference[i]
                .update(close)
                .map(Value::F64)
                .unwrap_or(Value::Missing);
            expected[3 * i..3 * i + 3].copy_from_slice(&[value, ema, ema]);
        }
        let input = if dense {
            &row_values[..]
        } else {
            &row_values[selected..selected + 1]
        };
        {
            let snapshot = plan.step(context(index, dense), input, 0).unwrap();
            assert_eq!(snapshot.values, &expected, "{mode} step {index}");
            assert!(snapshot.events.is_empty());
        }
        if index >= WARMUP {
            expected_work.add(&plan);
            let selected_output = ((index - WARMUP) * 17 + 5) % expected.len();
            expected_hash = checksum(expected_hash, expected[selected_output]);
        }
    }
    assert_eq!(plan.allocated_bytes(), owned);
    drop(plan);
    assert_eq!(
        base.since().retained_delta,
        0,
        "{mode} reference plan released"
    );
    println!(
        "{mode}: cold {cold_time:?}, {cold:?}, peak {cold_peak} bytes, retained {owned} bytes"
    );

    for pass in 0..2 {
        let before = Counts::read();
        let mut plan = make();
        assert_eq!(
            before.since().retained_delta,
            plan.allocated_bytes() as isize
        );
        assert_eq!(plan.allocated_bytes(), owned);
        let mut row_values = [Value::Missing; WIDTH];
        for (index, &price) in prices[..WARMUP].iter().enumerate() {
            let selected = index % WIDTH;
            if dense {
                for (i, value) in row_values.iter_mut().enumerate() {
                    *value = row(price, i);
                }
            } else {
                row_values[selected] = row(price, selected);
            }
            let input = if dense {
                &row_values[..]
            } else {
                &row_values[selected..selected + 1]
            };
            plan.step(context(index, dense), input, 0).unwrap();
        }
        samples.clear();
        let mut hash = 0xcbf29ce484222325;
        let mut work = Totals::default();
        let mark = Counts::read();
        let started = Instant::now();
        for (offset, &price) in prices[WARMUP..].iter().enumerate() {
            let index = WARMUP + offset;
            let selected = index % WIDTH;
            if dense {
                for (i, value) in row_values.iter_mut().enumerate() {
                    *value = row(price, i);
                }
            } else {
                row_values[selected] = row(price, selected);
            }
            let input = if dense {
                &row_values[..]
            } else {
                &row_values[selected..selected + 1]
            };
            let start = (offset % STRIDE == 0).then(Instant::now);
            let value = {
                let snapshot = plan.step(context(index, dense), input, 0).unwrap();
                snapshot.values[(offset * 17 + 5) % (WIDTH * 3)]
            };
            if let Some(start) = start {
                samples.push(start.elapsed());
            }
            work.add(&plan);
            hash = checksum(hash, value);
        }
        let elapsed = started.elapsed();
        let allocations = mark.since();
        assert_eq!(
            allocations,
            Counts::default(),
            "{mode} pass {pass} steady allocations"
        );
        assert_eq!(hash, expected_hash, "{mode} sampled-output checksum");
        assert_eq!(work, expected_work, "{mode} work accounting");
        assert_eq!(plan.allocated_bytes(), owned);
        drop(plan);
        assert_eq!(
            before.since().retained_delta,
            0,
            "{mode} pass {pass} released"
        );
        samples.sort_unstable();
        let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
        println!(
            "{mode} pass {pass}: {steps} steps {elapsed:?}, {:.0} steps/s, sampled step p50 {:?} p95 {:?} p99 {:?}; {work:?}; checksum {hash:016x}; {allocations:?}",
            steps as f64 / elapsed.as_secs_f64(), percentile(50), percentile(95), percentile(99)
        );
    }
}

fn main() {
    if cfg!(debug_assertions) {
        panic!("run sparse_profile in release mode");
    }
    println!("sparse_profile: Value copies and full projection passes, not clones; Rust requested heap bytes");
    run(false);
    run(true);
}

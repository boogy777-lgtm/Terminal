//! Round 8 NFR-07 / AT-78,85,86. Run as a standalone release executable:
//! cargo run --offline --locked --release -p terminal-graph --example candle_profile
//!
//! Counts Rust allocations only (System's requested sizes, not allocator
//! metadata, C/JVM heaps or RSS). This binary starts no worker or I/O runtime.
use std::{
    hint::black_box,
    time::{Duration, Instant},
};
use terminal_application::Ema;
use terminal_domain::identity::{Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned};
use terminal_graph::{BoundIdentity, CandlePlan, Mode};

#[path = "../../../TESTS/performance/meter.rs"]
mod meter;
use meter::Counts;

const STEPS: usize = 1_000_000;
const WARMUP: usize = 1024;
const PERIODS: [i32; 4] = [1, 20, 50, 260];
const BUDGET: usize = 64 * 1024;
const SAMPLE_STRIDE: usize = 100;
// Profile-local release regression budget, not an Android/server SLA.
const P99_BUDGET: Duration = Duration::from_micros(100);

fn initialized(
    candles: &[i64],
    compile: &impl Fn() -> CandlePlan,
    step: &impl Fn(&mut CandlePlan, u64, i64),
) -> CandlePlan {
    let mut plan = compile();
    for (index, &close) in candles[..WARMUP].iter().enumerate() {
        step(&mut plan, index as u64 + 1, close);
    }
    plan
}

fn main() {
    if cfg!(debug_assertions) {
        panic!(
            "use cargo run --offline --locked --release -p terminal-graph --example candle_profile"
        );
    }

    // Fixture, reference buffer and latency samples are reserved outside the
    // graph measurements. Include repeated closes and a varying envelope.
    let candles: Vec<_> = (0..STEPS + WARMUP)
        .map(|index| 2_500_000 + ((index as i64 / 3) * 97 % 123_457) - (index as i64 / 23 % 101))
        .collect();
    let mut expected = Vec::with_capacity(STEPS);
    let mut latency_samples = Vec::with_capacity(STEPS / SAMPLE_STRIDE);
    let mut direct = PERIODS.map(|period| Ema::new(period as usize));
    for &close in &candles[..WARMUP] {
        direct.iter_mut().for_each(|ema| {
            ema.update(close);
        });
    }
    let direct_before = Counts::read();
    let start = Instant::now();
    for &close in &candles[WARMUP..] {
        expected.push(direct.each_mut().map(|ema| ema.update(close)));
    }
    let direct_time = start.elapsed();
    let direct_stats = direct_before.since();
    assert_eq!(
        direct_stats,
        Counts::default(),
        "preallocated direct EMA baseline"
    );
    println!("direct EMA {direct_time:?} {direct_stats:?}");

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
    let positional = profile(
        "positional",
        &candles,
        &expected,
        &mut latency_samples,
        || CandlePlan::compile(&PERIODS, BUDGET).expect("profile admission"),
        |plan, order, close| {
            plan.push(order, close).expect("step");
        },
    );
    let bound = profile(
        "daily bound record",
        &candles,
        &expected,
        &mut latency_samples,
        || {
            CandlePlan::for_daily_series(
                &PERIODS,
                BUDGET,
                1,
                BoundIdentity {
                    namespace: "profile",
                    instance: "daily",
                },
                &series,
            )
            .expect("profile admission")
        },
        |plan, order, close| {
            plan.step_record(order, order + 10_000_000, 1, close, Mode::Live)
                .expect("step");
        },
    );
    assert_eq!(positional, bound, "positional and bound checksums");
}

fn profile(
    name: &str,
    candles: &[i64],
    expected: &[[Option<f64>; 4]],
    latency_samples: &mut Vec<Duration>,
    compile: impl Fn() -> CandlePlan,
    step: impl Fn(&mut CandlePlan, u64, i64),
) -> u64 {
    println!("{name}:");
    let cold_before = Counts::begin_peak();
    let start = Instant::now();
    let mut plan = compile();
    let cold_time = start.elapsed();
    let cold = cold_before.since();
    let cold_peak = cold_before.peak_since();
    let held = plan.allocated_bytes();
    assert_eq!(
        cold.retained_delta, held as isize,
        "admitted size versus allocator"
    );
    for (index, &close) in candles[..WARMUP].iter().enumerate() {
        step(&mut plan, index as u64 + 1, close);
    }

    let mut elapsed = [Duration::ZERO; 2];
    let mut checksums = [0u64; 2];
    for (pass, time) in elapsed.iter_mut().enumerate() {
        if pass != 0 {
            plan = initialized(candles, &compile, &step);
        }
        latency_samples.clear();
        let mut checksum = 0xcbf29ce484222325u64;
        let mark = Counts::read();
        let start = Instant::now();
        for (index, (&close, reference)) in candles[WARMUP..].iter().zip(expected).enumerate() {
            let sample = (index % SAMPLE_STRIDE == 0).then(Instant::now);
            step(&mut plan, (WARMUP + index + 1) as u64, close);
            let actual = plan.values();
            if let Some(sample) = sample {
                latency_samples.push(sample.elapsed());
            }
            assert_eq!(actual, reference, "equivalence at index {index}");
            checksum =
                (checksum ^ black_box(actual[2].unwrap().to_bits())).wrapping_mul(0x100000001b3);
        }
        *time = start.elapsed();
        let stats = mark.since();
        assert_eq!(
            stats,
            Counts::default(),
            "steady-state pass {pass} must not allocate or retain bytes"
        );
        checksums[pass] = checksum;
        assert_eq!(
            plan.allocated_bytes(),
            held,
            "steady-state storage remained bounded"
        );
        latency_samples.sort_unstable();
        let percentile = |percentage: usize| {
            latency_samples[(latency_samples.len() * percentage).div_ceil(100) - 1]
        };
        let (p95, p99) = (percentile(95), percentile(99));
        assert!(
            p99 <= P99_BUDGET,
            "pass {pass} p99 {p99:?} exceeds {P99_BUDGET:?}"
        );
        println!(
            "pass {pass}: {} steps, {:?}, {:.0} steps/s, sampled p95 {p95:?}, p99 {p99:?}, {:?}",
            STEPS,
            time,
            STEPS as f64 / time.as_secs_f64(),
            stats
        );
    }
    assert_eq!(checksums[0], checksums[1]);

    // Hold active state while candidates are prepared and dropped/activated.
    // Run each lifecycle against the same fixed profile and observe actual
    // retained bytes after every cycle, not just at process shutdown.
    let lifecycle = Counts::read();
    for iteration in 0..100 {
        let before = Counts::read();
        let candidate = initialized(candles, &compile, &step);
        let combined = plan.allocated_bytes() + candidate.allocated_bytes();
        assert!(combined <= BUDGET);
        assert_eq!(before.since().retained_delta, held as isize);
        if iteration % 2 == 0 {
            plan = candidate;
        } else {
            drop(candidate);
        }
        assert_eq!(
            lifecycle.since().retained_delta,
            0,
            "leak at lifecycle {iteration}"
        );
    }
    drop(plan);
    assert_eq!(lifecycle.since().retained_delta, -(held as isize));
    println!(
        "checksum {:016x}; cold {cold_time:?} {cold:?}, peak {cold_peak} bytes",
        checksums[0]
    );
    println!(
        "100 prepare/activate-or-discard cycles, released {held} bytes; {:?}",
        lifecycle.since()
    );
    checksums[0]
}

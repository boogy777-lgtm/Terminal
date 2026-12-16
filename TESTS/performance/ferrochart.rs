//! Round 18. cargo run --release --locked -p terminal-chart --example ferrochart
//! Single worker, no I/O inside measurement. Rust allocations, not JVM/GPU/RSS.
mod meter;

use meter::Counts;
use std::{hint::black_box, time::Instant};
use terminal_analytics::ferro;
use terminal_application::{analyze_v2, fixture};
use terminal_chart::{render, study, Sample, Step, View};
use terminal_domain::multiscale::MAX_INPUT_BARS;

fn measure<T>(name: &str, mut work: impl FnMut() -> T) {
    drop(black_box(work()));
    let mut samples = [0; 32];
    let before = Counts::begin_peak();
    for elapsed in &mut samples {
        let start = Instant::now();
        drop(black_box(work()));
        *elapsed = start.elapsed().as_nanos();
    }
    let peak = before.peak_since();
    let counts = before.since();
    samples.sort_unstable();
    println!(
        "{name} p50_ns={} p95_ns={} peak_B={peak} retained_B={} allocs/run={} requested_B/run={}",
        samples[15],
        samples[30],
        counts.retained_delta,
        (counts.alloc + counts.realloc) / samples.len(),
        (counts.alloc_bytes + counts.realloc_bytes) / samples.len(),
    );
    assert_eq!(counts.retained_delta, 0);
}

fn main() {
    let bars = fixture::daily(1, MAX_INPUT_BARS);
    let periods = [9, 21, 50, 100, 200];
    for n in [260, MAX_INPUT_BARS] {
        let history = &bars[..n];
        let old = || analyze_v2("d1", history, &periods).unwrap();
        let new = || ferro::analyze_reviewed_v1("d1", history, &periods).unwrap();
        assert_eq!(new()[0].series, old()[0]);
        measure(&format!("stream/{n}"), old);
        measure(&format!("ferro/{n}"), new);
        measure(&format!("snapshot-atr-rsi/{n}"), || {
            ferro::snapshot_indicators(history).unwrap()
        });
    }
    let steps =
        [("ema", None), ("rsi", Some("ema")), ("sma", Some("rsi"))].map(|(name, input)| Step {
            name: name.into(),
            input: input.map(String::from),
            period: Some(14),
        });
    let chain = || study(&steps, bars.iter().map(Sample::from)).unwrap();
    measure("ema-rsi-sma/16384", chain);
    let data = chain();
    assert!(data.outputs[0].values.last().unwrap().is_some());
    measure("cursor/16384", || {
        for value in &data.outputs[0].values {
            black_box(*value);
        }
    });
    let reviewed = ferro::analyze_reviewed_v1("d1", &bars[..260], &periods).unwrap();
    for (width, height, density) in [(864, 480, 2.625), (680, 320, 1.0)] {
        let view = View {
            width,
            height,
            density,
            background: 0x141b25,
            text: 0x91a1b5,
            grid: None,
            up: 0x55c5a5,
            down: 0xe38387,
            cursor: 0xe3ceb9,
            selected: Some(35),
            volume: true,
            overlays: &[(0, 0x5377b4), (1, 0xd19055), (2, 0x9977a1)],
            levels: None,
        };
        let points = &reviewed[0].series.points[188..];
        measure(&format!("rgba/{width}x{height}"), || {
            render(
                &view,
                points.iter().map(|p| Sample {
                    ema: &p.ema,
                    ..Sample::from(&p.bar)
                }),
            )
            .unwrap()
        });
    }
}

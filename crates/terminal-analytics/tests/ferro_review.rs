//! Round 18. Compare streaming EMA with public FerroChart at every retained slot.
use ferrochart_core::{
    chart::SeriesOptions, data::ValueColumns, frame::SeriesKind, plugin::Placement, Chart,
    ChartOptions,
};
use ferrochart_indicators::{ema, Source};
use terminal_analytics::ferro::analyze_reviewed_v1;
use terminal_analytics::{confirmed_impulse, review_with, Settings};
use terminal_application::{aggregate, fixture};
use terminal_domain::multiscale::TimedBar;

fn parity(source: &str, bars: &[TimedBar], periods: &[i32]) {
    let actual = analyze_reviewed_v1(source, bars, periods).unwrap();
    for reviewed in actual {
        let rows = aggregate(reviewed.series.timeframe, 0, bars).unwrap();
        let points = reviewed.series.points;
        assert_eq!(points.len(), rows.len().min(600));
        if rows.is_empty() {
            continue;
        }
        let mut chart = Chart::new(ChartOptions::default());
        let id = chart
            .add_series(
                chart.main_pane(),
                SeriesKind::Line,
                SeriesOptions::default(),
            )
            .unwrap();
        chart
            .set_data(
                id,
                ValueColumns {
                    time: (0..rows.len() as i64).collect(),
                    value: rows.iter().map(|r| r.bar.close as f64).collect(),
                    color: None,
                },
            )
            .unwrap();
        for (slot, &period) in periods.iter().enumerate() {
            let block = ema(period as usize, Source::Close).unwrap();
            let study = chart
                .add_indicator(id, Box::new(block), Placement::Overlay)
                .unwrap();
            let line = chart.indicator_series(study).unwrap()[0];
            let values = chart.data_view().ohlc(line, 0).unwrap().close;
            for (i, point) in points.iter().enumerate() {
                let expected = values
                    .get(rows.len() - points.len() + i)
                    .filter(|v| v.is_finite());
                assert_eq!(
                    point.ema[slot].map(f64::to_bits),
                    expected.map(f64::to_bits),
                    "{source} EMA{period} at {i}"
                );
            }
        }
    }
}

#[test]
fn all_nine_frames_replay_before_truncation_and_after_correction() {
    let daily = fixture::daily(123, 16_384);
    for count in [0, 1, 21, 49, 50, 600, 601, 16_384] {
        parity("d1", &daily[..count], &[1, 9, 50, 21, 200, 4096]);
    }
    for (source, stride) in [("w1", 7), ("mo1", 32)] {
        let rows: Vec<_> = daily.iter().step_by(stride).take(200).cloned().collect();
        parity(source, &rows, &[21, 50]);
    }
    for (source, slots, minutes) in [("m1", 360, 1), ("h1", 24, 60)] {
        let mut rows = daily[..3800].to_vec();
        for (i, row) in rows.iter_mut().enumerate() {
            row.bar.date.clone_from(&daily[i / slots].bar.date);
            row.minute = ((i % slots) * minutes) as i32;
        }
        rows.remove(2000);
        parity(source, &rows, &[9, 21, 50, 100, 200]);
        rows[1999].bar.close = rows[1999].bar.low;
        parity(source, &rows, &[9, 21, 50, 100, 200]);
    }
}

#[test]
fn disjoint_channels_confirm_only_strict_unambiguous_pivots() {
    let mut bars = fixture::daily(22, 9);
    for (row, high) in bars.iter_mut().zip([11, 12, 19, 13, 14, 17, 18, 18, 11]) {
        row.bar.open = 10;
        row.bar.close = 10;
        row.bar.low = 9;
        row.bar.high = high;
    }
    let settings = Settings {
        pivot_radius: 2,
        ..Settings::default()
    };
    let peaks = |rows: &[TimedBar]| {
        let s = review_with(rows, settings).unwrap().structure;
        (
            s.high.map(|p| (p.index, p.confirmed_at_index)),
            s.low.map(|p| p.index),
        )
    };
    assert_eq!(confirmed_impulse(&[]).unwrap(), None);
    for n in 0..=bars.len() {
        assert_eq!(peaks(&bars[..n]), ((n >= 5).then_some((2, 4)), None));
    }
    bars[2].bar.low = 1; // The outside bar is both a high and a low.
    assert_eq!(peaks(&bars), (None, None));
    bars[2].bar.high = i64::MAX - 1;
    bars[2].bar.low = 9;
    bars[3].bar.high = i64::MAX - 2;
    assert_eq!(peaks(&bars), (Some((2, 4)), None));
}

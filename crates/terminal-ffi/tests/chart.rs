//! Round 18. Cross the exported Rust records with scaled prices and a named input.
use terminal_ffi::*;

fn bars() -> Vec<BarV2> {
    (1..=4)
        .map(|n| BarV2 {
            date: format!("2026-03-0{n}"),
            minute: 0,
            open: n * 100_000,
            high: n * 100_000,
            low: n * 100_000,
            close: n * 100_000,
            volume: n,
        })
        .collect()
}

#[test]
fn catalogue_and_series_keep_nulls_and_ruble_units() {
    let choices = indicator_steps_v1();
    assert_eq!(choices.len(), 30);
    assert!(choices
        .iter()
        .any(|c| c.name == "ema" && c.accepts_period && !c.needs_volume));
    assert!(choices
        .iter()
        .any(|c| c.name == "vwap" && !c.accepts_period && c.needs_volume));
    let result = indicator_series_v1(
        vec![
            IndicatorStepV1 {
                name: "ema".into(),
                period: Some(3),
                input: None,
            },
            IndicatorStepV1 {
                name: "sma".into(),
                period: Some(2),
                input: Some("ema".into()),
            },
        ],
        bars(),
    )
    .unwrap();
    assert_eq!(result.outputs[0].values, [None, None, None, Some(25.)]);
    assert_eq!(result.warmup, 3);
    for mut bad in [bars(), Vec::new()] {
        if let Some(first) = bad.first_mut() {
            first.high = 1_i64 << 54;
        }
        assert!(indicator_series_v1(
            vec![IndicatorStepV1 {
                name: "sma".into(),
                input: None,
                period: None
            }],
            bad
        )
        .is_err());
    }
}

#[test]
fn only_complete_styles_and_in_range_selections_reach_the_renderer() {
    let style = || ChartStyleV1 {
        width: 320,
        height: 190,
        density: 1.,
        background: 0xffffff,
        text: 0x112233,
        grid: 0xeeeeee,
        up: 0x008877,
        down: 0xdd4455,
        cursor: 0x667788,
        selected: Some(0),
        overlays: vec![0],
        colors: vec![0xffa020],
        upper: Some(400_000),
        lower: Some(100_000),
    };
    let draw = |style| {
        render_chart_v1(
            bars()
                .into_iter()
                .map(|bar| PointV2 {
                    bar,
                    ema: vec![None],
                    change_pct: None,
                })
                .collect(),
            style,
        )
    };
    for bad in [
        ChartStyleV1 {
            upper: None,
            ..style()
        },
        ChartStyleV1 {
            lower: Some(500_000),
            ..style()
        },
        ChartStyleV1 {
            colors: vec![],
            ..style()
        },
        ChartStyleV1 {
            selected: Some(4),
            ..style()
        },
        ChartStyleV1 {
            overlays: vec![1],
            ..style()
        },
    ] {
        assert!(draw(bad).is_err());
    }
    let frame = draw(style()).unwrap();
    assert_eq!(frame.rgba.len(), 320 * 190 * 4);
    assert!(frame.left >= 0. && frame.width > 0. && frame.left + frame.width <= 320.);
}

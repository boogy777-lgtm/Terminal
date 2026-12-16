//! Round 18, FerroChart 0.8.0. cargo test --locked -p terminal-chart
use super::*;

fn step(name: &str, input: Option<&str>, period: Option<u32>) -> Step {
    Step {
        name: name.into(),
        input: input.map(str::to_owned),
        period,
    }
}

fn one(name: &str) -> [Step; 1] {
    [step(name, None, None)]
}

#[test]
fn study_document_round_trips_exact_inputs_and_rejects_malformed_documents() {
    let steps = [
        step("boll", None, Some(20)),
        step("sma", Some("mid"), Some(3)),
    ];
    let document = encode_study(&steps).unwrap();
    assert_eq!(decode_study(document.as_bytes()).unwrap(), steps);
    assert_eq!(study_input_lines(&steps).unwrap(), [None, Some(2)]);
    for bad in [
        r#"["ferrochart-indicators/0.8.0",[{"name":"ema"}]]"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[["ema"]]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema","name":"sma"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema","other":1}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"}],"other":1}"#,
        r#"{"algorithm":"future","steps":[{"name":"ema"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema","period":0}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"},{"name":"sma","input":"bad"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"},{"name":"obv","input":"ema"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"}]}{}"#,
    ] {
        assert!(decode_study(bad.as_bytes()).is_err(), "{bad}");
    }
    assert!(decode_study(&vec![b' '; MAX_STUDY_BYTES + 1]).is_err());
    assert!(encode_study(&[]).is_err());
    assert!(encode_study(&vec![step("ema", None, None); MAX_STEPS + 1]).is_err());
}

#[test]
fn saved_algorithm_matches_the_pinned_engine() {
    let version = ALGORITHM.strip_prefix("ferrochart-indicators/").unwrap();
    let manifest = include_str!("../../../Cargo.toml");
    for dependency in ["ferrochart-core", "ferrochart-indicators"] {
        let line = manifest
            .lines()
            .find(|line| line.starts_with(&format!("{dependency} = ")))
            .unwrap();
        assert!(line.contains(&format!("\"={version}\"")), "{line}");
    }
}

#[test]
fn signed_counts_use_the_same_chain_without_ohlcv_or_volume() {
    let steps = [
        step("ema", None, Some(2)),
        step("sma", Some("ema"), Some(2)),
    ];
    let run = [(1, -6), (2, -2), (3, 2), (4, 6)];
    let output = study_counts(&steps, run.into_iter()).unwrap();
    assert_eq!(output.outputs[0].values, [None, None, Some(-2.), Some(2.)]);
    assert!(study_counts(&one("vwap"), run.into_iter()).is_err());
    for invalid in [
        [(1, -1), (1, 0)],
        [(1, i64::MIN), (2, 0)],
        [(1, 0), (2, (1 << 53) + 1)],
    ] {
        assert!(study_counts(&steps, invalid.into_iter()).is_err());
    }
}

#[test]
fn count_preflight_uses_the_same_source_and_chain_rules() {
    let actual = || [(1, -6), (2, -2), (3, 2), (4, 6)].into_iter();
    for steps in [
        vec![
            step("ema", None, Some(2)),
            step("sma", Some("ema"), Some(2)),
        ],
        vec![step("macd", None, None), step("sma", Some("macd"), Some(2))],
        vec![step("vwap", None, None)],
        vec![step("ema", None, Some(0))],
        vec![step("ema", None, None), step("sma", Some("missing"), None)],
        vec![step("ema", None, None), step("obv", Some("ema"), None)],
    ] {
        assert_eq!(
            validate_count_steps(&steps).is_ok(),
            study_counts(&steps, actual()).is_ok()
        );
    }
    for choice in catalogue() {
        assert_eq!(
            validate_count_steps(&one(choice.name)).is_ok(),
            !choice.needs_volume,
            "{}",
            choice.name
        );
        assert!(prepare(&one(choice.name), StudySource::Candles).is_ok());
    }
    for steps in [
        vec![],
        vec![step("ema", Some("close"), None)],
        vec![step("ema", None, None), step("sma", None, None)],
        vec![step("ema", None, None), step("obv", Some("ema"), None)],
        vec![step("macd", None, Some(2))],
    ] {
        assert!(validate_count_steps(&steps).is_err());
        assert!(study_counts(&steps, actual()).is_err());
        assert!(prepare(&steps, StudySource::Candles).is_err());
    }
}

fn bar(minute: i32) -> Sample<'static> {
    let close = 1_000_000 + i64::from(minute) * 10_000;
    Sample {
        date: "2026-03-06",
        minute,
        open: close - 1_000,
        high: close + 2_000,
        low: close - 3_000,
        close,
        volume: 100 + i64::from(minute),
        ema: &[None],
        event: false,
    }
}

#[test]
fn catalogue_is_causal_at_the_original_slot_including_shifted_lines() {
    let history = |count: i32| {
        (0..count).map(|i| {
            // Include both trend directions so mutually exclusive outputs such
            // as Supertrend long and short each receive actual observations.
            let mut p = bar((i % 100 - 50).abs());
            p.minute = i;
            if i % 3 == 2 {
                p.close -= 20_000;
                p.low -= 30_000;
            }
            p
        })
    };
    assert_eq!(catalogue().count(), 30);
    for choice in catalogue() {
        let name = choice.name;
        let before = study(&one(name), history(117)).unwrap();
        let after = study(&one(name), history(260)).unwrap();
        let custom = step(name, None, Some(21));
        assert_eq!(
            study(&[custom], history(64)).is_ok(),
            choice.accepts_period,
            "{name}"
        );
        assert!(!before.outputs.is_empty(), "{name}");
        for (old, new) in before.outputs.iter().zip(&after.outputs) {
            assert_eq!(old.values, new.values[..117], "{name}/{}", old.name);
            assert!(
                new.values.iter().any(Option::is_some),
                "{name}/{}",
                old.name
            );
        }
    }
    assert!(study(&one("unknown"), history(10)).is_err());
}

#[test]
fn chains_use_selected_outputs_without_fabricating_volume_or_seed() {
    let rows = || (0..96).map(bar);
    let steps = [
        step("ema", None, Some(3)),
        step("sma", Some("ema"), Some(2)),
    ];
    let chain = study(&steps, rows()).unwrap();
    assert_eq!(
        study(&steps, (0..2).map(bar)).unwrap().outputs[0].values,
        [None; 2]
    );
    assert_eq!(chain.warmup, 3);
    assert_eq!(
        &chain.outputs[0].values[..4],
        &[None, None, None, Some(101.5)]
    );
    let macd = study(&one("macd"), rows()).unwrap();
    for output in macd.outputs {
        let pair = [
            step("macd", None, None),
            step("sma", Some(output.name), Some(2)),
        ];
        let smoothed = study(&pair, rows()).unwrap();
        let input = output.values;
        let expected = (input[94].unwrap() + input[95].unwrap()) / 2.;
        assert!((smoothed.outputs[0].values[95].unwrap() - expected).abs() < 1e-10);
        let earlier = study(&pair, (0..75).map(bar)).unwrap();
        assert_eq!(earlier.outputs[0].values, smoothed.outputs[0].values[..75]);
    }
    for bad in [
        step("sma", Some("absent"), None),
        step("sma", None, None),
        step("sma", Some("ema"), Some(4097)),
        step("obv", Some("ema"), None),
    ] {
        assert!(study(&[step("ema", None, None), bad], rows()).is_err());
    }
    let long: Vec<_> = (0..9)
        .map(|i| step("ema", (i > 0).then_some("ema"), None))
        .collect();
    assert!(study(&long, rows()).is_err());
    assert!(study(&[], rows()).is_err());
}

#[test]
fn empty_intermediates_keep_original_slots_and_nan_tail() {
    let steps = [
        step("ema", None, Some(4096)),
        step("sma", Some("ema"), Some(2)),
    ];
    let short = study(&steps, (0..4).map(bar)).unwrap();
    let longer = study(&steps, (0..5).map(bar)).unwrap();
    assert_eq!(short.outputs[0].values, [None; 4]);
    assert_eq!(longer.outputs[0].values, [None; 5]);
    assert_eq!(short.outputs[0].values, longer.outputs[0].values[..4]);
    let counts = study_counts(&steps, [(1, -2), (2, 0), (3, 2)].into_iter()).unwrap();
    assert_eq!(counts.outputs[0].values, [None; 3]);
}

#[test]
fn chains_preserve_original_slots_across_sparse_and_shifted_inputs() {
    let rows = |count: i32| {
        (0..count).map(|i| Sample {
            minute: i,
            ..bar((i % 80 - 40).abs())
        })
    };
    for name in ["ichimoku", "supertrend"] {
        for line in study(&one(name), rows(240)).unwrap().outputs {
            let steps = [
                step(name, None, None),
                step("sma", Some(line.name), Some(1)),
            ];
            let chain = study(&steps, rows(240)).unwrap();
            assert_eq!(chain.outputs[0].values, line.values, "{name}/{}", line.name);
            let prefix = study(&steps, rows(111)).unwrap();
            assert_eq!(
                prefix.outputs[0].values,
                line.values[..111],
                "{name}/{}",
                line.name
            );
        }
    }
}

#[test]
fn moscow_day_vwap_and_original_prices_are_independent_of_viewport() {
    let last = Sample {
        date: "2026-03-07",
        ..bar(0)
    };
    let vwap = study(&one("vwap"), [bar(1439), last].into_iter()).unwrap();
    assert!((vwap.outputs[0].values[1].unwrap() - (100.2 + 99.7 + 100.) / 3.).abs() < 1e-10);
    let sma = study(&one("sma"), (0..96).map(bar)).unwrap();
    assert_eq!(sma.warmup, 19);
    assert!(sma.outputs[0].values[18].is_none());
    assert_eq!(sma.outputs[0].values[64], Some(154.5));
    let mut corrected = (0..96).map(bar).collect::<Vec<_>>();
    corrected[47].close += 1000;
    let revised = study(&one("sma"), corrected.into_iter()).unwrap();
    assert!((revised.outputs[0].values[64].unwrap() - 154.505).abs() < 1e-10);
    assert_eq!(sma.outputs[0].values[64], Some(154.5));
}

#[test]
fn no_invented_times_no_ema_interpolation_and_no_duplicate_candles() {
    let mut chart = Chart::new(ChartOptions::default());
    let data = [
        Sample {
            ema: &[Some(1_200_000.)],
            ..bar(0)
        },
        Sample {
            event: true,
            ..bar(2)
        },
        Sample {
            ema: &[Some(1_500_000.)],
            ..bar(3)
        },
    ];
    let id = candles(&mut chart, data.into_iter(), &[(0, 0x889911)], None).unwrap();
    let index = chart.data_view().time_index();
    let first = index.time_at(0).unwrap();
    assert_eq!(first, 1_772_744_400_000); // 2026-03-05T21:00Z
    assert_eq!(index.index_of(first + 60_000), None);
    assert_eq!(chart.markers(id).unwrap()[0].time, first + 120_000);
    let ema = chart.data_view().ohlc(SeriesId(id.0 + 1), 0).unwrap().close;
    assert_eq!(ema.get(0), Some(120.));
    assert!(ema.get(1).unwrap().is_nan());
    assert_eq!(ema.get(2), Some(150.));
    for invalid in [vec![bar(1), bar(1)], vec![bar(2), bar(1)], vec![bar(1440)]] {
        assert!(study(&one("ema"), invalid.into_iter()).is_err());
    }
}

#[test]
#[cfg(feature = "raster")]
fn physical_frame_matches_the_candle_hit_map_and_preserves_known_colors() {
    let mut view = View {
        width: 864,
        height: 480,
        density: 2.625,
        background: 0x141b25,
        text: 0x91a1b5,
        grid: None,
        up: 0x55c5a5,
        down: 0xe38387,
        cursor: 0xff00ff,
        selected: Some(12),
        volume: true,
        overlays: &[(0, 0x4777ac)],
        levels: Some((1_190_000, 1_040_000)),
    };
    let frame = render(&view, (0..24).map(bar)).unwrap();
    assert_eq!(frame.rgba.len(), 864 * 480 * 4);
    let pixels = frame.rgba.as_chunks::<4>().0;
    assert!(pixels.iter().all(|p| p[3] == 255));
    let center = (frame.left + frame.width * 12.5 / 24.).round() as usize;
    let color_at = |x: usize, color: [u8; 3]| {
        pixels
            .as_chunks::<864>()
            .0
            .iter()
            .any(|row| row[x][..3] == color)
    };
    assert!((center - 2..=center + 2).any(|x| color_at(x, [255, 0, 255])));
    assert!(pixels.iter().any(|p| p[..3] == [0x55, 0xc5, 0xa5]));
    view.width = 8192;
    view.height = 8192;
    assert!(render(&view, (0..24).map(bar)).is_err());
}

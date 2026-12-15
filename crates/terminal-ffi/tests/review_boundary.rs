//! ASSISTANT round 6: reviewed replay wire contract (workspace Rust toolchain, UniFFI 0.29.4).
//! Reproduce on Windows/Linux with `cargo test --locked -p terminal-ffi --test review_boundary`.

use terminal_ffi::{
    analyze_reviewed_v1, analyze_v2, AnalyzeV2Error as Error, BarV2, BiasV1, BriefV1,
    ObservationKindV1 as Kind, ObservationV1, RangePositionV1,
};

fn bar(minute: i32, close: i64, volume: i64) -> BarV2 {
    BarV2 {
        date: "2024-02-29".into(),
        minute,
        open: close,
        high: close,
        low: close,
        close,
        volume,
    }
}

#[test]
fn reviewed_wire_preserves_v2_points_and_maps_optional_briefs() {
    let bars: Vec<_> = (0..50)
        .map(|i| {
            let mut input = bar(
                i * 5,
                if i == 49 { 111 } else { 100 },
                if i == 49 { 15 } else { 10 },
            );
            input.low = 90;
            input
        })
        .collect();
    let periods = vec![50, 1, 21];
    let reviewed = analyze_reviewed_v1("m1".into(), bars.clone(), periods.clone()).unwrap();
    let original = analyze_v2("m1".into(), bars, periods).unwrap();
    assert_eq!(reviewed.len(), 3);
    assert_eq!(reviewed.len(), original.len());
    for (new, old) in reviewed.iter().zip(original) {
        assert_eq!(new.timeframe, old.timeframe);
        assert_eq!(new.points, old.points);
    }
    assert_eq!(
        reviewed[0].brief,
        Some(BriefV1 {
            bias: BiasV1::Up,
            upper: 100,
            lower: 90,
            position: RangePositionV1::Above,
            events: vec![
                ObservationV1 {
                    index: 49,
                    kind: Kind::CrossUp,
                    reference: 101.0,
                },
                ObservationV1 {
                    index: 49,
                    kind: Kind::BreakHigh,
                    reference: 100.0,
                },
                ObservationV1 {
                    index: 49,
                    kind: Kind::Volume,
                    reference: 1.5,
                },
            ],
            upper_move_pct: -11.0 / 111.0 * 100.0,
            lower_move_pct: -21.0 / 111.0 * 100.0,
        })
    );
    assert!(reviewed[1..].iter().all(|s| s.brief.is_none()));
}

#[test]
fn reviewed_wire_returns_the_same_typed_errors_and_validation_order() {
    for (source, bars, periods, expected) in [
        (
            "bad",
            vec![],
            vec![],
            Error::UnknownSource {
                source: "bad".into(),
            },
        ),
        (
            "d1",
            vec![bar(-1, 100, 1)],
            vec![21, 21],
            Error::DuplicatePeriod {
                index: 1,
                period: 21,
            },
        ),
        (
            "h1",
            vec![bar(5, 100, 1)],
            vec![21, 50],
            Error::MisalignedMinute {
                index: 0,
                minute: 5,
                alignment: 60,
            },
        ),
        (
            "m1",
            vec![bar(0, 100, i64::MAX), bar(5, 100, 1)],
            vec![21, 50],
            Error::VolumeOverflow {
                index: 1,
                timeframe: "m15".into(),
            },
        ),
        (
            "bad",
            vec![bar(-1, 100, 1); 16_385],
            vec![],
            Error::TooManyBars {
                count: 16_385,
                limit: 16_384,
            },
        ),
    ] {
        let result = analyze_reviewed_v1(source.into(), bars.clone(), periods.clone());
        assert_eq!(result, Err(expected));
        assert_eq!(
            result.unwrap_err(),
            analyze_v2(source.into(), bars, periods).unwrap_err()
        );
    }
}

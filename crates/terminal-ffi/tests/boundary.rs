use terminal_ffi::{analyze_v1, AnalyzeError, BarV1};

fn bar(date: &str, close: i64) -> BarV1 {
    BarV1 {
        date: date.into(),
        open: close - 1,
        high: close + 2,
        low: close - 3,
        close,
        volume: i64::MAX,
    }
}

#[test]
fn boundary_preserves_bars_and_represents_unavailable_indicators() {
    let bars = vec![bar("2024-02-28", 10_000), bar("2024-02-29", 11_500)];
    let points = analyze_v1(bars.clone()).unwrap();
    assert_eq!(points.len(), bars.len());
    assert_eq!(points[0].bar, bars[0]);
    assert_eq!(points[1].bar, bars[1]);
    assert_eq!(points[0].change_pct, None);
    assert!((points[1].change_pct.unwrap() - 15.0).abs() < 1e-12);
    assert!(points
        .iter()
        .all(|point| point.ema20.is_none() && point.ema50.is_none()));
}

#[test]
fn boundary_returns_typed_errors() {
    let first = bar("2024-02-29", 1_000);
    assert_eq!(
        analyze_v1(vec![first.clone(), first.clone()]),
        Err(AnalyzeError::DatesNotAscending { index: 1 })
    );
    assert_eq!(
        analyze_v1(vec![bar("2025-02-29", 1_000)]),
        Err(AnalyzeError::InvalidDate { index: 0 })
    );
    assert_eq!(
        analyze_v1(vec![first; 601]),
        Err(AnalyzeError::TooManyBars {
            count: 601,
            limit: 600
        })
    );
}

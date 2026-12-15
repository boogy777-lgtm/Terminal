use std::num::NonZeroUsize;
use terminal_data::{
    coverage::{Backfill, CoverageError, GapKind, HistoryRequest, SessionSchedule, SessionSlice},
    identity::{
        Adjustment, Label, PriceUnit, QuantityUnit, Resolution, SeriesId, TimeRange, Versioned,
    },
    provider::{
        Candle, Finality, Freshness, HistoryPage, Ohlcv, PageEnd, Provenance, StreamScope,
        Terminator,
    },
};

const EARLY_OPEN: i64 = 1_732_890_600;
const EARLY_CLOSE: i64 = 1_732_903_200;

fn range(start: i64, end: i64) -> TimeRange {
    TimeRange::new(start, end).unwrap()
}

fn label(id: &str) -> Label {
    Label::new(id).unwrap()
}

fn versioned(id: &str, version: u32) -> Versioned {
    Versioned {
        id: label(id),
        version,
    }
}

fn calendar() -> Versioned {
    versioned("ny-archive", 7)
}

fn series(calendar: &Versioned, resolution: &Versioned) -> SeriesId {
    let mut series = SeriesId::stock("XNYS", "EQUITIES", "FIXTURE", "fixture").unwrap();
    series.shape.calendar = Some(calendar.clone());
    series.shape.resolution = Resolution::Calendar(resolution.clone());
    series.shape.price_unit = PriceUnit::Currency(label("USD"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series
}

fn scope() -> StreamScope {
    StreamScope {
        connection: label("fixture"),
        stream: label("calendar-bars"),
        epoch: 1,
        mapping_version: 1,
    }
}

fn limit(slots: usize) -> NonZeroUsize {
    NonZeroUsize::new(slots).unwrap()
}

fn slice(start: i64, end: i64, anchor: i64) -> SessionSlice {
    SessionSlice {
        range: range(start, end),
        anchor,
    }
}

fn plan(
    timeframe: &str,
    covered: TimeRange,
    slices: &[SessionSlice],
    requested: TimeRange,
    slots: usize,
) -> Result<HistoryRequest, CoverageError> {
    let calendar = calendar();
    let resolution = versioned(timeframe, 2);
    HistoryRequest::from_clipped_sessions(
        series(&calendar, &resolution),
        scope(),
        requested,
        SessionSchedule {
            calendar: &calendar,
            covered,
            slices,
        },
        &resolution,
        limit(slots),
    )
}

fn assert_edges(request: &HistoryRequest, edges: &[i64]) {
    let slots: Vec<_> = edges.windows(2).map(|p| range(p[0], p[1])).collect();
    assert_eq!(request.slots(), slots);
}

#[test]
fn new_york_dst_days_follow_elapsed_utc_without_duplicate_or_missing_hours() {
    // America/New_York local midnight-to-midnight on the two 2024 DST
    // transitions. These are resolved calendar instants, not trading days.
    for (open, close, hours, h4_edges, h12_edges) in [
        (
            1_710_046_800,
            1_710_129_600,
            23,
            &[
                1_710_046_800,
                1_710_061_200,
                1_710_075_600,
                1_710_090_000,
                1_710_104_400,
                1_710_118_800,
                1_710_129_600,
            ][..],
            &[1_710_046_800, 1_710_090_000, 1_710_129_600][..],
        ),
        (
            1_730_606_400,
            1_730_696_400,
            25,
            &[
                1_730_606_400,
                1_730_620_800,
                1_730_635_200,
                1_730_649_600,
                1_730_664_000,
                1_730_678_400,
                1_730_692_800,
                1_730_696_400,
            ][..],
            &[1_730_606_400, 1_730_649_600, 1_730_692_800, 1_730_696_400][..],
        ),
    ] {
        let day = range(open, close);
        let slices = [slice(open, close, open)];
        let h1 = plan("h1", day, &slices, day, 25).unwrap();
        let h1_edges: Vec<_> = (0..=hours).map(|i| open + 3600 * i).collect();
        assert_eq!(h1_edges.last(), Some(&close));
        assert_edges(&h1, &h1_edges);
        for (frame, edges) in [("h4", h4_edges), ("h12", h12_edges)] {
            assert_edges(&plan(frame, day, &slices, day, 8).unwrap(), edges);
        }
    }
}

#[test]
fn early_close_clips_4h_and_12h_to_session_and_respects_shifted_anchor() {
    // America/New_York 2024-11-29, 09:30–13:00 local.
    let session = range(EARLY_OPEN, EARLY_CLOSE);
    let ten_am = 1_732_892_400;
    for frame in ["h4", "h12"] {
        let opening_grid = [slice(EARLY_OPEN, EARLY_CLOSE, EARLY_OPEN)];
        let short = plan(frame, session, &opening_grid, session, 1).unwrap();
        assert_eq!(short.slots(), [session]);

        let shifted_grid = [slice(EARLY_OPEN, EARLY_CLOSE, ten_am)];
        let split = plan(frame, session, &shifted_grid, session, 2).unwrap();
        assert_edges(&split, &[EARLY_OPEN, ten_am, EARLY_CLOSE]);
    }
}

#[test]
fn archive_closures_leave_no_slots_and_requests_cannot_cut_a_slot() {
    // Independent synthetic session with an intraday break and an idle day.
    let covered = range(0, 259_200);
    let slices = [
        slice(1_800, 4_500, 0),
        slice(7_200, 21_600, 7_200),
        slice(172_800, 174_600, 172_800),
    ];
    let request = plan("h1", covered, &slices, covered, 8).unwrap();
    assert_eq!(request.range(), covered);
    assert_eq!(
        request.slots(),
        [
            range(1_800, 3_600),
            range(3_600, 4_500),
            range(7_200, 10_800),
            range(10_800, 14_400),
            range(14_400, 18_000),
            range(18_000, 21_600),
            range(172_800, 174_600),
        ],
    );
    let window = range(10_800, 14_400);
    assert_eq!(
        plan("h1", covered, &slices, window, 1).unwrap().slots(),
        [window]
    );
    for invalid in [range(-1, 21_600), range(1_801, 21_600), range(0, 21_599)] {
        assert_eq!(
            plan("h1", covered, &slices, invalid, 8),
            Err(CoverageError::InvalidSchedule)
        );
    }
    let idle = range(21_600, 172_800);
    assert!(plan("h1", covered, &slices, idle, 1)
        .unwrap()
        .slots()
        .is_empty());
}

#[test]
fn coverage_distinguishes_a_missing_early_close_bar_from_closed_hours() {
    let day = range(EARLY_OPEN - 1800, EARLY_CLOSE + 14_400);
    let slices = [slice(EARLY_OPEN, EARLY_CLOSE, EARLY_OPEN)];
    let request = plan("h4", day, &slices, day, 1).unwrap();
    let slot = range(EARLY_OPEN, EARLY_CLOSE);
    let candle = Candle {
        slot,
        values: Ohlcv {
            open: "100".parse().unwrap(),
            high: "100".parse().unwrap(),
            low: "100".parse().unwrap(),
            close: "100".parse().unwrap(),
            volume: "10".parse().unwrap(),
        },
        finality: Finality::Final,
        provenance: Provenance {
            scope: request.scope().clone(),
            native_id: label("early-close-fixture"),
            native_revision: None,
            observed_at: EARLY_CLOSE,
            source_time: Some(EARLY_OPEN),
            source_end: Some(EARLY_CLOSE),
            freshness: Freshness::Historical,
        },
    };
    for present in [true, false] {
        let page = HistoryPage {
            series: request.series().clone(),
            scope: request.scope().clone(),
            requested: day,
            cursor: None,
            end: PageEnd::End(Terminator::UnpaginatedResponse),
            candles: if present {
                vec![candle.clone()]
            } else {
                vec![]
            },
        };
        let coverage = Backfill::restore(request.clone(), limit(1), limit(1), [page], 0)
            .unwrap()
            .coverage();
        assert_eq!(coverage.requested, day);
        assert_eq!(coverage.complete(), present);
        if present {
            assert_eq!(coverage.verified_slots, [slot]);
            assert!(coverage.gaps.is_empty());
        } else {
            assert!(coverage.verified_slots.is_empty());
            assert_eq!(coverage.gaps, [(slot, GapKind::MissingBar)]);
        }
    }
}

#[test]
fn calendar_and_resolution_identities_must_match_without_weakening_seconds() {
    let calendar = calendar();
    let resolution = versioned("h4", 2);
    let covered = range(0, 3_600);
    let slices = [slice(0, 3_600, 0)];
    let schedule = SessionSchedule {
        calendar: &calendar,
        covered,
        slices: &slices,
    };
    let wrong_calendar = versioned("ny-archive", 8);
    let wrong_resolution_version = versioned("h4", 3);
    let wrong_resolution_id = versioned("h12", 2);
    let mut fixed_seconds = series(&calendar, &resolution);
    fixed_seconds.shape.resolution = Resolution::Seconds(14_400.try_into().unwrap());
    for wrong in [
        series(&wrong_calendar, &resolution),
        series(&calendar, &wrong_resolution_version),
        series(&calendar, &wrong_resolution_id),
        fixed_seconds.clone(),
    ] {
        assert_eq!(
            HistoryRequest::from_clipped_sessions(
                wrong,
                scope(),
                covered,
                schedule,
                &resolution,
                limit(1)
            ),
            Err(CoverageError::InvalidSchedule)
        );
    }
    assert_eq!(
        HistoryRequest::new(fixed_seconds, scope(), covered, vec![covered]),
        Err(CoverageError::InvalidSchedule)
    );
    for frame in ["d1", "w1", "mo1", "not-a-timeframe"] {
        assert_eq!(
            plan(frame, covered, &slices, covered, 1),
            Err(CoverageError::InvalidSchedule)
        );
    }
}

#[test]
fn session_plan_rejects_out_of_order_overlapping_and_out_of_archive_slices() {
    let covered = range(0, 3_600);
    for slices in [
        [slice(1_800, 3_600, 0), slice(0, 1_800, 0)],
        [slice(0, 1_801, 0), slice(1_800, 3_600, 0)],
        [slice(0, 1_800, 0), slice(1_800, 3_601, 0)],
        [slice(-1, 1_800, 0), slice(1_800, 3_600, 0)],
    ] {
        assert_eq!(
            plan("h1", covered, &slices, covered, 4),
            Err(CoverageError::InvalidSchedule)
        );
    }
    // Validate the archive order even for slices outside the requested window.
    let order_outside_request = [slice(1_800, 3_600, 0), slice(0, 1_800, 0)];
    assert_eq!(
        plan(
            "h1",
            covered,
            &order_outside_request,
            range(1_800, 3_600),
            4
        ),
        Err(CoverageError::InvalidSchedule)
    );
}

#[test]
fn slot_budget_is_enforced_and_extreme_utc_instants_do_not_overflow() {
    let covered = range(i64::MIN, i64::MAX);
    let slices = [
        slice(i64::MIN, i64::MIN + 1, i64::MAX),
        slice(i64::MAX - 1, i64::MAX, i64::MIN),
    ];
    let plan_at_limit = plan("h12", covered, &slices, covered, 2).unwrap();
    assert_eq!(plan_at_limit.slots(), [slices[0].range, slices[1].range]);
    assert_eq!(
        plan("h12", covered, &slices, covered, 1),
        Err(CoverageError::LimitsExceeded)
    );
    assert_eq!(
        plan("h12", covered, &[slice(i64::MIN, i64::MAX, 0)], covered, 2),
        Err(CoverageError::LimitsExceeded)
    );
}

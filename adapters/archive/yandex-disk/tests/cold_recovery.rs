//! AT-70, round 8: cold replay over the real archive worker/SQLite codec, no network.
//! Repro (Windows, Rust 1.100.1, locked rusqlite 0.37.0):
//! `cargo test --locked --offline -j 2 -p terminal-archive-yandex --test cold_recovery`

#[path = "../../../../TESTS/fixtures/archive_store.rs"]
mod archive_store;

use archive_store::{ExportAllowed, Snapshot, TestStore};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use terminal_application::{
    archive::{
        ArchiveId, Budget, CalculationInput, Component, Digest, HistoryRow, ObjectKey, RawReplay,
        SegmentMeta, SeriesIdentity, Window,
    },
    Ema,
};
use terminal_archive_yandex::{seal, ArchiveWorker, LocalHistory};

const HOUR_MS: i64 = 3_600_000;
const START: i64 = 3; // EMA seed starts inside the oldest selected segment.
const T0: i64 = 48;
const T1: i64 = T0 + 24;
const CORRECTED_HOUR: i64 = 23;
const MISSED_HOUR: i64 = T0 + 8;

fn timestamp(hour: i64) -> i64 {
    1_800_000_000_000 + hour * HOUR_MS
}

fn window(hours: Range<i64>) -> Window {
    Window {
        from_ms: timestamp(hours.start),
        to_ms: timestamp(hours.end),
    }
}

fn observation(hour: i64, revision: u32) -> HistoryRow {
    let event_ms = timestamp(hour);
    let mut row = HistoryRow {
        event_ms,
        received_ms: event_ms + 120_000,
        available_ms: (hour.rem_euclid(5) != 0).then_some(event_ms + 180_000),
        scaled_value: 100_000 + hour * 47 + hour.rem_euclid(7) * 233,
    };
    if revision == 1 && hour == CORRECTED_HOUR {
        row.received_ms = timestamp(T0 - 3);
        row.available_ms = Some(row.received_ms + 60_000);
        row.scaled_value += 1_337;
    }
    row
}

fn provider(request: Window) -> impl Iterator<Item = HistoryRow> {
    (T0 - 3..=T1)
        .map(|hour| observation(hour, 0))
        .filter(move |r| request.contains(r.event_ms))
}

// The replay view joins verified cache rows and provider rows without writing fake archive
// coverage for the provider. Overlap is idempotent only for identical observations.
type Versions = BTreeMap<(i64, u32), HistoryRow>;

fn merge(history: &mut Versions, revision: u32, rows: impl IntoIterator<Item = HistoryRow>) {
    for row in rows {
        assert_eq!(
            *history.entry((row.event_ms, revision)).or_insert(row),
            row,
            "conflicting delivery for the same event/revision"
        );
    }
}

fn versions(history: &Versions) -> impl Iterator<Item = (u32, HistoryRow)> + '_ {
    history.iter().map(|(&(_, revision), &row)| (revision, row))
}

fn complete_replay(history: &Versions) -> std::result::Result<Vec<HistoryRow>, i64> {
    // Choose the latest revision at every hourly slot; the last timestamp is not coverage.
    (START..T1)
        .map(|hour| {
            let time = timestamp(hour);
            history
                .range((time, 0)..=(time, u32::MAX))
                .next_back()
                .map(|(_, &row)| row)
                .ok_or(time)
        })
        .collect()
}

#[test]
fn cold_recovery_matches_uninterrupted_replay_after_a_24h_gap() {
    let component = |value: &str| Component::new(value).unwrap();
    let id = ArchiveId {
        account: component("fixture"),
        dataset: component("cold-recovery"),
    };
    let series = SeriesIdentity {
        id: component("DEMO-hourly"),
        venue: component("demo"),
        board: component("main"),
        product: component("DEMO"),
        provider: component("deterministic"),
        route_epoch: 1,
        channel: component("close"),
        resolution: component("1h"),
        price_basis: component("last"),
        adjustment: component("raw"),
        units: component("RUB"),
        scale: 4,
        calendar_revision: component("hourly-utc-v1"),
        normalizer_revision: component("v1"),
    };
    let cancelled = AtomicBool::new(false);
    let budget = Budget {
        deadline: Instant::now() + Duration::from_secs(60),
        cancelled: &cancelled,
    };
    let archive_window = window(START..T0);
    let mut objects = HashMap::new();
    let (outside, selected, current) = {
        let local = tempfile::tempdir().unwrap();
        let mut writer =
            ArchiveWorker::open(&local.path().join("writer.db"), local.path(), id.clone()).unwrap();
        let mut store = TestStore::connect(&id, &mut objects);
        let sealed = |hours: Range<i64>, supersedes: Option<Digest>| {
            let meta = SegmentMeta {
                series: series.clone(),
                range: window(hours.clone()),
                records: (hours.end - hours.start) as u32,
                finalised: true,
                gaps: Vec::new(),
                revision: u32::from(supersedes.is_some()),
                supersedes,
            };
            let mut rows = Snapshot(hours.map(|hour| observation(hour, meta.revision)));
            (
                seal(local.path(), &ExportAllowed, &meta, &mut rows, budget).unwrap(),
                meta,
            )
        };
        let [outside, old, middle, new] = [-24..0, 0..16, 16..32, 32..T0].map(|r| sealed(r, None));
        let correction = sealed(16..32, Some(middle.0.object().hash));
        let selected = [&old, &middle, &correction, &new].map(|(segment, meta)| CalculationInput {
            archive: id.clone(),
            object: segment.object(),
            segment: meta.clone(),
            window: archive_window.intersection(meta.range).unwrap(),
        });
        let outside_key = ObjectKey::Segment(outside.0.object().hash);
        let current = [
            vec![outside.0],
            vec![old.0],
            vec![middle.0],
            vec![new.0, correction.0],
        ]
        .into_iter()
        .enumerate()
        .map(|(i, segments)| {
            let job = writer
                .prepare(&mut store, &ExportAllowed, segments, budget)
                .unwrap();
            assert_eq!(job.generation, i as u64 + 1);
            assert_eq!(
                writer.publish(&mut store, &ExportAllowed, budget).unwrap(),
                Some(job)
            );
            job
        })
        .last()
        .unwrap();
        (outside_key, selected, current)
    };

    // The writer's files and client are gone. Only the published object bytes survive.
    let local = tempfile::tempdir().unwrap();
    let reader =
        ArchiveWorker::open(&local.path().join("cold.db"), local.path(), id.clone()).unwrap();
    assert_eq!(reader.status().unwrap().verified_local_ack, None);
    let history_path = local.path().join("history.db");
    let mut cache = LocalHistory::open(&history_path, id.clone()).unwrap();
    for input in &selected {
        assert_eq!(cache.replay(input).unwrap(), RawReplay::MissingRaw);
    }
    let mut store = TestStore::connect(&id, &mut objects);
    assert_eq!(
        reader
            .restore(&mut store, &series, archive_window, &mut cache, budget)
            .unwrap(),
        Some(current)
    );
    let manifests: Vec<_> = store
        .gets
        .iter()
        .copied()
        .filter(|key| matches!(key, ObjectKey::Manifest { .. }))
        .collect();
    assert_eq!(
        manifests,
        [ObjectKey::Manifest {
            generation: current.generation,
            hash: current.hash
        }]
    );
    let mut segments: Vec<_> = store
        .gets
        .iter()
        .filter_map(|&key| match key {
            ObjectKey::Segment(hash) => Some(hash),
            _ => None,
        })
        .collect();
    segments.sort_unstable();
    let mut expected_segments = selected.each_ref().map(|input| input.object.hash);
    expected_segments.sort_unstable();
    assert_eq!(segments, expected_segments);
    assert!(store.objects.contains_key(&outside));
    assert!(
        !store.sizes.contains(&outside),
        "out-of-window segment was probed"
    );

    // Close and reopen the importer before using the persisted rows and coverage.
    drop(cache);
    let mut cache = LocalHistory::open(&history_path, id).unwrap();
    let mut recovered = Versions::new();
    for input in &selected {
        let RawReplay::Exact(rows) = cache.replay(input).unwrap() else {
            panic!("missing verified archive input: {input:?}");
        };
        merge(&mut recovered, input.segment.revision, rows);
    }
    let full_old = CalculationInput {
        window: selected[0].segment.range,
        ..selected[0].clone()
    };
    assert_eq!(
        cache.replay(&full_old).unwrap(),
        RawReplay::MissingRaw,
        "restore must not claim coverage before the requested boundary"
    );

    // Reference is one pass from the same declared EMA initialization boundary,
    // with historical revisions known by T0; no cache, manifest, provider, or merge.
    let mut expected_versions = Vec::new();
    let mut uninterrupted = Vec::new();
    for hour in START..T1 {
        expected_versions.push((0, observation(hour, 0)));
        let revision = u32::from((16..32).contains(&hour));
        let latest = observation(hour, revision);
        if revision != 0 {
            expected_versions.push((revision, latest));
        }
        uninterrupted.push(latest);
    }
    assert_eq!(
        versions(&recovered).collect::<Vec<_>>(),
        expected_versions[..expected_versions.partition_point(|(_, r)| r.event_ms < timestamp(T0))]
    );
    assert_eq!(complete_replay(&recovered), Err(timestamp(T0)));

    let page: Vec<_> = provider(window(T0 - 3..T1)).collect();
    assert!(
        page.iter()
            .map(|r| r.event_ms)
            .eq((T0 - 3..T1).map(timestamp)),
        "provider page must include three archived hours and exactly 24 new hours"
    );
    merge(
        &mut recovered,
        0,
        page.iter()
            .copied()
            .filter(|r| r.event_ms != timestamp(MISSED_HOUR)),
    );
    assert_eq!(
        recovered.last_key_value().unwrap().1.event_ms,
        timestamp(T1 - 1)
    );
    assert_eq!(
        complete_replay(&recovered),
        Err(timestamp(MISSED_HOUR)),
        "a provider hole must block replay even with the last row present"
    );
    merge(&mut recovered, 0, page.iter().copied());
    let before_redelivery = recovered.clone();
    merge(&mut recovered, 0, page);
    assert_eq!(
        recovered, before_redelivery,
        "redelivery of the overlap and tail must be idempotent"
    );
    assert_eq!(
        versions(&recovered).collect::<Vec<_>>(),
        expected_versions,
        "history, revision and availability must survive exactly"
    );
    let complete = complete_replay(&recovered).expect("every required hourly slot must be present");
    assert_eq!(complete, uninterrupted);

    // Compare every post-seed value in fixed-point input units, not only the endpoint.
    const TOLERANCE: f64 = 1e-9;
    for period in [20, 50] {
        let (mut reference, mut restored) = (Ema::new(period), Ema::new(period));
        for (i, (expected, actual)) in uninterrupted.iter().zip(&complete).enumerate() {
            let expected = reference.update(expected.scaled_value);
            let value = restored.update(actual.scaled_value);
            match (expected, value) {
                (None, None) if i + 1 < period => {}
                (Some(a), Some(b)) if i + 1 >= period => {
                    assert!(
                        (a - b).abs() <= TOLERANCE,
                        "EMA{period} at {}: expected {a}, got {b}",
                        actual.event_ms
                    );
                }
                _ => panic!(
                    "EMA{period} at {}: expected {expected:?}, got {value:?}",
                    actual.event_ms
                ),
            }
        }
    }
}

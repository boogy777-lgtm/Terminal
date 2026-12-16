//! Round 8 / AT-71: deterministic archive correction + SQLite forecast replay.
//! Rust 1.100.1, locked dependencies; no Yandex or provider network.
//! `cargo test -j 2 --locked --offline -p terminal-daemon --test forecast_replay`

#[path = "../../../../TESTS/fixtures/archive_store.rs"]
mod archive_store;

use super::*;
use archive_store::{ExportAllowed, Snapshot as ArchiveSnapshot, TestStore};
use std::{
    collections::HashMap,
    fmt::Write as _,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use terminal_application::{
    archive::{
        ArchiveId, Budget, CalculationInput, Component, HistoryRow, ObjectKey, RawReplay,
        SegmentMeta, SeriesIdentity, Window,
    },
    journal::{HistoryRange, HistoryView, JournalEntry, RecoveryJournal},
};
use terminal_archive_yandex::{seal, ArchiveWorker, LocalHistory, Published};

const PREFIX: usize = 4;
const CHANGE: usize = 2;
const REVISED_CLOSE: i64 = 180_000;

fn day_at(index: usize) -> i64 {
    EPOCH + (index as i64 - 1) * DAY
}

fn manifest(job: Published) -> ObjectKey {
    ObjectKey::Manifest {
        generation: job.generation,
        hash: job.hash,
    }
}

fn raw_change(journal: &SqliteJournal, stream: &str, view: HistoryView) -> Vec<JournalEntry> {
    let mut rows = Vec::new();
    journal
        .history_into(
            stream,
            HistoryRange {
                from: day_at(CHANGE),
                to: day_at(CHANGE + 1),
                after: None,
                ingested_through: None,
                view,
            },
            3,
            &mut rows,
        )
        .unwrap();
    rows
}

#[test]
fn archived_close_revision_recomputes_without_rewriting_observed_forecast() {
    let local = tempfile::tempdir().unwrap();
    let db = local.path().join("runtime.sqlite");
    let profile = profile();
    let scope = scope(&profile, 1);
    let stream = candle_stream(&profile);
    let mut bars = candles();
    // Both closes fit inside the original OHLCV range. This high exists before
    // the original ingest; it is deliberately not recovered from the archive.
    bars[CHANGE].bar.high = 200_100;
    let observed = &bars[PREFIX - 1];
    let at = observed.available_at;
    let revised_at = bars[PREFIX].available_at + 60;
    let model = model(&scope, at - 1);
    let mut runtime = open(&db);
    assert_eq!(runtime.ingest(&bars[..PREFIX - 1]).unwrap(), PREFIX - 1);
    assert_eq!(
        runtime.ingest_observed(observed, at * 1_000 + 240).unwrap(),
        1
    );
    let original_snapshot = runtime.snapshot().unwrap();
    let original = runtime
        .publish_forecast(Inputs {
            snapshot: &original_snapshot,
            input_revision: "observed-fixture/v1",
            published_at: at + 2,
            scope: &scope,
            model: Some(&model),
            feature: Some(feature(&original_snapshot, at, at)),
        })
        .unwrap();
    assert_eq!(original.origin, Origin::Observed);
    assert_eq!(original.revision, 1);
    assert_eq!(original.key.as_of, observed.bar.date);
    drop(runtime);
    let before = raw_change(
        &SqliteJournal::open(&db).unwrap(),
        &stream,
        HistoryView::AllRevisions,
    );
    assert_eq!(before.len(), 1);

    let component = |value: &str| Component::new(value).unwrap();
    let id = ArchiveId {
        account: component("fixture"),
        dataset: component("forecast"),
    };
    let series = SeriesIdentity {
        id: component("fixture.close.unadjusted"),
        venue: component("demo"),
        board: component("synthetic"),
        product: component(&profile.binding.instrument),
        provider: component("fixture"),
        route_epoch: 1,
        channel: component("close"),
        resolution: component(&profile.binding.timeframe),
        price_basis: component("last"),
        adjustment: component("unadjusted"),
        units: component("RUB"),
        scale: 4,
        calendar_revision: component("synthetic-24x7-v1"),
        normalizer_revision: component("candles-v1"),
    };
    let provider = series.provider.as_str();
    assert_eq!(scope.target.instrument, series.product.as_str());
    assert_eq!(
        scope.target.series,
        format!(
            "{provider}:{}:{}",
            series.channel.as_str(),
            series.adjustment.as_str()
        )
    );
    assert_eq!(
        scope.target.lineage,
        format!("{provider}/{}", series.normalizer_revision.as_str())
    );
    assert_eq!(scope.timeframe, series.resolution.as_str());
    assert_eq!(
        scope.calendar_revision,
        format!("{provider}/{}", series.calendar_revision.as_str())
    );

    let range = Window {
        from_ms: day_at(0) * 1_000,
        to_ms: day_at(PREFIX) * 1_000,
    };
    let original_rows: Vec<_> = bars[..PREFIX]
        .iter()
        .enumerate()
        .map(|(i, event)| {
            assert_eq!(event.bar.date, format!("2024-01-{:02}", i + 1));
            assert_eq!(event.available_at, day_at(i + 1));
            HistoryRow {
                event_ms: day_at(i) * 1_000,
                received_ms: event.available_at * 1_000,
                available_ms: Some(event.available_at * 1_000),
                scaled_value: event.bar.close,
            }
        })
        .collect();
    let mut revised_rows = original_rows.clone();
    revised_rows[CHANGE].scaled_value = REVISED_CLOSE;
    revised_rows[CHANGE].received_ms = revised_at * 1_000;
    revised_rows[CHANGE].available_ms = Some(revised_at * 1_000);
    let meta = SegmentMeta {
        series: series.clone(),
        range,
        records: PREFIX as u32,
        finalised: true,
        gaps: Vec::new(),
        revision: 0,
        supersedes: None,
    };
    let cancelled = AtomicBool::new(false);
    let budget = Budget {
        deadline: Instant::now() + Duration::from_secs(60),
        cancelled: &cancelled,
    };
    let mut objects = HashMap::new();
    let (base, revised, latest) = {
        let mut writer = ArchiveWorker::open(
            &local.path().join("writer.sqlite"),
            local.path(),
            id.clone(),
        )
        .unwrap();
        let mut store = TestStore::connect(&id, &mut objects);
        let mut publish = |store: &mut TestStore<'_>, meta, rows: &[HistoryRow]| {
            let segment = seal(
                local.path(),
                &ExportAllowed,
                &meta,
                &mut ArchiveSnapshot(rows.iter().copied()),
                budget,
            )
            .unwrap();
            let input = CalculationInput {
                archive: id.clone(),
                object: segment.object(),
                segment: meta,
                window: range,
            };
            let job = writer
                .prepare(store, &ExportAllowed, vec![segment], budget)
                .unwrap();
            assert_eq!(
                writer.publish(store, &ExportAllowed, budget).unwrap(),
                Some(job)
            );
            (input, job)
        };
        let (base, first) = publish(&mut store, meta.clone(), &original_rows);
        assert_eq!(first.generation, 1);
        let old_key = ObjectKey::Segment(base.object.hash);
        let old_bytes = store.objects[&old_key].clone();
        let (revised, latest) = publish(
            &mut store,
            SegmentMeta {
                revision: 1,
                supersedes: Some(base.object.hash),
                ..meta
            },
            &revised_rows,
        );
        assert_eq!(latest.generation, 2);
        assert_ne!(base.object.hash, revised.object.hash);
        assert_eq!(store.objects[&old_key], old_bytes);
        assert!(store.objects.contains_key(&manifest(first)));
        assert_eq!(
            writer.publish(&mut store, &ExportAllowed, budget).unwrap(),
            None
        );
        (base, revised, latest)
    };

    let cold = tempfile::tempdir().unwrap();
    let reader =
        ArchiveWorker::open(&cold.path().join("reader.sqlite"), cold.path(), id.clone()).unwrap();
    assert_eq!(reader.status().unwrap().verified_local_ack, None);
    let cache_path = cold.path().join("history.sqlite");
    {
        let mut cache = LocalHistory::open(&cache_path, id.clone()).unwrap();
        assert_eq!(cache.replay(&base).unwrap(), RawReplay::MissingRaw);
        assert_eq!(cache.replay(&revised).unwrap(), RawReplay::MissingRaw);
    }
    let mut store = TestStore::connect(&id, &mut objects);
    let mut restore = || {
        let mut cache = LocalHistory::open(&cache_path, id.clone()).unwrap();
        assert_eq!(
            reader
                .restore(&mut store, &series, range, &mut cache, budget)
                .unwrap(),
            Some(latest)
        );
        assert_eq!(
            cache.replay(&base).unwrap(),
            RawReplay::Exact(original_rows.clone())
        );
        let RawReplay::Exact(rows) = cache.replay(&revised).unwrap() else {
            panic!("current manifest must restore the full revised segment");
        };
        rows
    };
    let cold_rows = restore();
    assert_eq!(cold_rows, revised_rows);
    assert_eq!(restore(), cold_rows);
    assert!(store
        .sizes
        .contains(&ObjectKey::Segment(revised.object.hash)));
    assert!(store
        .gets
        .iter()
        .filter(|key| matches!(key, ObjectKey::Manifest { .. }))
        .copied()
        .eq([manifest(latest); 2]));
    // Join the verified close correction to the original OHLCV by series and day;
    // never synthesize an open, high, low or volume from a close-only record.
    let row = cold_rows[CHANGE];
    assert_eq!(base.segment.series, revised.segment.series);
    assert_eq!(revised.segment.supersedes, Some(base.object.hash));
    assert_eq!(row.event_ms, original_rows[CHANGE].event_ms);
    let mut patch = bars[CHANGE].clone();
    assert!((patch.bar.low..=patch.bar.high).contains(&row.scaled_value));
    patch.bar.close = row.scaled_value;
    patch.revision += revised.segment.revision - base.segment.revision;
    patch.available_at = row.available_ms.unwrap() / 1_000;
    assert_eq!(patch.available_at, revised_at);

    let mut runtime = open(&db);
    let later = &bars[PREFIX];
    assert_eq!(
        runtime
            .ingest_observed(later, later.available_at * 1_000)
            .unwrap(),
        1
    );
    assert_eq!(runtime.ingest(std::slice::from_ref(&patch)).unwrap(), 1);
    let change_seq = runtime.snapshot().unwrap().seq;
    let key = &original.key;
    let corrected = runtime
        .corrected_forecast_snapshot(key, change_seq)
        .unwrap();
    assert_eq!(corrected.snapshot.as_of, original_snapshot.as_of);
    assert_eq!(corrected.snapshot.close, original_snapshot.close);
    assert_eq!(corrected.decision_at, revised_at);
    assert_ne!(corrected.id, original.snapshot_id);
    assert_ne!(corrected.id, runtime.snapshot().unwrap().id());
    let mut provenance = format!("archive:g{}:sha256:", latest.generation);
    for byte in revised.object.hash.0 {
        write!(&mut provenance, "{byte:02x}").unwrap();
    }
    let corrected_input = || Inputs {
        snapshot: &corrected.snapshot,
        input_revision: &provenance,
        published_at: revised_at + 1,
        scope: &scope,
        model: Some(&model),
        feature: Some(feature(&corrected.snapshot, at, revised_at)),
    };
    let revision = runtime
        .recompute_forecast(key, original.revision, change_seq, corrected_input())
        .unwrap();
    assert_eq!(revision.revision, 2);
    assert_eq!(
        revision.origin,
        Origin::Retrospective {
            original: 1,
            previous: 1
        }
    );
    assert_eq!(revision.input_revision, provenance);
    assert_eq!(revision.snapshot_id, corrected.id);
    assert_eq!(revision.snapshot_seq, change_seq);
    assert_eq!(revision.config_revision, original.config_revision);
    assert_eq!(revision.calibration, original.calibration);
    assert_ne!(ready(&revision.outcome), ready(&original.outcome));

    // Independent chronological reference, seeded with the same original OHLCV
    // and the intended revised close, without the later bar or any archive reads.
    let mut clean_runtime = Runtime::open(MemoryJournal::default(), profile).unwrap();
    let mut prefix = bars[..PREFIX].to_vec();
    prefix[CHANGE].bar.close = REVISED_CLOSE;
    for bar in &mut prefix {
        bar.available_at = revised_at;
    }
    clean_runtime.ingest(&prefix).unwrap();
    let clean = clean_runtime.snapshot().unwrap();
    assert_eq!(clean.ema, corrected.snapshot.ema);
    let Forecast::Ready { probabilities, .. } =
        evaluation::forecast(Some(&model), &scope, Some(feature(&clean, at, revised_at)))
    else {
        panic!("reference research result was not ready");
    };
    assert_eq!(ready(&revision.outcome), reference(probabilities));
    drop(runtime);

    let mut runtime = open(&db);
    assert_eq!(runtime.ingest(std::slice::from_ref(&patch)).unwrap(), 0);
    assert_eq!(runtime.snapshot().unwrap().seq, change_seq);
    assert_eq!(
        runtime
            .recompute_forecast(key, original.revision, change_seq, corrected_input())
            .unwrap(),
        revision
    );
    assert_eq!(
        runtime.historical(original.snapshot_seq).unwrap().as_ref(),
        Some(original_snapshot.as_ref())
    );
    for view in [View::Original, View::KnownAt(revised_at - 1)] {
        assert_eq!(
            runtime.replay_forecast(key, view).unwrap().as_ref(),
            Some(&original)
        );
    }
    assert_eq!(
        runtime.replay_forecast(key, View::Corrected).unwrap(),
        Some(revision)
    );
    assert_eq!(
        runtime.replay_forecast(key, View::Revision(3)).unwrap(),
        None
    );
    drop(runtime);

    let journal = SqliteJournal::open(&db).unwrap();
    let all = raw_change(&journal, &stream, HistoryView::AllRevisions);
    let [old, changed] = all.as_slice() else {
        panic!("expected exactly two raw revisions: {all:?}")
    };
    assert_eq!(old, &before[0]);
    assert_eq!(changed.record.sequence, change_seq);
    assert_eq!(changed.record.timestamp, old.record.timestamp);
    assert_eq!(changed.record.timestamp * 1_000, row.event_ms);
    assert_eq!(changed.record.revision, old.record.revision + 1);
    let old_meta = old.metadata.as_ref().unwrap();
    let changed_meta = changed.metadata.as_ref().unwrap();
    assert_eq!(changed_meta.event_type, "DataCorrected");
    assert_eq!(changed_meta.event_id, old_meta.event_id);
    assert_eq!(changed_meta.available_at, Some(revised_at));
    assert_eq!(changed_meta.received_at * 1_000, row.received_ms);
    let mut expected_payload: serde_json::Value =
        serde_json::from_slice(&old.record.payload).unwrap();
    expected_payload["close"] = REVISED_CLOSE.into();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&changed.record.payload).unwrap(),
        expected_payload
    );
    assert_eq!(
        raw_change(&journal, &stream, HistoryView::KnownAt(revised_at - 1)),
        std::slice::from_ref(old)
    );
    for view in [HistoryView::KnownAt(revised_at), HistoryView::Corrected] {
        assert_eq!(
            raw_change(&journal, &stream, view),
            std::slice::from_ref(changed)
        );
    }
}

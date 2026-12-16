//! Round 8, AT-53/54: `cargo test -p terminal-daemon --test summary`.
use std::collections::BTreeSet;
use terminal_application::{
    fixture,
    journal::{Checkpoint, Journal, OutboxMessage, ProjectionKey, Record, RecoveryJournal},
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality},
};
use terminal_domain::Bar;
use terminal_runtime::{ClosedBar, Error, Profile, Runtime, BATCH};
use terminal_storage::memory::MemoryJournal;

const DAY: i64 = 86_400;
const JAN_2_2024: i64 = 1_704_153_600;

fn profile() -> Profile {
    let config =
        terminal_config::resolve_json(include_str!("../../../instances/default.json")).unwrap();
    let instance = &config[0];
    Profile {
        binding: Binding {
            namespace: "recovery.integration".into(),
            instance: instance.id.clone(),
            instrument: instance.instrument.clone(),
            series: "fixture.daily.sber.close".into(),
            timeframe: "d1".into(),
        },
        revision: instance.revision,
        periods: instance.periods.clone(),
        quality: Quality::Historical,
        budget: 64 * 1024 * 1024,
    }
}

fn bars(count: usize) -> Vec<Bar> {
    fixture::daily(19, count)
        .into_iter()
        .map(|timed| Bar {
            date: timed.bar.date,
            open: 100_000,
            high: 100_050,
            low: 99_950,
            close: 100_000,
            volume: 100,
        })
        .collect()
}

fn at(bar: &Bar, revision: u32, available_at: i64) -> ClosedBar {
    ClosedBar {
        bar: bar.clone(),
        revision,
        available_at,
    }
}

fn spike(bar: &Bar, close: i64) -> Bar {
    Bar {
        high: close + 50,
        close,
        volume: 500,
        ..bar.clone()
    }
}

fn seed(runtime: &mut Runtime<MemoryJournal>, bars: &[Bar], omit: usize) {
    let events: Vec<_> = bars
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != omit)
        .map(|(index, bar)| at(bar, 1, JAN_2_2024 + index as i64 * DAY))
        .collect();
    for batch in events.chunks(BATCH) {
        assert_eq!(runtime.ingest(batch).unwrap(), batch.len());
    }
}

fn report(runtime: &Runtime<MemoryJournal>, after: u64, when: i64) -> String {
    String::from_utf8(runtime.recovery_report(after, when).unwrap()).unwrap()
}

// These assertions target canonical compact string fields in the wire contract.
fn has_string(json: &str, key: &str, value: &str) {
    assert!(
        json.contains(&format!("\"{key}\":\"{value}\"")),
        "missing {key}={value}"
    );
}

fn ids(json: &str) -> Vec<&str> {
    json.split("\"id\":\"")
        .skip(1)
        .map(|tail| tail.split('"').next().unwrap())
        .collect()
}

#[test]
fn daily_context_recovers_after_a_day_without_inventing_tick_evidence() {
    let mut runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let bars = bars(208);
    let skipped = 180;
    seed(&mut runtime, &bars[..207], skipped);
    let before = runtime.snapshot().unwrap();
    let received_at = before.available_at + 3 * DAY;
    let detected_at = received_at + 2 * DAY;
    let arriving = spike(&bars[207], 140_000);
    assert_eq!(runtime.ingest(&[at(&arriving, 1, received_at)]).unwrap(), 1);
    let next = runtime.snapshot().unwrap();

    let history = report(&runtime, before.seq, detected_at);
    has_string(&history, "schema_version", "tit/recovery-report/v1");
    has_string(&history, "current_readiness", "ready_from_observed_bars");
    has_string(
        &history,
        "historical_completeness",
        "unverified_session_coverage",
    );
    has_string(
        &history,
        "historical_completeness",
        "no_intraday_tick_evidence",
    );
    has_string(
        &history,
        "reason",
        "daily_ohlcv_cannot_reconstruct_tick_path_order_book_or_cascade",
    );
    has_string(&history, "after_bar_date", &bars[skipped - 1].date);
    has_string(&history, "before_bar_date", &bars[skipped + 1].date);
    has_string(&history, "as_of", &arriving.date);
    has_string(
        &history,
        "first_input_available_at",
        &received_at.to_string(),
    );
    has_string(&history, "event_time", &arriving.date);
    has_string(&history, "detected_at", &detected_at.to_string());
    has_string(&history, "available_at", &detected_at.to_string());
    has_string(&history, "close", "140000");
    has_string(&history, "origin", "retrospectively_reconstructed");
    assert!(history.contains("\"expected_as_of\":null"));
    assert!(history.contains("\"source_delay\":null"));
    assert!(history.contains("\"enqueue_live_alerts\":false"));
    assert!(ids(&history)
        .iter()
        .any(|id| id.contains(":close_break_high:")));

    let prior = report(&runtime, before.seq, received_at - 1);
    has_string(&prior, "as_of", &before.as_of);
    has_string(&prior, "through_ingested", &before.seq.to_string());
    assert!(prior.contains("\"conditions\":[]"));
    assert!(!prior.contains(&arriving.date));
    let empty = report(&runtime, 0, JAN_2_2024 - 1);
    has_string(&empty, "through_applied", "0");
    has_string(&empty, "current_readiness", "no_observed_bars");
    assert!(empty.contains("\"as_of\":null"));
    assert!(matches!(
        runtime.recovery_report(next.seq, received_at - 1),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        runtime.recovery_report(next.seq + 1, detected_at),
        Err(Error::Invalid(_))
    ));
    assert_eq!(runtime.snapshot().unwrap(), next);

    let activated_at = detected_at + DAY;
    let revision = runtime
        .configure(next.config_revision, vec![21], activated_at)
        .unwrap();
    let configured = report(&runtime, next.seq, activated_at);
    has_string(&configured, "config_revision", &revision.to_string());
    has_string(&configured, "config_activations", "1");
    has_string(&configured, "review_readiness", "not_configured");
    assert!(configured.contains("\"conditions\":[]"));
    assert_eq!(report(&runtime, before.seq, detected_at), history);
}

#[test]
fn per_output_readiness_tracks_independent_warmup_and_as_known_history() {
    let mut runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let bars = bars(51);
    seed(&mut runtime, &bars, usize::MAX);

    for count in [0_usize, 8, 9, 14, 15, 21, 49, 50, 51] {
        let when = JAN_2_2024 + (count as i64 - 1) * DAY;
        let report: serde_json::Value = serde_json::from_str(&report(&runtime, 0, when)).unwrap();
        let outputs = report["output_readiness"].as_array().unwrap();
        let find = |name: &str, period: Option<&str>| {
            outputs
                .iter()
                .find(|row| row["output"] == name && row["period"].as_str() == period)
                .unwrap()
        };
        let generation = &report["recovery_generation"];
        for output in outputs {
            assert_eq!(&output["recovery_generation"], generation);
            for unknown in ["expected_as_of", "age_seconds", "source_delay"] {
                assert_eq!(output.get(unknown), Some(&serde_json::Value::Null));
            }
            assert_eq!(output["freshness"], "unknown");
        }
        let close = find("close", None);
        assert_eq!(close["progress"]["observed_bars"], count.to_string());
        assert_eq!(close["progress"]["required_bars"], "1");
        assert_eq!(
            close["current_readiness"],
            if count == 0 {
                "no_observed_bars"
            } else {
                "ready_from_observed_bars"
            }
        );
        assert_eq!(
            close["historical_completeness"],
            "unverified_session_coverage"
        );
        assert_eq!(close["coverage_gaps"]["details_ref"], "coverage_gaps");
        if count == 0 {
            assert!(close["as_of"].is_null());
        } else {
            assert_eq!(close["as_of"], bars[count - 1].date);
        }
        for period in [9, 21, 50, 100, 200] {
            let period = period.to_string();
            let row = find("ema", Some(&period));
            let actual = report["candle_context"]["ema"]
                .as_array()
                .unwrap()
                .iter()
                .find(|ema| ema["period"] == period)
                .unwrap();
            assert_eq!(row["progress"]["observed_bars"], count.to_string());
            assert_eq!(row["progress"]["required_bars"], period);
            assert_eq!(
                row["current_readiness"] == "ready_from_observed_bars",
                !actual["value"].is_null()
            );
        }
        if count == 15 {
            assert_eq!(
                find("ema", Some("9"))["current_readiness"],
                "ready_from_observed_bars"
            );
            assert_eq!(find("ema", Some("200"))["current_readiness"], "warming_up");
        }
        for indicator in ["atr", "rsi"] {
            let row = find(indicator, Some("14"));
            assert_eq!(row["progress"]["observed_bars"], count.to_string());
            assert_eq!(row["progress"]["required_bars"], "15");
            assert_eq!(
                row["current_readiness"] == "ready_from_observed_bars",
                !report["candle_context"][indicator].is_null()
            );
            if count == 14 {
                assert_eq!(row["current_readiness"], "warming_up");
            } else if count == 15 {
                assert_eq!(row["current_readiness"], "ready_from_observed_bars");
            }
        }
        let scenario = find("reviewed_scenario", None);
        assert_eq!(scenario["progress"]["observed_bars"], count.to_string());
        assert_eq!(scenario["progress"]["required_bars"], "50");
        assert_eq!(
            scenario["current_readiness"] == "ready_from_observed_bars",
            report["candle_context"]["review_readiness"] == "ready_from_observed_bars"
        );
        if count == 49 {
            assert_eq!(scenario["current_readiness"], "warming_up");
        } else if count == 50 {
            assert_eq!(scenario["current_readiness"], "ready_from_observed_bars");
        }
        let ticks = find("historical_ticks", None);
        assert_eq!(ticks["current_readiness"], "unavailable");
        assert_eq!(
            ticks["historical_completeness"],
            "no_intraday_tick_evidence"
        );
        assert_eq!(ticks["coverage_gaps"]["status"], "no_intraday_evidence");
        assert!(ticks["as_of"].is_null());
        assert!(ticks["progress"].is_null());
    }

    let before = runtime.snapshot().unwrap();
    let changed_at = before.available_at + DAY;
    runtime
        .configure(before.config_revision, vec![21], changed_at)
        .unwrap();
    let configured: serde_json::Value =
        serde_json::from_str(&report(&runtime, before.seq, changed_at)).unwrap();
    let outputs = configured["output_readiness"].as_array().unwrap();
    let scenario = outputs
        .iter()
        .find(|row| row["output"] == "reviewed_scenario")
        .unwrap();
    assert_eq!(scenario["current_readiness"], "not_configured");
    assert_eq!(scenario["reason"], "disabled_by_configuration");
    assert!(scenario["progress"].is_null());
    assert_eq!(
        outputs.iter().filter(|row| row["output"] == "ema").count(),
        1
    );
}

#[test]
fn reports_are_repeatable_and_do_not_enqueue_or_replay_previously_sent_notifications() {
    let journal = MemoryJournal::default();
    let profile = profile();
    let ns = profile.binding.namespace.clone();
    let mut runtime = Runtime::open(journal.clone(), profile).unwrap();
    let bars = bars(58);
    seed(&mut runtime, &bars[..57], usize::MAX);
    let before = runtime.snapshot().unwrap();
    let received = before.available_at + 2 * DAY;
    assert_eq!(
        runtime
            .ingest(&[at(&spike(&bars[57], 140_000), 1, received)])
            .unwrap(),
        1
    );
    let detected = received + DAY;
    let original = report(&runtime, before.seq, detected);
    let stable_ids = ids(&original);
    assert!(!stable_ids.is_empty());
    assert_eq!(
        stable_ids.iter().collect::<BTreeSet<_>>().len(),
        stable_ids.len()
    );

    // Simulate alerts from a pre-existing, independent notification consumer
    // in the same namespace. The sent ID deliberately matches a summary row.
    let other = ProjectionKey {
        namespace: ns.clone(),
        consumer_id: "existing-live-alert-consumer".into(),
        config_generation: 1,
        stream: "existing-live-alert-input".into(),
    };
    journal
        .append(
            &other.stream,
            &[Record {
                sequence: 1,
                timestamp: received,
                revision: 1,
                payload: vec![1],
            }],
        )
        .unwrap();
    let before_checkpoint = Checkpoint {
        applied_cursor: 1,
        state: vec![1],
    };
    let sent = OutboxMessage {
        id: stable_ids[0].into(),
        payload: vec![1],
    };
    let pending = OutboxMessage {
        id: "another-alert".into(),
        payload: vec![2],
    };
    journal
        .commit(
            &other,
            0,
            &before_checkpoint,
            &[sent.clone(), pending.clone()],
        )
        .unwrap();
    journal.acknowledge_outbox(&ns, &sent.id).unwrap();
    assert_eq!(
        journal.pending_outbox(&ns, 64).unwrap(),
        std::slice::from_ref(&pending)
    );

    let snapshot = runtime.snapshot().unwrap();
    let mut subscriber = runtime.subscribe().unwrap();
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(_)));
    let repeated = report(&runtime, before.seq, detected);
    assert_eq!(repeated, original);
    assert_eq!(
        ids(&report(&runtime, before.seq, detected + DAY)),
        stable_ids
    );
    has_string(&repeated, "prior_delivery_status", "not_inspected");
    has_string(&repeated, "notification_delivery", "not_enqueued");
    has_string(&repeated, "review_readiness", "ready_from_observed_bars");
    has_string(&repeated, "ema_readiness", "warming_up");
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(runtime.snapshot().unwrap(), snapshot);
    assert_eq!(runtime.revision(), snapshot.config_revision);
    assert!(runtime.historical(snapshot.seq + 1).is_err());
    assert_eq!(journal.pending_outbox(&ns, 64).unwrap(), [pending]);
    assert_eq!(
        journal.checkpoint(&other, None).unwrap(),
        Some(before_checkpoint)
    );
    journal.acknowledge_outbox(&ns, &sent.id).unwrap();
}

#[test]
fn changed_input_cursor_includes_late_old_bars_and_preserves_known_at_views() {
    let mut runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let bars = bars(56);
    let missing = 49;
    seed(&mut runtime, &bars, missing);
    let before = runtime.snapshot().unwrap();
    let first_observed_at = before.available_at + 3 * DAY;
    let late = spike(&bars[missing], 140_000);
    assert_eq!(
        runtime.ingest(&[at(&late, 1, first_observed_at)]).unwrap(),
        1
    );
    let late_view = report(&runtime, before.seq, first_observed_at);
    let late_cursor = runtime.snapshot().unwrap().seq;
    let expected_suffix = format!(":close_break_high:{}", late.date);
    let late_id = ids(&late_view)
        .into_iter()
        .find(|id| id.ends_with(&expected_suffix))
        .unwrap();
    has_string(&late_view, "as_of", &before.as_of);
    has_string(&late_view, "first_affected_bar_date", &late.date);
    has_string(&late_view, "daily_closes", "1");
    assert!(!report(&runtime, before.seq, first_observed_at - 1).contains(late_id));

    let corrected_at = first_observed_at + 2 * DAY;
    let corrected = spike(&bars[missing], 145_000);
    assert_eq!(
        runtime.ingest(&[at(&corrected, 2, corrected_at)]).unwrap(),
        1
    );
    let revised = report(&runtime, late_cursor, corrected_at);
    assert!(ids(&revised).contains(&late_id));
    has_string(&revised, "daily_corrections", "1");
    has_string(&revised, "daily_closes", "0");
    has_string(&revised, "status", "revised");
    has_string(&revised, "close", "145000");
    has_string(&revised, "available_at", &corrected_at.to_string());
    assert_eq!(report(&runtime, before.seq, first_observed_at), late_view);

    let retracted_at = corrected_at + DAY;
    assert_eq!(
        runtime
            .ingest(&[at(&bars[missing], 3, retracted_at)])
            .unwrap(),
        1
    );
    let retracted = report(&runtime, before.seq, retracted_at);
    assert!(retracted.contains("\"conditions\":[]"));
    has_string(&retracted, "daily_corrections", "2");
    assert_eq!(report(&runtime, before.seq, first_observed_at), late_view);
    assert_eq!(report(&runtime, late_cursor, corrected_at), revised);
}

#[test]
fn large_changed_input_range_discloses_its_scanned_suffix() {
    let mut runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let bar = &bars(1)[0];
    for batch in (1..=4100_u32).collect::<Vec<_>>().chunks(BATCH) {
        let changes: Vec<_> = batch
            .iter()
            .map(|&revision| at(bar, revision, JAN_2_2024))
            .collect();
        assert_eq!(runtime.ingest(&changes).unwrap(), changes.len());
    }
    let bounded = report(&runtime, 0, JAN_2_2024);
    has_string(&bounded, "after", "0");
    has_string(&bounded, "scanned_after", "4");
    has_string(&bounded, "through_applied", "4100");
    has_string(&bounded, "omitted_prefix", "4");
    has_string(&bounded, "daily_corrections", "4096");
    assert!(bounded.len() <= 1024 * 1024);
    assert_eq!(runtime.bar_count(), 1);
}

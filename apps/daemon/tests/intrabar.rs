//! AT-19: R05 projection tests through the public runtime and journal ports.
use std::num::NonZeroUsize;
use terminal_application::journal::{
    EventMetadata, Finality, JournalEntry, Record, RecoveryJournal,
};
use terminal_graph::Mode;
use terminal_runtime::intrabar::{
    Direction, Error, Intrabar, Observation, Origin, Phase, EVENT_TYPE,
};
use terminal_storage::{memory::MemoryJournal, SqliteJournal};

const STREAM: &str = "synthetic:intrabar";

fn entry(cursor: u64, at: i64, last: i64, origin: Origin) -> JournalEntry {
    let payload = serde_json::to_vec(&Observation {
        origin,
        last,
        confirmed_reference: 100,
        prior_scale: Some(5.0),
    })
    .unwrap();
    JournalEntry {
        record: Record {
            sequence: cursor,
            timestamp: at,
            revision: 1,
            payload,
        },
        metadata: Some(EventMetadata {
            event_id: format!("observation/{cursor}"),
            event_type: EVENT_TYPE.into(),
            schema_version: 1,
            normalization_version: 1,
            received_at: at,
            available_at: Some(at),
            source_sequence: None,
            causation_id: None,
            correlation_id: None,
            quality: "Demo".into(),
            finality: Finality::Forming,
        }),
    }
}

#[test]
fn intrabar_accepts_only_the_next_durable_cursor_of_its_partition() {
    let journal = MemoryJournal::default();
    let mut owner = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
    journal
        .append_events("another-partition", &[entry(1, 10, 75, Origin::Comparable)])
        .unwrap();
    assert!(matches!(owner.apply(1), Err(Error::NotDurable(1))));
    assert!(owner.snapshot().is_none());
    journal
        .append_events(STREAM, &[entry(2, 20, 75, Origin::Comparable)])
        .unwrap();
    assert!(matches!(
        owner.apply(2),
        Err(Error::Gap {
            expected: 1,
            found: 2
        })
    ));
    assert!(matches!(
        owner.apply(1),
        Err(Error::Gap {
            expected: 1,
            found: 2
        })
    ));
    assert!(owner.snapshot().is_none());
}

#[test]
fn intrabar_rejects_bad_envelopes_payloads_and_times_without_advancing() {
    let valid = entry(2, 11, 75, Origin::Comparable);
    let mut missing_time = valid.clone();
    missing_time.metadata.as_mut().unwrap().available_at = None;
    let mut future_event = valid.clone();
    future_event.record.timestamp = 12;
    let mut closed = valid.clone();
    closed.metadata.as_mut().unwrap().finality = Finality::Final;
    let mut bad_payload = valid.clone();
    bad_payload.record.payload = b"{}".to_vec();
    let mut invalid_scale = valid;
    invalid_scale.record.payload = serde_json::to_vec(&Observation {
        origin: Origin::Comparable,
        last: 75,
        confirmed_reference: 100,
        prior_scale: Some(-1.0),
    })
    .unwrap();

    for bad in [
        missing_time,
        future_event,
        closed,
        bad_payload,
        invalid_scale,
        entry(2, 9, 75, Origin::Comparable),
    ] {
        let journal = MemoryJournal::default();
        journal
            .append_events(
                STREAM,
                &[entry(1, 10, 100, Origin::Comparable), bad.clone()],
            )
            .unwrap();
        let mut owner = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
        let before = owner.apply(1).unwrap();
        assert!(
            matches!(
                owner.apply(2),
                Err(Error::Invalid(_) | Error::Payload(_) | Error::Detector(_))
            ),
            "{bad:?}"
        );
        assert_eq!(owner.snapshot(), before, "{bad:?}");
        assert!(owner.apply(1).unwrap().is_none());
        assert_eq!(owner.acknowledge(), before);
    }
}

#[test]
fn intrabar_ignores_noncomparable_origins_and_ack_does_not_clear_shock() {
    let journal = MemoryJournal::default();
    let rows = [
        (100, Origin::Comparable),
        (75, Origin::Rollover),
        (75, Origin::Correction),
        (75, Origin::CorporateAction),
        (75, Origin::Unknown),
        (75, Origin::Comparable),
        (75, Origin::Comparable),
        (100, Origin::Comparable),
        (100, Origin::Comparable),
        (100, Origin::Comparable),
    ]
    .into_iter()
    .zip(1..)
    .map(|((last, origin), cursor)| entry(cursor, 10 + cursor as i64, last, origin))
    .collect::<Vec<_>>();
    journal.append_events(STREAM, &rows).unwrap();
    let mut owner = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
    assert_eq!(owner.apply(1).unwrap().unwrap().shock.phase, Phase::Normal);
    for cursor in 2..=5 {
        let snapshot = owner.apply(cursor).unwrap().unwrap();
        assert_eq!(snapshot.shock.phase, Phase::Normal);
        assert_eq!(snapshot.shock.normalized_move, None);
    }
    let detected = owner.apply(6).unwrap().unwrap();
    assert_eq!(
        (detected.shock.phase, detected.shock.direction),
        (Phase::Shock, Some(Direction::Down))
    );
    let acknowledged = owner.acknowledge().unwrap();
    assert_eq!(acknowledged.shock.phase, Phase::Shock);
    assert!(acknowledged.shock.acknowledged);
    assert!(owner.apply(6).unwrap().is_none());
    assert_eq!(owner.snapshot(), Some(acknowledged));
    assert!(owner.apply(7).unwrap().unwrap().shock.acknowledged);
    for cursor in 8..=9 {
        assert_eq!(
            owner.apply(cursor).unwrap().unwrap().shock.phase,
            Phase::Recovery
        );
    }
    let settled = owner.apply(10).unwrap().unwrap();
    assert_eq!(
        (settled.shock.phase, settled.shock.acknowledged),
        (Phase::Normal, false)
    );
    let mut replay = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
    for cursor in 1..=10 {
        replay.apply(cursor).unwrap();
    }
    assert_eq!(replay.snapshot(), Some(settled));
}

#[test]
fn input_gap_rewarms_only_on_new_comparable_live_observations() {
    let journal = MemoryJournal::default();
    let mut no_scale = entry(8, 18, 75, Origin::Comparable);
    no_scale.record.payload = serde_json::to_vec(&Observation {
        origin: Origin::Comparable,
        last: 75,
        confirmed_reference: 100,
        prior_scale: None,
    })
    .unwrap();
    let rows = vec![
        entry(1, 11, 75, Origin::Comparable),
        entry(2, 12, 75, Origin::Comparable),
        entry(3, 13, 75, Origin::Comparable),
        entry(4, 14, 75, Origin::Comparable),
        entry(5, 15, 75, Origin::Rollover),
        entry(6, 16, 75, Origin::CorporateAction),
        entry(7, 17, 75, Origin::Correction),
        no_scale,
        entry(9, 19, 100, Origin::Comparable),
        entry(10, 20, 75, Origin::Comparable),
        entry(11, 21, 75, Origin::Comparable),
        entry(12, 22, 75, Origin::Comparable),
    ];
    journal.append_events(STREAM, &rows).unwrap();
    let mut owner = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
    assert_eq!(owner.apply(1).unwrap().unwrap().shock.phase, Phase::Shock);
    assert!(owner.acknowledge().unwrap().shock.acknowledged);
    let required = NonZeroUsize::new(2).unwrap();
    assert!(matches!(
        owner.mark_gap("  ", required),
        Err(Error::Invalid("empty gap reason"))
    ));
    assert!(owner.snapshot().unwrap().shock.acknowledged);
    owner.mark_gap("missing tick history", required).unwrap();
    assert!(owner.snapshot().is_none());
    assert!(owner.acknowledge().is_none());
    assert!(owner.apply(1).unwrap().is_none()); // Duplicate precedes mode checks.
    assert!(matches!(
        owner.apply(3),
        Err(Error::Gap {
            expected: 2,
            found: 3
        })
    ));
    assert!(matches!(
        owner.apply(2),
        Err(Error::Invalid("mode required after input gap"))
    ));
    assert_eq!(owner.gap_recovery().unwrap().observed, 0);

    assert!(owner.apply_in_mode(2, Mode::Live).unwrap().is_none());
    assert_eq!(owner.gap_recovery().unwrap().observed, 1);
    assert!(owner.apply_in_mode(2, Mode::Replay).unwrap().is_none());
    assert_eq!(owner.gap_recovery().unwrap().observed, 1);
    assert!(owner.apply_in_mode(3, Mode::Replay).unwrap().is_none());
    assert_eq!(owner.gap_recovery().unwrap().observed, 0);
    assert!(owner.apply_in_mode(4, Mode::Live).unwrap().is_none());
    for cursor in 5..=8 {
        assert!(owner.apply_in_mode(cursor, Mode::Live).unwrap().is_none());
        assert_eq!(owner.gap_recovery().unwrap().observed, 0);
        assert!(owner.snapshot().is_none());
    }
    assert!(owner.apply_in_mode(9, Mode::Live).unwrap().is_none());
    let snapshot = owner.apply_in_mode(10, Mode::Live).unwrap().unwrap();
    assert_eq!(snapshot.cursor, 10);
    assert_eq!(
        (
            snapshot.shock.phase,
            snapshot.shock.direction,
            snapshot.shock.acknowledged
        ),
        (Phase::Shock, Some(Direction::Down), false)
    );
    assert_eq!(owner.snapshot(), Some(snapshot));
    let progress = owner.gap_recovery().unwrap();
    assert!(progress.ready());
    assert_eq!(
        (progress.reason, progress.observed),
        ("missing tick history", 2)
    );
    assert!(owner.acknowledge().unwrap().shock.acknowledged);
    let acknowledged = owner.snapshot();
    assert!(owner.apply_in_mode(11, Mode::Replay).unwrap().is_none());
    assert_eq!(owner.snapshot(), acknowledged);
    assert!(
        owner
            .apply_in_mode(12, Mode::Live)
            .unwrap()
            .unwrap()
            .shock
            .acknowledged
    );
    let before = owner.snapshot();
    assert!(matches!(
        owner.apply_in_mode(13, Mode::Replay),
        Err(Error::NotDurable(13))
    ));
    assert_eq!(owner.snapshot(), before);
}

#[test]
fn rewarm_faults_do_not_advance_progress_or_publish_stale_snapshot() {
    for (bad, expected) in [
        (entry(3, 9, 75, Origin::Comparable), "invalid"),
        (
            {
                let mut row = entry(3, 13, 75, Origin::Comparable);
                row.record.payload = serde_json::to_vec(&Observation {
                    origin: Origin::Comparable,
                    last: 75,
                    confirmed_reference: 100,
                    prior_scale: Some(-1.0),
                })
                .unwrap();
                row
            },
            "invalid",
        ),
        (
            {
                let mut row = entry(3, 13, 75, Origin::Comparable);
                row.record.payload = serde_json::to_vec(&Observation {
                    origin: Origin::Comparable,
                    last: 75,
                    confirmed_reference: 100,
                    prior_scale: Some(1e-320),
                })
                .unwrap();
                row
            },
            "numerical",
        ),
        (
            {
                let mut row = entry(3, 13, 75, Origin::Comparable);
                row.record.payload = b"{}".to_vec();
                row
            },
            "payload",
        ),
    ] {
        let journal = MemoryJournal::default();
        journal
            .append_events(
                STREAM,
                &[
                    entry(1, 10, 100, Origin::Comparable),
                    entry(2, 11, 100, Origin::Comparable),
                    bad,
                ],
            )
            .unwrap();
        let mut owner = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
        owner.apply(1).unwrap();
        owner
            .mark_gap("input interrupted", NonZeroUsize::new(2).unwrap())
            .unwrap();
        owner.apply_in_mode(2, Mode::Live).unwrap();
        let before = owner.gap_recovery();
        let error = owner.apply_in_mode(3, Mode::Live).unwrap_err();
        match (expected, error) {
            (
                "invalid",
                Error::Detector(terminal_analytics::Error::Invalid("shock chronology or baseline")),
            )
            | (
                "numerical",
                Error::Detector(terminal_analytics::Error::Numerical("non-finite shock score")),
            )
            | ("payload", Error::Payload(_)) => {}
            (expected, error) => panic!("expected {expected}, got {error:?}"),
        }
        assert_eq!(owner.gap_recovery(), before);
        assert!(owner.snapshot().is_none());
        assert!(owner.apply_in_mode(2, Mode::Live).unwrap().is_none());
        assert!(matches!(
            owner.apply_in_mode(4, Mode::Live),
            Err(Error::Gap {
                expected: 3,
                found: 4
            })
        ));
    }
}

#[test]
fn sqlite_tick_replay_after_reopen_does_not_count_as_new_live_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("intrabar.sqlite");
    {
        let journal = SqliteJournal::open(&path).unwrap();
        journal
            .append_events(
                STREAM,
                &[
                    entry(1, 11, 75, Origin::Comparable),
                    entry(2, 12, 75, Origin::Comparable),
                ],
            )
            .unwrap();
    }

    let journal = SqliteJournal::open(&path).unwrap();
    let mut owner = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
    owner
        .mark_gap("historical ticks missing", NonZeroUsize::new(2).unwrap())
        .unwrap();
    for sequence in 1..=2 {
        assert!(owner
            .apply_in_mode(sequence, Mode::Replay)
            .unwrap()
            .is_none());
    }
    assert_eq!(owner.gap_recovery().unwrap().observed, 0);
    for sequence in 3..=4 {
        journal
            .append_events(
                STREAM,
                &[entry(
                    sequence,
                    10 + sequence as i64,
                    75,
                    Origin::Comparable,
                )],
            )
            .unwrap();
        assert_eq!(
            owner.apply_in_mode(sequence, Mode::Live).unwrap().is_some(),
            sequence == 4
        );
    }
    assert_eq!(owner.snapshot().unwrap().cursor, 4);
    assert_eq!(
        owner.gap_recovery().unwrap().reason,
        "historical ticks missing"
    );
}

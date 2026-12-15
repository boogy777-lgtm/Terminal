//! AT-19: R05 projection tests through the public runtime and journal ports.
use terminal_application::journal::{
    EventMetadata, Finality, JournalEntry, Record, RecoveryJournal,
};
use terminal_runtime::intrabar::{
    Direction, Error, Intrabar, Observation, Origin, Phase, EVENT_TYPE,
};
use terminal_storage::memory::MemoryJournal;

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

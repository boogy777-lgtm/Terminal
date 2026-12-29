use rnd003_replay::{probe::*, replay::*, *};
fn key() -> Key {
    Key {
        profile: "A".into(),
        source: "FINAM".into(),
        board: "LABB".into(),
        symbol: "LAB@MISX".into(),
        interval: 300,
        price_basis: "raw-share".into(),
        currency: "RUB".into(),
        calendar: "lab-v1".into(),
    }
}
fn bars() -> Vec<Bar> {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/wire-cases.json")).unwrap();
    v["transcript"]["final_rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(expected_bar)
        .collect()
}
fn lab() -> Lab {
    let mut x = Lab::open(":memory:", key()).unwrap();
    x.change(key(), true, true, true).unwrap();
    x
}
fn reconcile(x: &mut Lab, t: &Ticket, b: &[Bar]) -> Check<Vec<Stored>> {
    let s = sessions();
    x.reconcile(t, b, &s, s[0].start, s[1].end, s[1].end, 0, None)
}
#[test]
fn wire_oracle() {
    assert_eq!(case_count(), 15);
    assert_eq!(mismatch_count(), 0, "{:?}", wire_results())
}
#[test]
fn exact_schedule_and_delay() {
    let s = sessions();
    let expected = expectation(&s, 300, s[0].start, s[1].end, s[1].end, 0).unwrap();
    assert_eq!(expected, bars().iter().map(|b| b.start).collect::<Vec<_>>());
    assert_eq!(
        expectation(&s, 300, s[0].start, s[1].end, s[1].end, 1).unwrap(),
        expected[..3]
    );
    assert_eq!(
        expectation(&s, 300, s[0].start, s[0].start + 299, s[1].end, 0).unwrap(),
        Vec::<i64>::new()
    );
    assert!(!expected.contains(&s[0].end))
}
#[test]
fn gap_no_commit_and_retry() {
    let mut x = lab();
    let b = bars();
    let t = x.issue(Lane::History).unwrap();
    assert_eq!(reconcile(&mut x, &t, &b[..3]), Err("gap"));
    assert!(x.read().unwrap().is_empty() && x.signals.is_empty());
    assert_eq!(reconcile(&mut x, &t, &b).unwrap().len(), 4);
    assert_eq!(reconcile(&mut x, &t, &b), Err("late"));
}
#[test]
fn sqlite_rollback_on_second_write_and_retry() {
    let mut x = lab();
    let b = bars();
    let t = x.issue(Lane::History).unwrap();
    let s = sessions();
    assert_eq!(
        x.reconcile(&t, &b, &s, s[0].start, s[1].end, s[1].end, 0, Some(1)),
        Err("storage")
    );
    assert!(x.read().unwrap().is_empty() && x.signals.is_empty());
    assert_eq!(reconcile(&mut x, &t, &b).unwrap().len(), 4);
    let before = x.read().unwrap();
    let mut revised = b.clone();
    revised[0].volume += 1;
    revised[1].volume += 1;
    let t = x.issue(Lane::History).unwrap();
    assert_eq!(
        x.reconcile(&t, &revised, &s, s[0].start, s[1].end, s[1].end, 0, Some(1)),
        Err("storage")
    );
    assert_eq!(x.read().unwrap(), before);
    assert_eq!(x.signals.len(), 4);
    assert_eq!(
        reconcile(&mut x, &t, &revised)
            .unwrap()
            .iter()
            .map(|r| r.revision)
            .collect::<Vec<_>>(),
        [2, 2]
    );
}
#[test]
fn late_old_request_and_context() {
    let mut x = lab();
    let a = x.issue(Lane::History).unwrap();
    let b = x.issue(Lane::History).unwrap();
    let rows = bars();
    assert_eq!(reconcile(&mut x, &a, &rows), Err("late"));
    assert_eq!(reconcile(&mut x, &b, &rows).unwrap().len(), 4);
    let pending = x.issue(Lane::History).unwrap();
    let other = Key {
        profile: "B".into(),
        ..key()
    };
    x.change(other, true, true, true).unwrap();
    assert_eq!(reconcile(&mut x, &pending, &rows), Err("late"));
    assert!(x.read().unwrap().is_empty() && x.signals.is_empty());
    x.change(key(), false, true, true).unwrap();
    assert_eq!(x.read().unwrap().len(), 4);
    assert_eq!(x.issue(Lane::History), Err("offline"));
    assert!(x.signals.is_empty());
    let mut y = lab();
    assert_eq!(reconcile(&mut y, &pending, &rows), Err("late"))
}
#[test]
fn rights_and_source_board_isolation() {
    let mut x = lab();
    let rows = bars();
    let t = x.issue(Lane::History).unwrap();
    reconcile(&mut x, &t, &rows).unwrap();
    for mask in 0..4 {
        x.change(key(), true, mask & 1 != 0, mask & 2 != 0).unwrap();
        assert_eq!(x.issue(Lane::History).is_ok(), mask & 1 != 0);
        assert_eq!(x.issue(Lane::Stream).is_ok(), mask & 2 != 0);
        assert!(x.signals.is_empty())
    }
    for other in [
        Key {
            price_basis: "adjusted-share".into(),
            ..key()
        },
        Key {
            currency: "USD".into(),
            ..key()
        },
        Key {
            calendar: "lab-v2".into(),
            ..key()
        },
        Key {
            source: "MOEX".into(),
            ..key()
        },
        Key {
            board: "OTHER".into(),
            ..key()
        },
        Key {
            symbol: "OTHER@MISX".into(),
            ..key()
        },
        Key {
            interval: 60,
            ..key()
        },
    ] {
        x.change(other, false, false, false).unwrap();
        assert!(x.read().unwrap().is_empty())
    }
}
#[test]
fn ordered_bars_and_provisional_never_signal() {
    let mut x = lab();
    let rows = bars();
    let w = x.issue(Lane::Stream).unwrap();
    x.push(&w, &rows).unwrap();
    x.push(&w, &rows).unwrap();
    assert_eq!(x.provisional.len(), 4);
    assert!(x.read().unwrap().is_empty() && x.signals.is_empty());
    let t = x.issue(Lane::History).unwrap();
    reconcile(&mut x, &t, &rows).unwrap();
    assert!(x.provisional.is_empty());
    let t = x.issue(Lane::History).unwrap();
    assert!(reconcile(&mut x, &t, &rows).unwrap().is_empty());
    assert_eq!(x.signals.len(), 4);
}
#[test]
fn numeric_and_negative_end() {
    assert_eq!(fixed("-922337203685477.5808", 4), Ok(i64::MIN));
    for x in ["0.00001", "1e1", "NaN", "-922337203685477.5809"] {
        assert_eq!(fixed(x, 4), Err("decimal"))
    }
    let s = [Session {
        start: 0,
        end: i64::MAX,
    }];
    assert!(expectation(&s, 1, 0, i64::MAX, i64::MAX, 0).is_err());
    assert!(expectation(&s, 0, 0, i64::MAX, i64::MAX, 0).is_err())
}
#[test]
fn previous_rnd002_shapes_exact() {
    let h: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/history.json")).unwrap();
    let sessions = h["bars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            let start = timestamp(b["timestamp"].as_str().unwrap()).unwrap();
            Session {
                start,
                end: start + 86400,
            }
        })
        .collect::<Vec<_>>();
    let now = sessions.last().unwrap().end;
    let b = normalize("rest", "ALFA@MISX", 86400, now, &sessions, &h).unwrap();
    assert_eq!(
        b.iter().map(|b| b.close).collect::<Vec<_>>(),
        [1000000, 1010000, 1040000]
    );
    let s: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/stream.json")).unwrap();
    let start = timestamp("2026-12-29T09:40:00Z").unwrap();
    let w = normalize(
        "ws",
        "ALFA@MISX",
        300,
        start + 300,
        &[Session {
            start,
            end: start + 300,
        }],
        &s[2],
    )
    .unwrap();
    assert_eq!(w[0].close, 1042500);
    assert_eq!(w[0].volume, 780);
}
#[test]
fn correction_journal_as_of() {
    let mut x = lab();
    let rows = bars();
    let s = sessions();
    let t = x.issue(Lane::History).unwrap();
    reconcile(&mut x, &t, &rows).unwrap();
    let mut new = rows.clone();
    new[1].close -= 10000;
    let t = x.issue(Lane::History).unwrap();
    x.reconcile(&t, &new, &s, s[0].start, s[1].end, s[1].end + 1, 0, None)
        .unwrap();
    assert_eq!(
        x.read_as_of(s[1].end)
            .unwrap()
            .iter()
            .map(|r| &r.bar)
            .collect::<Vec<_>>(),
        rows.iter().collect::<Vec<_>>()
    );
    assert_eq!(x.read().unwrap()[1].revision, 2);
    assert_eq!(x.read_as_of(s[1].end - 1).unwrap().len(), 0);
    let t = x.issue(Lane::History).unwrap();
    assert_eq!(reconcile(&mut x, &t, &rows), Err("storage"));
    assert_eq!(x.read().unwrap()[1].bar, new[1]);
}

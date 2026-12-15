use serde_json::{json, Value};
use terminal_application::{
    journal::OutboxMessage,
    snapshot::{Binding, Quality, Snapshot},
};
use terminal_protocol::{
    alerts::{decode, encode, LIMIT},
    ProtocolError, MAX_RESPONSE,
};

fn snapshot(seq: u64) -> Snapshot {
    Snapshot {
        binding: Binding {
            namespace: "demo".into(),
            instance: "main".into(),
            instrument: "SBER".into(),
            series: "MOEX:TQBR:raw".into(),
            timeframe: "d1".into(),
        },
        seq,
        config_revision: 1,
        available_at: 0,
        as_of: "2024-02-29".into(),
        quality: Quality::Historical,
        close: 1_000_000,
        ema: vec![(21, None)],
        atr: None,
        rsi: None,
    }
}

fn message(cursor: u64) -> OutboxMessage {
    OutboxMessage {
        id: format!("alert:{cursor}"),
        payload: serde_json::to_vec(&json!({
            "version": 1, "id": "ignored", "cursor": cursor.to_string(),
            "instrument": "SBER", "date": "2024-02-29", "kind": "EMA21_UP",
            "detected_at": i64::MIN.to_string(), "extra": {"also_ignored": true}
        }))
        .unwrap(),
    }
}

#[test]
fn read_only_page_keeps_exact_values_and_stable_ids_with_one_lookahead() {
    let s = snapshot(u64::MAX);
    let start = u64::MAX - LIMIT as u64;
    let pending: Vec<_> = (start..=u64::MAX).map(message).collect();
    let empty = decode(&encode(&s, &[]).unwrap(), &s).unwrap();
    assert!(!empty.more && empty.alerts.is_empty());
    let bytes = encode(&s, &pending).unwrap();
    let page = decode(&bytes, &s).unwrap();
    assert!(page.more);
    assert_eq!(page.alerts.len(), LIMIT);
    assert_eq!(page.alerts[0].cursor, start);
    assert_eq!(page.alerts[0].detected_at, i64::MIN);
    assert_eq!(page.alerts[LIMIT - 1].cursor, u64::MAX - 1);
    assert_eq!(page.alerts[0].id, pending[0].id);
    let wire: Value = serde_json::from_slice(&bytes).unwrap();
    let base: Value = serde_json::from_slice(&terminal_protocol::encode(&s).unwrap()).unwrap();
    assert_eq!(wire["snapshot_id"], base["snapshot_id"]);
    assert_eq!(wire["version"], 1);
    assert_eq!(
        wire["alerts"][0],
        json!({
            "id": pending[0].id, "cursor": start.to_string(), "instrument": "SBER",
            "date": "2024-02-29", "kind": "EMA21_UP", "detected_at": i64::MIN.to_string()
        })
    );
    let full = decode(&encode(&s, &pending[1..]).unwrap(), &s).unwrap();
    assert!(!full.more);
    assert_eq!(full.alerts.last().unwrap().cursor, u64::MAX);
}

#[test]
fn schema_binding_and_alert_invariants_fail_closed() {
    let s = snapshot(2);
    let good = encode(&s, &[message(1), message(2)]).unwrap();
    let wire: Value = serde_json::from_slice(&good).unwrap();
    for (path, replacement) in [
        ("/snapshot_id", json!("bad")),
        ("/more", json!(true)),
        ("/alerts/0/id", json!("")),
        ("/alerts/0/id", json!("bad\nid")),
        ("/alerts/0/id", json!("x".repeat(1025))),
        ("/alerts/0/id", json!("alert:2")),
        ("/alerts/0/cursor", json!(1)),
        ("/alerts/0/cursor", json!("0")),
        ("/alerts/0/cursor", json!("01")),
        ("/alerts/0/cursor", json!("+1")),
        ("/alerts/0/cursor", json!("18446744073709551616")),
        ("/alerts/0/instrument", json!("GAZP")),
        ("/alerts/0/date", json!("2023-02-29")),
        ("/alerts/0/date", json!("2024-2-29")),
        ("/alerts/0/kind", json!("EMA9_UP")),
        ("/alerts/0/detected_at", json!("-0")),
        ("/alerts/0/detected_at", json!("9223372036854775808")),
        ("/alerts/1/cursor", json!("1")),
        ("/alerts/1/cursor", json!("3")),
    ] {
        let mut bad = wire.clone();
        *bad.pointer_mut(path).unwrap() = replacement;
        assert!(
            decode(&serde_json::to_vec(&bad).unwrap(), &s).is_err(),
            "{path}"
        );
    }
    let mut reversed = wire.clone();
    reversed["alerts"].as_array_mut().unwrap().swap(0, 1);
    assert!(decode(&serde_json::to_vec(&reversed).unwrap(), &s).is_err());
    for path in ["", "/alerts/0"] {
        let mut bad = wire.clone();
        bad.pointer_mut(path).unwrap()["extra"] = json!(true);
        assert!(decode(&serde_json::to_vec(&bad).unwrap(), &s).is_err());
    }
    let text = std::str::from_utf8(&good).unwrap();
    let duplicate = text.replacen(r#""cursor":"1""#, r#""cursor":"1","cursor":"2""#, 1);
    assert!(decode(duplicate.as_bytes(), &s).is_err());
    let new_version = text.replacen(r#""version":1"#, r#""version":2"#, 1);
    assert_eq!(
        decode(new_version.as_bytes(), &s),
        Err(ProtocolError::Version)
    );
    let mut different_binding = s.clone();
    different_binding.binding.series.push('2');
    let mut different_revision = s.clone();
    different_revision.config_revision += 1;
    for different in [snapshot(3), different_binding, different_revision] {
        assert_eq!(
            decode(&good, &different),
            Err(ProtocolError::Invalid("snapshot_id"))
        );
    }
}

#[test]
fn encoder_rejects_bad_lookahead_and_both_sides_enforce_bounds() {
    let s = snapshot(100);
    let mut pending: Vec<_> = (1..=LIMIT as u64 + 1).map(message).collect();
    let tail = pending.last_mut().unwrap();
    let mut payload: Value = serde_json::from_slice(&tail.payload).unwrap();
    payload["version"] = json!(2);
    tail.payload = serde_json::to_vec(&payload).unwrap();
    assert_eq!(encode(&s, &pending), Err(ProtocolError::Version));
    pending.push(message(100));
    assert_eq!(encode(&s, &pending), Err(ProtocolError::TooLarge));
    let mut oversized = message(1);
    oversized.payload.resize(MAX_RESPONSE + 1, b' ');
    assert_eq!(encode(&s, &[oversized]), Err(ProtocolError::TooLarge));
    assert_eq!(
        decode(&vec![0; MAX_RESPONSE + 1], &s),
        Err(ProtocolError::TooLarge)
    );
    let mut wire: Value = serde_json::from_slice(&encode(&s, &[message(1)]).unwrap()).unwrap();
    wire["alerts"] = json!(vec![wire["alerts"][0].clone(); LIMIT + 1]);
    assert_eq!(
        decode(&serde_json::to_vec(&wire).unwrap(), &s),
        Err(ProtocolError::TooLarge)
    );

    let mut escaped = s;
    escaped.binding.instrument = "\"".repeat(1024);
    pending.truncate(LIMIT);
    for item in &mut pending {
        item.id.insert_str(0, &"\"".repeat(1000));
        let mut payload: Value = serde_json::from_slice(&item.payload).unwrap();
        payload["instrument"] = json!(escaped.binding.instrument);
        item.payload = serde_json::to_vec(&payload).unwrap();
    }
    assert_eq!(encode(&escaped, &pending), Err(ProtocolError::TooLarge));
}

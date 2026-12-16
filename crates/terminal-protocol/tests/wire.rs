use serde_json::{json, Value};
use terminal_application::snapshot::{Binding, Quality, Snapshot};
use terminal_protocol::{decode, encode, ProtocolError, GRAPH_VERSION, MAX_RESPONSE, PRICE_SCALE};

fn snapshot() -> Snapshot {
    Snapshot {
        binding: Binding {
            namespace: "demo".into(),
            instance: "main".into(),
            instrument: "SBER".into(),
            series: "MOEX:TQBR:raw".into(),
            timeframe: "d1".into(),
        },
        seq: u64::MAX,
        config_revision: (1 << 53) + 1,
        available_at: i64::MAX,
        as_of: "2024-02-29".into(),
        quality: Quality::Historical,
        close: i64::MAX,
        ema: vec![(9, Some(99.25)), (200, None)],
        atr: Some(0.1),
        rsi: None,
    }
}

#[test]
fn counters_and_prices_are_lossless_for_javascript_clients() {
    let s = snapshot();
    let bytes = encode(&s).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(GRAPH_VERSION, "2");
    assert_eq!(value["version"], 1);
    assert_eq!(PRICE_SCALE, 4);
    assert_eq!(value["graph_version"], "2");
    assert!(s.id().starts_with(&format!("v{GRAPH_VERSION}:")));
    assert_eq!(value["snapshot_id"], s.id());
    assert_eq!(value["model_version"], Value::Null);
    assert_eq!(value["seq"], "18446744073709551615");
    assert_eq!(value["data"]["close"], "9223372036854775807");
    assert_eq!(value["data"]["ema"][1]["reason"], "WARMUP");
    assert_eq!(decode(&bytes).unwrap(), s);
}

#[test]
fn legacy_snapshot_id_is_rejected_even_with_current_graph() {
    let mut value: Value = serde_json::from_slice(&encode(&snapshot()).unwrap()).unwrap();
    let id = value["snapshot_id"].as_str().unwrap();
    value["snapshot_id"] = json!(id.replacen(&format!("v{GRAPH_VERSION}:"), "v1:", 1));
    assert_eq!(
        decode(&serde_json::to_vec(&value).unwrap()),
        Err(ProtocolError::Invalid("snapshot_id"))
    );
}

#[test]
fn unknown_graph_and_model_versions_are_rejected() {
    let original: Value = serde_json::from_slice(&encode(&snapshot()).unwrap()).unwrap();
    for (field, replacement) in [
        ("graph_version", json!("1")),
        ("graph_version", json!("3")),
        ("graph_version", json!("02")),
        ("model_version", json!("unknown")),
    ] {
        let mut bad = original.clone();
        bad[field] = replacement;
        assert_eq!(
            decode(&serde_json::to_vec(&bad).unwrap()),
            Err(ProtocolError::Version),
            "{field}"
        );
    }
}

#[test]
fn incompatible_units_nonfinite_and_misbound_snapshots_are_rejected() {
    let original: Value = serde_json::from_slice(&encode(&snapshot()).unwrap()).unwrap();
    for (pointer, replacement) in [
        ("/version", json!(2)),
        ("/seq", json!(9007199254740991_u64)),
        ("/as_of", json!("2025-02-29")),
        ("/namespace", json!("live")),
        ("/data/close", json!("001")),
        ("/data/price_scale", json!(2)),
        ("/data/ema/0/value", json!("NaN")),
        ("/data/ema/1/reason", Value::Null),
        ("/data/ema/1/period", json!(9)),
    ] {
        let mut bad = original.clone();
        *bad.pointer_mut(pointer).unwrap() = replacement;
        assert!(
            decode(&serde_json::to_vec(&bad).unwrap()).is_err(),
            "{pointer}"
        );
    }
    assert_eq!(
        decode(&vec![0; MAX_RESPONSE + 1]),
        Err(ProtocolError::TooLarge)
    );
}

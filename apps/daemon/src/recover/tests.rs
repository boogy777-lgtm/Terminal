use super::*;
use clap::Parser;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use terminal_data::provider::{ProviderError, ReadRequest, ReadResponse, ReadTransport};
use terminal_provider_moex::PreparedDaily;

const SESSIONS: &str = "2026-12-01,2026-12-02,2026-12-03,2026-12-04";
const NOW: u64 = 1_797_206_400; // 2026-12-14 00:00:00 UTC

#[derive(Clone, Copy, Default)]
enum Tail {
    #[default]
    Normal,
    Missing,
    Correction,
    Conflict,
    Quota,
    Auth,
    OfflineOnce,
}

#[derive(Clone, Default)]
struct Fixture {
    calls: Arc<Mutex<Vec<String>>>,
    tail: Tail,
}

impl ReadTransport for Fixture {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        let path = &request.path_and_query;
        let mut calls = self.calls.lock().unwrap();
        calls.push(path.clone());
        let tail = if path.contains("/securities/SBER/candles.json?from=2026-12-03") {
            self.tail
        } else {
            Tail::Normal
        };
        match tail {
            Tail::Auth | Tail::Quota => {
                return Ok(ReadResponse {
                    status: if matches!(tail, Tail::Auth) { 401 } else { 429 },
                    retry_after_seconds: Some(3600),
                    body: String::new(),
                    received_at: NOW as i64,
                })
            }
            Tail::OfflineOnce
                if calls.iter().filter(|p| *p == path).count() == 1
                    && path.contains("start=0&") =>
            {
                return Err(ProviderError::Unavailable)
            }
            _ => {}
        }
        let symbol = if path.contains("/securities/SBER") {
            "SBER"
        } else if path.contains("/securities/GAZP") {
            "GAZP"
        } else {
            return Err(ProviderError::InvalidRequest(format!(
                "unexpected fixture request: {path}"
            )));
        };
        let body = if path.contains("/candles.json?") {
            let start = path
                .split('&')
                .find_map(|part| part.strip_prefix("start="))
                .ok_or_else(|| ProviderError::InvalidRequest("missing ISS offset".into()))?;
            let mut prices = if symbol == "SBER" {
                [10, 20, 30, 40]
            } else {
                [100, 110, 120, 130]
            };
            if matches!(tail, Tail::Correction | Tail::Conflict) {
                prices[2] = 39;
            }
            let rows: Vec<_> = if start == "0" {
                prices
                    .into_iter()
                    .enumerate()
                    .filter(|(index, _)| !(matches!(tail, Tail::Missing) && *index == 3))
                    .map(|(index, price)| {
                        let date = format!("2026-12-{:02}", index + 1);
                        json!([
                            price,
                            price,
                            price,
                            price,
                            1,
                            1,
                            format!("{date} 00:00:00"),
                            format!("{date} 23:59:55")
                        ])
                    })
                    .collect()
            } else if start.parse::<usize>().is_ok_and(|offset| offset > 0) {
                Vec::new()
            } else {
                return Err(ProviderError::InvalidRequest("invalid ISS offset".into()));
            };
            json!({"candles": {
                "columns": ["open", "close", "high", "low", "value", "volume", "begin", "end"],
                "data": rows
            }})
        } else if path.contains("iss.only=securities") {
            json!({"securities": {
                "columns": ["SECID", "BOARDID", "MINSTEP", "LOTSIZE", "CURRENCYID", "SECTYPE"],
                "data": [[symbol, "TQBR", 0.01, 1, "SUR", "1"]]
            }})
        } else {
            return Err(ProviderError::InvalidRequest(format!(
                "unexpected fixture request: {path}"
            )));
        };
        Ok(ReadResponse {
            status: 200,
            body: body.to_string(),
            retry_after_seconds: None,
            received_at: NOW as i64 + i64::from(matches!(tail, Tail::Correction)),
        })
    }
}

fn options(bindings: &[&str], sessions: &str, cut: &str) -> Options {
    let config = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../instances/graphs/recovery.json");
    let mut args = vec![
        "terminal-daemon".to_owned(),
        "recover".into(),
        "--config".into(),
        config.to_str().unwrap().into(),
        "--namespace".into(),
        "demo".into(),
        "--owner".into(),
        "desk".into(),
    ];
    for binding in bindings {
        args.extend(["--bind".into(), (*binding).into()]);
    }
    args.extend([
        "--sessions".into(),
        sessions.into(),
        "--cut".into(),
        cut.into(),
        "--overlap".into(),
        "1".into(),
    ]);
    match crate::Options::try_parse_from(args)
        .unwrap()
        .command
        .unwrap()
    {
        crate::Command::Recover(options) => options,
        _ => panic!("recover command was not parsed"),
    }
}

fn run(fixture: &Fixture, options: Options) -> Result<Value, Failure> {
    execute(options, |symbol, dates, grace| {
        PreparedDaily::prepare(
            symbol,
            dates,
            grace,
            UNIX_EPOCH + Duration::from_secs(NOW),
            fixture.clone(),
        )
    })
}

fn output(snapshot: &Value, id: &str, name: &str) -> f64 {
    let mut offset = 0;
    for member in snapshot["members"].as_array().unwrap() {
        let outputs = member["outputs"].as_array().unwrap();
        if member["id"] == id {
            let index = outputs.iter().position(|v| v == name).unwrap();
            return snapshot["values"][offset + index].as_f64().unwrap();
        }
        offset += outputs.len();
    }
    panic!("missing member {id}");
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
}

fn check_envelope(result: &Value, status: &str) {
    assert_eq!(result["status"], status);
    assert_eq!(result["event_completeness"], "UNKNOWN");
    assert!(result["as_of"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(result["snapshot"]["schema"], "terminal.group.result.v1");
    assert!(result["snapshot"]["through"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert_eq!(result["expected_as_of"], "1796418000");
    let recovered = status == "OVERLAP_ONLY";
    let outputs = result["output_readiness"].as_array().unwrap();
    assert_eq!(outputs.len(), 2);
    for (member, name, input, warmup) in [
        ("gazp", "ema.3", "a.gazp", 3),
        ("sber", "ema.2", "z.sber", 2),
    ] {
        let output = outputs
            .iter()
            .find(|output| output["member"] == member && output["output"] == name)
            .unwrap();
        assert_eq!(output["dependencies"], json!([input]));
        assert_eq!(output["as_of"], result["as_of"]);
        assert_eq!(output["expected_as_of"], result["expected_as_of"]);
        assert_eq!(
            output["recovery_generation"],
            result["snapshot"]["generation"]
        );
        assert_eq!(output["calculation_readiness"], "ready_from_verified_cut");
        assert_eq!(output["current_readiness"], "not_applicable");
        assert_eq!(output.get("source_delay"), Some(&Value::Null));
        assert_eq!(output["freshness"], "unknown");
        assert_eq!(output["progress"]["required_bars"], warmup);
        assert_eq!(
            output["progress"]["verified_bars"],
            if recovered { 4 } else { 3 }
        );
        if recovered {
            assert_eq!(output["reconstruction_readiness"], "ready");
            assert_eq!(output["coverage_gaps"], json!([]));
        } else {
            assert_eq!(output["reconstruction_readiness"], "missing");
            assert_eq!(
                output["coverage_gaps"],
                json!([{"input": input, "count": 1}])
            );
        }
    }
}

fn check_calls(fixture: &Fixture) {
    let calls = fixture.calls.lock().unwrap();
    let first_history = calls
        .iter()
        .position(|path| path.contains("/candles.json?"))
        .unwrap();
    let metadata = &calls[..first_history];
    assert_eq!(metadata.len(), 2, "{calls:?}");
    assert!(metadata
        .iter()
        .any(|path| path.contains("/securities/SBER")));
    assert!(metadata
        .iter()
        .any(|path| path.contains("/securities/GAZP")));
    let mut ranges = BTreeSet::new();
    for path in &calls[first_history..] {
        assert!(path.contains("/candles.json?"), "{calls:?}");
        let symbol = if path.contains("/securities/SBER/") {
            "SBER"
        } else if path.contains("/securities/GAZP/") {
            "GAZP"
        } else {
            panic!("unexpected history request: {path}");
        };
        let window = if path.contains("from=2026-12-01&till=2026-12-03") {
            "initial"
        } else if path.contains("from=2026-12-03&till=2026-12-04") {
            "tail"
        } else {
            panic!("unexpected history window: {path}");
        };
        ranges.insert((symbol, window));
    }
    assert_eq!(
        ranges,
        BTreeSet::from([
            ("SBER", "initial"),
            ("GAZP", "initial"),
            ("SBER", "tail"),
            ("GAZP", "tail"),
        ])
    );
}

#[test]
fn recovers_both_emas_independent_of_binding_order() {
    let mut snapshots = Vec::new();
    for bindings in [
        ["z.sber=SBER", "a.gazp=GAZP"],
        ["a.gazp=GAZP", "z.sber=SBER"],
    ] {
        let fixture = Fixture::default();
        let result = run(&fixture, options(&bindings, SESSIONS, "2026-12-03")).unwrap();
        check_envelope(&result, "OVERLAP_ONLY");
        check_calls(&fixture);
        let snapshot = &result["snapshot"];
        // The graph uses terminal_application::Ema's SMA seed, in scale-4 integers.
        near(output(snapshot, "sber", "ema.2"), 350_000.0);
        near(output(snapshot, "gazp", "ema.3"), 1_200_000.0);
        snapshots.push(snapshot.clone());
    }
    assert_eq!(snapshots[0], snapshots[1]);
}

#[test]
fn missing_one_tail_never_publishes_a_partial_group() {
    let fixture = Fixture {
        tail: Tail::Missing,
        ..Fixture::default()
    };
    let result = run(
        &fixture,
        options(&["a.gazp=GAZP", "z.sber=SBER"], SESSIONS, "2026-12-03"),
    )
    .unwrap();
    check_envelope(&result, "DEGRADED");
    assert!(result["reason"].as_str().is_some_and(|s| !s.is_empty()));
    check_calls(&fixture);
    let snapshot = &result["snapshot"];
    near(output(snapshot, "sber", "ema.2"), 250_000.0);
    near(output(snapshot, "gazp", "ema.3"), 1_100_000.0);

    let complete = run(
        &Fixture::default(),
        options(&["z.sber=SBER", "a.gazp=GAZP"], SESSIONS, "2026-12-03"),
    )
    .unwrap();
    assert_ne!(snapshot["through"], complete["snapshot"]["through"]);
}

#[test]
fn later_overlap_correction_replays_from_seed_without_repeating_the_other_input() {
    let fixture = Fixture {
        tail: Tail::Correction,
        ..Fixture::default()
    };
    let result = run(
        &fixture,
        options(&["z.sber=SBER", "a.gazp=GAZP"], SESSIONS, "2026-12-03"),
    )
    .unwrap();
    check_envelope(&result, "OVERLAP_ONLY");
    // EMA2: 15, 31 with corrected third close 39, then 37 on 40.
    near(output(&result["snapshot"], "sber", "ema.2"), 370_000.0);
    near(output(&result["snapshot"], "gazp", "ema.3"), 1_200_000.0);
    assert_eq!(result["inputs"][1]["correction_from"], "1796245200");
    assert_eq!(result["snapshot"]["through"], "4");
}

#[test]
fn conflicting_or_unavailable_tail_keeps_last_cut_and_never_ignores_quota() {
    for (tail, reason) in [
        (Tail::Conflict, "ConflictingRevision"),
        (Tail::Quota, "3600"),
        (Tail::Auth, "AuthRequired"),
    ] {
        let fixture = Fixture {
            tail,
            ..Fixture::default()
        };
        let result = run(
            &fixture,
            options(&["z.sber=SBER", "a.gazp=GAZP"], SESSIONS, "2026-12-03"),
        )
        .unwrap();
        check_envelope(&result, "DEGRADED");
        assert!(
            result["reason"].as_str().unwrap().contains(reason),
            "{result}"
        );
        assert_eq!(
            result["history_calls"],
            if matches!(tail, Tail::Conflict) { 8 } else { 7 }
        );
        assert_ne!(result["as_of"], result["expected_as_of"]);
        assert_eq!(result["snapshot"]["through"], "3");
        near(output(&result["snapshot"], "sber", "ema.2"), 250_000.0);
        near(output(&result["snapshot"], "gazp", "ema.3"), 1_100_000.0);
    }
}

#[test]
fn temporary_offline_retries_only_the_unaccepted_page() {
    let fixture = Fixture {
        tail: Tail::OfflineOnce,
        ..Fixture::default()
    };
    let result = run(
        &fixture,
        options(&["z.sber=SBER", "a.gazp=GAZP"], SESSIONS, "2026-12-03"),
    )
    .unwrap();
    check_envelope(&result, "OVERLAP_ONLY");
    assert_eq!(result["history_calls"], 9);
    assert_eq!(result["snapshot"]["through"], "4");
    near(output(&result["snapshot"], "sber", "ema.2"), 350_000.0);
}

#[test]
#[ignore = "requires direct network access to verified public MOEX ISS"]
fn public_group_cut_matches_independent_uninterrupted_reads() {
    let result = execute(
        options(&["z.sber=SBER", "a.gazp=GAZP"], SESSIONS, "2026-12-03"),
        terminal_provider_moex::prepare_daily_tqbr,
    )
    .unwrap();
    check_envelope(&result, "OVERLAP_ONLY");
    assert_eq!(result["as_of"], result["expected_as_of"]);
    assert_eq!(result["snapshot"]["through"], "4");
    for (symbol, period) in [("SBER", 2), ("GAZP", 3)] {
        let history =
            terminal_provider_moex::daily_tqbr(symbol, "2026-12-01", "2026-12-04").unwrap();
        assert_eq!(history.final_bars().count(), history.bars.len());
        assert!(history
            .final_bars()
            .map(|b| b.date.as_str())
            .eq(SESSIONS.split(',')));
        let closes: Vec<_> = history.final_bars().map(|b| b.close).collect();
        let seed = closes[..period].iter().sum::<i64>() as f64 / period as f64;
        let expected = closes[period..].iter().fold(seed, |ema, close| {
            ema + 2.0 * (*close as f64 - ema) / (period + 1) as f64
        });
        near(
            output(
                &result["snapshot"],
                &symbol.to_lowercase(),
                &format!("ema.{period}"),
            ),
            expected,
        );
        println!("{symbol} scale4={closes:?} EMA{period}={expected}");
    }
    println!(
        "calls={} first_ms={} total_ms={} as_of={}",
        result["history_calls"], result["first_cut_ms"], result["elapsed_ms"], result["as_of"]
    );
}

#[test]
fn invalid_bindings_and_short_warmup_fail_before_network() {
    for (bindings, sessions, cut) in [
        (
            vec!["z.sber=SBER", "a.gazp=GAZP", "unknown=SBER"],
            SESSIONS,
            "2026-12-03",
        ),
        (
            vec!["z.sber=SBER", "a.gazp=GAZP"],
            "2026-12-01,2026-12-02,2026-12-03",
            "2026-12-02",
        ),
    ] {
        let fixture = Fixture::default();
        assert!(run(&fixture, options(&bindings, sessions, cut)).is_err());
        assert!(fixture.calls.lock().unwrap().is_empty());
    }
}

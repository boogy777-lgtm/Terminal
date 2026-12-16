use serde_json::{json, Value};
use std::{
    fs,
    process::{Command, Output},
};

fn run(dir: &tempfile::TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terminal-daemon"))
        .current_dir(dir.path())
        .args(args)
        .output()
        .unwrap()
}

fn history(dir: &tempfile::TempDir, closes: &[i64], volume: i64) {
    let bars: Vec<_> = closes
        .iter()
        .enumerate()
        .map(|(i, close)| {
            json!({
                "date": format!("2026-03-{:02}", i + 1), "minute": 0,
                "open": close, "high": close, "low": close, "close": close, "volume": volume
            })
        })
        .collect();
    fs::write(
        dir.path().join("history.json"),
        json!({
            "instrument": "SBER", "series_ref": "moex.tqbr.sber.trades", "calendar": "moex",
            "sources": [{"source": "d1", "bars": bars}]
        })
        .to_string(),
    )
    .unwrap();
}

fn json_output(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn reject(output: Output) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

fn one_step(dir: &tempfile::TempDir, source: &str, step: &str) -> Output {
    run(
        dir,
        &[
            "indicators",
            "--history",
            "history.json",
            "--source",
            source,
            "--step",
            step,
        ],
    )
}

#[test]
fn list_composition_and_warmup() {
    let dir = tempfile::tempdir().unwrap();
    let list = json_output(run(&dir, &["indicators", "--list"]));
    assert_eq!(list, json_output(run(&dir, &["indicators"])));
    assert!(list["indicators"]
        .as_array()
        .unwrap()
        .contains(&json!("ema")));

    history(&dir, &[100_000, 200_000, 300_000, 400_000], 10);
    let command = [
        "indicators",
        "--history",
        "history.json",
        "--source",
        "d1",
        "--step",
        r#"{"name":"ema","period":3}"#,
        "--step",
        r#"{"name":"sma","input":"ema","period":2}"#,
    ];
    let result = json_output(run(&dir, &command));
    assert_eq!(result["algorithm"], "ferrochart-indicators/0.8.0");
    assert_eq!(
        (
            result["instrument"].as_str(),
            result["calendar"].as_str(),
            result["source"].as_str()
        ),
        (Some("SBER"), Some("moex"), Some("d1"))
    );
    assert_eq!(result["gap_policy"], "observed_bars_only");
    assert_eq!(result["bar"], json!({"date": "2026-03-04", "minute": 0}));
    assert_eq!(
        result["outputs"],
        json!([{"name":"sma", "shift":0, "value":25.0}])
    );
    assert_eq!(result["steps"].as_array().unwrap().len(), 2);

    let shifted = json_output(one_step(&dir, "d1", r#"{"name":"ichimoku"}"#));
    let outputs = shifted["outputs"].as_array().unwrap();
    assert!(outputs
        .iter()
        .any(|value| value["name"] == "span_a" && value["shift"] == 26));
    assert!(outputs
        .iter()
        .any(|value| value["name"] == "chikou" && value["shift"] == -26));

    history(&dir, &[100_000, 200_000], 10);
    let warmup = json_output(one_step(&dir, "d1", r#"{"name":"ema","period":3}"#));
    assert_eq!(
        warmup["outputs"],
        json!([{"name":"ema", "shift":0, "value":null}])
    );
}

#[test]
fn rejects_invalid_input_before_writing_json() {
    let dir = tempfile::tempdir().unwrap();
    history(&dir, &[100_000, 200_000, 300_000, 400_000], 10);
    for step in [
        r#"{"name":"ema","unexpected":1}"#,
        r#"{"name":"ema","name":"sma"}"#,
        r#"["ema"]"#,
        r#"{"name":"not-an-indicator"}"#,
        r#"{"name":"ema","period":0}"#,
        r#"{"name":"macd","period":3}"#,
        r#"{"name":"ema","input":"close"}"#,
    ] {
        reject(one_step(&dir, "d1", step));
    }
    let mut too_many = vec!["indicators", "--history", "history.json", "--source", "d1"];
    for _ in 0..9 {
        too_many.extend(["--step", r#"{"name":"ema"}"#]);
    }
    reject(run(&dir, &too_many));
    reject(one_step(&dir, "unknown", r#"{"name":"ema"}"#));
    reject(one_step(&dir, "m1", r#"{"name":"ema"}"#));
    reject(run(
        &dir,
        &["indicators", "--history", "history.json", "--source", "d1"],
    ));
    reject(run(
        &dir,
        &[
            "indicators",
            "--history",
            "missing.json",
            "--source",
            "d1",
            "--step",
            r#"{"name":"ema"}"#,
        ],
    ));
    reject(run(
        &dir,
        &[
            "indicators",
            "--history",
            "history.json",
            "--source",
            "d1",
            "--step",
            r#"{"name":"ema","period":3}"#,
            "--step",
            r#"{"name":"sma","input":"bad","period":2}"#,
        ],
    ));
    history(&dir, &[100_000], -1);
    reject(one_step(&dir, "d1", r#"{"name":"ema"}"#));
    history(&dir, &[], 10);
    reject(one_step(&dir, "d1", r#"{"name":"ema"}"#));
}

#[test]
fn saved_chains_match_inline_and_reject_invalid_documents() {
    let dir = tempfile::tempdir().unwrap();
    history(&dir, &[100_000, 200_000, 300_000, 400_000], 10);
    let saved = [
        "indicators",
        "--history",
        "history.json",
        "--source",
        "d1",
        "--study",
        "study.json",
    ];
    let definition = json!({
        "algorithm": "ferrochart-indicators/0.8.0",
        "steps": [
            {"name":"ema", "period":3},
            {"name":"sma", "input":"ema", "period":2}
        ]
    });
    let inline = [
        "indicators",
        "--history",
        "history.json",
        "--source",
        "d1",
        "--step",
        r#"{"name":"ema","period":3}"#,
        "--step",
        r#"{"name":"sma","input":"ema","period":2}"#,
    ];
    let path = dir.path().join("study.json");
    fs::write(&path, definition.to_string()).unwrap();
    assert_eq!(
        json_output(run(&dir, &saved)),
        json_output(run(&dir, &inline))
    );
    // This is the canonical document emitted by the Android inspector codec.
    let android = r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"boll","period":20},{"name":"sma","input":"mid","period":3}]}"#;
    fs::write(&path, android).unwrap();
    let selected_output = [
        "indicators",
        "--history",
        "history.json",
        "--source",
        "d1",
        "--step",
        r#"{"name":"boll","period":20}"#,
        "--step",
        r#"{"name":"sma","input":"mid","period":3}"#,
    ];
    assert_eq!(
        json_output(run(&dir, &saved)),
        json_output(run(&dir, &selected_output))
    );
    fs::write(&path, definition.to_string()).unwrap();
    reject(run(
        &dir,
        &["indicators", "--list", "--study", "study.json"],
    ));
    reject(run(&dir, &["indicators", "--study", "study.json"]));
    reject(run(
        &dir,
        &[
            "indicators",
            "--history",
            "history.json",
            "--source",
            "d1",
            "--study",
            "study.json",
            "--step",
            r#"{"name":"ema"}"#,
        ],
    ));

    for text in [
        r#"{"algorithm":"ferrochart-indicators/0.7.0","steps":[{"name":"ema"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[["ema"]]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema","name":"sma"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema","extra":1}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"}],"extra":1}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0"}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"}]}{}"#,
        r#"["ferrochart-indicators/0.8.0",[{"name":"ema"}]]"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema","period":0}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"},{"name":"sma","input":"bad"}]}"#,
        r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"ema"},{"name":"obv","input":"ema"}]}"#,
    ] {
        fs::write(&path, text).unwrap();
        reject(run(&dir, &saved));
    }
    let too_many = json!({
        "algorithm": "ferrochart-indicators/0.8.0",
        "steps": vec![json!({"name":"ema"}); 9]
    });
    fs::write(&path, too_many.to_string()).unwrap();
    reject(run(&dir, &saved));

    let mut exact = definition.to_string();
    exact.push_str(&" ".repeat(64 * 1024 - exact.len()));
    fs::write(&path, &exact).unwrap();
    assert!(run(&dir, &saved).status.success());
    exact.push(' ');
    fs::write(&path, exact).unwrap();
    reject(run(&dir, &saved));
    fs::remove_file(&path).unwrap();
    reject(run(&dir, &saved));
}

#[test]
fn positioning_rejects_bad_studies_before_network() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("study.json");
    let prefix = [
        "positioning",
        "--family",
        "Si",
        "--max-age-seconds",
        "3600",
        "--from",
        "2026-03-01",
        "--till",
        "2026-03-02",
    ];
    for (steps, expected) in [
        (json!([{"name":"unknown"}]), "unknown indicator"),
        (json!([{"name":"vwap"}]), "needs volume"),
        (
            json!([{"name":"ema"},{"name":"sma","input":"bad"}]),
            "unknown indicator output",
        ),
        (json!([{"name":"ema","period":0}]), "invalid period"),
    ] {
        fs::write(
            &path,
            json!({
                "algorithm": "ferrochart-indicators/0.8.0", "steps": steps
            })
            .to_string(),
        )
        .unwrap();
        let mut args = prefix.to_vec();
        args.extend(["--study", "study.json"]);
        let output = run(&dir, &args);
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
        reject(output);
    }
    let mut args = prefix.to_vec();
    args.extend(["--step", r#"{"name":"vwap"}"#]);
    let output = run(&dir, &args);
    assert!(String::from_utf8_lossy(&output.stderr).contains("needs volume"));
    reject(output);
    fs::write(&path, r#"{"algorithm":"old","steps":[{"name":"ema"}]}"#).unwrap();
    let mut args = prefix.to_vec();
    args.extend(["--study", "study.json"]);
    let output = run(&dir, &args);
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported study algorithm"));
    reject(output);
    reject(run(
        &dir,
        &[
            "positioning",
            "--family",
            "Si",
            "--max-age-seconds",
            "3600",
            "--study",
            "study.json",
        ],
    ));
    let mut args = prefix.to_vec();
    args.extend(["--study", "study.json", "--step", r#"{"name":"ema"}"#]);
    reject(run(&dir, &args));
}

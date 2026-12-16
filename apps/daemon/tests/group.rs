//! Persistent group commands are exercised through independent daemon processes.
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const SEED: &[u8] = include_bytes!("../../../instances/graphs/group.json");

struct Harness {
    _dir: tempfile::TempDir,
    seed: PathBuf,
    store: PathBuf,
    candidate: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed.json");
        let store = dir.path().join("group.sqlite");
        let candidate = dir.path().join("candidate.json");
        fs::write(&seed, SEED).unwrap();
        fs::write(
            &candidate,
            serde_json::to_vec(&candidate_document()).unwrap(),
        )
        .unwrap();
        Self {
            _dir: dir,
            seed,
            store,
            candidate,
        }
    }

    fn run(&self, seed: &Path, symbol: &str, allow_linear: bool, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_terminal-daemon"));
        command
            .arg("group")
            .arg("--config")
            .arg(seed)
            .arg("--store")
            .arg(&self.store)
            .args([
                "--namespace",
                "demo",
                "--owner",
                "desk",
                "--symbol",
                symbol,
                "--series",
                "demo.sber.daily",
                "--calendar",
                "moex",
            ])
            .stdin(Stdio::null());
        if allow_linear {
            command.arg("--allow-linear");
        }
        command.args(args).output().expect("launch group command")
    }

    fn success(&self, args: &[&str]) -> Value {
        let output = self.run(&self.seed, "SBER", true, args);
        assert!(
            output.status.success(),
            "group command {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).expect("one JSON result");
        check_result(&result);
        result
    }

    fn reject(&self, seed: &Path, symbol: &str, allow_linear: bool, args: &[&str]) {
        let output = self.run(seed, symbol, allow_linear, args);
        assert!(!output.status.success(), "unexpected success: {args:?}");
        assert!(output.stdout.is_empty(), "failure leaked partial JSON");
        assert!(!String::from_utf8_lossy(&output.stderr).trim().is_empty());
    }

    fn close(&self, sequence: u64, value: i64) -> Value {
        self.success(&[
            "close",
            "--sequence",
            &sequence.to_string(),
            "--time",
            &(sequence * 100).to_string(),
            "--revision",
            "1",
            "--value",
            &value.to_string(),
        ])
    }
}

fn candidate_document() -> Value {
    let mut doc: Value = serde_json::from_slice(SEED).unwrap();
    doc["generation"] = json!("2");
    let config = &mut doc["configuration"];
    let template = &mut config["templates"][0];
    template["version"] = json!("2.0.0");
    template["config"]["operations"][1]["value"]["params"] = json!({"ratios": [0.25]});
    let pin = terminal_config::content_hash(template).unwrap();
    config["lockfile"]["templates"] = json!({"analysis.base@2.0.0": pin});
    for instance in config["instances"].as_array_mut().unwrap() {
        instance["template"] = json!("analysis.base@2.0.0");
        instance["revision"] = json!(2);
    }
    config["instances"][0]["config"]["regions"]
        .as_object_mut()
        .unwrap()
        .remove("fibonacci");
    doc["configuration"]["instances"][1]["model_refs"] = json!(["fair@8.0.0"]);
    doc["models"][0]["reference"] = json!("fair@8.0.0");
    doc["models"][0]["input_contract"]["features"][0]["producer"]["ratio_bits"] =
        json!(0.25_f64.to_bits().to_string());
    let hash = terminal_config::content_hash(&doc["models"][0]).unwrap();
    doc["configuration"]["lockfile"]["models"] = json!({"fair@8.0.0": hash});
    doc
}

fn check_members(members: &Value) -> usize {
    let members = members.as_array().expect("members array");
    assert!(!members.is_empty());
    members
        .iter()
        .map(|member| {
            for key in ["id", "series", "semantic_hash"] {
                assert!(member[key].as_str().is_some_and(|s| !s.is_empty()), "{key}");
            }
            assert!(member["models"].as_array().is_some());
            member["outputs"].as_array().expect("member outputs").len()
        })
        .sum()
}

fn check_result(result: &Value) {
    assert_eq!(result["schema"], "terminal.group.result.v1");
    for key in ["generation", "plan_hash"] {
        assert!(result[key].as_str().is_some_and(|s| !s.is_empty()), "{key}");
    }
    assert!(result["through"].is_null() || result["through"].as_str().is_some());
    assert!(result["warmup_events"].as_u64().is_some());
    let count = check_members(&result["members"]);
    let values = result["values"].as_array().expect("active values");
    assert_eq!(values.len(), count);
    assert!(values
        .iter()
        .all(|v| v.is_null() || v.as_f64().is_some_and(f64::is_finite)));
    if !result["activation"].is_null() {
        let receipt = &result["activation"];
        for key in ["previous", "generation", "plan_hash"] {
            assert!(receipt[key].as_str().is_some(), "activation {key}");
        }
        assert!(receipt["through"].is_null() || receipt["through"].as_str().is_some());
    }
}

fn output(result: &Value, id: &str, name: &str) -> f64 {
    let mut offset = 0;
    for member in result["members"].as_array().unwrap() {
        let outputs = member["outputs"].as_array().unwrap();
        if member["id"] == id {
            let index = outputs
                .iter()
                .position(|v| v == name)
                .expect("named output");
            return result["values"][offset + index]
                .as_f64()
                .expect("ready output");
        }
        offset += outputs.len();
    }
    panic!("missing member {id}");
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-8, "{actual} != {expected}");
}

#[test]
fn persistent_group_preview_activate_and_rollback_are_atomic() {
    let h = Harness::new();
    h.reject(&h.seed, "SBER", false, &["status"]);
    assert!(
        !h.store.exists(),
        "missing capability must fail before store creation"
    );

    let empty = h.success(&["status"]);
    assert_eq!(empty["generation"], "1");
    assert!(empty["through"].is_null());
    assert!(empty["activation"].is_null());
    assert!(empty["preparation"].is_null());
    for (sequence, value) in [(1, 12000), (2, 14000), (3, 16000), (4, 18000)] {
        h.close(sequence, value);
    }
    let before = h.success(&["status"]);
    assert_eq!(before["through"], "4");
    near(output(&before, "leader", "fib.fibonacci.0"), 14000.0);
    near(output(&before, "follower", "context.peer"), 14000.0);
    near(output(&before, "follower", "estimate"), 15501.0);

    let path = h.candidate.to_str().unwrap();
    let preview = h.success(&["preview", "--expected", "1", "--candidate", path]);
    let staged = &preview["preparation"];
    assert_eq!(staged["generation"], "2");
    assert!(staged["plan_hash"].as_str().is_some());
    assert_eq!(staged["through"], "4");
    for key in ["warmup_events", "remaining", "allocated_bytes"] {
        assert!(staged[key].as_u64().is_some(), "preparation {key}");
    }
    assert_eq!(
        check_members(&staged["members"]),
        check_members(&before["members"])
    );
    assert!(
        staged.get("values").is_none(),
        "preview leaked staged values"
    );
    assert_eq!(preview["members"], before["members"]);
    assert_eq!(preview["values"], before["values"]);
    assert_eq!(h.success(&["status"]), before, "preview persisted a change");

    let activated = h.success(&["activate", "--expected", "1", "--candidate", path]);
    assert_eq!(activated["generation"], "2");
    assert_eq!(activated["through"], "4");
    assert_eq!(activated["plan_hash"], staged["plan_hash"]);
    assert_eq!(activated["members"], staged["members"]);
    assert!(activated["preparation"].is_null());
    assert_eq!(activated["activation"]["previous"], "1");
    assert_eq!(activated["activation"]["generation"], "2");
    assert_eq!(activated["activation"]["through"], "4");
    assert_eq!(activated["activation"]["plan_hash"], activated["plan_hash"]);
    near(output(&activated, "leader", "fib.fibonacci.0"), 15000.0);
    near(output(&activated, "follower", "context.peer"), 15000.0);
    near(output(&activated, "follower", "estimate"), 15751.0);
    assert_eq!(h.success(&["status"]), activated);

    h.reject(
        &h.seed,
        "SBER",
        true,
        &["activate", "--expected", "1", "--candidate", path],
    );
    assert_eq!(h.success(&["status"]), activated, "stale CAS changed state");
    let fifth = h.close(5, 20000);
    assert_eq!(fifth["generation"], "2");
    assert_eq!(fifth["through"], "5");
    near(output(&fifth, "follower", "estimate"), 17251.0);

    let rolled_back = h.success(&["rollback", "--expected", "2"]);
    assert_eq!(rolled_back["generation"], "3");
    assert_eq!(rolled_back["through"], "5");
    assert_eq!(rolled_back["plan_hash"], before["plan_hash"]);
    assert_eq!(rolled_back["activation"]["previous"], "2");
    assert_eq!(rolled_back["activation"]["generation"], "3");
    assert_eq!(rolled_back["activation"]["through"], "5");
    assert_eq!(
        rolled_back["activation"]["plan_hash"],
        rolled_back["plan_hash"]
    );
    near(output(&rolled_back, "leader", "fib.fibonacci.0"), 14000.0);
    near(output(&rolled_back, "follower", "context.peer"), 14000.0);
    near(output(&rolled_back, "follower", "estimate"), 17001.0);
    assert_eq!(h.success(&["status"]), rolled_back);

    h.reject(&h.seed, "GAZP", true, &["status"]);
    let bad_seed = h.seed.with_file_name("other-seed.json");
    let mut changed_seed: Value = serde_json::from_slice(SEED).unwrap();
    changed_seed["configuration"]["instances"][0]["ui_revision"] = json!(9);
    fs::write(&bad_seed, serde_json::to_vec(&changed_seed).unwrap()).unwrap();
    h.reject(&bad_seed, "SBER", true, &["status"]);
    assert_eq!(h.success(&["status"]), rolled_back);
}

//! RISK-03 / CFG-10: each CLI invocation reacquires the actual SQLite owner.
use serde_json::{json, Value};
use std::{
    collections::hash_map::RandomState,
    fs,
    hash::BuildHasher,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_analytics::risk::{Assessment, Money, Portfolio, RiskPolicy};
use terminal_application::journal::{Journal, JournalError, Record};
use terminal_runtime::risk::{
    Book, Capability, Context, PolicyVersion, Proposal, Revisions, TOOL_ID,
};
use terminal_storage::memory::MemoryJournal;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn owner_review_is_bound_to_the_actual_diff_and_receipts_survive_process_exit() {
    let path = std::env::temp_dir().join(format!(
        "terminal-risk-{:016x}",
        RandomState::new().hash_one("policy")
    ));
    fs::create_dir(&path).unwrap();
    let root = Scratch(path);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut host = json!({
        "snapshot":"account-1", "config":3,"instrument":"RFUD:SiZ6","allow_evaluation":true,
        "portfolio":{"as_of":now, "currency":"RUB","contracts":-3,"price_minor":101,
                     "multiplier":5,"equity_minor":3000},
        "policy":{"revision":7,"max_age_seconds":900,"currency":"RUB",
                  "max_gross_minor":1010,"max_equity_bps":3367}
    });
    let mut proposal = json!({
        "tool_id":"risk.evaluate","unit":"contracts","change_contracts":1,
        "expected":{"snapshot":"account-1","config":3,"policy":7},
        "deadline":now+900,"key":"case-1"
    });
    let write = |name, value: &Value| fs::write(root.0.join(name), value.to_string()).unwrap();
    write("context.json", &host);
    write("request.json", &proposal);
    let cli = |command: &str, args: &[&str], error: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_terminal-daemon"))
            .current_dir(&root.0)
            .arg(command)
            .args(["--store", "owner.db", "--context", "context.json"])
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.success(), error.is_empty(), "{stderr}");
        if error.is_empty() {
            serde_json::from_slice(&out.stdout).unwrap()
        } else {
            assert!(stderr.contains(error), "{stderr}");
            assert!(out.stdout.is_empty());
            Value::Null
        }
    };
    let evaluate = |error| cli("risk", &["--proposal", "request.json"], error);
    let activate = |error| cli("risk-policy", &["--approve", "review.json"], error);
    let review = cli("risk-policy", &[], "");
    assert!(review["before"].is_null());
    write("review.json", &review);
    evaluate("not activated");
    cli(
        "risk-policy",
        &["--namespace", "other", "--approve", "review.json"],
        "differs",
    );
    host["policy"]["max_gross_minor"] = json!(9999);
    write("context.json", &host);
    activate("differs");
    host["policy"]["max_gross_minor"] = json!(1010);
    write("context.json", &host);
    assert_eq!(activate("")["activated"], review["after"]);
    activate("StaleRevision");
    proposal["tool_id"] = json!("config_activate");
    write("request.json", &proposal);
    evaluate("UnknownTool");
    proposal["tool_id"] = json!("risk.evaluate");
    write("request.json", &proposal);
    let first = evaluate("");
    assert_eq!(first["assessment"]["status"], "WITHIN_LIMIT");
    assert_eq!(first["replayed"], false);
    let repeat = evaluate("");
    assert_eq!(repeat["replayed"], true);
    assert_eq!(repeat["result_id"], first["result_id"]);
    assert_eq!(repeat["evaluated_at"], first["evaluated_at"]);
    host["allow_evaluation"] = json!(false);
    write("context.json", &host);
    evaluate("Forbidden");
    host["allow_evaluation"] = json!(true);
    host["portfolio"]["contracts"] = json!(-5);
    write("context.json", &host);
    evaluate("KeyConflict");
    host["portfolio"]["contracts"] = json!(-3);
    host["policy"]["max_gross_minor"] = json!(1000);
    write("context.json", &host);
    evaluate("StaleRevision");
    host["policy"]["revision"] = json!(8);
    write("context.json", &host);
    let changed = cli("risk-policy", &[], "");
    assert_eq!(changed["before"], review["after"]);
    write("review.json", &changed);
    activate("");
    evaluate("StaleRevision");
    proposal["expected"]["policy"] = json!(8);
    write("request.json", &proposal);
    evaluate("KeyConflict");
    proposal["key"] = json!("case-2");
    write("request.json", &proposal);
    assert_eq!(evaluate("")["assessment"]["status"], "EXCEEDS_LIMIT");
    cli(
        "risk",
        &["--namespace", "other", "--proposal", "request.json"],
        "not activated",
    );
}

#[derive(Default)]
struct Fallible {
    inner: MemoryJournal,
    fail: AtomicBool,
    corrupt: AtomicBool,
}

impl Journal for Fallible {
    fn append(&self, stream: &str, records: &[Record]) -> Result<(), JournalError> {
        if self.fail.swap(false, Ordering::SeqCst) {
            return Err(JournalError::QueueFull);
        }
        self.inner.append(stream, records)
    }

    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>, JournalError> {
        let mut records = self.inner.read(stream, after, limit)?;
        if self.corrupt.load(Ordering::SeqCst) {
            if let Some(record) = records.iter_mut().find(|r| r.sequence == 2) {
                let mut value: Value = serde_json::from_slice(&record.payload).unwrap();
                value["Evaluated"]["result_id"] = json!("forged");
                record.payload = serde_json::to_vec(&value).unwrap();
            }
        }
        Ok(records)
    }

    fn cursor(&self, stream: &str) -> Result<u64, JournalError> {
        self.inner.cursor(stream)
    }
}

#[test]
fn failed_writes_never_activate_or_reserve_a_key_and_recovery_checks_the_answer() {
    let store = Fallible::default();
    let mut owner = Book::open(&store, "desk", "Si").unwrap();
    let version = PolicyVersion {
        config: 1,
        policy: RiskPolicy {
            revision: 1,
            max_age_seconds: 30,
            max_equity_bps: 100,
            max_gross: Money {
                currency: *b"RUB",
                minor: 100,
            },
            min_available_margin: None,
        },
    };
    let mut invalid = version.clone();
    invalid.policy.max_gross.minor = -1;
    assert!(owner.config_diff(invalid).is_err());
    let empty = Portfolio {
        instrument: "Si".into(),
        contracts: None,
        price: None,
        multiplier: None,
        equity: None,
        available_margin: None,
    };
    let request = Proposal {
        tool_id: TOOL_ID.into(),
        unit: "contracts".into(),
        change_contracts: 1,
        expected: Revisions {
            snapshot: "s1".into(),
            config: 1,
            policy: 1,
        },
        key: "missing".into(),
        deadline: 150,
    };
    let context = |now| Context {
        revisions: &request.expected,
        portfolio: &empty,
        policy: &version.policy,
        capability: Capability::EvaluateRisk,
        now,
    };
    let candidate = || version.clone();
    let change = owner.config_diff(candidate()).unwrap();
    store.fail.store(true, Ordering::SeqCst);
    assert!(owner.activate(change, 100).is_err());
    assert!(owner.dispatch(&request, context(101)).is_err());
    let change = owner.config_diff(candidate()).unwrap();
    let outdated = owner.config_diff(candidate()).unwrap();
    owner.activate(change, 100).unwrap();
    assert!(owner.activate(outdated, 101).is_err());
    store.fail.store(true, Ordering::SeqCst);
    assert!(owner.dispatch(&request, context(101)).is_err());
    let saved = owner.dispatch(&request, context(102)).unwrap();
    assert!(!saved.replayed);
    assert!(matches!(saved.assessment, Assessment::Unknown(_)));
    let mut reopened = Book::open(&store, "desk", "Si").unwrap();
    let replay = reopened.dispatch(&request, context(140)).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.evaluated_at, 102);
    assert!(reopened.dispatch(&request, context(151)).is_err());
    store.corrupt.store(true, Ordering::SeqCst);
    assert!(Book::open(&store, "desk", "Si").is_err());
}

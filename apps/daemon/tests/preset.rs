use serde_json::{json, Value};
use std::{
    collections::hash_map::RandomState,
    fs,
    hash::BuildHasher,
    path::PathBuf,
    process::{Command, Output},
};
use terminal_application::snapshot::Quality;
use terminal_domain::multiscale::MAX_INPUT_BARS;

const PRESET: &str = "user.multiscale.v1@1.0.0";
const EMA: &str = "region.ema_stack@1.0.0";
const FORWARD: &[&str] = &[
    "preset",
    "--config",
    "instance.json",
    "--config",
    "library.json",
    "--instance",
    "main",
];
const REVERSE: &[&str] = &[
    "preset",
    "--config",
    "library.json",
    "--config",
    "instance.json",
    "--instance",
    "main",
];

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let suffix = RandomState::new().hash_one("terminal-preset");
        let path = std::env::temp_dir().join(format!(
            "terminal-preset-{}-{suffix:016x}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn put(&self, name: &str, data: impl AsRef<[u8]>) {
        fs::write(self.0.join(name), data).unwrap();
    }

    fn daemon(&self, args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>) -> Output {
        Command::new(env!("CARGO_BIN_EXE_terminal-daemon"))
            .current_dir(&self.0)
            .env_remove("TERMINAL_READ_TOKEN")
            .args(args)
            .output()
            .unwrap()
    }

    fn split_config(&self) -> Value {
        let mut library: Value =
            serde_json::from_str(include_str!("../../../instances/default.json")).unwrap();
        let mut instances = std::mem::replace(&mut library["instances"], json!([]));
        instances[0]["config"] = json!({"timeframes": ["d1"]});
        let instance = json!({
            "schema_version": "tit/v1", "templates": [], "instances": instances,
            "lockfile": {"templates": {}, "definitions": {}}
        });
        self.put("library.json", library.to_string());
        self.put("instance.json", instance.to_string());
        instance
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn success(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn reject(output: Output, needle: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(needle), "expected {needle:?}, got {error:?}");
}

fn history() -> Value {
    let bars = (1..=12)
        .map(|day| {
            json!({
                "date": format!("2026-03-{day:02}"), "minute": 0,
                "open": 12345, "high": 12345, "low": 12345, "close": 12345, "volume": 10
            })
        })
        .collect::<Vec<_>>();
    json!({
        "instrument": "SBER", "series_ref": "moex.tqbr.sber.trades", "calendar": "moex",
        "sources": [{"source": "d1", "bars": bars}]
    })
}

fn replay(scratch: &Scratch) -> Output {
    scratch.daemon(FORWARD.iter().copied().chain(["--history", "history.json"]))
}

#[test]
fn packaged_bundled_and_user_templates_replay_via_preset_cli() {
    let scratch = Scratch::new();
    let mut bundled: Value =
        serde_json::from_str(include_str!("../../../instances/examples.json")).unwrap();
    let mut instance = bundled["instances"].as_array_mut().unwrap().remove(0);
    bundled["instances"] = json!([]);
    instance["config"] = json!({"timeframes": ["d1"]});
    let user_template = bundled["templates"].as_array_mut().unwrap().pop().unwrap();
    let user_pin = bundled["lockfile"]["templates"]
        .as_object_mut()
        .unwrap()
        .remove(PRESET)
        .unwrap();
    let user = json!({
        "schema_version": "tit/v1", "templates": [user_template], "instances": [],
        "lockfile": {"templates": {PRESET: user_pin}, "definitions": {}}
    });
    let instances = json!({
        "schema_version": "tit/v1", "templates": [], "instances": [instance],
        "lockfile": {"templates": {}, "definitions": {}}
    });
    scratch.put("bundled.json", bundled.to_string());
    scratch.put("user.json", user.to_string());
    scratch.put("instance.json", instances.to_string());
    scratch.put("history.json", history().to_string());
    let common = ["--instance", "sber.full", "--history", "history.json"];
    let packaged = [
        "preset",
        "--package",
        "bundled.json",
        "--package",
        "user.json",
        "--config",
        "instance.json",
    ];
    let legacy = [
        "preset",
        "--config",
        "bundled.json",
        "--config",
        "user.json",
        "--config",
        "instance.json",
    ];
    let output: Value = serde_json::from_slice(&success(
        scratch.daemon(packaged.iter().copied().chain(common)),
    ))
    .unwrap();
    let expected: Value = serde_json::from_slice(&success(
        scratch.daemon(legacy.iter().copied().chain(common)),
    ))
    .unwrap();
    assert_eq!(output, expected);
    assert_eq!(output["matrix"]["frames"][0]["timeframe"], "d1");
    assert_eq!(output["matrix"]["frames"][0]["bars"], 12);

    reject(
        scratch.daemon([
            "preset",
            "--package",
            "user.json",
            "--package",
            "bundled.json",
            "--config",
            "instance.json",
            "--instance",
            "sber.full",
        ]),
        "unknown template",
    );
    reject(
        scratch.daemon([
            "preset",
            "--package",
            "bundled.json",
            "--package",
            "bundled.json",
            "--config",
            "instance.json",
            "--instance",
            "sber.full",
        ]),
        "duplicate declaration",
    );
    reject(
        scratch.daemon([
            "preset",
            "--package",
            "bundled.json",
            "--config",
            "bundled.json",
            "--instance",
            "sber.full",
        ]),
        "instance documents cannot declare templates",
    );
    let mut too_many = vec![
        "preset",
        "--config",
        "instance.json",
        "--instance",
        "sber.full",
    ];
    for _ in 0..32 {
        too_many.extend(["--package", "bundled.json"]);
    }
    reject(scratch.daemon(too_many), "at most 32");

    scratch.put("bundled.json", format!("{bundled}{}", " ".repeat(600_000)));
    scratch.put("user.json", format!("{user}{}", " ".repeat(600_000)));
    reject(
        scratch.daemon(packaged.iter().copied().chain(common)),
        "exceed 1 MiB",
    );
}

#[test]
fn monthly_warmup_requires_a_compatible_strictly_earlier_seed() {
    let scratch = Scratch::new();
    let mut instance = scratch.split_config();
    let series = "fixture.ydex.monthly.v1";
    instance["instances"][0]["instrument"] = json!("YDEX");
    instance["instances"][0]["series_ref"] = json!(series);
    instance["instances"][0]["calendar"] = json!("synthetic");
    instance["instances"][0]["config"]["timeframes"] = json!(["mo1"]);
    scratch.put("instance.json", instance.to_string());
    let monthly = |start: usize, end: usize| {
        let rows: Vec<_> = (start..end)
            .map(|i| {
                let price = 100_000 + i * 100;
                json!({"date":format!("{:04}-{:02}-01", 2005 + i/12, 1 + i%12),
                "minute":0,"open":price,"high":price,"low":price,"close":price,"volume":1})
            })
            .collect();
        json!({"instrument":"YDEX","calendar":"synthetic","series_ref":series,
               "sources":[{"source":"mo1","bars":rows}]})
    };
    let seeded = || {
        scratch.daemon(FORWARD.iter().copied().chain([
            "--history",
            "history.json",
            "--seed",
            "seed.json",
        ]))
    };
    let frame = |out| {
        let result: Value = serde_json::from_slice(&success(out)).unwrap();
        result["matrix"]["frames"][0].clone()
    };
    scratch.put("history.json", monthly(150, 210).to_string());
    let cold = frame(replay(&scratch));
    assert_eq!(cold["status"], "WARMING_UP");
    assert_eq!(cold["remaining"], json!([0, 0, 0, 40, 140]));
    assert!(cold["ema"][4].is_null());
    scratch.put("seed.json", monthly(11, 150).to_string());
    let partial = frame(seeded());
    assert_eq!(partial["remaining"][4], 1);
    assert!(partial["ema"][4].is_null());
    scratch.put("seed.json", monthly(0, 150).to_string());
    let ready = frame(seeded());
    assert_eq!(ready["status"], "READY");
    assert_eq!(ready["bars"], 210);
    // Arithmetic progression: the arithmetic mean at 200 is 109950.
    // EMA of the next ten closes continues with the same slope.
    assert_eq!(ready["ema"][4], 110_950.0);
    scratch.put("history.json", monthly(0, 210).to_string());
    assert_eq!(ready, frame(replay(&scratch)));
    reject(seeded(), "TimestampsNotAscending");
    scratch.put("history.json", monthly(150, 210).to_string());
    for key in ["instrument", "series_ref", "calendar"] {
        let mut foreign = monthly(0, 150);
        foreign[key] = json!("different");
        scratch.put("seed.json", foreign.to_string());
        reject(seeded(), "seed binding mismatch");
    }
    let mut duplicates = monthly(150, 210);
    duplicates["sources"][0]["bars"][1]["date"] = json!("2017-07-02");
    scratch.put("history.json", duplicates.to_string());
    reject(replay(&scratch), "TimestampsNotAscending");
    scratch.put("history.json", monthly(0, 0).to_string());
    let empty = frame(replay(&scratch));
    assert_eq!(empty["status"], "MISSING");
    assert_eq!(empty["remaining"], json!([9, 21, 50, 100, 200]));
    assert_eq!(empty["ema"], json!([null, null, null, null, null]));
}

#[test]
fn inspect_and_daily_replay_share_one_pinned_config_without_a_store() {
    let scratch = Scratch::new();
    scratch.split_config();
    let forward = success(scratch.daemon(FORWARD));
    assert_eq!(forward, success(scratch.daemon(REVERSE)));
    let inspected: Value = serde_json::from_slice(&forward).unwrap();
    assert!(inspected["matrix"].is_null());
    let config = &inspected["config"];
    assert_eq!(config["id"], "main");
    assert_eq!(config["frames"], json!(["d1"]));
    assert_eq!(config["periods"], json!([9, 21, 50, 100, 200]));
    assert_eq!(
        config["provenance"]["/regions/ema/params/periods"],
        json!({"source": "template", "reference": PRESET})
    );
    assert_eq!(
        config["lockfile"]["templates"][PRESET],
        "fnv1a128:aad421cfff5ae501ef33ae20a9aa86c7"
    );
    assert_eq!(
        config["lockfile"]["definitions"][EMA],
        "fnv1a128:f987dfb675e5d0fa2e0bedde74349d38"
    );

    scratch.put("history.json", history().to_string());
    let replayed: Value = serde_json::from_slice(&success(replay(&scratch))).unwrap();
    assert_eq!(&replayed["config"], config);
    let matrix = &replayed["matrix"];
    assert_eq!(matrix["periods"], config["periods"]);
    assert_eq!(matrix["frames"].as_array().unwrap().len(), 1);
    assert_eq!(matrix["frames"][0]["timeframe"], "d1");
    assert_eq!(matrix["frames"][0]["bars"], 12);
    assert_eq!(
        matrix["frames"][0]["ema"],
        json!([12345.0, null, null, null, null])
    );
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 3);
}

#[test]
fn conflicts_bad_schema_and_config_limits_fail_before_replay() {
    let scratch = Scratch::new();
    let mut instance = scratch.split_config();
    instance["lockfile"]["templates"][PRESET] = json!("fnv1a128:00000000000000000000000000000000");
    scratch.put("instance.json", instance.to_string());
    for args in [FORWARD, REVERSE] {
        reject(scratch.daemon(args), "conflicting pin");
    }
    instance["schema_version"] = json!("tit/v2");
    scratch.put("instance.json", instance.to_string());
    reject(scratch.daemon(FORWARD), "explicit migration required");

    let instance = scratch.split_config();
    let pad = " ".repeat(600 * 1024);
    let library = fs::read_to_string(scratch.0.join("library.json")).unwrap();
    scratch.put("library.json", library + &pad);
    scratch.put("instance.json", instance.to_string() + &pad);
    reject(scratch.daemon(FORWARD), "exceed 1 MiB in total");
    let args = ["preset", "--instance", "main"]
        .into_iter()
        .chain((0..33).flat_map(|_| ["--config", "absent.json"]));
    reject(scratch.daemon(args), "at most 32 configuration documents");
}

#[test]
fn normalized_history_rejects_bad_shapes_duplicates_and_bounds() {
    let scratch = Scratch::new();
    scratch.split_config();
    let history = history();
    let good = history.to_string();
    for (input, message) in [
        ("[]".to_owned(), "expected a JSON object"),
        (
            good.replace(r#""source":"d1""#, r#""source":"d1","source":"d1""#),
            "duplicate field",
        ),
        (
            good.replace(r#""minute":0"#, r#""minute":0,"minute":0"#),
            "duplicate field",
        ),
        (
            good.replace(r#""instrument":"SBER""#, r#""unknown":"SBER""#),
            "unknown field",
        ),
        (good.replace("SBER", "YDEX"), "history binding mismatch"),
    ] {
        scratch.put("history.json", input);
        reject(replay(&scratch), message);
    }
    let mut invalid = history;
    let source = invalid["sources"][0].clone();
    invalid["sources"] = json!([source, source]);
    scratch.put("history.json", invalid.to_string());
    reject(replay(&scratch), "duplicate source");

    invalid["sources"] = json!([{"source": "d1", "bars": [[1, 2]]}]);
    scratch.put("history.json", invalid.to_string());
    reject(replay(&scratch), "expected a JSON object");

    let item = source["bars"][0].clone();
    invalid["sources"][0]["bars"] = Value::Array(vec![item; MAX_INPUT_BARS + 1]);
    scratch.put("history.json", invalid.to_string());
    reject(replay(&scratch), "bars exceeds the limit");

    fs::File::create(scratch.0.join("history.json"))
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    reject(replay(&scratch), "normalized history exceeds 16 MiB");
}

#[test]
fn ordinary_arguments_preserve_store_default_and_repeated_config() {
    let scratch = Scratch::new();
    scratch.split_config();
    reject(scratch.daemon(["--config", "instance.json"]), "--store");
    reject(scratch.daemon(["preset", "--instance", "main"]), "--config");
    reject(
        scratch.daemon(["preset", "--config", "library.json"]),
        "--instance",
    );
    reject(
        scratch.daemon(
            ["--store", "forbidden.sqlite"]
                .into_iter()
                .chain(FORWARD.iter().copied()),
        ),
        "preset",
    );
    reject(
        scratch.daemon(
            FORWARD
                .iter()
                .copied()
                .chain(["--store", "forbidden.sqlite"]),
        ),
        "--store",
    );
    assert!(!scratch.0.join("forbidden.sqlite").exists());
    let original = success(scratch.daemon(["--store", "default.sqlite"]));
    let default = terminal_protocol::decode(&original).unwrap();
    assert_eq!(default.binding.instance, "main");
    assert_eq!(default.binding.instrument, "SBER");
    assert_eq!(default.quality, Quality::Demo);
    assert!(scratch.0.join("default.sqlite").is_file());

    let configured = success(scratch.daemon([
        "--store",
        "selected.sqlite",
        "--config",
        "instance.json",
        "--config",
        "library.json",
        "--instance",
        "main",
        "--periods",
        "21,50",
        "--expected",
        "1",
    ]));
    let selected = terminal_protocol::decode(&configured).unwrap();
    assert_eq!(selected.config_revision, 2);
    assert_eq!(
        selected
            .ema
            .iter()
            .map(|&(period, _)| period)
            .collect::<Vec<_>>(),
        [21, 50]
    );
}

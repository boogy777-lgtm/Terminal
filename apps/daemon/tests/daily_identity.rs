//! Round 14 C04/C06, SQLite and offline CLI.
//! Run: cargo test --locked --offline -p terminal-daemon --test daily_identity -j2
use std::{
    path::Path,
    process::{Command, Output},
};

use terminal_application::{
    fixture,
    journal::Journal,
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality},
};
use terminal_domain::identity::{
    Adjustment, Channel, Label, PriceUnit, Resolution, SeriesId, SeriesSource, Versioned,
};
use terminal_runtime::{ClosedBar, Profile, Runtime};
use terminal_storage::SqliteJournal;

#[derive(Clone)]
struct DailyFixture {
    received_at: i64,
    close: f64,
}

impl terminal_data::provider::ReadTransport for DailyFixture {
    fn get(
        &self,
        request: &terminal_data::provider::ReadRequest,
    ) -> Result<terminal_data::provider::ReadResponse, terminal_data::provider::ProviderError> {
        let body = if request.path_and_query.contains("/candles.json?") {
            let mut value: serde_json::Value = serde_json::from_str(include_str!(
                "../../../adapters/providers/moex/tests/fixtures/sber-tqbr-daily.json"
            ))
            .unwrap();
            let row = value["candles"]["data"][2].clone();
            value["candles"]["data"] = serde_json::json!([row]);
            value["candles"]["data"][0][1] = serde_json::json!(self.close);
            value["candles.cursor"] =
                serde_json::json!({"columns": ["INDEX", "TOTAL", "PAGESIZE"], "data": [[0, 1, 1]]});
            value
        } else {
            serde_json::json!({"securities": {
                "columns": ["SECID", "BOARDID", "MINSTEP", "LOTSIZE", "CURRENCYID", "SECTYPE"],
                "data": [["SBER", "TQBR", 0.01, 1, "SUR", "1"]]
            }})
        };
        Ok(terminal_data::provider::ReadResponse {
            status: 200,
            body: body.to_string(),
            retry_after_seconds: None,
            received_at: self.received_at,
        })
    }
}

#[test]
fn scheduled_daily_observations_only_reconcile_after_elapsed_policy_and_reopen() {
    use std::time::{Duration, UNIX_EPOCH};

    let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scheduled.sqlite");
    let id = series();
    let p = profile(&id);
    let mut runtime = open(&path, &p, &id);
    let read = |received_at: i64, close: f64| {
        let prepared = terminal_provider_moex::PreparedDaily::prepare(
            "SBER",
            &["2025-03-12"],
            3600,
            UNIX_EPOCH + Duration::from_secs(received_at as u64),
            DailyFixture { received_at, close },
        )
        .unwrap();
        prepared.read_history().unwrap()
    };
    let apply = |runtime: &mut Runtime<SqliteJournal>,
                 history: &terminal_provider_moex::DailyHistory| {
        let final_bars: Vec<_> = history.final_bars().cloned().collect();
        runtime.reconcile(&final_bars, history.received_at).unwrap()
    };
    let provisional = read(at("2025-03-12T20:59:59Z"), 318.39);
    assert_eq!(
        provisional.bars[0].1,
        terminal_data::provider::Finality::Provisional
    );
    assert_eq!(apply(&mut runtime, &provisional), 0);
    assert_eq!(runtime.bar_count(), 0);

    let grace = read(at("2025-03-12T21:59:59Z"), 318.39);
    assert_eq!(apply(&mut runtime, &grace), 0);
    let confirmed = read(at("2025-03-12T22:00:00Z"), 318.39);
    assert_eq!(apply(&mut runtime, &confirmed), 1);
    assert_eq!(apply(&mut runtime, &confirmed), 0);
    let unconfirmed_revision = read(at("2025-03-12T20:59:59Z"), 320.0);
    assert_eq!(apply(&mut runtime, &unconfirmed_revision), 0);
    assert_eq!(runtime.snapshot().unwrap().seq, 1);
    let corrected = read(at("2025-03-12T22:01:00Z"), 319.0);
    assert_eq!(apply(&mut runtime, &corrected), 1);
    let saved = runtime.snapshot().unwrap();
    assert_eq!(saved.seq, 2);
    drop(runtime);
    let mut reopened = open(&path, &p, &id);
    assert_eq!(reopened.snapshot().unwrap(), saved);
    assert_eq!(reopened.bar_count(), 1);
    assert_eq!(apply(&mut reopened, &corrected), 0);
    let revised = read(at("2025-03-12T22:02:00Z"), 320.0);
    assert_eq!(apply(&mut reopened, &revised), 1);
    let saved = reopened.snapshot().unwrap();
    assert_eq!(saved.seq, 3);
    drop(reopened);
    assert_eq!(open(&path, &p, &id).snapshot().unwrap(), saved);
}

fn series() -> SeriesId {
    terminal_provider_moex::daily_tqbr_series("SBER").unwrap()
}

fn label(value: &str) -> Label {
    Label::new(value).unwrap()
}

fn version(id: &str, version: u32) -> Versioned {
    Versioned {
        id: label(id),
        version,
    }
}

fn profile(series: &SeriesId) -> Profile {
    let instance = terminal_config::resolve_json(include_str!("../../../instances/default.json"))
        .unwrap()
        .remove(0);
    Profile {
        binding: Binding {
            namespace: "history".into(),
            instance: instance.id,
            instrument: instance.instrument,
            series: series.key(),
            timeframe: "d1".into(),
        },
        revision: instance.revision,
        periods: instance.periods,
        quality: Quality::Historical,
        budget: 64 * 1024 * 1024,
    }
}

fn open(path: &Path, profile: &Profile, series: &SeriesId) -> Runtime<SqliteJournal> {
    Runtime::open_bound(
        SqliteJournal::open(path).unwrap(),
        profile.clone(),
        series.clone(),
    )
    .unwrap()
}

fn bar(index: usize, at: i64) -> ClosedBar {
    ClosedBar {
        bar: fixture::daily(2, index + 1).pop().unwrap().bar,
        revision: 1,
        available_at: at,
    }
}

fn cause(runtime: &Runtime<SqliteJournal>, date: &str) -> (String, u64, u64) {
    let (stream, id) = runtime.evaluation(date).unwrap().expect("evaluated date");
    (stream.to_owned(), id.generation, id.sequence)
}

#[test]
fn sqlite_identity_axes_have_independent_warmup_and_exact_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("axes.sqlite");
    let base = series();
    let mut cases = vec![("base", base.clone(), profile(&base))];

    let mut variants = Vec::new();
    let mut item = base.clone();
    item.source = SeriesSource::Provider(label("other-provider"));
    variants.push(("provider", item));
    let mut item = base.clone();
    item.shape.instrument.board = label("other-board");
    variants.push(("board", item));
    let mut item = base.clone();
    item.shape.calendar = Some(version("other-calendar", 1));
    variants.push(("calendar", item));
    let mut item = base.clone();
    item.shape.calendar.as_mut().unwrap().version += 1;
    variants.push(("calendar-version", item));
    let mut item = base.clone();
    item.shape.adjustment = Adjustment::CorporateActions(version("actions", 1));
    variants.push(("adjustment", item));
    let mut item = base.clone();
    item.shape.adjustment = Adjustment::CorporateActions(version("actions", 2));
    variants.push(("adjustment-version", item));
    for (name, id) in variants {
        cases.push((name, id.clone(), profile(&id)));
    }
    let mut owner = profile(&base);
    owner.binding.namespace = "other-owner".into();
    cases.push(("namespace", base.clone(), owner));
    let mut instance = profile(&base);
    instance.binding.instance = "other-instance".into();
    cases.push(("instance", base.clone(), instance));
    let mut quality = profile(&base);
    quality.quality = Quality::Demo;
    cases.push(("quality", base.clone(), quality));
    let mut generation = profile(&base);
    generation.revision += 1;
    cases.push(("generation", base.clone(), generation));

    let mut expected = Vec::new();
    let mut streams = std::collections::HashSet::new();
    for (index, (name, id, p)) in cases.iter().enumerate() {
        let mut runtime = open(&path, p, id);
        assert_eq!(runtime.bar_count(), 0, "{name} inherited history");
        assert!(runtime.snapshot().is_none(), "{name} inherited snapshot");
        assert!(runtime.evaluation(&bar(0, 1).bar.date).unwrap().is_none());
        let count = index + 1;
        let events: Vec<_> = (0..count).map(|i| bar(i, i as i64 + 1)).collect();
        assert_eq!(runtime.ingest(&events).unwrap(), count, "{name}");
        let snapshot = runtime.snapshot().unwrap();
        assert_eq!(snapshot.seq, count as u64, "{name}");
        for (period, value) in &snapshot.ema {
            assert_eq!(
                value.is_some(),
                count >= *period as usize,
                "{name} warmup {period}"
            );
        }
        let (stream, generation, sequence) = cause(&runtime, &events[0].bar.date);
        assert!(
            streams.insert(stream.clone()),
            "{name} collided with another owner"
        );
        assert_eq!((generation, sequence), (p.revision, 1), "{name}");
        expected.push((snapshot, stream));
    }
    for ((name, id, p), (snapshot, expected_stream)) in cases.iter().zip(expected) {
        let runtime = open(&path, p, id);
        assert_eq!(runtime.snapshot().unwrap(), snapshot, "{name} reopen");
        assert_eq!(
            runtime.bar_count(),
            snapshot.seq as usize,
            "{name} reopen count"
        );
        let (stream, generation, sequence) = cause(&runtime, &bar(0, 1).bar.date);
        assert_eq!(stream, expected_stream, "{name} reopened another stream");
        assert_eq!((generation, sequence), (p.revision, 1), "{name}");
    }
}

#[test]
fn canonical_binding_rejects_spoofing_and_incompatible_seed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("binding.sqlite");
    let id = series();
    let p = profile(&id);
    let mut runtime = open(&path, &p, &id);
    runtime.ingest(&[bar(0, 1)]).unwrap();
    let saved = runtime.snapshot().unwrap();
    drop(runtime);

    let mut seed = p.clone();
    seed.periods = vec![2];
    assert!(Runtime::open_bound(SqliteJournal::open(&path).unwrap(), seed, id.clone()).is_err());
    let mut spoof = p.clone();
    spoof.binding.series.push('x');
    assert!(Runtime::open_bound(SqliteJournal::open(&path).unwrap(), spoof, id.clone()).is_err());
    let mut ticker = p.clone();
    ticker.binding.instrument = "GAZP".into();
    assert!(Runtime::open_bound(SqliteJournal::open(&path).unwrap(), ticker, id.clone()).is_err());
    let mut timeframe = p.clone();
    timeframe.binding.timeframe = "h1".into();
    assert!(
        Runtime::open_bound(SqliteJournal::open(&path).unwrap(), timeframe, id.clone()).is_err()
    );
    let mut other = id.clone();
    other.source = SeriesSource::Provider(label("other-provider"));
    assert!(Runtime::open_bound(SqliteJournal::open(&path).unwrap(), p.clone(), other).is_err());
    assert!(Runtime::open(SqliteJournal::open(&path).unwrap(), p.clone()).is_err());

    for altered in [
        {
            let mut s = id.clone();
            s.shape.channel = Channel::Trades;
            s
        },
        {
            let mut s = id.clone();
            s.shape.price_unit = PriceUnit::Currency(label("USD"));
            s
        },
        {
            let mut s = id.clone();
            s.shape.resolution = Resolution::Event;
            s
        },
        {
            let mut s = id.clone();
            s.shape.calendar = None;
            s
        },
        {
            let mut s = id.clone();
            s.shape.adjustment = Adjustment::Unspecified;
            s
        },
    ] {
        let altered_profile = profile(&altered);
        assert!(Runtime::open_bound(
            SqliteJournal::open(&path).unwrap(),
            altered_profile,
            altered
        )
        .is_err());
    }
    assert_eq!(open(&path, &p, &id).snapshot().unwrap(), saved);
}

#[test]
fn sqlite_late_insert_correction_activation_preserves_record_causes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("causes.sqlite");
    let control_path = dir.path().join("control.sqlite");
    let id = series();
    let p = profile(&id);
    let first = bar(0, 1);
    let middle = bar(1, 3);
    let last = bar(2, 2);
    let mut fixed = middle.clone();
    fixed.bar.close += 100;
    fixed.bar.high = fixed.bar.high.max(fixed.bar.close);
    fixed.revision = 2;
    fixed.available_at = 4;
    let mut next = bar(3, 6);

    let mut runtime = open(&path, &p, &id);
    let mut subscriber = runtime.subscribe().unwrap();
    runtime.ingest(&[first.clone(), last.clone()]).unwrap();
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(s) if s.seq == 2));
    let stream = cause(&runtime, &first.bar.date).0;
    assert_eq!(
        cause(&runtime, &first.bar.date),
        (stream.clone(), p.revision, 1)
    );
    assert_eq!(
        cause(&runtime, &last.bar.date),
        (stream.clone(), p.revision, 2)
    );
    runtime.ingest(std::slice::from_ref(&middle)).unwrap();
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Next(s) if s.seq == 3));
    assert_eq!(
        cause(&runtime, &middle.bar.date),
        (stream.clone(), p.revision, 3)
    );
    assert_eq!(
        cause(&runtime, &last.bar.date),
        (stream.clone(), p.revision, 2)
    );
    runtime.ingest(std::slice::from_ref(&fixed)).unwrap();
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Next(s) if s.seq == 4));
    assert_eq!(
        cause(&runtime, &first.bar.date),
        (stream.clone(), p.revision, 1)
    );
    assert_eq!(
        cause(&runtime, &middle.bar.date),
        (stream.clone(), p.revision, 4)
    );
    assert_eq!(
        cause(&runtime, &last.bar.date),
        (stream.clone(), p.revision, 2)
    );
    runtime.configure(p.revision, vec![2, 3], 5).unwrap();
    assert!(
        matches!(subscriber.poll().unwrap(), Delivery::Resync(s) if s.seq == 5 && s.config_revision == p.revision + 1)
    );
    for (event, sequence) in [(&first, 1), (&fixed, 4), (&last, 2)] {
        assert_eq!(
            cause(&runtime, &event.bar.date),
            (stream.clone(), p.revision + 1, sequence)
        );
    }
    next.available_at = 6;
    runtime.ingest(std::slice::from_ref(&next)).unwrap();
    assert_eq!(
        cause(&runtime, &next.bar.date),
        (stream.clone(), p.revision + 1, 6)
    );
    let saved = runtime.snapshot().unwrap();
    assert_eq!(saved.seq, 6);
    assert_eq!(saved.as_of, next.bar.date);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Next(s) if s == saved));
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(runtime.ingest(std::slice::from_ref(&next)).unwrap(), 0);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    drop(runtime);

    let mut control = open(&control_path, &p, &id);
    let mut chronological = vec![first.clone(), fixed.clone(), last.clone()];
    for (i, event) in chronological.iter_mut().enumerate() {
        event.revision = 1;
        event.available_at = i as i64 + 1;
    }
    control.ingest(&chronological).unwrap();
    control.configure(p.revision, vec![2, 3], 5).unwrap();
    control.ingest(std::slice::from_ref(&next)).unwrap();
    let expected = control.snapshot().unwrap();
    assert_eq!(saved.ema, expected.ema);
    assert_eq!(
        (saved.close, &saved.as_of),
        (expected.close, &expected.as_of)
    );
    drop(control);

    let reopened = open(&path, &p, &id);
    assert_eq!(reopened.snapshot().unwrap(), saved);
    assert_eq!(reopened.bar_count(), 4);
    for (event, sequence) in [(&first, 1), (&fixed, 4), (&last, 2), (&next, 6)] {
        assert_eq!(
            cause(&reopened, &event.bar.date),
            (stream.clone(), p.revision + 1, sequence)
        );
    }
    drop(reopened);
    assert_eq!(
        SqliteJournal::open(&path).unwrap().cursor(&stream).unwrap(),
        6
    );
}

#[test]
fn canonical_cli_recovers_offline_and_refuses_csv_and_other_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cli.sqlite");
    let id = series();
    let p = profile(&id);
    let mut runtime = open(&path, &p, &id);
    runtime.ingest(&[bar(0, 1), bar(1, 2)]).unwrap();
    let saved = runtime.snapshot().unwrap();
    drop(runtime);
    let run = |key: &str, extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_terminal-daemon"))
            .arg("--store")
            .arg(&path)
            .arg("--series")
            .arg(key)
            .args(extra)
            .env_remove("TERMINAL_READ_TOKEN")
            .output()
            .unwrap()
    };
    let key = id.key();
    let result = run(&key, &[]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let recovered = terminal_protocol::decode(&result.stdout).unwrap();
    assert_eq!(&recovered, saved.as_ref());
    let rejected = run(&key, &["--import", "nonexistent.csv"]);
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("CSV import is not permitted"));
    let other = terminal_provider_moex::daily_tqbr_series("GAZP")
        .unwrap()
        .key();
    let rejected = run(&other, &[]);
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("canonical series does not match"));
    assert_eq!(open(&path, &p, &id).snapshot().unwrap(), saved);
}

fn config(path: &Path, namespace: Option<&str>, calendar: &str, alias: Option<&str>) {
    let mut document: serde_json::Value =
        serde_json::from_str(include_str!("../../../instances/default.json")).unwrap();
    let instance = document["instances"][0].as_object_mut().unwrap();
    if let Some(namespace) = namespace {
        instance.insert("namespace".into(), namespace.into());
    }
    instance.insert("calendar".into(), calendar.into());
    if let Some(alias) = alias {
        instance.insert("series_ref".into(), alias.into());
    } else {
        instance.remove("series_ref");
    }
    std::fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
}

fn cli(store: &Path, config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terminal-daemon"))
        .arg("--store")
        .arg(store)
        .arg("--config")
        .arg(config)
        .args(args)
        .env_remove("TERMINAL_READ_TOKEN")
        .output()
        .unwrap()
}

#[test]
fn cli_namespaces_isolate_canonical_and_csv_state_in_one_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("namespace.sqlite");
    let id = series();
    let key = id.key();
    let cases = [
        (None, "history"),
        (Some("live.main"), "history:live.main"),
        (Some("desk.two"), "history:desk.two"),
    ];
    let mut snapshots = Vec::new();
    for (index, (namespace, effective)) in cases.iter().enumerate() {
        let mut p = profile(&id);
        p.binding.namespace = (*effective).into();
        let mut runtime = open(&store, &p, &id);
        let bars: Vec<_> = (0..=index).map(|i| bar(i, i as i64 + 1)).collect();
        runtime.ingest(&bars).unwrap();
        snapshots.push(runtime.snapshot().unwrap());
        drop(runtime);
        let file = dir.path().join(format!("canonical-{index}.json"));
        config(&file, *namespace, "moex", Some("moex.tqbr.sber.trades"));
        let output = cli(&store, &file, &["--series", &key]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            terminal_protocol::decode(&output.stdout).unwrap(),
            *snapshots[index]
        );
    }
    for (index, (namespace, effective)) in cases.iter().enumerate() {
        let file = dir.path().join(format!("local-{index}.json"));
        config(&file, *namespace, "moex", Some("unrelated.csv.alias"));
        let csv = dir.path().join(format!("local-{index}.csv"));
        let mut data = String::from("date,open,high,low,close,volume,revision,available_at\n");
        for i in 0..=index {
            let event = bar(i, i as i64 + 1);
            let b = event.bar;
            data.push_str(&format!(
                "{},{},{},{},{},{},1,{}\n",
                b.date, b.open, b.high, b.low, b.close, b.volume, event.available_at
            ));
        }
        std::fs::write(&csv, data).unwrap();
        let csv = csv.to_str().unwrap();
        let output = cli(&store, &file, &["--series", "local.csv", "--import", csv]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let snapshot = terminal_protocol::decode(&output.stdout).unwrap();
        assert_eq!(snapshot.binding.namespace, *effective);
        assert_eq!(snapshot.seq, (index + 1) as u64);
        let reopened = cli(&store, &file, &["--series", "local.csv"]);
        assert!(
            reopened.status.success(),
            "{}",
            String::from_utf8_lossy(&reopened.stderr)
        );
        assert_eq!(
            terminal_protocol::decode(&reopened.stdout).unwrap(),
            snapshot
        );
    }
    for (index, (namespace, _)) in cases.iter().enumerate() {
        let file = dir.path().join(format!("canonical-reopen-{index}.json"));
        config(&file, *namespace, "moex", Some("moex.tqbr.sber.trades"));
        let output = cli(&store, &file, &["--series", &key]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            terminal_protocol::decode(&output.stdout).unwrap(),
            *snapshots[index]
        );
    }
    for (index, (namespace, effective)) in [(None, "demo"), (Some("live.main"), "demo:live.main")]
        .iter()
        .enumerate()
    {
        let demo = dir.path().join(format!("demo-{index}.json"));
        config(&demo, *namespace, "moex", Some("unrelated.csv.alias"));
        let output = cli(&store, &demo, &[]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            terminal_protocol::decode(&output.stdout)
                .unwrap()
                .binding
                .namespace,
            *effective
        );
    }
}

#[test]
fn cli_rejects_bad_calendar_and_tqbr_alias_before_io() {
    let dir = tempfile::tempdir().unwrap();
    let key = series().key();
    let bad_calendar = dir.path().join("calendar.json");
    config(&bad_calendar, None, "other", Some("moex.tqbr.sber.trades"));
    let bad_alias = dir.path().join("alias.json");
    config(&bad_alias, None, "moex", Some("moex.tqbr.gazp.trades"));
    // Invalid dates ensure that even a regression never attempts an HTTPS request.
    let requests: [(&Path, &[&str], &str); 6] = [
        (
            &bad_calendar,
            &[],
            "daily profile requires the moex calendar",
        ),
        (
            &bad_calendar,
            &["--series", "local.csv", "--import", "missing.csv"],
            "daily profile requires the moex calendar",
        ),
        (
            &bad_calendar,
            &["--series", &key],
            "daily profile requires the moex calendar",
        ),
        (
            &bad_calendar,
            &["--moex-from", "invalid", "--moex-through", "invalid"],
            "daily profile requires the moex calendar",
        ),
        (&bad_alias, &["--series", &key], "series_ref does not match"),
        (
            &bad_alias,
            &["--moex-from", "invalid", "--moex-through", "invalid"],
            "series_ref does not match",
        ),
    ];
    for (index, (file, args, diagnostic)) in requests.iter().enumerate() {
        let store = dir.path().join(format!("rejected-{index}.sqlite"));
        let output = cli(&store, file, args);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(*diagnostic),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!store.exists(), "rejected request opened SQLite");
    }
    let absent_alias = dir.path().join("no-alias.json");
    config(&absent_alias, None, "moex", None);
    let store = dir.path().join("no-alias.sqlite");
    let output = cli(&store, &absent_alias, &["--series", &key]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no history"));
    assert!(store.exists(), "absent alias must reach offline recovery");
    let valid_alias = dir.path().join("valid-alias.json");
    config(&valid_alias, None, "moex", Some("moex.tqbr.sber.trades"));
    for (index, file) in [&valid_alias, &absent_alias].iter().enumerate() {
        let store = dir.path().join(format!("date-{index}.sqlite"));
        let output = cli(
            &store,
            file,
            &["--moex-from", "invalid", "--moex-through", "invalid"],
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Date"));
        assert!(!store.exists());
    }
}

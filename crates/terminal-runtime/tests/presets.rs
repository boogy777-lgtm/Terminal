//! AT-03/04/09. Frozen synthetic input, with native month/week feeds.
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use terminal_application::{analyze_v2, fixture};
use terminal_config::{resolve_json, ResolvedInstance};
use terminal_domain::multiscale::TimedBar;
use terminal_runtime::preset::{History, Matrix, Preset};

const EXAMPLES: &str = include_str!("../../../instances/examples.json");
const DEFAULT: &str = include_str!("../../../instances/default.json");

#[test]
fn native_periods_cannot_gain_an_extra_close_at_a_calendar_boundary() {
    let mut bars = fixture::daily(2, 2);
    for (first, second, week, month) in [
        ("2024-12-30", "2025-01-01", false, true),
        ("2024-12-29", "2024-12-30", true, false),
        ("2024-02-29", "2024-03-01", false, true),
        ("2024-02-29", "2024-03-04", true, true),
        ("0001-01-01", "0001-01-07", false, false),
    ] {
        bars[0].bar.date = first.into();
        bars[1].bar.date = second.into();
        for (frame, accepted) in [("w1", week), ("mo1", month)] {
            assert_eq!(
                terminal_application::aggregate(frame, 0, &bars).is_ok(),
                accepted,
                "{first} → {second} {frame}"
            );
        }
    }
}

fn resolve(document: Value, id: &str) -> ResolvedInstance {
    resolve_json(&document.to_string())
        .unwrap()
        .into_iter()
        .find(|c| c.id == id)
        .unwrap()
}

fn intraday(days: usize, step: i32) -> Vec<TimedBar> {
    let stamps = fixture::daily(1, days);
    let per_day = 1440 / step as usize;
    let mut bars = fixture::daily(5, days * per_day);
    for (i, row) in bars.iter_mut().enumerate() {
        row.bar.date.clone_from(&stamps[i / per_day].bar.date);
        row.minute = (i % per_day) as i32 * step;
    }
    bars
}

fn history(config: &ResolvedInstance) -> History {
    let mut months = fixture::daily(2, 260);
    for (i, row) in months.iter_mut().enumerate() {
        row.bar.date = format!("{:04}-{:02}-01", 2003 + i / 12, 1 + i % 12);
    }
    let weeks = fixture::daily(7, 260 * 7).into_iter().step_by(7).collect();
    // The unmodified fixture has tied adjacent wicks at every reversal.
    // Supply two strict extrema without changing its golden closes or EMAs.
    let mut days = fixture::daily(1, 260);
    days[252].bar.low -= 60_000;
    days[255].bar.high += 60_000;
    History {
        instrument: config.instrument.clone(),
        series_ref: config.series_ref().map(String::from),
        calendar: config.calendar().to_owned(),
        sources: BTreeMap::from([
            ("mo1".into(), months),
            ("w1".into(), weeks),
            ("d1".into(), days),
            ("h1".into(), intraday(130, 60)),
            ("m1".into(), intraday(6, 1)),
        ]),
    }
}

fn compare_to_client(snapshot: &Matrix, history: &History, expected: usize) {
    let mut count = 0;
    for (source, bars) in &history.sources {
        for series in analyze_v2(source, bars, &snapshot.periods).unwrap() {
            if let Some(frame) = snapshot
                .frames
                .iter()
                .find(|f| f.timeframe == series.timeframe)
            {
                assert_eq!(frame.source, source);
                assert_eq!(frame.ema, series.points.last().unwrap().ema);
                count += frame.ema.iter().flatten().count();
            }
        }
    }
    assert_eq!(count, expected);
}

#[test]
fn levels_require_two_confirmed_pivots_at_the_read_cut() {
    let mut document: Value = serde_json::from_str(DEFAULT).unwrap();
    document["instances"][0]["config"] = json!({"timeframes":["d1"]});
    let config = resolve(document, "main");
    let mut input = history(&config);
    let rows = input.sources.remove("d1").unwrap();
    let mut cut = |days| {
        input.sources.insert("d1".into(), days);
        Preset::new(config.clone(), &input).unwrap().snapshot()
    };
    let tied = cut(fixture::daily(1, 260));
    let pending = cut(rows[..257].to_vec());
    let confirmed = cut(rows[..258].to_vec());
    assert!(tied.frames[0].fibonacci["fibonacci"].is_none());
    assert!(pending.frames[0].fibonacci["fibonacci"].is_none());
    let levels = confirmed.frames[0].fibonacci["fibonacci"].as_ref().unwrap();
    assert_eq!(levels[2], (801_067.0 + 922_255.0) / 2.0);
    assert_eq!(
        confirmed.frames[0].last_date.as_ref(),
        Some(&rows[257].bar.date)
    );
}

#[test]
fn presets_run_only_selected_frames_and_enabled_fibonacci() {
    let main = resolve_json(DEFAULT).unwrap().remove(0);
    let sber = history(&main);
    let full = Preset::new(main, &sber).unwrap();
    let first = full.snapshot();
    assert_eq!(first.frames.len(), 9);
    assert_eq!(first.periods, [9, 21, 50, 100, 200]);
    compare_to_client(&first, &sber, 45);
    let day = first.frames.iter().find(|f| f.timeframe == "d1").unwrap();
    assert_eq!(day.fibonacci["fibonacci"].as_ref().unwrap().len(), 5);
    let reference = terminal_analytics::review(&sber.sources["d1"]).unwrap();
    for (&level, expected) in day.fibonacci["fibonacci"]
        .iter()
        .flatten()
        .zip(reference.structure.fibonacci)
    {
        assert_eq!(level, expected.price);
    }

    let examples: Value = serde_json::from_str(EXAMPLES).unwrap();
    let compact = resolve(examples, "ydex.compact");
    let mut ydex = history(&compact);
    ydex.sources.remove("mo1");
    ydex.sources.remove("w1");
    let second = Preset::new(compact.clone(), &ydex).unwrap().snapshot();
    assert_eq!(
        second
            .frames
            .iter()
            .map(|f| f.timeframe)
            .collect::<Vec<_>>(),
        ["d1", "h4", "h1", "m15"]
    );
    assert_eq!(second.periods, [8, 21, 55, 233]);
    assert!(second.frames.iter().all(|f| f.fibonacci.is_empty()));
    compare_to_client(&second, &ydex, 16);
    assert!(Preset::new(compact.clone(), &sber).is_err());
    // Both volumes fit separately in H4. H12 would overflow if computed then hidden.
    let h = ydex.sources.get_mut("h1").unwrap();
    h[0].bar.volume = i64::MAX / 2;
    h[4].bar.volume = i64::MAX / 2;
    assert!(analyze_v2("h1", h, &compact.periods).is_err());
    let replayed = Preset::new(compact, &ydex).unwrap().snapshot();
    assert_eq!(replayed.frames[1].ema, second.frames[1].ema);
    assert!(Arc::ptr_eq(&first, &full.snapshot()));
}

#[test]
fn same_template_and_instrument_have_independent_atomic_generations() {
    let mut document: Value = serde_json::from_str(EXAMPLES).unwrap();
    document["instances"][1]["instrument"] = json!("SBER");
    document["instances"][1]["series_ref"] = document["instances"][0]["series_ref"].clone();
    let config = resolve(document.clone(), "sber.full");
    let input = history(&config);
    let mut full = Preset::new(config, &input).unwrap();
    let compact = Preset::new(resolve(document.clone(), "ydex.compact"), &input).unwrap();
    let other = compact.snapshot();
    let original = full.snapshot();
    assert_ne!(original.instance, other.instance);
    assert_eq!(original.instrument, other.instrument);
    assert_eq!(original.frames[2].ema[1], other.frames[0].ema[1]);
    assert!(!original.frames[2].fibonacci.is_empty());
    assert!(other.frames[0].fibonacci.is_empty());

    document["instances"][0]["ui_revision"] = json!(2);
    full.activate(resolve(document.clone(), "sber.full"))
        .unwrap();
    assert_eq!(full.config().ui_revision(), 2);
    assert!(Arc::ptr_eq(&original, &full.snapshot()));

    document["instances"][0]["overrides"] = json!({"config": {"regions": {
        "ema": {"params":{"periods":[9,21,50,100,233]}},
        "fibonacci": {"params":{"ratios":[0.5,1.618]}}
    }}});
    assert!(full
        .activate(resolve(document.clone(), "sber.full"))
        .is_err());
    assert!(Arc::ptr_eq(&original, &full.snapshot()));
    document["instances"][0]["revision"] = json!(2);
    full.activate(resolve(document.clone(), "sber.full"))
        .unwrap();
    let changed = full.snapshot();
    assert_eq!((original.revision, changed.revision), (1, 2));
    assert_eq!(original.periods[4], 200);
    assert_eq!(changed.periods[4], 233);
    assert_eq!(
        changed.frames[2].fibonacci["fibonacci"]
            .as_ref()
            .unwrap()
            .len(),
        2
    );
    compare_to_client(&changed, &input, 45);
    assert!(Arc::ptr_eq(&other, &compact.snapshot()));
    assert!(full.activate(compact.config().clone()).is_err());
    let mut stale_hash = full.config().clone();
    stale_hash.periods[4] = 1000;
    assert!(full.activate(stale_hash).is_err());
    document["instances"][0]["revision"] = json!(3);
    document["instances"][0]["intraday_anchor_minutes"] = json!(555);
    // Native targets succeeded, but H12 would have to split hourly candles.
    assert!(full.activate(resolve(document, "sber.full")).is_err());
    assert_eq!(full.config().revision, 2);
    assert!(Arc::ptr_eq(&changed, &full.snapshot()));
}

#[test]
fn sparse_anchored_cuts_keep_warmup_and_reject_missing_inputs() {
    let mut document: Value = serde_json::from_str(DEFAULT).unwrap();
    document["instances"][0]["intraday_anchor_minutes"] = json!(600);
    document["instances"][0]["config"] = json!({"timeframes":["h4","h12"],
        "regions":{"ema":{"params":{"periods":[1,4,50]}}}});
    let config = resolve(document, "main");
    let mut input = history(&config);
    let rows = input.sources.get_mut("h1").unwrap();
    *rows = [9, 10, 13, 14, 21, 22, 34].map(|i| rows[i].clone()).into();
    let snapshot = Preset::new(config.clone(), &input).unwrap().snapshot();
    // D1: [09] [10,13] [14] [21] [22], D2: [10]; no synthetic overnight rows.
    assert_eq!(snapshot.frames[0].bars, 6);
    assert_eq!(snapshot.frames[1].bars, 4);
    for frame in &snapshot.frames {
        assert_eq!(frame.last_minute, Some(600));
        assert!(frame.ema[1].is_some());
        assert!(frame.ema[2].is_none());
    }
    input.sources.get_mut("h1").unwrap().clear();
    let empty = Preset::new(config.clone(), &input).unwrap().snapshot();
    assert!(empty
        .frames
        .iter()
        .all(|f| f.bars == 0 && f.ema == [None; 3]));
    input.sources.remove("h1");
    assert!(Preset::new(config, &input).is_err());
}

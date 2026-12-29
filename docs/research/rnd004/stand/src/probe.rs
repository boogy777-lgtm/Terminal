use super::*;
use serde_json::json;
pub fn runner() -> Value {
    serde_json::from_str(include_str!("../fixtures/runner-cases.json")).unwrap()
}
pub fn oracle() -> Value {
    serde_json::from_str(include_str!("../fixtures/futoi-cases.json")).unwrap()
}
pub fn sessions() -> Vec<Session> {
    serde_json::from_value(runner()["sessions"].clone()).unwrap()
}
pub fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap()
}
pub fn when(v: &Value, k: &str) -> i64 {
    timestamp(text(v, k)).unwrap()
}
pub fn decode_case(c: &Value) -> Check<Vec<Row>> {
    decode(
        "XZ",
        text(c, "channel"),
        c["entitled"].as_bool().unwrap(),
        when(c, "received_at"),
        &sessions(),
        &c["payload"],
    )
}
pub fn query(q: &Value, rows: &[Stored]) -> Value {
    if q["scope"] != "family" || q["target"] != "XZ" {
        return Value::Null;
    }
    let t = when(q, "effective_at");
    let cut = when(q, "cutoff");
    let Some(s) = rows.iter().find(|r| {
        r.row.exchange_time == t && r.row.group == text(q, "group") && r.row.known_at <= cut
    }) else {
        return Value::Null;
    };
    let m = metrics(&s.row).unwrap();
    let frac = |v: Option<[i64; 2]>| v.map(|[a, b]| format!("{a}/{b}"));
    let stamp = DateTime::from_timestamp(s.row.known_at, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    json!({"long":s.row.long,"short":s.row.short_signed,"net":s.row.net,"gross":m.gross,"long_count":s.row.long_count,"short_count":s.row.short_count,"share":frac(m.share),"imbalance":frac(m.imbalance),"revision":s.revision,"known_at":stamp})
}
pub fn delta_query(q: &Value, rows: &[Stored]) -> Value {
    let t = when(q, "current");
    let p = when(q, "previous");
    let cut = when(q, "cutoff");
    let get = |t| {
        rows.iter()
            .find(|r| {
                r.row.exchange_time == t && r.row.group == text(q, "group") && r.row.family == "XZ"
            })
            .map(|s| &s.row)
    };
    json!(delta(get(t), get(p), cut).unwrap())
}
pub fn simulate() -> (Vec<Value>, BTreeMap<String, Vec<Stored>>) {
    let f = runner();
    let spec = oracle();
    let mut history = BTreeMap::<String, Vec<Stored>>::new();
    let mut log = Vec::new();
    for c in f["cases"].as_array().unwrap() {
        let exp = &c["expected"];
        let outcome = decode_case(c);
        let normalize_ok = if exp["status"] == "ok" {
            let wanted: Vec<Row> = serde_json::from_value(exp["rows"].clone()).unwrap();
            outcome.as_ref() == Ok(&wanted)
        } else {
            outcome.as_ref().err() == Some(&text(exp, "reason"))
        };
        let scope = history.entry(text(c, "channel").into()).or_default();
        let replay = outcome.and_then(|rows| plan(scope, &rows));
        let exp_replay = &spec["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == c["id"])
            .unwrap()["expected"];
        let replay_ok = if let Ok(rows) = &replay {
            rows.len() == exp_replay["accepted"].as_u64().unwrap() as usize
                && exp_replay["rejected"] == 0
        } else {
            exp_replay["rejected"] == 1
                && replay.as_ref().err() == Some(&text(exp_replay, "reason"))
        };
        if let Ok(rows) = &replay {
            scope.extend(rows.clone())
        }
        log.push(json!({"id":c["id"],"pass":normalize_ok&&replay_ok,"write":replay}));
    }
    for kind in ["queries", "deltas"] {
        for q in f[kind].as_array().unwrap() {
            let rows = as_of(&history[text(q, "channel")], when(q, "cutoff"));
            let result = if kind == "queries" {
                query(q, &rows)
            } else {
                delta_query(q, &rows)
            };
            let gap = kind == "deltas" && delta_gap(q, &rows);
            log.push(json!({"id":q["id"],"pass":q["expected"]==result&&gap==q["explicit_gap"].as_bool().unwrap_or(false),"result":result,"explicit_gap":gap}))
        }
    }
    {
        log.extend(daily());
        log.extend(market_daily());
        log.extend(negative());
        log.push(coverage(&history["apim"]));
        (log, history)
    }
}
pub fn daily() -> Vec<Value> {
    let d: Value = serde_json::from_str(include_str!("../fixtures/day-cases.json")).unwrap();
    let calendar: Vec<Session> = serde_json::from_value(d["sessions"].clone()).unwrap();
    let history: Vec<Stored> = serde_json::from_value(d["history"].clone()).unwrap();
    d["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| {
            let c = when(q, "cutoff");
            let group = text(q, "group");
            let prev = day_sample(&history, &calendar, "2027-01-06", group, c);
            let row = day_sample(&history, &calendar, "2027-01-07", group, c);
            let actual = json!(delta(row, prev, c).unwrap());
            json!({"id":q["id"],"pass":actual==q["expected"],"result":actual})
        })
        .collect()
}
/// Independent daily-oracle policy: select last visible slot, expose incomplete/provisional state,
/// and compute daily delta only for complete synthetic final-slot samples of both dates.
pub fn market_daily() -> Vec<Value> {
    let d: Value = serde_json::from_str(include_str!("../fixtures/daily-cases.json")).unwrap();
    let observations = d["observations"].as_array().unwrap();
    let days = d["days"].as_array().unwrap();
    let pick = |day: &Value, group: &str, cutoff: i64| {
        let slots = day["expected_slots"].as_array().unwrap();
        let selected = observations
            .iter()
            .filter(|o| {
                o["trade_session_date"] == day["trade_session_date"]
                    && o["group"] == group
                    && when(o, "known_at") <= cutoff
                    && slots.contains(&o["effective_at"])
            })
            .max_by_key(|o| (when(o, "effective_at"), o["revision"].as_i64().unwrap()));
        let state = if cutoff < when(day, "close_at") {
            "provisional_session_open"
        } else if selected.is_some_and(|o| Some(&o["effective_at"]) == slots.last()) {
            "complete_synthetic"
        } else {
            "incomplete_last_slot_missing"
        };
        (selected, state)
    };
    let net = |o: &Value| {
        o["long"]
            .as_i64()
            .unwrap()
            .checked_add(o["short_signed"].as_i64().unwrap())
            .unwrap()
    };
    d["queries"].as_array().unwrap().iter().map(|q|{
  let day=days.iter().position(|x|x["trade_session_date"]==q["trade_session_date"]).unwrap();let cutoff=when(q,"cutoff");let group=text(q,"group");
  let (selected,state)=pick(&days[day],group,cutoff);let s=selected.unwrap();
  let daily_delta=if state=="complete_synthetic"&&day>0{let (prev,pstate)=pick(&days[day-1],group,cutoff);if pstate=="complete_synthetic"{Some(net(s).checked_sub(net(prev.unwrap())).unwrap())}else{None}}else{None};
  let actual=json!({"state":state,"selected_slot":s["effective_at"],"net":net(s),"revision":s["revision"],"daily_delta":daily_delta});
  json!({"id":q["id"],"pass":actual==q["expected"],"result":actual})
 }).collect()
}
/// Independent extra controls use the exact same synthetic wire seed.
pub fn negative() -> Vec<Value> {
    let c = runner()["cases"][0].clone();
    let original = decode_case(&c).unwrap();
    let mutate = |i: usize, v: Value| {
        let mut x = c.clone();
        x["payload"]["futoi"]["data"][0][i] = v;
        decode_case(&x)
    };
    let mut results = vec![];
    let mut add = |id: &str, market: &str, rust: &str, actual: Check<Vec<Row>>| {
        results.push(json!({"id":id,"pass":actual.as_ref().err()==Some(&rust),"rust_reason":actual.err(),"oracle_reason":market}));
    };
    add(
        "null-not-zero",
        "invalid_integer",
        "shape",
        mutate(6, Value::Null),
    );
    add(
        "fractional-number",
        "invalid_integer",
        "shape",
        mutate(7, json!(1.25)),
    );
    add(
        "i64-overflow",
        "invalid_integer",
        "shape",
        mutate(7, json!(9223372036854775808u64)),
    );
    add(
        "i32-overflow",
        "invalid_integer",
        "position",
        mutate(1, json!(2147483648i64)),
    );
    add(
        "unknown-group",
        "invalid_group",
        "group",
        mutate(5, json!("OTHER")),
    );
    add(
        "wrong-trading-date",
        "wrong_session",
        "calendar",
        mutate(12, json!("2027-01-07")),
    );
    let mut early = c.clone();
    early["received_at"] = json!("2027-01-05T20:50:07Z");
    add(
        "received-before-pub",
        "before_publication",
        "before_documented_delay_floor",
        decode_case(&early),
    );
    let mut missing = c.clone();
    missing["payload"]["futoi"]["columns"]
        .as_array_mut()
        .unwrap()
        .pop();
    add(
        "missing-field",
        "bad_columns",
        "shape",
        decode_case(&missing),
    );
    add(
        "negative-person-count",
        "negative_count",
        "position",
        mutate(9, json!(-1)),
    );
    let mut reordered = c.clone();
    reordered["payload"]["futoi"]["columns"]
        .as_array_mut()
        .unwrap()
        .reverse();
    reordered["payload"]["futoi"]["data"][0]
        .as_array_mut()
        .unwrap()
        .reverse();
    results.push(json!({"id":"reordered-columns","pass":decode_case(&reordered)==Ok(original.clone()),"oracle_reason":"accepted_same_values"}));
    let old = plan(&[], &original).unwrap();
    let mut bad = original.clone();
    bad[0].net += 1;
    bad[0].long += 1;
    let actual = plan(&old, &bad);
    results.push(json!({"id":"same-publication-conflict","pass":actual==Err("ambiguous"),"rust_reason":actual.err(),"oracle_reason":"preserved_not_overwritten"}));
    results
}
pub fn coverage(history: &[Stored]) -> Value {
    let rows = as_of(history, i64::MAX);
    let mut missing = Vec::new();
    let mut expected = Vec::new();
    for s in sessions() {
        let mut p = s.start;
        while p < s.end {
            expected.push(p);
            for group in ["FIZ", "YUR"] {
                if !rows.iter().any(|r| {
                    r.row.group == group && r.row.exchange_time == p && r.row.sess_id == s.sess_id
                }) {
                    missing.push(format!(
                        "{group}@{}",
                        DateTime::from_timestamp(p, 0)
                            .unwrap()
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    ))
                }
            }
            p += 300
        }
    }
    let wanted = oracle()["expected_schedule"].clone();
    let wanted_times = wanted["expected_effective_at"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| timestamp(t.as_str().unwrap()).unwrap())
        .collect::<Vec<_>>();
    json!({"id":"schedule-missing","pass":json!(missing)==wanted["missing"]&&expected==wanted_times,"missing":missing,"expected_slots":expected})
}
/// Report a missing intermediate expected slot when comparing non-adjacent available observations.
/// A calendar break alone is not a gap. Missing endpoints yield no delta, not a bridged one.
pub fn delta_gap(q: &Value, rows: &[Stored]) -> bool {
    let from = when(q, "previous");
    let to = when(q, "current");
    let g = text(q, "group");
    if !rows
        .iter()
        .any(|r| r.row.group == g && r.row.exchange_time == from)
        || !rows
            .iter()
            .any(|r| r.row.group == g && r.row.exchange_time == to)
    {
        return false;
    }
    sessions().iter().any(|s| {
        let mut t = s.start;
        while t < s.end {
            if t > from
                && t < to
                && !rows.iter().any(|r| {
                    r.row.group == g && r.row.exchange_time == t && r.row.sess_id == s.sess_id
                })
            {
                return true;
            }
            t += 300
        }
        false
    })
}

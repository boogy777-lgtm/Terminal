use rnd004_futoi::{journal::*, probe::*, *};
use serde_json::json;
fn scope(channel: &str) -> Scope {
    let mut s: Scope = serde_json::from_value(runner()["context"].clone()).unwrap();
    s.channel = channel.into();
    s
}
fn main() {
    let path = std::env::args().nth(1).expect("fresh db path");
    assert!(!std::path::Path::new(&path).exists());
    let f = runner();
    let (pure, history) = simulate();
    assert!(pure.iter().all(|v| v["pass"] == true), "{pure:?}");
    let mut lab = Lab::open(&path, scope("apim")).unwrap();
    let mut channel = "";
    let mut replay = Vec::new();
    for c in f["cases"].as_array().unwrap() {
        let ch = text(c, "channel");
        if channel != ch {
            channel = ch;
            lab.change(scope(ch), true, true, false).unwrap();
        }
        let before = lab.read_as_of(i64::MAX).unwrap();
        let normalized = decode_case(c);
        let result = normalized.and_then(|rows| {
            let t = lab.issue(Lane::Futoi)?;
            lab.apply(&t, &rows, None)
        });
        if result.as_ref().is_err() || result.as_ref().is_ok_and(|r| r.is_empty()) {
            assert_eq!(lab.read_as_of(i64::MAX).unwrap(), before)
        }
        let independent = pure.iter().find(|r| r["id"] == c["id"]).unwrap();
        assert_eq!(json!(result), independent["write"]);
        let (accepted, rejected, duplicates) = match &result {
            Ok(v) => (
                v.len(),
                0,
                if v.is_empty() {
                    c["expected"]["rows"].as_array().map_or(0, Vec::len)
                } else {
                    0
                },
            ),
            Err(_) => (0, 1, 0),
        };
        replay.push(json!({"id":c["id"],"result":result,"accepted":accepted,"rejected":rejected,"duplicates":duplicates}));
    }
    // Read all 14 temporal queries and 4 deltas from durable SQLite, compare to oracle.
    let mut queries = Vec::new();
    for kind in ["queries", "deltas"] {
        for q in f[kind].as_array().unwrap() {
            lab.change(scope(text(q, "channel")), false, false, false)
                .unwrap();
            let cut = when(q, "cutoff");
            let rows = lab.read_as_of(cut).unwrap();
            assert_eq!(rows, as_of(&history[text(q, "channel")], cut));
            let v = if kind == "queries" {
                query(q, &rows)
            } else {
                delta_query(q, &rows)
            };
            assert_eq!(v, q["expected"]);
            let gap = kind == "deltas" && delta_gap(q, &rows);
            assert_eq!(gap, q["explicit_gap"].as_bool().unwrap_or(false));
            queries.push(json!({"id":q["id"],"result":v,"explicit_gap":gap}));
        }
    }
    // Separately store synthetic total OI of two distinct expirations; never derive groups from it.
    let mut oi_scope = scope("fixture");
    oi_scope.source = "SYNTHETIC/OI".into();
    lab.change(oi_scope, true, false, true).unwrap();
    assert_eq!(lab.issue(Lane::Futoi), Err("denied"));
    let mut oi_rows = vec![];
    for o in oracle()["context"]["series"].as_array().unwrap() {
        let oi = ContractOi {
            family: "XZ".into(),
            contract: text(o, "secid").into(),
            expiry: text(o, "expiry").into(),
            oi: o["oi"].as_i64().unwrap(),
            received_at: timestamp("2027-01-05T21:09:00Z").unwrap(),
        };
        assert_eq!(infer_people_from_oi(&oi), Err("oi-not-people"));
        assert_eq!(
            project_family_to_contract(&history["apim"][0].row, &oi),
            Err("family-not-contract")
        );
        let t = lab.issue(Lane::Oi).unwrap();
        lab.store_oi(&t, &oi).unwrap();
        oi_rows.push(oi);
    }
    // Reopen durable journal, retry exact original payload including pre-correction duplicates.
    drop(lab);
    let mut lab = Lab::open(&path, scope("apim")).unwrap();
    assert_eq!(lab.issue(Lane::Futoi), Err("offline"));
    let mut actual_history = std::collections::BTreeMap::new();
    for ch in ["apim", "iss"] {
        lab.change(scope(ch), true, true, false).unwrap();
        assert_eq!(
            lab.read_as_of(i64::MAX).unwrap(),
            as_of(&history[ch], i64::MAX)
        );
        for c in f["cases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["channel"] == ch)
        {
            if let Ok(rows) = decode_case(c) {
                let t = lab.issue(Lane::Futoi).unwrap();
                assert!(lab.apply(&t, &rows, None).unwrap().is_empty());
            }
        }
        let actual = lab.history().unwrap();
        let mut wanted = history[ch].clone();
        wanted.sort_by_key(|r| (r.row.key(), r.revision));
        assert_eq!(actual, wanted);
        actual_history.insert(ch, actual);
    }
    let out = json!({"pure":pure,"replay":replay,"queries":queries,"history":actual_history,"daily":daily(),"daily_oracle":market_daily(),"oi":oi_rows,"duplicate_after_reopen":true});
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

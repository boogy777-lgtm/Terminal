use rnd003_replay::{probe::*, replay::*, *};
use serde_json::{json, Value};
fn time(v: &Value) -> i64 {
    timestamp(v.as_str().unwrap()).unwrap()
}
fn main() {
    let path = std::env::args().nth(1).expect("fresh SQLite output path");
    assert!(!std::path::Path::new(&path).exists());
    let f: Value = serde_json::from_str(include_str!("../fixtures/wire-cases.json")).unwrap();
    let key = Key {
        profile: "alpha".into(),
        source: "FINAM".into(),
        symbol: "LAB@MISX".into(),
        board: "LABB".into(),
        interval: 300,
        price_basis: "raw-share".into(),
        currency: "RUB".into(),
        calendar: "lab-v1".into(),
    };
    let sess = sessions();
    let mut lab = Lab::open(&path, key.clone()).unwrap();
    lab.change(key.clone(), true, true, true).unwrap();
    let old = lab.issue(Lane::Stream).unwrap();
    let mut log = Vec::new();
    let mut last = None;
    for op in f["transcript"]["operations"].as_array().unwrap() {
        let exp = &op["expected"];
        let when = time(&op["received_at"]);
        let before = lab.read().unwrap();
        let signal_before = lab.signals.len();
        let mut result = json!(null);
        match op["id"].as_str().unwrap() {
            "initial" | "recover" | "duplicate" => {
                let t = lab.issue(Lane::History).unwrap();
                let b = normalize(
                    "rest",
                    &key.symbol,
                    key.interval,
                    when,
                    &sess,
                    &op["payload"],
                )
                .unwrap();
                let start = time(&op["range"]["start"]);
                let end = time(&op["range"]["end_exclusive"]);
                assert!(Lab::missing(&sess, key.interval, start, end, when, 0, &b)
                    .unwrap()
                    .is_empty());
                let changed = lab
                    .reconcile(&t, &b, &sess, start, end, when, 0, None)
                    .unwrap();
                assert_eq!(changed.len(), exp["accepted"].as_u64().unwrap() as usize);
                assert_eq!(lab.signals.len() - signal_before, changed.len());
                if op["id"] == "recover" {
                    assert_eq!(changed.iter().filter(|x| x.revision == 2).count(), 1)
                }
                result = json!({"changed":changed});
                last = Some(t);
            }
            "drop" => {
                lab.change(key.clone(), false, true, true).unwrap();
                let expected =
                    expectation(&sess, 300, sess[0].start, sess[1].end, when, 0).unwrap();
                let missing = expected
                    .into_iter()
                    .filter(|t| !before.iter().any(|r| r.bar.start == *t))
                    .collect::<Vec<_>>();
                assert_eq!(
                    missing,
                    exp["gap_candidates"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(time)
                        .collect::<Vec<_>>()
                );
                assert_eq!(lab.issue(Lane::Stream), Err("offline"));
                result = json!({"missing":missing});
            }
            "reconnect" => lab.change(key.clone(), true, true, true).unwrap(),
            "late-old" => {
                let b = normalize("ws", &key.symbol, 300, when, &sess, &op["payload"]).unwrap();
                assert_eq!(lab.push(&old, &b), Err("late"));
                assert_eq!(lab.read().unwrap(), before)
            }
            "uncorroborated-stream" => {
                let t = lab.issue(Lane::Stream).unwrap();
                let b = normalize("ws", &key.symbol, 300, when, &sess, &op["payload"]).unwrap();
                lab.push(&t, &b).unwrap();
                lab.push(&t, &b).unwrap();
                assert_eq!(lab.provisional.len(), 1);
                assert_eq!(lab.read().unwrap(), before);
                assert_eq!(lab.signals.len(), signal_before);
            }
            "disable" => {
                lab.change(key.clone(), false, false, false).unwrap();
                assert!(lab.provisional.is_empty());
                assert_eq!(lab.issue(Lane::History), Err("offline"));
            }
            "late-disabled" => {
                let b = normalize("rest", &key.symbol, 300, when, &sess, &op["payload"]).unwrap();
                assert_eq!(
                    lab.reconcile(
                        last.as_ref().unwrap(),
                        &b,
                        &sess,
                        sess[0].start,
                        sess[1].end,
                        when,
                        0,
                        None
                    ),
                    Err("late")
                );
                assert_eq!(lab.read().unwrap(), before)
            }
            other => panic!("unhandled {other}"),
        }
        let rows = lab.read().unwrap();
        assert_eq!(rows.len(), exp["rows"].as_u64().unwrap() as usize);
        if let Some(value) = exp["close_at_20_55"].as_str() {
            assert_eq!(rows[1].bar.close, fixed(value, SCALE).unwrap())
        }
        if let Some(r) = exp["local_revision_20_55"].as_i64() {
            assert_eq!(rows[1].revision, r)
        }
        log.push(json!({"id":op["id"],"result":result,"rows":rows}));
    }
    let expected = f["transcript"]["final_rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| Stored {
            bar: expected_bar(r),
            revision: r["local_revision"].as_i64().unwrap(),
            known_at: timestamp(if r["start"] == "2027-01-05T20:50:00Z" {
                "2027-01-05T21:01:00Z"
            } else {
                "2027-01-05T21:15:02Z"
            })
            .unwrap(),
        })
        .collect::<Vec<_>>();
    assert_eq!(lab.read().unwrap(), expected);
    drop(lab);
    let mut reopened = Lab::open(&path, key.clone()).unwrap();
    assert_eq!(reopened.read().unwrap(), expected);
    let past = reopened
        .read_as_of(timestamp("2027-01-05T21:01:00Z").unwrap())
        .unwrap();
    assert_eq!(past.len(), 2);
    assert_eq!((past[1].bar.close, past[1].revision), (1030000, 1));
    assert_eq!(reopened.issue(Lane::History), Err("offline"));
    assert!(reopened.signals.is_empty());
    // Reconnected overlap after reopen, same payload: no new durable revision or lab event.
    assert_eq!(reopened.read().unwrap(), expected);
    reopened.change(key, true, true, true).unwrap();
    let t = reopened.issue(Lane::History).unwrap();
    let r = expected.iter().map(|x| x.bar.clone()).collect::<Vec<_>>();
    assert!(reopened
        .reconcile(
            &t,
            &r,
            &sess,
            sess[0].start,
            sess[1].end,
            time(&f["transcript"]["operations"][8]["received_at"]),
            0,
            None
        )
        .unwrap()
        .is_empty());
    assert_eq!(reopened.read().unwrap(), expected);
    assert!(reopened.signals.is_empty());

    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"wire":wire_results(),"transcript":log,"final":expected,"reopened":true,"duplicate_after_reopen":true})
        )
        .unwrap()
    );
}

use rnd005_cashflow::{journal::*, probe::*, revisions::*};
use serde_json::json;
fn main() {
    let path = std::env::args().nth(1).expect("fresh db path");
    assert!(!std::path::Path::new(&path).exists());
    let f = ext();
    let r = &f["revisions"];
    let scope = scope();
    let mut db = Journal::open(&path, scope.clone()).unwrap();
    let mut events = vec![];
    for (i, v) in r["observations"].as_array().unwrap().iter().enumerate() {
        let row = decode(v, &scope).unwrap();
        let accepted = db.apply(&[row], None).unwrap();
        assert_eq!(accepted.len(), if i == 2 || i == 4 { 0 } else { 1 });
        events.push(json!({"index":i,"accepted":accepted.len(),"rows":accepted}));
    }
    let mut queries = vec![];
    for q in r["queries"].as_array().unwrap() {
        let cut = ts(q, "cutoff").unwrap();
        let rows = db.read(cut).unwrap();
        let actual = as_of(&rows, &scope, cut);
        assert_eq!(actual, q["expected"]);
        queries.push(json!({"cutoff":q["cutoff"],"actual":actual,"visible":rows}));
    }
    let before = db.read(i64::MAX).unwrap();
    assert_eq!(before.len(), 3);
    drop(db);
    let mut db = Journal::open(&path, scope.clone()).unwrap();
    assert_eq!(db.read(i64::MAX).unwrap(), before);
    for v in r["observations"].as_array().unwrap() {
        assert!(db
            .apply(&[decode(v, &scope).unwrap()], None)
            .unwrap()
            .is_empty())
    }
    let checks = cases();
    assert!(checks.iter().all(|c| c["pass"] == true));
    println!("{}",serde_json::to_string_pretty(&json!({"checks":checks,"fingerprint":rnd005_cashflow::fingerprint_rows(&checks).to_string(),"events":events,"queries":queries,"history":before,"duplicate_after_reopen":true})).unwrap());
}

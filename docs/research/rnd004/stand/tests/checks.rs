use rnd004_futoi::{journal::*, probe::*, *};
fn scope() -> Scope {
    serde_json::from_value(runner()["context"].clone()).unwrap()
}
fn lab() -> Lab {
    let mut x = Lab::open(":memory:", scope()).unwrap();
    x.change(scope(), true, true, false).unwrap();
    x
}
fn rows(id: &str) -> Vec<Row> {
    decode_case(
        runner()["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap(),
    )
    .unwrap()
}
#[test]
fn pure_oracle() {
    let (checks, h) = simulate();
    assert_eq!(checks.len(), 54);
    assert!(checks.iter().all(|v| v["pass"] == true), "{checks:?}");
    assert_eq!((h["apim"].len(), h["iss"].len()), (6, 1))
}
#[test]
fn normalized_precision_boundaries() {
    let mut r = rows("fiz-first")[0].clone();
    assert_eq!(metrics(&r).unwrap().share, Some([80, 100]));
    r.long = i64::MAX;
    r.short_signed = -1;
    r.net = i64::MAX - 1;
    assert_eq!(metrics(&r), Err("overflow"));
    r.long = 0;
    r.short_signed = i64::MIN;
    r.net = i64::MIN;
    assert_eq!(metrics(&r), Err("overflow"));
    r.long = 0;
    r.short_signed = 0;
    r.net = 0;
    assert_eq!(metrics(&r).unwrap().imbalance, None);
}
#[test]
fn shape_column_order_and_missing() {
    let f = runner();
    let c = f["cases"][0].clone();
    let before = decode_case(&c).unwrap();
    let mut reordered = c.clone();
    reordered["payload"]["futoi"]["columns"]
        .as_array_mut()
        .unwrap()
        .reverse();
    reordered["payload"]["futoi"]["data"][0]
        .as_array_mut()
        .unwrap()
        .reverse();
    assert_eq!(decode_case(&reordered).unwrap(), before);
    let mut dup = c.clone();
    dup["payload"]["futoi"]["columns"][0] = dup["payload"]["futoi"]["columns"][1].clone();
    assert_eq!(decode_case(&dup), Err("shape"));
    let mut missing = c.clone();
    missing["payload"]["futoi"]["data"][0][6] = serde_json::Value::Null;
    assert_eq!(decode_case(&missing), Err("shape"));
}
#[test]
fn rollback_retry() {
    let mut x = lab();
    let rows = rows("next-slot");
    let t = x.issue(Lane::Futoi).unwrap();
    assert_eq!(x.apply(&t, &rows, Some(1)), Err("storage"));
    assert!(x.read_as_of(i64::MAX).unwrap().is_empty());
    assert_eq!(x.apply(&t, &rows, None).unwrap().len(), 2);
    let t = x.issue(Lane::Futoi).unwrap();
    assert!(x.apply(&t, &rows, None).unwrap().is_empty());
}
#[test]
fn late_generation_and_request_context() {
    let mut x = lab();
    let rows = rows("fiz-first");
    let a = x.issue(Lane::Futoi).unwrap();
    let b = x.issue(Lane::Futoi).unwrap();
    assert_eq!(x.apply(&a, &rows, None), Err("late"));
    x.apply(&b, &rows, None).unwrap();
    let pending = x.issue(Lane::Futoi).unwrap();
    x.change(
        Scope {
            profile: "other".into(),
            ..scope()
        },
        true,
        true,
        false,
    )
    .unwrap();
    assert!(x.read_as_of(i64::MAX).unwrap().is_empty());
    assert_eq!(x.apply(&pending, &rows, None), Err("late"));
    x.change(scope(), false, false, false).unwrap();
    assert_eq!(x.issue(Lane::Futoi), Err("offline"));
    assert_eq!(x.read_as_of(i64::MAX).unwrap().len(), 1);
    let mut y = lab();
    assert_eq!(y.apply(&pending, &rows, None), Err("late"));
}
#[test]
fn independent_lanes_and_scopes() {
    let mut x = lab();
    for mask in 0..4 {
        x.change(scope(), true, mask & 1 != 0, mask & 2 != 0)
            .unwrap();
        assert_eq!(x.issue(Lane::Futoi).is_ok(), mask & 1 != 0);
        assert!(!x.issue(Lane::Oi).is_ok());
        let mut s = scope();
        s.source = "SYNTHETIC/OI".into();
        s.channel = "fixture".into();
        x.change(s, true, mask & 1 != 0, mask & 2 != 0).unwrap();
        assert_eq!(x.issue(Lane::Oi).is_ok(), mask & 2 != 0);
        assert!(x.issue(Lane::Futoi).is_err());
    }
}
#[test]
fn ambiguity_and_older_changed_refused() {
    let mut x = lab();
    let r = rows("fiz-first");
    let c = rows("correction");
    let t = x.issue(Lane::Futoi).unwrap();
    x.apply(&t, &r, None).unwrap();
    let t = x.issue(Lane::Futoi).unwrap();
    x.apply(&t, &c, None).unwrap();
    let t = x.issue(Lane::Futoi).unwrap();
    assert!(x.apply(&t, &r, None).unwrap().is_empty());
    let mut bad = r.clone();
    bad[0].long += 1;
    bad[0].net += 1;
    let t = x.issue(Lane::Futoi).unwrap();
    assert_eq!(x.apply(&t, &bad, None), Err("late"));
    let mut same = c.clone();
    same[0].long += 1;
    same[0].net += 1;
    let t = x.issue(Lane::Futoi).unwrap();
    assert_eq!(x.apply(&t, &same, None), Err("ambiguous"));
    assert_eq!(x.read_as_of(i64::MAX).unwrap()[0].revision, 2);
}
#[test]
fn pure_scope_and_time() {
    let a = rows("fiz-first")[0].clone();
    let b = rows("yur-late")[0].clone();
    assert_eq!(delta(Some(&b), Some(&a), i64::MAX), Err("scope"));
    let c = rows("next-slot")[0].clone();
    assert_eq!(delta(Some(&c), Some(&a), a.known_at), Err("scope"));
    assert_eq!(delta(Some(&c), None, i64::MAX), Ok(None));
}

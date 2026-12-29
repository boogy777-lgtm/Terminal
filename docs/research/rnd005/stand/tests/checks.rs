use rnd005_cashflow::{journal::*, probe::*, revisions::*, *};
#[test]
fn all_oracle() {
    let rows = cases();
    assert_eq!(rows.len(), 85);
    let bad = rows
        .iter()
        .filter(|r| r["pass"] != true)
        .collect::<Vec<_>>();
    assert!(bad.is_empty(), "{bad:?}")
}
#[test]
fn overflow_and_exact_fraction() {
    let big = Q::decimal("170141183460469231731687303715884105727").unwrap();
    assert_eq!(big.checked_add(Q::ONE), Err("overflow"));
    assert_eq!(big.checked_mul(Q::integer(2).unwrap()), Err("overflow"));
    assert_eq!(Q::ONE.checked_div(Q::ZERO), Err("zero_denominator"));
    assert_eq!(
        Q::decimal("1.2")
            .unwrap()
            .checked_div(Q::decimal("3.6").unwrap())
            .unwrap()
            .text(),
        "1/3"
    );
    assert_eq!(Q::decimal("0.005").unwrap().text(), "0.005");
}
#[test]
fn journal_rollback_retry() {
    let f = ext();
    let s = scope();
    let x = f["revisions"]["observations"].as_array().unwrap();
    let a = decode(&x[0], &s).unwrap();
    let b = decode(&x[1], &s).unwrap();
    let mut db = Journal::open(":memory:", s.clone()).unwrap();
    assert_eq!(db.apply(&[a.clone(), b.clone()], Some(1)), Err("storage"));
    assert!(db.read(i64::MAX).unwrap().is_empty());
    assert_eq!(db.apply(&[a, b], None).unwrap().len(), 2);
    let c = decode(&x[3], &s).unwrap();
    assert_eq!(db.apply(&[c], None).unwrap().len(), 1);
    assert!(db
        .apply(&[decode(&x[4], &s).unwrap()], None)
        .unwrap()
        .is_empty());
    assert_eq!(db.read(i64::MAX).unwrap().len(), 3);
    let mut other = s;
    other.instrument = "OTHER".into();
    let mut row = decode(&x[0], &scope()).unwrap();
    row.scope = other;
    assert_eq!(db.apply(&[row], None), Err("scope"));
}

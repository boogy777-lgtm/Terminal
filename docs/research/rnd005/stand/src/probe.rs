use super::*;
use crate::revisions::*;
use serde_json::json;
pub fn ext() -> Value {
    serde_json::from_str(include_str!("../fixtures/extended.json")).unwrap()
}
pub fn old() -> Value {
    serde_json::from_str(include_str!("../fixtures/original-financial.json")).unwrap()
}
/// Exact comparison except the explicitly bounded absolute tolerance in original protocol.
fn equal(a: &Value, b: &Value, tolerance: Q) -> Check<bool> {
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (x, y) in a.iter().zip(b) {
                if !equal(x, y, tolerance)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Value::Object(a), Value::Object(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (key, x) in a {
                let Some(y) = b.get(key) else {
                    return Ok(false);
                };
                if !equal(x, y, tolerance)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Value::String(a), Value::String(b)) => match (Q::decimal(a), Q::decimal(b)) {
            (Ok(x), Ok(y)) => x.approx(y, tolerance),
            _ => Ok(a == b),
        },
        (Value::String(a), Value::Number(b)) => {
            Q::decimal(a)?.approx(Q::decimal(&b.to_string())?, tolerance)
        }
        _ => Ok(a == b),
    }
}
pub fn cases() -> Vec<Value> {
    let mut out = Vec::new();
    let legacy = old();
    for c in legacy.as_array().unwrap() {
        let actual = original(c);
        let pass = actual
            .as_ref()
            .is_ok_and(|v| equal(v, &c["expected"], Q::decimal("0.00000001").unwrap()) == Ok(true));
        out.push(json!({"id":c["id"],"pass":pass,"actual":actual}));
    }
    let f = ext();
    for c in f["cases"].as_array().unwrap() {
        let actual = extended(c);
        let wrapped = match &actual {
            Ok(v) => json!({"ok":v}),
            Err(e) => json!({"error":e}),
        };
        let pass = equal(&wrapped, &c["expected"], Q::ZERO) == Ok(true);
        out.push(json!({"id":c["id"],"pass":pass,"actual":wrapped}));
    }
    let local: Value =
        serde_json::from_str(include_str!("../fixtures/local-controls.json")).unwrap();
    for c in local.as_array().unwrap() {
        let actual = extended(c);
        let wrapped = match &actual {
            Ok(v) => json!({"ok":v}),
            Err(e) => json!({"error":e}),
        };
        let pass = equal(&wrapped, &c["expected"], Q::ZERO) == Ok(true);
        out.push(json!({"id":c["id"],"pass":pass,"actual":wrapped}));
    }
    let cases = &f["revisions"];
    let s = scope();
    let mut history = Vec::new();
    for (i, v) in cases["observations"].as_array().unwrap().iter().enumerate() {
        let row = decode(v, &s).unwrap();
        let accepted = plan(&history, &[row]).unwrap();
        let count = if i == 2 || i == 4 { 0 } else { 1 };
        out.push(
            json!({"id":format!("revision-{}",i+1),"pass":accepted.len()==count,"actual":accepted}),
        );
        history.extend(accepted)
    }
    for (i, q) in cases["queries"].as_array().unwrap().iter().enumerate() {
        let actual = as_of(&history, &s, ts(q, "cutoff").unwrap());
        out.push(json!({"id":format!("asof-{}",i+1),"pass":equal(&actual,&q["expected"],Q::ZERO)==Ok(true),"actual":actual}));
    }
    out
}

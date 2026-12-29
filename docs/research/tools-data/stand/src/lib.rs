//! Synthetic data-boundary probe. No I/O, wall clock, credentials or provider client.
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
pub struct Contract {
    version: u8,
    scalars: BTreeMap<String, Scalar>,
    tools: BTreeMap<String, Dataset>,
}
#[derive(Deserialize)]
struct Scalar {
    encoding: String,
    scale: u32,
    bound: String,
}
#[derive(Deserialize)]
struct Dataset {
    kind: String,
    fields: BTreeMap<String, String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    pub tool: String,
    pub expected: String,
    pub row: Row,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    kind: String,
    source: String,
    board: String,
    instrument: String,
    known_at: i64,
    as_of: i64,
    ttl: i64,
    data: BTreeMap<String, Value>,
}
pub fn contract() -> Contract {
    serde_json::from_str(include_str!("../contracts/v1.json")).unwrap()
}
pub fn cases() -> Vec<Case> {
    serde_json::from_str(include_str!("../fixtures/bt-cases.json")).unwrap()
}
type Check<T> = Result<T, &'static str>;

// No f64 parse: reject excess scale/overflow, including values disguised as scientific notation.
fn fixed(s: &str, scale: u32) -> Check<i64> {
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |x| (true, x));
    let (a, b) = match s.split_once('.') {
        Some((_, "")) => return Err("encoding"),
        Some(p) => p,
        None => (s, ""),
    };
    if a.is_empty()
        || (a.len() > 1 && a.starts_with('0'))
        || !a.bytes().chain(b.bytes()).all(|x| x.is_ascii_digit())
    {
        return Err("encoding");
    }
    if b.len() > scale as usize {
        return Err("precision");
    }
    let sign = if neg { "-" } else { "" };
    format!("{sign}{a}{b}{}", "0".repeat(scale as usize - b.len()))
        .parse::<i64>()
        .map_err(|_| "range")
}
fn valid_date(s: &str) -> bool {
    let v = s.as_bytes();
    if v.len() != 10
        || v[4] != b'-'
        || v[7] != b'-'
        || !v
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let y: u32 = s[..4].parse().unwrap();
    let m: u32 = s[5..7].parse().unwrap();
    let d: u32 = s[8..].parse().unwrap();
    let max = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)) => 29,
        2 => 28,
        _ => 0,
    };
    y > 0 && d > 0 && d <= max
}
fn ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}
fn scalar(x: &Scalar, v: &Value) -> Check<Option<i64>> {
    let string = || v.as_str().ok_or("encoding");
    let n = match x.encoding.as_str() {
        "decimal" => Some(fixed(string()?, x.scale)?),
        "int" => Some(v.as_i64().ok_or("encoding")?),
        "bool" => {
            v.as_bool().ok_or("encoding")?;
            None
        }
        kind => {
            let s = string()?;
            match kind {
                "date" if !valid_date(s) => return Err("date"),
                "tag" if !ident(s) => return Err("encoding"),
                // Synthetic profiles specify RUB; restricting the domain here is not an ISO currency-list implementation.
                "currency" if s != "RUB" => return Err("currency"),
                "side" if !matches!(s, "call" | "put") => return Err("side"),
                "cat" if !matches!(s, "individual" | "legal") => return Err("category"),
                "tag" | "currency" | "cat" | "side" | "date" => {}
                _ => return Err("schema"),
            };
            None
        }
    };
    if let Some(n) = n {
        if (x.bound == "positive" && n <= 0) || (x.bound == "nonnegative" && n < 0) {
            return Err("range");
        }
    }
    Ok(n)
}
/// Validates a selected calculation projection, not the availability of the entire tool's UI.
pub fn validate(c: &Contract, tool: &str, r: &Row) -> Check<()> {
    if c.version != 1 {
        return Err("version");
    }
    let s = c.tools.get(tool).ok_or("tool")?;
    if s.kind != r.kind {
        return Err("kind");
    }
    if r.source != "SYNTHETIC" {
        return Err("source");
    }
    if !ident(&r.board) || !ident(&r.instrument) {
        return Err("identity");
    }
    if r.known_at < 0 || r.as_of < 0 || r.ttl < 0 {
        return Err("range");
    }
    if r.known_at > r.as_of {
        return Err("future");
    }
    if r.as_of - r.known_at > r.ttl {
        return Err("stale");
    }
    if r.data.keys().any(|k| !s.fields.contains_key(k)) {
        return Err("unknown");
    }
    let mut n = BTreeMap::<&str, i64>::new();
    for (k, t) in &s.fields {
        let v = r.data.get(k).filter(|x| !x.is_null()).ok_or("missing")?;
        if let Some(q) = scalar(c.scalars.get(t).ok_or("schema")?, v)? {
            n.insert(k, q);
        }
    }
    let d = &r.data;
    match tool {
        "BT-01" => {
            if n["high"] < n["open"].max(n["close"]) || n["low"] > n["open"].min(n["close"]) {
                return Err("range");
            }
            if n["end"] - n["start"] != n["interval"] {
                return Err("interval");
            }
            if d["closed"] != true {
                return Err("provisional");
            }
            if n["end"] > r.known_at {
                return Err("future");
            }
        }
        "BT-02" if n["trade"] % n["tick"] != 0 => return Err("off-tick"),
        "BT-04" => {
            if d["pay_day"].as_str() > d["ofr_day"].as_str() {
                return Err("horizon");
            }
            if n["remaining"] < 0 || n["amort"] < 0 {
                return Err("range");
            }
            if i128::from(n["amort"]) + i128::from(n["remaining"]) > i128::from(n["face"]) {
                return Err("range");
            }
        }
        "BT-05" | "BT-08" if n["expiry"] <= r.as_of => return Err("expired"),
        "BT-06" if n["price"] <= 0 => return Err("range"),
        "BT-07" if n["capital"] < 0 || n["monthly"] < 0 => return Err("range"),
        "BT-08" if n["bid"] > n["ask"] => return Err("range"),
        "BT-09" if n["base"] <= 0 || n["price"] < 0 => return Err("range"),
        "BT-11" if d["kind"] != "dividend" => return Err("kind"),
        "BT-12" => {
            if d["closed"] != true {
                return Err("provisional");
            }
            if n["end"] > r.known_at {
                return Err("future");
            }
            if n["sequence"] <= n["previous"] {
                return Err("duplicate");
            }
            if n["sequence"] - n["previous"] != 1 {
                return Err("gap");
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn rows() -> Vec<(String, String, String, String)> {
    let c = contract();
    let mut ids = BTreeSet::new();
    cases()
        .into_iter()
        .map(|t| {
            assert!(ids.insert(t.id.clone()));
            let actual = validate(&c, &t.tool, &t.row)
                .err()
                .unwrap_or("ok")
                .to_string();
            (t.tool, t.id, t.expected, actual)
        })
        .collect()
}
/// Standalone native/Wasm parity probe; zero means every embedded case returned its prescribed status.
#[no_mangle]
pub extern "C" fn case_count() -> u32 {
    cases().len() as u32
}
#[no_mangle]
pub extern "C" fn mismatch_count() -> u32 {
    rows().iter().filter(|r| r.2 != r.3).count() as u32
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_external_vectors() {
        for (tool, id, expected, actual) in rows() {
            assert_eq!(actual, expected, "{tool} {id}")
        }
    }
    #[test]
    fn every_tool_exercises_failures() {
        let all = rows();
        for i in 1..=12 {
            let tool = format!("BT-{i:02}");
            for e in ["ok", "missing", "stale", "future", "source", "unknown"] {
                assert!(all.iter().any(|r| r.0 == tool && r.3 == e));
            }
        }
    }
    #[test]
    fn scale_is_exact() {
        assert_eq!(fixed("-0.05", 2), Ok(-5));
        for s in ["1e4", "01", "NaN", "-", "12.", "0,2", "9_0"] {
            assert_eq!(fixed(s, 4), Err("encoding"));
        }
        assert_eq!(fixed("1.234", 2), Err("precision"));
        assert_eq!(fixed("99999999999999999999999999990.00", 2), Err("range"));
    }
    #[test]
    fn calendar() {
        assert!(valid_date("2000-02-29"));
        for d in [
            "1900-02-29",
            "2025-00-01",
            "2025-04-31",
            "0000-01-01",
            "2025-01-00",
            "2025-é-10",
        ] {
            assert!(!valid_date(d))
        }
    }
}

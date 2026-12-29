//! Observation history: synthetic local publication/receipt and revision, no broker/client.
use super::{date, funding, txt, Check};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Scope {
    pub profile: String,
    pub source: String,
    pub scenario: String,
    pub instrument: String,
    pub currency: String,
    pub period: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Observation {
    pub scope: Scope,
    pub stage: String,
    pub revision: i64,
    pub event_at: i64,
    pub published_at: i64,
    pub known_at: i64,
    pub input: Value,
}
pub fn scope() -> Scope {
    Scope {
        profile: "LAB".into(),
        source: "SYNTHETIC".into(),
        scenario: "LAB-2-LONG".into(),
        instrument: "LAB-PERP".into(),
        currency: "RUB".into(),
        period: "2027-01-05".into(),
    }
}
pub fn ts(v: &Value, k: &str) -> Check<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(txt(v, k)?).map_err(|_| "time")?;
    if t.timestamp() < 0 || t.timestamp_subsec_nanos() != 0 {
        return Err("time");
    }
    Ok(t.timestamp())
}
pub fn decode(v: &Value, s: &Scope) -> Check<Observation> {
    if s.source != "SYNTHETIC"
        || v["instrument"] != s.instrument
        || v["settlement_currency"] != s.currency
        || v["period"] != s.period
        || !date(&s.period)
    {
        return Err("scope");
    }
    let stage = txt(v, "stage")?;
    let revision = v["revision"].as_i64().ok_or("revision")?;
    if revision <= 0 {
        return Err("revision");
    }
    let (event_at, published_at, known_at) = (
        ts(v, "event_at")?,
        ts(v, "published_at")?,
        ts(v, "received_at")?,
    );
    if event_at > published_at || published_at > known_at {
        return Err("time");
    }
    let input = json!({"side":v["side"],"count":v["count"],"multiplier":v["multiplier"],"price":v["price"],"rate_unit":v["rate_unit"],"rate":v["rate"],"currency":s.currency,"stage":stage});
    // An explicit hypothetical position independent of any actual portfolio. Same scenario cannot change quantity.
    if input["side"] != 1 || input["count"] != 2 {
        return Err("scenario");
    }
    funding(&input)?;
    Ok(Observation {
        scope: s.clone(),
        stage: stage.into(),
        revision,
        event_at,
        published_at,
        known_at,
        input,
    })
}
pub fn plan(history: &[Observation], batch: &[Observation]) -> Check<Vec<Observation>> {
    let mut state = history.to_vec();
    let mut changed = Vec::new();
    for r in batch {
        if r.known_at < r.published_at || r.published_at < r.event_at || r.revision <= 0 {
            return Err("time");
        }
        if r.scope.source != "SYNTHETIC"
            || r.input["stage"] != r.stage
            || r.input["currency"] != r.scope.currency
            || r.input["side"] != 1
            || r.input["count"] != 2
        {
            return Err("scope");
        }
        funding(&r.input)?;
        let versions = state
            .iter()
            .filter(|x| x.scope == r.scope && x.stage == r.stage)
            .collect::<Vec<_>>();
        if let Some(old) = versions.iter().find(|x| x.revision == r.revision) {
            let mut copy = r.clone();
            copy.known_at = old.known_at;
            if **old == copy {
                continue;
            } else {
                return Err("conflict");
            }
        }
        if let Some(latest) = versions.iter().max_by_key(|x| x.revision) {
            if latest.revision.checked_add(1) != Some(r.revision)
                || r.published_at <= latest.published_at
                || r.known_at < latest.known_at
                || r.event_at != latest.event_at
            {
                return Err("late");
            }
        } else if r.revision != 1 {
            return Err("revision");
        }
        changed.push(r.clone());
        state.push(r.clone());
    }
    Ok(changed)
}
pub fn as_of(h: &[Observation], scope: &Scope, cut: i64) -> Value {
    let mut stages = BTreeMap::<&str, &Observation>::new();
    for r in h {
        if &r.scope == scope
            && r.known_at <= cut
            && stages
                .get(r.stage.as_str())
                .is_none_or(|o| o.revision < r.revision)
        {
            stages.insert(&r.stage, r);
        }
    }
    match stages.get("final").or_else(|| stages.get("indicative")) {
        None => json!({"stage":null,"revision":null,"cash":null}),
        Some(o) => {
            json!({"stage":o.stage,"revision":o.revision,"cash":funding(&o.input).expect("validated observation")})
        }
    }
}

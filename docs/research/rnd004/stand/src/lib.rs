//! Synthetic family report; no client or transport. Exact whole contracts and exact rational metrics.
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
pub type Check<T> = Result<T, &'static str>;
pub const DELAY: i64 = 15 * 86400;
pub const COLUMNS: [&str; 13] = [
    "sess_id",
    "seqnum",
    "tradedate",
    "tradetime",
    "ticker",
    "clgroup",
    "pos",
    "pos_long",
    "pos_short",
    "pos_long_num",
    "pos_short_num",
    "systime",
    "trade_session_date",
];
pub fn timestamp(s: &str) -> Check<i64> {
    let t = DateTime::parse_from_rfc3339(s).map_err(|_| "time")?;
    if t.timestamp() < 0 || t.timestamp_subsec_nanos() != 0 {
        return Err("time");
    }
    Ok(t.timestamp())
}
pub fn msk(s: &str) -> Check<i64> {
    let n = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map_err(|_| "time")?;
    let t = FixedOffset::east_opt(3 * 3600)
        .unwrap()
        .from_local_datetime(&n)
        .single()
        .ok_or("time")?
        .timestamp();
    if t < 0 {
        return Err("time");
    }
    Ok(t)
}
fn date(s: &str) -> bool {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub start: i64,
    pub end: i64,
    pub trade_session_date: String,
    pub sess_id: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct FamilyKey {
    pub family: String,
    pub group: String,
    pub trade_session_date: String,
    pub exchange_time: i64,
    pub sess_id: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Row {
    pub family: String,
    pub group: String,
    pub trade_session_date: String,
    pub exchange_time: i64,
    pub publication: i64,
    pub known_at: i64,
    pub net: i64,
    pub long: i64,
    pub short_signed: i64,
    pub long_count: i64,
    pub short_count: i64,
    pub seqnum: i64,
    pub sess_id: i64,
}
impl Row {
    pub fn key(&self) -> FamilyKey {
        FamilyKey {
            family: self.family.clone(),
            group: self.group.clone(),
            trade_session_date: self.trade_session_date.clone(),
            exchange_time: self.exchange_time,
            sess_id: self.sess_id,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Metrics {
    pub gross: i64,
    pub share: Option<[i64; 2]>,
    pub imbalance: Option<[i64; 2]>,
}
pub fn metrics(r: &Row) -> Check<Metrics> {
    if r.short_signed > 0 {
        return Err("invalid_short_sign");
    }
    if r.long < 0 || r.long_count < 0 || r.short_count < 0 {
        return Err("position");
    }
    if r.long.checked_add(r.short_signed) != Some(r.net) {
        return Err("net_mismatch");
    }
    let gross = r.long.checked_sub(r.short_signed).ok_or("overflow")?;
    let frac = |n| if gross == 0 { None } else { Some([n, gross]) };
    Ok(Metrics {
        gross,
        share: frac(r.long),
        imbalance: frac(r.net),
    })
}
/// Channel delay is synthetic 15-day fixed-seconds model. Systime is interpreted
/// as publication only in this fixture; calendar and entitlement local.
pub fn decode(
    family: &str,
    channel: &str,
    entitled: bool,
    received_at: i64,
    calendar: &[Session],
    payload: &Value,
) -> Check<Vec<Row>> {
    if received_at < 0 {
        return Err("time");
    }
    let delay = match channel {
        "apim" if entitled => 0,
        "apim" => return Err("denied"),
        "iss" => DELAY,
        _ => return Err("channel"),
    };
    if calendar.is_empty()
        || calendar
            .iter()
            .any(|s| s.start < 0 || s.end <= s.start || !date(&s.trade_session_date))
        || calendar.windows(2).any(|s| s[0].end > s[1].start)
    {
        return Err("calendar");
    }
    let columns = payload["futoi"]["columns"].as_array().ok_or("shape")?;
    let data = payload["futoi"]["data"].as_array().ok_or("shape")?;
    if columns.len() != COLUMNS.len() || data.len() > 10000 {
        return Err("shape");
    }
    let index = columns
        .iter()
        .enumerate()
        .map(|(i, c)| c.as_str().map(|n| (n, i)).ok_or("shape"))
        .collect::<Check<BTreeMap<_, _>>>()?;
    if index.len() != columns.len() || COLUMNS.iter().any(|k| !index.contains_key(k)) {
        return Err("shape");
    }
    let mut rows = Vec::new();
    let mut unique = BTreeSet::new();
    for v in data {
        let a = v.as_array().ok_or("shape")?;
        if a.len() != columns.len() {
            return Err("shape");
        }
        let txt = |k: &str| a[index[k]].as_str().ok_or("shape");
        let int = |k: &str| a[index[k]].as_i64().ok_or("shape");
        if txt("ticker")? != family {
            return Err("wrong_scope");
        }
        let group = txt("clgroup")?;
        if !matches!(group, "FIZ" | "YUR") {
            return Err("group");
        }
        let td = txt("trade_session_date")?;
        let sess_id = int("sess_id")?;
        let exchange_time = msk(&format!("{} {}", txt("tradedate")?, txt("tradetime")?))?;
        let publication = msk(txt("systime")?)?;
        if publication < exchange_time {
            return Err("time");
        }
        if !calendar.iter().any(|s| {
            s.sess_id == sess_id
                && s.trade_session_date == td
                && exchange_time >= s.start
                && exchange_time < s.end
                && (exchange_time - s.start) % 300 == 0
        }) {
            return Err("calendar");
        }
        let available = publication.checked_add(delay).ok_or("time")?;
        if received_at < available {
            return Err("before_documented_delay_floor");
        }
        let r = Row {
            family: family.into(),
            group: group.into(),
            trade_session_date: td.into(),
            exchange_time,
            publication,
            known_at: received_at.max(available),
            net: int("pos")?,
            long: int("pos_long")?,
            short_signed: int("pos_short")?,
            long_count: int("pos_long_num")?,
            short_count: int("pos_short_num")?,
            seqnum: int("seqnum")?,
            sess_id,
        };
        if r.seqnum < 0
            || r.seqnum > i32::MAX as i64
            || r.sess_id < 0
            || r.sess_id > i32::MAX as i64
        {
            return Err("position");
        }
        metrics(&r)?;
        if !unique.insert(r.key()) {
            return Err("duplicate");
        }
        rows.push(r)
    }
    rows.sort_by_key(Row::key);
    Ok(rows)
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContractOi {
    pub family: String,
    pub contract: String,
    pub expiry: String,
    pub oi: i64,
    pub received_at: i64,
}
pub fn project_family_to_contract(_: &Row, _: &ContractOi) -> Check<()> {
    Err("family-not-contract")
}
pub fn infer_people_from_oi(_: &ContractOi) -> Check<()> {
    Err("oi-not-people")
}
#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Delta {
    pub long: i64,
    pub short: i64,
    pub net: i64,
}
/// Exact pair of observations selected at a shared decision cutoff.
pub fn delta(r: Option<&Row>, p: Option<&Row>, cutoff: i64) -> Check<Option<Delta>> {
    match (r, p) {
        (Some(r), Some(p))
            if p.family == r.family
                && p.group == r.group
                && p.exchange_time < r.exchange_time
                && p.known_at <= cutoff
                && r.known_at <= cutoff =>
        {
            Ok(Some(Delta {
                long: r.long.checked_sub(p.long).ok_or("overflow")?,
                short: r
                    .short_signed
                    .checked_sub(p.short_signed)
                    .ok_or("overflow")?,
                net: r.net.checked_sub(p.net).ok_or("overflow")?,
            }))
        }
        (Some(_), Some(_)) => Err("scope"),
        _ => Ok(None),
    }
}
#[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
pub mod journal;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub row: Row,
    pub revision: i64,
}
/// Equal provider observations at original publication are idempotent even after correction.
/// Differing older or equal-publication observations fail closed; this is lab policy, not exchange guarantee.
pub fn plan(history: &[Stored], rows: &[Row]) -> Check<Vec<Stored>> {
    let mut visited = BTreeSet::new();
    let mut result = Vec::new();
    for r in rows {
        metrics(r)?;
        if r.known_at < r.publication {
            return Err("early");
        }
        if !visited.insert(r.key()) {
            return Err("duplicate");
        }
        let versions = history
            .iter()
            .filter(|x| x.row.key() == r.key())
            .collect::<Vec<_>>();
        if versions.iter().any(|s| {
            let mut x = r.clone();
            x.known_at = s.row.known_at;
            x == s.row
        }) {
            continue;
        }
        let revision = if let Some(latest) = versions.iter().max_by_key(|s| s.revision) {
            if r.publication < latest.row.publication || r.known_at < latest.row.known_at {
                return Err("late");
            }
            if r.publication == latest.row.publication {
                return Err("ambiguous");
            }
            latest.revision.checked_add(1).ok_or("overflow")?
        } else {
            1
        };
        result.push(Stored {
            row: r.clone(),
            revision,
        })
    }
    result.sort_by_key(|s| s.row.key());
    Ok(result)
}
pub fn as_of(history: &[Stored], cutoff: i64) -> Vec<Stored> {
    let mut map: BTreeMap<FamilyKey, Stored> = BTreeMap::new();
    for s in history {
        if s.row.known_at <= cutoff
            && map
                .get(&s.row.key())
                .is_none_or(|old| old.revision < s.revision)
        {
            map.insert(s.row.key(), s.clone());
        }
    }
    map.into_values().collect()
}
pub mod probe;
#[no_mangle]
pub extern "C" fn mismatch_count() -> u32 {
    probe::simulate()
        .0
        .iter()
        .filter(|x| x["pass"] != true)
        .count() as u32
}
#[no_mangle]
pub extern "C" fn case_count() -> u32 {
    probe::simulate().0.len() as u32
}
/// Conservative daily closing sample: require the calendar's final expected slot of that
/// trading date; if group is absent, do not silently substitute an earlier intraday row.
pub fn day_sample<'a>(
    rows: &'a [Stored],
    calendar: &[Session],
    day: &str,
    group: &str,
    cutoff: i64,
) -> Option<&'a Row> {
    let session = calendar
        .iter()
        .filter(|s| s.trade_session_date == day)
        .max_by_key(|s| s.end)?;
    let t = session.end.checked_sub(300)?;
    if t < session.start || cutoff < session.end {
        return None;
    }
    rows.iter()
        .filter(|r| {
            r.row.trade_session_date == day
                && r.row.group == group
                && r.row.sess_id == session.sess_id
                && r.row.exchange_time == t
                && r.row.known_at <= cutoff
        })
        .max_by_key(|r| r.revision)
        .map(|r| &r.row)
}

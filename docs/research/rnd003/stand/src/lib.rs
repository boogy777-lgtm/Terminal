//! RND-003: pure source-boundary normalization; deliberately no transport or wall-clock.
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub type Check<T> = Result<T, &'static str>;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub start: i64,
    pub end: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bar {
    pub start: i64,
    pub end: i64,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: i64,
}
pub const SCALE: u32 = 4;
pub fn timestamp(s: &str) -> Check<i64> {
    let t = DateTime::parse_from_rfc3339(s).map_err(|_| "timestamp")?;
    if t.timestamp_subsec_nanos() != 0 || t.timestamp() < 0 {
        return Err("timestamp");
    }
    Ok(t.timestamp())
}
pub fn fixed(s: &str, scale: u32) -> Check<i64> {
    if scale > 9 || s.len() > 32 {
        return Err("decimal");
    }
    let (sign, s) = s.strip_prefix('-').map_or(("", s), |a| ("-", a));
    let (wh, frac) = s.split_once('.').unwrap_or((s, ""));
    if wh.is_empty()
        || (wh.len() > 1 && wh.starts_with('0'))
        || s.ends_with('.')
        || !wh.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
        || frac.len() > scale as usize
    {
        return Err("decimal");
    }
    format!(
        "{sign}{wh}{frac}{}",
        "0".repeat(scale as usize - frac.len())
    )
    .parse()
    .map_err(|_| "decimal")
}
fn numeric(v: &Value, rest: bool, scale: u32) -> Check<i64> {
    let s = if rest {
        let m = v.as_object().ok_or("shape")?;
        if m.len() != 1 {
            return Err("shape");
        }
        v["value"].as_str()
    } else {
        v.as_str()
    };
    fixed(s.ok_or("shape")?, scale)
}
pub fn sessions_ok(s: &[Session], interval: i64) -> bool {
    interval > 0
        && !s.is_empty()
        && s.iter()
            .all(|x| x.start >= 0 && x.end > x.start && (x.end - x.start) % interval == 0)
        && s.windows(2).all(|w| w[0].end <= w[1].start)
}
/// Requires session-aligned bars, e.g. a synthetic M5 window; supports signed prices.
pub fn normalize(
    channel: &str,
    symbol: &str,
    interval: i64,
    received_at: i64,
    sessions: &[Session],
    payload: &Value,
) -> Check<Vec<Bar>> {
    if !sessions_ok(sessions, interval) || received_at < 0 {
        return Err("calendar");
    }
    let rest = match channel {
        "rest" => true,
        "ws" => false,
        _ => return Err("channel"),
    };
    let body = if rest || payload["type"].is_null() {
        payload
    } else {
        if payload["type"] != "DATA" || payload["subscription_type"] != "BARS" {
            return Err("shape");
        }
        &payload["payload"]
    };
    if body["symbol"] != symbol {
        return Err("symbol");
    }
    let bars = body["bars"].as_array().ok_or("shape")?;
    if bars.is_empty() || bars.len() > 10000 {
        return Err("shape");
    }
    let mut result = Vec::new();
    for v in bars {
        let start = timestamp(v["timestamp"].as_str().ok_or("timestamp")?)?;
        let end = start.checked_add(interval).ok_or("calendar")?;
        if start > received_at {
            return Err("future");
        }
        if !sessions
            .iter()
            .any(|s| start >= s.start && end <= s.end && (start - s.start) % interval == 0)
        {
            return Err("calendar");
        }
        let dec = |k: &str, scale| numeric(&v[k], rest, scale);
        let b = Bar {
            start,
            end,
            open: dec("open", SCALE)?,
            high: dec("high", SCALE)?,
            low: dec("low", SCALE)?,
            close: dec("close", SCALE)?,
            volume: dec("volume", 0)?,
        };
        if b.high < b.open.max(b.close) || b.low > b.open.min(b.close) || b.volume < 0 {
            return Err("range");
        }
        result.push(b);
    }
    result.sort_by_key(|b| b.start);
    if result.windows(2).any(|w| w[0].start == w[1].start) {
        return Err("duplicate");
    }
    Ok(result)
}
/// Returns expected complete bars at a local decision watermark. Never extrapolates outside sessions.
pub fn expectation(
    sessions: &[Session],
    interval: i64,
    start: i64,
    end: i64,
    as_of: i64,
    delay: i64,
) -> Check<Vec<i64>> {
    if !sessions_ok(sessions, interval) || start < 0 || end <= start || delay < 0 || as_of < 0 {
        return Err("calendar");
    }
    let stop = as_of.checked_sub(delay).ok_or("calendar")?.min(end);
    let mut out = Vec::new();
    for s in sessions {
        let left = start.max(s.start);
        let right = s.end.min(stop);
        if right <= left {
            continue;
        }
        if (left - s.start) % interval != 0 {
            return Err("calendar");
        }
        let mut t = left;
        while let Some(next) = t.checked_add(interval) {
            if next > right {
                break;
            }
            if out.len() >= 10000 {
                return Err("calendar");
            }
            out.push(t);
            t = next;
        }
    }
    Ok(out)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quote {
    pub time: i64,
    pub last: i64,
    pub bid: Option<i64>,
    pub bid_time: Option<i64>,
    pub ask: Option<i64>,
    pub ask_time: Option<i64>,
    pub volume: i64,
    pub turnover: i64,
}
pub fn quote(symbol: &str, received_at: i64, payload: &Value, channel: &str) -> Check<Quote> {
    let (r, rest) = match channel {
        "quote-rest" => (&payload["quote"], true),
        "quote-ws" => {
            let body = if payload["type"].is_null() {
                payload
            } else {
                if payload["type"] != "DATA" || payload["subscription_type"] != "QUOTES" {
                    return Err("shape");
                }
                &payload["payload"]
            };
            let v = body["quote"].as_array().ok_or("shape")?;
            if v.len() != 1 {
                return Err("shape");
            }
            (&v[0], false)
        }
        _ => return Err("channel"),
    };
    if r["symbol"] != symbol || (rest && payload["symbol"] != symbol) {
        return Err("symbol");
    }
    let ts = timestamp(r["timestamp"].as_str().ok_or("timestamp")?)?;
    if ts > received_at {
        return Err("future");
    }
    let side = |name: &str| -> Check<(Option<i64>, Option<i64>)> {
        let size = &r[format!("{name}_size")];
        let at = &r[format!("{name}_time")];
        let value = &r[name];
        if size.is_null() && at.is_null() {
            if value.is_null() || numeric(value, rest, SCALE)? == 0 {
                return Ok((None, None));
            }
            return Err("quote-side");
        }
        let n = numeric(size, rest, 0)?;
        if n < 0 {
            return Err("range");
        }
        if n == 0 {
            return Ok((None, None));
        }
        let when = timestamp(at.as_str().ok_or("timestamp")?)?;
        if when > received_at {
            return Err("future");
        }
        Ok((Some(numeric(value, rest, SCALE)?), Some(when)))
    };
    let (bid, bid_time) = side("bid")?;
    let (ask, ask_time) = side("ask")?;
    if bid.zip(ask).is_some_and(|(b, a)| b > a) {
        return Err("range");
    }
    let volume = numeric(&r["volume"], rest, 0)?;
    let turnover = numeric(&r["turnover"], rest, SCALE)?;
    if volume < 0 || turnover < 0 {
        return Err("range");
    }
    Ok(Quote {
        time: ts,
        last: numeric(&r["last"], rest, SCALE)?,
        bid,
        bid_time,
        ask,
        ask_time,
        volume,
        turnover,
    })
}
pub mod probe;
#[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
pub mod replay;
#[no_mangle]
pub extern "C" fn mismatch_count() -> u32 {
    probe::wire_results()
        .iter()
        .filter(|x| x["pass"] != true)
        .count() as u32
}
#[no_mangle]
pub extern "C" fn case_count() -> u32 {
    probe::wire_results().len() as u32
}

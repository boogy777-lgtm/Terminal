//! Strict, bounded local replay of complete uncompressed quote frames.
//! This module does not open a connection or collect market data.
use crate::{Error, Limits, Quote};
use serde::Deserialize;
use terminal_input::Object;
use tv_vnquants::chart::OHLCV;
use tv_vnquants::quote::{models::QuoteValue, utils::merge_quotes};

pub use tv_vnquants::DataPoint;

/// Converts already-decoded SDK points before `HistoricalState::finalize`.
///
/// The transport must bound the input before decoding; this function enforces
/// only the row budget, not wire or decoded byte limits. Slots are explicit,
/// sorted, nonoverlapping half-open intervals in seconds. The SDK's point
/// index is batch-relative, not a persistent bar identifier or revision.
pub fn history_rows(
    points: &[DataPoint],
    slots: &[crate::Range],
    budget: crate::reconnect::Budget,
) -> Result<Vec<crate::reconnect::Bar>, crate::Error> {
    if points.len() > budget.rows {
        return Err(Error::Bounds);
    }
    if slots.iter().any(|slot| slot.start >= slot.end)
        || slots.windows(2).any(|pair| pair[0].end > pair[1].start)
    {
        return Err(Error::Invalid);
    }

    let mut rows = Vec::with_capacity(points.len());
    for point in points {
        let len = point.value.len();
        if !matches!(len, 5 | 6) {
            return Err(Error::Invalid);
        }
        let timestamp = point.value[0];
        if !timestamp.is_finite()
            || timestamp.fract() != 0.0
            || timestamp.abs() > ((1u64 << 53) - 1) as f64
        {
            return Err(Error::Invalid);
        }
        let timestamp = point.timestamp();
        let slot = slots
            .binary_search_by_key(&timestamp, |slot| slot.start)
            .ok()
            .map(|index| slots[index])
            .ok_or(Error::Invalid)?;
        let open = Some(point.open());
        let high = Some(point.high());
        let low = Some(point.low());
        let close = Some(point.close());
        let volume = (len == 6).then(|| point.volume());
        if !crate::valid_ohlcv(open, high, low, close, volume) {
            return Err(Error::Invalid);
        }
        rows.push(crate::reconnect::Bar {
            slot,
            exchange_time: None,
            open,
            high,
            low,
            close,
            volume,
            finality: crate::Finality::Unknown,
        });
    }
    Ok(rows)
}

pub struct QuoteFeed {
    session: String,
    instrument: String,
    limits: Limits,
    value: QuoteValue,
}

impl QuoteFeed {
    pub fn new(session: &str, instrument: &str, limits: Limits) -> Result<Self, Error> {
        if [session, instrument]
            .into_iter()
            .any(|label| label.trim().is_empty() || label.len() > limits.label_bytes)
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            session: session.to_owned(),
            instrument: instrument.to_owned(),
            limits,
            value: QuoteValue::default(),
        })
    }

    /// Commits only when every message in the frame has been validated.
    pub fn apply_frame(&mut self, frame: &[u8]) -> Result<usize, Error> {
        if frame.len() > self.limits.frame_bytes {
            return Err(Error::Bounds);
        }
        let frame = std::str::from_utf8(frame).map_err(|_| Error::Malformed)?;
        if frame.is_empty() {
            return Err(Error::Malformed);
        }
        let mut rest = frame;
        let mut value = self.value;
        let mut messages = 0usize;
        let mut accepted = 0usize;
        while !rest.is_empty() {
            messages = messages.checked_add(1).ok_or(Error::Bounds)?;
            if messages > self.limits.batch {
                return Err(Error::Bounds);
            }
            let (payload, tail) = split_message(rest, self.limits.message_bytes)?;
            rest = tail;
            if let Some(heartbeat) = payload.strip_prefix("~h~") {
                if heartbeat.is_empty() || !heartbeat.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Error::Malformed);
                }
                continue;
            }
            let Object(message): Object<Message> =
                serde_json::from_str(payload).map_err(|_| Error::Malformed)?;
            let (session, Object(data)) = message.params;
            if message.method != "qsd"
                || session != self.session
                || data.name != self.instrument
                || data.status != "ok"
            {
                return Err(Error::Invalid);
            }
            let projection = data.value;
            if projection
                .lp_time
                .is_some_and(|time| time > (1u64 << 53) - 1)
            {
                return Err(Error::Invalid);
            }
            let update = projection.into_value();
            value = merge_quotes(&value, &update);
            if !as_quote(value).valid() {
                return Err(Error::Invalid);
            }
            accepted += 1;
        }
        self.value = value;
        Ok(accepted)
    }

    pub fn quote(&self) -> Quote {
        as_quote(self.value)
    }
}

fn as_quote(value: QuoteValue) -> Quote {
    Quote {
        exchange_time: value.timestamp.map(|time| time as i64),
        open: value.open,
        high: value.high,
        low: value.low,
        close: value.price,
        volume: value.volume,
        change: value.change,
    }
}

fn split_message(input: &str, max_bytes: usize) -> Result<(&str, &str), Error> {
    let after_marker = input.strip_prefix("~m~").ok_or(Error::Malformed)?;
    let (digits, body) = after_marker.split_once("~m~").ok_or(Error::Malformed)?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(Error::Malformed);
    }
    let mut remaining: usize = digits.parse().map_err(|_| Error::Bounds)?;
    if remaining > max_bytes {
        return Err(Error::Bounds);
    }
    for (index, ch) in body.char_indices() {
        remaining = remaining
            .checked_sub(ch.len_utf16())
            .ok_or(Error::Malformed)?;
        let end = index + ch.len_utf8();
        if end > max_bytes {
            return Err(Error::Bounds);
        }
        if remaining == 0 {
            return Ok((&body[..end], &body[end..]));
        }
    }
    Err(Error::Malformed)
}

#[derive(Deserialize)]
struct Message {
    #[serde(rename = "m")]
    method: String,
    #[serde(rename = "p")]
    params: (String, Object<Data>),
}

#[derive(Deserialize)]
struct Data {
    #[serde(rename = "n")]
    name: String,
    #[serde(rename = "s")]
    status: String,
    #[serde(rename = "v", deserialize_with = "terminal_input::object")]
    value: NumericProjection,
}

// Only known numeric fields reach the SDK; wire metadata is never interned.
#[derive(Deserialize)]
struct NumericProjection {
    lp: Option<f64>,
    ch: Option<f64>,
    volume: Option<f64>,
    open_price: Option<f64>,
    high_price: Option<f64>,
    low_price: Option<f64>,
    lp_time: Option<u64>,
}

impl NumericProjection {
    fn into_value(self) -> QuoteValue {
        QuoteValue {
            price: self.lp,
            change: self.ch,
            volume: self.volume,
            open: self.open_price,
            high: self.high_price,
            low: self.low_price,
            timestamp: self.lp_time.map(|time| time as f64),
            ..QuoteValue::default()
        }
    }
}

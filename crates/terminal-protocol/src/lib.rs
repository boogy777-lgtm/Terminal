//! JSON boundary for exact prices, cursors and revisions. No transport here.
pub mod alerts;
pub mod navigation;
pub mod workspace;

use serde::{Deserialize, Serialize};
use std::fmt::Display;
use std::str::FromStr;
pub use terminal_application::snapshot::GRAPH_VERSION;
use terminal_application::snapshot::{Binding, Quality, Snapshot};

pub const VERSION: u16 = 1;
pub const MAX_RESPONSE: usize = 64 * 1024;
/// Fixed-point close price scale for the v1 wire profile.
pub const PRICE_SCALE: u8 = 4;

#[derive(Debug, PartialEq, Eq)]
pub enum ProtocolError {
    Invalid(&'static str),
    Version,
    TooLarge,
}

impl Display for ProtocolError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "terminal snapshot: {self:?}")
    }
}
impl std::error::Error for ProtocolError {}
use ProtocolError::Invalid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u16,
    snapshot_id: String,
    namespace: String,
    seq: String,
    as_of: String,
    available_at: String,
    config_revision: String,
    graph_version: String,
    model_version: Option<String>,
    quality: String,
    data: Data,
    next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    instance: String,
    instrument: String,
    series: String,
    timeframe: String,
    price_scale: u8,
    close: String,
    ema: Vec<Reading>,
    atr: Option<String>,
    rsi: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    period: i32,
    value: Option<String>,
    reason: Option<String>,
}

fn number<T: FromStr + ToString>(text: &str) -> Result<T, ProtocolError> {
    let value = text.parse::<T>().map_err(|_| Invalid("number"))?;
    if value.to_string() != text {
        return Err(Invalid("canonical number"));
    }
    Ok(value)
}

fn validate(s: &Snapshot) -> Result<(), ProtocolError> {
    let b = &s.binding;
    for part in [
        &b.namespace,
        &b.instance,
        &b.instrument,
        &b.series,
        &b.timeframe,
    ] {
        if part.trim().is_empty() || part.len() > 1024 || part.chars().any(char::is_control) {
            return Err(Invalid("binding"));
        }
    }
    if s.seq == 0 || s.config_revision == 0 || s.close <= 0 {
        return Err(Invalid("cursor or close"));
    }
    terminal_domain::validate_date(&s.as_of, 0).map_err(|_| Invalid("as_of"))?;
    let periods: Vec<_> = s.ema.iter().map(|(period, _)| *period).collect();
    terminal_domain::multiscale::validate_periods(&periods).map_err(|_| Invalid("periods"))?;
    if s.ema
        .iter()
        .any(|(_, v)| v.is_some_and(|x| !x.is_finite() || x <= 0.0))
        || s.atr.is_some_and(|x| !x.is_finite() || x < 0.0)
        || s.rsi.is_some_and(|x| !(0.0..=100.0).contains(&x))
    {
        return Err(Invalid("reading"));
    }
    Ok(())
}

pub fn encode(s: &Snapshot) -> Result<Vec<u8>, ProtocolError> {
    validate(s)?;
    let b = &s.binding;
    let envelope = Envelope {
        version: VERSION,
        snapshot_id: s.id(),
        namespace: b.namespace.clone(),
        seq: s.seq.to_string(),
        as_of: s.as_of.clone(),
        available_at: s.available_at.to_string(),
        config_revision: s.config_revision.to_string(),
        graph_version: GRAPH_VERSION.into(),
        model_version: None,
        quality: match s.quality {
            Quality::Demo => "demo",
            Quality::Historical => "historical",
            Quality::Reconstructed => "reconstructed",
        }
        .into(),
        data: Data {
            instance: b.instance.clone(),
            instrument: b.instrument.clone(),
            series: b.series.clone(),
            timeframe: b.timeframe.clone(),
            price_scale: PRICE_SCALE,
            close: s.close.to_string(),
            ema: s
                .ema
                .iter()
                .map(|&(period, value)| Reading {
                    period,
                    value: value.map(|v| v.to_string()),
                    reason: value.is_none().then(|| "WARMUP".into()),
                })
                .collect(),
            atr: s.atr.map(|v| v.to_string()),
            rsi: s.rsi.map(|v| v.to_string()),
        },
        next_cursor: None,
    };
    let bytes = serde_json::to_vec(&envelope).map_err(|_| Invalid("serialization"))?;
    if bytes.len() > MAX_RESPONSE {
        return Err(ProtocolError::TooLarge);
    }
    Ok(bytes)
}

pub fn decode(bytes: &[u8]) -> Result<Snapshot, ProtocolError> {
    if bytes.len() > MAX_RESPONSE {
        return Err(ProtocolError::TooLarge);
    }
    let e: Envelope = serde_json::from_slice(bytes).map_err(|_| Invalid("schema"))?;
    if e.version != VERSION || e.graph_version != GRAPH_VERSION || e.model_version.is_some() {
        return Err(ProtocolError::Version);
    }
    let data = e.data;
    if data.price_scale != PRICE_SCALE || e.next_cursor.is_some() {
        return Err(Invalid("scale or pagination"));
    }
    let mut ema = Vec::new();
    for item in data.ema {
        let value = match (item.value, item.reason.as_deref()) {
            (None, Some("WARMUP")) => None,
            (Some(value), None) => Some(number(&value)?),
            _ => return Err(Invalid("readiness")),
        };
        ema.push((item.period, value));
    }
    let s = Snapshot {
        binding: Binding {
            namespace: e.namespace,
            instance: data.instance,
            instrument: data.instrument,
            series: data.series,
            timeframe: data.timeframe,
        },
        seq: number(&e.seq)?,
        config_revision: number(&e.config_revision)?,
        available_at: number(&e.available_at)?,
        as_of: e.as_of,
        quality: match e.quality.as_str() {
            "demo" => Quality::Demo,
            "historical" => Quality::Historical,
            "reconstructed" => Quality::Reconstructed,
            _ => return Err(Invalid("quality")),
        },
        close: number(&data.close)?,
        ema,
        atr: data.atr.as_deref().map(number).transpose()?,
        rsi: data.rsi.as_deref().map(number).transpose()?,
    };
    validate(&s)?;
    if s.id() != e.snapshot_id {
        return Err(Invalid("snapshot_id"));
    }
    Ok(s)
}

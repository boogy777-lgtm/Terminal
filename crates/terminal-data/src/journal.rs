//! Strict, partition-bound representation of normalized provider candles.
use crate::{
    coverage::HistoryRequest,
    identity::{Decimal, Label, SeriesId, TimeRange},
    provider::{Candle, Finality, Freshness, Ohlcv, Provenance},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt::{self, Write},
    num::{NonZeroU32, NonZeroU64},
};
use terminal_application::journal::{
    EventMetadata, Finality as JournalFinality, JournalEntry, Record,
};

const SCHEMA: u32 = 1;
pub(crate) const MAX_PAYLOAD: usize = 64 * 1024;
const MAX_KEY: usize = 8192;
const EVENT_TYPE: &str = "terminal.candle";

/// Acceptance information supplied by the durable ingest owner, not inferred from a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Acceptance {
    pub sequence: NonZeroU64,
    pub source_sequence: Option<u64>,
    pub revision: u32,
    pub available_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCandle;
impl fmt::Display for InvalidCandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid or mismatched journal candle")
    }
}
impl std::error::Error for InvalidCandle {}

/// One full stream identity and its independently validated expected slots.
pub struct CandlePartition<'a> {
    request: &'a HistoryRequest,
    key: String,
    normalization: NonZeroU32,
}

impl<'a> CandlePartition<'a> {
    pub fn new(
        request: &'a HistoryRequest,
        namespace: &Label,
        normalization: NonZeroU32,
    ) -> Result<Self, InvalidCandle> {
        let scope = request.scope();
        if [namespace, &scope.connection, &scope.stream]
            .iter()
            .any(|value| value.as_str().len() > MAX_KEY)
        {
            return Err(InvalidCandle);
        }
        let mut key = String::from("candle-partition/1/");
        let series = request.series().key();
        let epoch = scope.epoch.to_string();
        let mapping = scope.mapping_version.to_string();
        let normalization_version = normalization.to_string();
        for value in [
            namespace.as_str(),
            &series,
            scope.connection.as_str(),
            scope.stream.as_str(),
            &epoch,
            &mapping,
            &normalization_version,
        ] {
            write!(key, "{}:{value}", value.len()).expect("writing to a String cannot fail");
        }
        if key.len() > MAX_KEY {
            return Err(InvalidCandle);
        }
        Ok(Self {
            request,
            key,
            normalization,
        })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// `series` must come from the provider page or the caller's validated live subscription;
    /// a standalone `Candle` does not carry its series identity.
    pub fn encode(
        &self,
        series: &SeriesId,
        candle: &Candle,
        stamp: Acceptance,
    ) -> Result<JournalEntry, InvalidCandle> {
        let dto = self.to_payload(series, candle, stamp)?;
        let payload = serde_json::to_vec(&dto).map_err(|_| InvalidCandle)?;
        if payload.len() > MAX_PAYLOAD {
            return Err(InvalidCandle);
        }
        Ok(JournalEntry {
            record: Record {
                sequence: stamp.sequence.get(),
                timestamp: candle.slot.start(),
                revision: stamp.revision,
                payload,
            },
            metadata: Some(EventMetadata {
                event_id: format!("candle/1/{}", candle.slot.start()),
                event_type: EVENT_TYPE.into(),
                schema_version: SCHEMA,
                normalization_version: self.normalization.get(),
                received_at: candle.provenance.observed_at,
                available_at: stamp.available_at,
                source_sequence: stamp.source_sequence,
                causation_id: None,
                correlation_id: None,
                quality: quality(candle.provenance.freshness),
                finality: match candle.finality {
                    Finality::Provisional => JournalFinality::Forming,
                    Finality::Final => JournalFinality::Final,
                },
            }),
        })
    }

    pub(crate) fn to_payload(
        &self,
        series: &SeriesId,
        candle: &Candle,
        stamp: Acceptance,
    ) -> Result<Payload, InvalidCandle> {
        if series != self.request.series()
            || candle.provenance.scope != *self.request.scope()
            || self.request.slot_at(candle.slot.start()) != Some(candle.slot)
            || !candle.values.valid()
            || candle.provenance.native_id.as_str().len() > MAX_PAYLOAD
            || stamp
                .available_at
                .is_some_and(|at| at < candle.provenance.observed_at)
        {
            return Err(InvalidCandle);
        }
        Ok(Payload {
            schema: SCHEMA,
            partition: self.key.clone(),
            slot_start: candle.slot.start(),
            slot_end: candle.slot.end(),
            open: decimal(candle.values.open),
            high: decimal(candle.values.high),
            low: decimal(candle.values.low),
            close: decimal(candle.values.close),
            volume: decimal(candle.values.volume),
            native_id: candle.provenance.native_id.as_str().to_owned(),
            native_revision: candle.provenance.native_revision,
            source_time: candle.provenance.source_time,
            source_end: candle.provenance.source_end,
            freshness: candle.provenance.freshness,
            finality: candle.finality,
            observed_at: candle.provenance.observed_at,
            sequence: stamp.sequence.get(),
            source_sequence: stamp.source_sequence,
            revision: stamp.revision,
            available_at: stamp.available_at,
        })
    }

    /// Validate both envelope and payload before returning an original candle and acceptance.
    pub fn decode(&self, entry: &JournalEntry) -> Result<(Candle, Acceptance), InvalidCandle> {
        if entry.record.payload.len() > MAX_PAYLOAD {
            return Err(InvalidCandle);
        }
        let dto = serde_json::from_slice(&entry.record.payload).map_err(|_| InvalidCandle)?;
        let (candle, stamp) = self.decode_payload(dto)?;
        if self.encode(self.request.series(), &candle, stamp)? != *entry {
            return Err(InvalidCandle);
        }
        Ok((candle, stamp))
    }

    // Callers must round-trip the containing wire once to check canonical encoding
    // and validate the reconstructed candle via `to_payload`.
    pub(crate) fn decode_payload(
        &self,
        dto: Payload,
    ) -> Result<(Candle, Acceptance), InvalidCandle> {
        if dto.schema != SCHEMA || dto.partition != self.key || dto.native_id.len() > MAX_PAYLOAD {
            return Err(InvalidCandle);
        }
        let stamp = Acceptance {
            sequence: NonZeroU64::new(dto.sequence).ok_or(InvalidCandle)?,
            source_sequence: dto.source_sequence,
            revision: dto.revision,
            available_at: dto.available_at,
        };
        let candle = Candle {
            slot: TimeRange::new(dto.slot_start, dto.slot_end).map_err(|_| InvalidCandle)?,
            values: Ohlcv {
                open: parse_decimal(&dto.open)?,
                high: parse_decimal(&dto.high)?,
                low: parse_decimal(&dto.low)?,
                close: parse_decimal(&dto.close)?,
                volume: parse_decimal(&dto.volume)?,
            },
            finality: dto.finality,
            provenance: Provenance {
                scope: self.request.scope().clone(),
                native_id: Label::new(&dto.native_id).map_err(|_| InvalidCandle)?,
                native_revision: dto.native_revision,
                observed_at: dto.observed_at,
                source_time: dto.source_time,
                source_end: dto.source_end,
                freshness: dto.freshness,
            },
        };
        Ok((candle, stamp))
    }
}

fn decimal(value: Decimal) -> String {
    format!("{}e-{}", value.coefficient(), value.scale())
}
fn parse_decimal(value: &str) -> Result<Decimal, InvalidCandle> {
    value.parse().map_err(|_| InvalidCandle)
}
fn quality(value: Freshness) -> String {
    match value {
        Freshness::Unknown => "unknown".into(),
        Freshness::Realtime => "realtime".into(),
        Freshness::Historical => "historical".into(),
        Freshness::Delayed { seconds } => format!("delayed/{seconds}"),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Payload {
    schema: u32,
    partition: String,
    slot_start: i64,
    slot_end: i64,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
    native_id: String,
    native_revision: Option<u64>,
    source_time: Option<i64>,
    source_end: Option<i64>,
    #[serde(with = "FreshnessDto")]
    freshness: Freshness,
    #[serde(with = "FinalityDto")]
    finality: Finality,
    observed_at: i64,
    sequence: u64,
    source_sequence: Option<u64>,
    revision: u32,
    available_at: Option<i64>,
}

impl Payload {
    pub(crate) fn check_size(&self) -> Result<(), InvalidCandle> {
        // All other fields have fixed, bounded representations well under 2 KiB.
        // Labels cannot contain control characters, so JSON escaping at most
        // doubles their size. Only near the limit do we need an exact count.
        if self
            .partition
            .len()
            .saturating_add(self.native_id.len())
            .saturating_mul(2)
            .saturating_add(2048)
            <= MAX_PAYLOAD
        {
            return Ok(());
        }
        struct Count(usize);
        impl std::io::Write for Count {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if bytes.len() > MAX_PAYLOAD.saturating_sub(self.0) {
                    return Err(std::io::Error::other("candle payload limit"));
                }
                self.0 += bytes.len();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        serde_json::to_writer(&mut Count(0), self).map_err(|_| InvalidCandle)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "Freshness", tag = "kind", deny_unknown_fields)]
enum FreshnessDto {
    Unknown,
    Realtime,
    Delayed { seconds: u32 },
    Historical,
}
#[derive(Serialize, Deserialize)]
#[serde(remote = "Finality")]
enum FinalityDto {
    Provisional,
    Final,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_v1_wire_format_is_stable() {
        let payload = Payload {
            schema: 1,
            partition: "partition".into(),
            slot_start: 10,
            slot_end: 20,
            open: "1e-1".into(),
            high: "2e-1".into(),
            low: "1e-1".into(),
            close: "2e-1".into(),
            volume: "3e-0".into(),
            native_id: "native".into(),
            native_revision: Some(u64::MAX),
            source_time: Some(11),
            source_end: None,
            freshness: Freshness::Delayed { seconds: 900 },
            finality: Finality::Provisional,
            observed_at: 21,
            sequence: 1,
            source_sequence: Some(u64::MAX),
            revision: 0,
            available_at: None,
        };
        let golden = concat!(
            r#"{"schema":1,"partition":"partition","slot_start":10,"slot_end":20,"open":"1e-1","#,
            r#""high":"2e-1","low":"1e-1","close":"2e-1","volume":"3e-0","native_id":"native","#,
            r#""native_revision":18446744073709551615,"source_time":11,"source_end":null,"#,
            r#""freshness":{"kind":"Delayed","seconds":900},"finality":"Provisional","observed_at":21,"#,
            r#""sequence":1,"source_sequence":18446744073709551615,"revision":0,"available_at":null}"#
        );
        assert_eq!(serde_json::to_string(&payload).unwrap(), golden);
        let restored: Payload = serde_json::from_str(golden).unwrap();
        assert_eq!(restored.freshness, payload.freshness);
        assert_eq!(restored.finality, payload.finality);
        assert_eq!(restored.available_at, None);
        assert!(serde_json::from_str::<Payload>(
            &golden.replace(r#""seconds":900"#, r#""seconds":900,"unexpected":true"#)
        )
        .is_err());
    }

    #[test]
    fn all_freshness_and_finality_variants_keep_v1_names() {
        #[derive(Serialize, Deserialize)]
        struct Wire {
            #[serde(with = "FreshnessDto")]
            freshness: Freshness,
            #[serde(with = "FinalityDto")]
            finality: Finality,
        }
        for (freshness, name) in [
            (Freshness::Unknown, "Unknown"),
            (Freshness::Realtime, "Realtime"),
            (Freshness::Historical, "Historical"),
        ] {
            for (finality, finality_name) in [
                (Finality::Provisional, "Provisional"),
                (Finality::Final, "Final"),
            ] {
                let expected =
                    format!(r#"{{"freshness":{{"kind":"{name}"}},"finality":"{finality_name}"}}"#);
                let wire = Wire {
                    freshness,
                    finality,
                };
                assert_eq!(serde_json::to_string(&wire).unwrap(), expected);
                let decoded: Wire = serde_json::from_str(&expected).unwrap();
                assert_eq!(decoded.freshness, freshness);
                assert_eq!(decoded.finality, finality);
            }
        }
    }
}

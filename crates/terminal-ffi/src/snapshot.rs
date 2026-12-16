use std::fmt;
use terminal_application::snapshot::{Binding, Quality, Snapshot};
use terminal_protocol::{decode, encode, ProtocolError, GRAPH_VERSION, PRICE_SCALE, VERSION};

// The v1 FFI remains pinned to the v1 protocol, not a future wire format.
const WIRE_VERSION: u16 = 1;
const _: () = assert!(VERSION == WIRE_VERSION);
const _: () = assert!(PRICE_SCALE == 4);

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteSnapshotV1 {
    pub protocol_version: u16,
    pub graph_version: String,
    pub price_scale: u8,
    pub binding: SnapshotBindingV1,
    pub seq: u64,
    pub config_revision: u64,
    pub as_of: String,
    /// Unix time in seconds.
    pub available_at: i64,
    pub quality: SnapshotQualityV1,
    /// Exact fixed-point price, in units of 10^-price_scale RUB.
    pub close: i64,
    pub ema: Vec<SnapshotReadingV1>,
    /// Calculated indicator in scaled price units, not an exact price.
    pub atr: Option<f64>,
    pub rsi: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SnapshotBindingV1 {
    pub namespace: String,
    pub instance: String,
    pub instrument: String,
    pub series: String,
    pub timeframe: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SnapshotQualityV1 {
    Demo,
    Historical,
    Reconstructed,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SnapshotReadingV1 {
    pub period: i32,
    /// The application's binary64 EMA in scaled price units.
    pub value: Option<f64>,
    pub reason: Option<SnapshotReadingReasonV1>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SnapshotReadingReasonV1 {
    Warmup,
}

impl SnapshotReadingReasonV1 {
    fn for_ema(value: Option<f64>) -> Option<Self> {
        value.is_none().then_some(Self::Warmup)
    }
}

impl From<(i32, Option<f64>)> for SnapshotReadingV1 {
    fn from((period, value): (i32, Option<f64>)) -> Self {
        Self {
            period,
            value,
            reason: SnapshotReadingReasonV1::for_ema(value),
        }
    }
}

#[derive(Debug, PartialEq, Eq, uniffi::Error)]
pub enum SnapshotV1Error {
    UnsupportedVersion,
    Invalid { field: String },
    TooLarge,
}

impl fmt::Display for SnapshotV1Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, out)
    }
}

impl std::error::Error for SnapshotV1Error {}

impl From<ProtocolError> for SnapshotV1Error {
    fn from(error: ProtocolError) -> Self {
        match error {
            ProtocolError::Version => Self::UnsupportedVersion,
            ProtocolError::Invalid(field) => Self::Invalid {
                field: field.into(),
            },
            ProtocolError::TooLarge => Self::TooLarge,
        }
    }
}

/// Validates the canonical wire snapshot, including its derived snapshot ID.
#[uniffi::export]
pub fn decode_snapshot_v1(bytes: Vec<u8>) -> Result<RemoteSnapshotV1, SnapshotV1Error> {
    Ok(decode(&bytes)?.into())
}

/// Encodes the same canonical application snapshot. Fixed-point prices and
/// counters are serialized by the protocol as decimal strings, never JSON numbers.
#[uniffi::export]
pub fn encode_snapshot_v1(snapshot: RemoteSnapshotV1) -> Result<Vec<u8>, SnapshotV1Error> {
    Ok(encode(&snapshot.try_into()?)?)
}

impl From<Snapshot> for RemoteSnapshotV1 {
    fn from(snapshot: Snapshot) -> Self {
        let Snapshot {
            binding,
            seq,
            config_revision,
            as_of,
            available_at,
            quality,
            close,
            ema,
            atr,
            rsi,
        } = snapshot;
        Self {
            protocol_version: WIRE_VERSION,
            graph_version: GRAPH_VERSION.into(),
            price_scale: PRICE_SCALE,
            binding: SnapshotBindingV1 {
                namespace: binding.namespace,
                instance: binding.instance,
                instrument: binding.instrument,
                series: binding.series,
                timeframe: binding.timeframe,
            },
            seq,
            config_revision,
            as_of,
            available_at,
            quality: match quality {
                Quality::Demo => SnapshotQualityV1::Demo,
                Quality::Historical => SnapshotQualityV1::Historical,
                Quality::Reconstructed => SnapshotQualityV1::Reconstructed,
            },
            close,
            ema: ema.into_iter().map(Into::into).collect(),
            atr,
            rsi,
        }
    }
}

impl TryFrom<RemoteSnapshotV1> for Snapshot {
    type Error = SnapshotV1Error;

    fn try_from(snapshot: RemoteSnapshotV1) -> Result<Self, Self::Error> {
        let RemoteSnapshotV1 {
            protocol_version,
            graph_version,
            price_scale,
            binding,
            seq,
            config_revision,
            as_of,
            available_at,
            quality,
            close,
            ema,
            atr,
            rsi,
        } = snapshot;
        if protocol_version != WIRE_VERSION || graph_version != GRAPH_VERSION {
            return Err(SnapshotV1Error::UnsupportedVersion);
        }
        if price_scale != PRICE_SCALE {
            return Err(SnapshotV1Error::Invalid {
                field: "price_scale".into(),
            });
        }
        let ema = ema
            .into_iter()
            .map(|reading| {
                if reading.reason != SnapshotReadingReasonV1::for_ema(reading.value) {
                    return Err(SnapshotV1Error::Invalid {
                        field: "readiness".into(),
                    });
                }
                Ok((reading.period, reading.value))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            binding: Binding {
                namespace: binding.namespace,
                instance: binding.instance,
                instrument: binding.instrument,
                series: binding.series,
                timeframe: binding.timeframe,
            },
            seq,
            config_revision,
            as_of,
            available_at,
            quality: match quality {
                SnapshotQualityV1::Demo => Quality::Demo,
                SnapshotQualityV1::Historical => Quality::Historical,
                SnapshotQualityV1::Reconstructed => Quality::Reconstructed,
            },
            close,
            ema,
            atr,
            rsi,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Snapshot {
        Snapshot {
            binding: Binding {
                namespace: "demo".into(),
                instance: "main".into(),
                instrument: "SBER".into(),
                series: "fixture.daily.v1:1".into(),
                timeframe: "d1".into(),
            },
            seq: u64::MAX,
            config_revision: (1 << 53) + 1,
            as_of: "2024-09-16".into(),
            available_at: i64::MIN,
            quality: Quality::Reconstructed,
            close: i64::MAX,
            ema: vec![(9, Some(99.25)), (200, None)],
            atr: Some(0.125),
            rsi: None,
        }
    }

    #[test]
    fn remote_codec_round_trips_the_canonical_record_without_precision_loss() {
        let original = sample();
        let wire = encode(&original).unwrap();
        let text = std::str::from_utf8(&wire).unwrap();
        assert!(text.contains(&format!(r#""graph_version":"{GRAPH_VERSION}""#)));
        assert!(text.contains(&format!(r#""price_scale":{PRICE_SCALE},"#)));
        assert!(text.contains(r#""seq":"18446744073709551615""#));
        assert!(text.contains(r#""close":"9223372036854775807""#));
        let dto = decode_snapshot_v1(wire.clone()).unwrap();
        assert_eq!(dto.seq, u64::MAX);
        assert_eq!(dto.config_revision, (1 << 53) + 1);
        assert_eq!(dto.available_at, i64::MIN);
        assert_eq!(dto.close, i64::MAX);
        assert_eq!(dto.quality, SnapshotQualityV1::Reconstructed);
        assert_eq!(dto.ema[1].reason, Some(SnapshotReadingReasonV1::Warmup));
        let encoded = encode_snapshot_v1(dto).unwrap();
        assert_eq!(encoded, wire);
        assert_eq!(decode(&encoded).unwrap(), original);
    }

    #[test]
    fn version_and_number_failures_are_typed() {
        let wire = encode(&sample()).unwrap();
        let text = std::str::from_utf8(&wire).unwrap();
        for graph in ["1", "3"] {
            let mut dto: RemoteSnapshotV1 = sample().into();
            dto.graph_version = graph.into();
            assert_eq!(
                encode_snapshot_v1(dto),
                Err(SnapshotV1Error::UnsupportedVersion)
            );
        }
        for (old, new) in [
            (r#""version":1"#, r#""version":2"#),
            (r#""graph_version":"2""#, r#""graph_version":"1""#),
            (r#""graph_version":"2""#, r#""graph_version":"3""#),
            (r#""model_version":null"#, r#""model_version":"unknown""#),
        ] {
            assert_eq!(
                decode_snapshot_v1(text.replace(old, new).into_bytes()),
                Err(SnapshotV1Error::UnsupportedVersion)
            );
        }
        for (old, new) in [
            ("18446744073709551615", "18446744073709551616"),
            ("9223372036854775807", "9223372036854775808"),
            ("-9223372036854775808", "-9223372036854775809"),
        ] {
            assert_eq!(
                decode_snapshot_v1(text.replace(old, new).into_bytes()),
                Err(SnapshotV1Error::Invalid {
                    field: "number".into()
                })
            );
        }
        assert_eq!(
            decode_snapshot_v1(vec![0; terminal_protocol::MAX_RESPONSE + 1]),
            Err(SnapshotV1Error::TooLarge)
        );
        let mut dto = decode_snapshot_v1(wire).unwrap();
        dto.ema[1].reason = None;
        assert_eq!(
            encode_snapshot_v1(dto),
            Err(SnapshotV1Error::Invalid {
                field: "readiness".into()
            })
        );
    }
}

//! Ground analyst proposals without accepting prose, formulas or numeric claims.
use crate::{forecast, Error, Runtime};
use serde::Deserialize;
use terminal_application::{
    journal::RecoveryJournal,
    snapshot::{Quality, Snapshot},
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRef {
    pub id: String,
    pub seq: u64,
    pub namespace: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub enum Field {
    Close,
    Ema(i32),
    Atr,
    Rsi,
}

/// A directional hypothesis, not a fact or a confidence score.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Hypothesis {
    Strength,
    Weakness,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRef {
    pub version: String,
    pub dataset_revision: String,
    pub validated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForecastRef {
    pub key: forecast::Key,
    pub revision: u32,
    pub input_revision: String,
    pub model: Option<ModelRef>,
    pub published_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub enum Horizon {
    NextClose,
    OriginalForecast(ForecastRef),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub snapshot: SnapshotRef,
    pub fact: Field,
    pub hypothesis: Hypothesis,
    pub pro: Field,
    pub contra: Field,
    pub horizon: Horizon,
    pub reconsider_if_changed: Field,
}

/// The variant names the cited field. Close, EMA and ATR use 1/10000 price units.
#[derive(Debug, PartialEq)]
pub enum Evidence {
    Close(i64),
    Ema { period: i32, value: f64 },
    Atr(f64),
    Rsi(f64),
}

#[derive(Debug, PartialEq)]
pub enum ForecastEvidence {
    /// No original forecast referenced; does not assert that the store is empty.
    Unavailable,
    Original {
        reference: ForecastRef,
        outcome: forecast::Outcome,
    },
}

#[derive(Debug)]
pub struct Reply {
    /// Shared provenance for all cited fields and any original forecast.
    pub snapshot: SnapshotRef,
    pub quality: Quality,
    pub fact: Evidence,
    pub hypothesis: Hypothesis,
    pub pro: Evidence,
    pub contra: Evidence,
    pub horizon: forecast::Horizon,
    pub reconsider_if_changed: Evidence,
    pub forecast: ForecastEvidence,
}

impl Field {
    fn resolve(self, snapshot: &Snapshot) -> Result<Evidence, Error> {
        match self {
            Self::Close => Ok(Evidence::Close(snapshot.close)),
            Self::Ema(period) => {
                let (_, value) = snapshot
                    .ema
                    .iter()
                    .find(|(configured, _)| *configured == period)
                    .ok_or(Error::Invalid("analyst unsupported EMA period"))?;
                let value = value.ok_or(Error::Invalid("analyst EMA warming up"))?;
                Ok(Evidence::Ema { period, value })
            }
            Self::Atr => snapshot
                .atr
                .map(Evidence::Atr)
                .ok_or(Error::Invalid("analyst ATR unavailable")),
            Self::Rsi => snapshot
                .rsi
                .map(Evidence::Rsi)
                .ok_or(Error::Invalid("analyst RSI unavailable")),
        }
    }
}

impl<J: RecoveryJournal> Runtime<J> {
    /// `known_at` is Unix seconds from the caller's trusted clock, not the draft.
    pub fn analyst_reply(&self, draft: &Draft, known_at: i64) -> Result<Reply, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        let snapshot = self
            .channel
            .snapshot()
            .filter(|s| s.seq == self.applied)
            .ok_or(Error::Invalid("analyst snapshot unavailable"))?;
        let source = SnapshotRef {
            id: snapshot.id(),
            seq: snapshot.seq,
            namespace: snapshot.binding.namespace.clone(),
        };
        if source != draft.snapshot || known_at <= 0 || snapshot.available_at > known_at {
            return Err(Error::Invalid("analyst snapshot scope or cutoff"));
        }
        let fact = draft.fact.resolve(&snapshot)?;
        let pro = draft.pro.resolve(&snapshot)?;
        let contra = draft.contra.resolve(&snapshot)?;
        let reconsider_if_changed = draft.reconsider_if_changed.resolve(&snapshot)?;
        let (horizon, forecast) = match &draft.horizon {
            Horizon::NextClose => (
                forecast::Horizon::TradingBars(1),
                ForecastEvidence::Unavailable,
            ),
            Horizon::OriginalForecast(request) => {
                if request.key.as_of != snapshot.as_of {
                    return Err(Error::Invalid("analyst forecast date"));
                }
                let row = self
                    .replay_forecast(&request.key, forecast::View::Original)?
                    .ok_or(Error::Invalid("analyst original forecast not found"))?;
                if row.snapshot_id != source.id
                    || row.snapshot_seq != source.seq
                    || row.config_revision != snapshot.config_revision
                    || row.published_at > known_at
                {
                    return Err(Error::Invalid("analyst forecast scope or cutoff"));
                }
                let reference = ForecastRef {
                    key: row.key,
                    revision: row.revision,
                    input_revision: row.input_revision,
                    model: row.calibration.map(|model| ModelRef {
                        version: model.model_version,
                        dataset_revision: model.dataset_revision,
                        validated_at: model.validated_at,
                    }),
                    published_at: row.published_at,
                };
                if reference != *request {
                    return Err(Error::Invalid("analyst forecast reference mismatch"));
                }
                (
                    reference.key.horizon,
                    ForecastEvidence::Original {
                        reference,
                        outcome: row.outcome,
                    },
                )
            }
        };
        Ok(Reply {
            snapshot: source,
            quality: snapshot.quality,
            fact,
            hypothesis: draft.hypothesis,
            pro,
            contra,
            horizon,
            reconsider_if_changed,
            forecast,
        })
    }
}

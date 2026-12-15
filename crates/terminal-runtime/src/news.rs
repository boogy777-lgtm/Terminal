//! Durable news extraction results. A replay uses an exact receipt and a pinned
//! view of the same stream; this module has no inference or fallback path.

use crate::{storage, Error};
use serde::{Deserialize, Serialize};
use terminal_application::journal::{Journal, JournalError, Record};

const FORMAT: u32 = 1;
const MAX_LABEL: usize = 256;
const MAX_TEXT: usize = 64 * 1024;
const MAX_RECORD: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Namespace {
    Live(String),
    Research(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extraction {
    pub source: String,
    pub item_id: String,
    pub item_revision: u32,
    /// Exact input text consumed by the extraction.
    pub input: String,
    pub input_available_at: i64,
    pub model: String,
    pub model_version: String,
    pub prompt_version: String,
    pub output_schema_version: u32,
    /// Normalized JSON object or array, preserved verbatim under the caller's schema.
    pub output: String,
    /// Observation times are UTC Unix seconds, not the news publication time.
    pub completed_at: i64,
    pub available_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    namespace: Namespace,
    sequence: u64,
}

impl Receipt {
    pub fn namespace(&self) -> &Namespace {
        &self.namespace
    }
}

/// One version of an external macro observation, stamped at ingestion rather
/// than at the provider's original release or observation date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacroVintage {
    pub source: String,
    /// Full factor identity; empty on legacy records, which cannot form features.
    #[serde(default)]
    pub instrument: String,
    pub series: String,
    #[serde(default)]
    pub lineage: String,
    pub observation_at: i64,
    pub vintage: String,
    pub value: String,
    pub received_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacroReceipt {
    namespace: Namespace,
    sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacroReplayPoint {
    namespace: Namespace,
    through: u64,
    as_of: i64,
}

impl MacroReceipt {
    pub fn namespace(&self) -> &Namespace {
        &self.namespace
    }
}

pub struct MacroLog<'a> {
    journal: &'a dyn Journal,
    namespace: Namespace,
    stream: String,
}

impl<'a> MacroLog<'a> {
    pub fn new(journal: &'a dyn Journal, namespace: Namespace) -> Result<Self, Error> {
        let (mode, name) = match &namespace {
            Namespace::Live(name) => ("live", name),
            Namespace::Research(name) => ("research", name),
        };
        if !label(name) {
            return Err(Error::Invalid("macro namespace"));
        }
        Ok(Self {
            journal,
            stream: format!("macro.v{FORMAT}:{mode}:{name}"),
            namespace,
        })
    }

    pub fn record(&self, sequence: u64, vintage: &MacroVintage) -> Result<MacroReceipt, Error> {
        validate_vintage(vintage)?;
        let cursor = self.journal.cursor(&self.stream).map_err(storage)?;
        if sequence == 0 || sequence > cursor.saturating_add(1) {
            return Err(Error::Invalid("macro vintage sequence"));
        }
        let payload =
            serde_json::to_vec(&(FORMAT, &self.namespace, sequence, vintage)).map_err(storage)?;
        if payload.len() > MAX_RECORD {
            return Err(Error::Capacity("macro vintage record bytes"));
        }
        self.journal
            .append(
                &self.stream,
                &[Record {
                    sequence,
                    timestamp: vintage.received_at,
                    revision: 1,
                    payload,
                }],
            )
            .map_err(|error| match error {
                JournalError::Conflict(message) => Error::Conflict(message.into()),
                other => storage(other),
            })?;
        Ok(MacroReceipt {
            namespace: self.namespace.clone(),
            sequence,
        })
    }

    pub fn pin(&self, as_of: i64) -> Result<MacroReplayPoint, Error> {
        if as_of <= 0 {
            return Err(Error::Invalid("macro replay time"));
        }
        Ok(MacroReplayPoint {
            namespace: self.namespace.clone(),
            through: self.journal.cursor(&self.stream).map_err(storage)?,
            as_of,
        })
    }

    pub fn replay(
        &self,
        point: &MacroReplayPoint,
        receipt: &MacroReceipt,
    ) -> Result<Option<MacroVintage>, Error> {
        if point.namespace != self.namespace || receipt.namespace != self.namespace {
            return Err(Error::Invalid("macro replay namespace mismatch"));
        }
        let sequence = receipt.sequence;
        if sequence == 0
            || point.as_of <= 0
            || point.through > self.journal.cursor(&self.stream).map_err(storage)?
        {
            return Err(Error::Invalid("macro replay position"));
        }
        if sequence > point.through {
            return Ok(None);
        }
        let records = self
            .journal
            .read(&self.stream, sequence - 1, 1)
            .map_err(storage)?;
        let [record] = records.as_slice() else {
            return Err(Error::Invalid("missing macro record"));
        };
        if record.sequence != sequence || record.payload.len() > MAX_RECORD {
            return Err(Error::Invalid("invalid macro journal record"));
        }
        let (format, namespace, stored_seq, vintage): (u32, Namespace, u64, MacroVintage) =
            serde_json::from_slice(&record.payload)
                .map_err(|_| Error::Invalid("corrupt macro payload"))?;
        if format != FORMAT
            || namespace != self.namespace
            || stored_seq != sequence
            || record.timestamp != vintage.received_at
            || record.revision != 1
        {
            return Err(Error::Invalid("macro record envelope mismatch"));
        }
        validate_vintage(&vintage)?;
        Ok((vintage.received_at <= point.as_of).then_some(vintage))
    }
}

fn validate_vintage(vintage: &MacroVintage) -> Result<(), Error> {
    if ![&vintage.source, &vintage.series, &vintage.vintage]
        .into_iter()
        .all(|value| label(value))
        || vintage.value.trim().is_empty()
        || vintage.value.len() > MAX_TEXT
        || vintage.observation_at <= 0
        || vintage.received_at < vintage.observation_at
    {
        return Err(Error::Invalid("macro vintage metadata"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayPoint {
    namespace: Namespace,
    through: u64,
    as_of: i64,
}

pub struct NewsLog<'a> {
    journal: &'a dyn Journal,
    namespace: Namespace,
    stream: String,
}

impl<'a> NewsLog<'a> {
    pub fn new(journal: &'a dyn Journal, namespace: Namespace) -> Result<Self, Error> {
        let (mode, name) = match &namespace {
            Namespace::Live(name) => ("live", name),
            Namespace::Research(name) => ("research", name),
        };
        if !label(name) {
            return Err(Error::Invalid("news namespace"));
        }
        let stream = format!("news.v{FORMAT}:{mode}:{name}");
        Ok(Self {
            journal,
            namespace,
            stream,
        })
    }

    /// The owner assigns contiguous sequences starting at one. Retry the same
    /// sequence with identical data; a separate computation gets a new sequence.
    pub fn record(&self, sequence: u64, extraction: &Extraction) -> Result<Receipt, Error> {
        validate(extraction)?;
        let cursor = self.journal.cursor(&self.stream).map_err(storage)?;
        if sequence == 0 || sequence > cursor.saturating_add(1) {
            return Err(Error::Invalid("news extraction sequence"));
        }
        let payload = serde_json::to_vec(&(FORMAT, &self.namespace, sequence, extraction))
            .map_err(storage)?;
        if payload.len() > MAX_RECORD {
            return Err(Error::Capacity("news record bytes"));
        }
        let record = Record {
            sequence,
            timestamp: extraction.available_at,
            revision: extraction.item_revision,
            payload,
        };
        self.journal
            .append(&self.stream, &[record])
            .map_err(|error| match error {
                JournalError::Conflict(message) => Error::Conflict(message.into()),
                other => storage(other),
            })?;
        Ok(Receipt {
            namespace: self.namespace.clone(),
            sequence,
        })
    }

    /// Persist this alongside the receipts consumed by the original decision.
    pub fn pin(&self, as_of: i64) -> Result<ReplayPoint, Error> {
        if as_of <= 0 {
            return Err(Error::Invalid("news replay time"));
        }
        Ok(ReplayPoint {
            namespace: self.namespace.clone(),
            through: self.journal.cursor(&self.stream).map_err(storage)?,
            as_of,
        })
    }

    /// Return the exact recorded result if it was durable and available at
    /// the pinned point. Never search for or substitute a newer extraction.
    pub fn replay(
        &self,
        point: &ReplayPoint,
        receipt: &Receipt,
    ) -> Result<Option<Extraction>, Error> {
        if point.namespace != self.namespace || receipt.namespace != self.namespace {
            return Err(Error::Invalid("news replay namespace mismatch"));
        }
        let sequence = receipt.sequence;
        if sequence == 0
            || point.as_of <= 0
            || point.through > self.journal.cursor(&self.stream).map_err(storage)?
        {
            return Err(Error::Invalid("news replay position"));
        }
        if sequence > point.through {
            return Ok(None);
        }
        let records = self
            .journal
            .read(&self.stream, sequence - 1, 1)
            .map_err(storage)?;
        let [record] = records.as_slice() else {
            return Err(Error::Invalid("missing news record"));
        };
        if record.sequence != sequence || record.payload.len() > MAX_RECORD {
            return Err(Error::Invalid("invalid news journal record"));
        }
        let (format, namespace, stored_seq, extraction): (u32, Namespace, u64, Extraction) =
            serde_json::from_slice(&record.payload)
                .map_err(|_| Error::Invalid("corrupt news payload"))?;
        if (
            format,
            &namespace,
            stored_seq,
            record.timestamp,
            record.revision,
        ) != (
            FORMAT,
            &self.namespace,
            sequence,
            extraction.available_at,
            extraction.item_revision,
        ) {
            return Err(Error::Invalid("news record envelope mismatch"));
        }
        validate(&extraction)?;
        Ok((extraction.available_at <= point.as_of).then_some(extraction))
    }
}

fn label(value: &str) -> bool {
    value.len() <= MAX_LABEL && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn validate(extraction: &Extraction) -> Result<(), Error> {
    if extraction.input.len() > MAX_TEXT || extraction.output.len() > MAX_TEXT {
        return Err(Error::Capacity("news extraction text bytes"));
    }
    if ![
        &extraction.source,
        &extraction.item_id,
        &extraction.model,
        &extraction.model_version,
        &extraction.prompt_version,
    ]
    .into_iter()
    .all(|value| label(value))
        || extraction.item_revision == 0
        || extraction.output_schema_version == 0
        || extraction.input.trim().is_empty()
        || extraction.input_available_at <= 0
        || extraction.completed_at < extraction.input_available_at
        || extraction.available_at < extraction.completed_at
    {
        return Err(Error::Invalid("news extraction metadata"));
    }
    match serde_json::from_str::<serde_json::Value>(&extraction.output) {
        Ok(serde_json::Value::Object(_) | serde_json::Value::Array(_)) => Ok(()),
        _ => Err(Error::Invalid("normalized news output")),
    }
}

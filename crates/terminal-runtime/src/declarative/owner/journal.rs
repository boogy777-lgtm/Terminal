//! Durable, single-writer wrapper for a bound graph.
//!
//! Journal I/O and its transient JSON allocations are outside the graph budget.
use super::{BoundGraph, ConfigActivated, Generation};
use crate::{declarative::document::WireValue, storage, Error};
use serde::{Deserialize, Serialize};
use terminal_application::journal::{Journal, Record};
use terminal_graph::{Mode, StepContext, TriggerId, Value};

const FORMAT: u32 = 1;
const MAX_RECORD: usize = 1024 * 1024;
const MAX_IDENTITY: usize = 128 * 1024;
const MAX_RECORDS: u64 = 1 + 2 * crate::declarative::MAX_EVENTS as u64;
const PAGE: usize = 4;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    Seed {
        generation: String,
        document: String,
        identity: Vec<u8>,
        plan_hash: String,
    },
    Input {
        trigger: usize,
        sequence: String,
        time: String,
        revision: String,
        values: Vec<WireValue>,
    },
    Activated {
        previous: String,
        generation: String,
        through: Option<String>,
        plan_hash: String,
        document: String,
        identity: Vec<u8>,
    },
}

fn number<T: std::str::FromStr + ToString>(value: &str) -> Result<T, Error> {
    let text = serde::de::value::StrDeserializer::<serde::de::value::Error>::new(value);
    crate::declarative::integer(text).map_err(|_| Error::Invalid("invalid graph journal integer"))
}

fn definition(generation: &Generation) -> Result<(String, Vec<u8>), Error> {
    let identity = generation.plan.canonical_identity();
    if identity.len() > MAX_IDENTITY {
        return Err(Error::Capacity("graph journal identity"));
    }
    if generation.document.len() > MAX_RECORD {
        return Err(Error::Capacity("graph journal document"));
    }
    let document = std::str::from_utf8(&generation.document)
        .map_err(|_| Error::Invalid("graph document is not UTF-8"))?
        .to_owned();
    Ok((document, identity.to_vec()))
}

fn seed(generation: &Generation) -> Result<Entry, Error> {
    let (document, identity) = definition(generation)?;
    Ok(Entry::Seed {
        generation: generation.plan.generation().to_string(),
        document,
        identity,
        plan_hash: generation.plan.plan_hash().to_string(),
    })
}

fn activation(receipt: ConfigActivated, generation: &Generation) -> Result<Entry, Error> {
    let (document, identity) = definition(generation)?;
    Ok(Entry::Activated {
        previous: receipt.previous.to_string(),
        generation: receipt.generation.to_string(),
        through: receipt.through.map(|value| value.to_string()),
        plan_hash: receipt.plan_hash.to_string(),
        document,
        identity,
    })
}

fn encode(entry: &Entry) -> Result<Vec<u8>, Error> {
    let bytes = serde_json::to_vec(entry).map_err(storage)?;
    if bytes.len() > MAX_RECORD {
        return Err(Error::Capacity("graph journal record"));
    }
    Ok(bytes)
}

struct Writer<'a> {
    journal: &'a dyn Journal,
    stream: String,
    cursor: u64,
    closed: bool,
}

impl Writer<'_> {
    fn current(&mut self) -> Result<(), Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        match self.journal.cursor(&self.stream) {
            Ok(cursor) if cursor == self.cursor => Ok(()),
            Ok(_) => {
                self.closed = true;
                Err(Error::Conflict(
                    "graph journal advanced; reopen owner".into(),
                ))
            }
            Err(error) => {
                self.closed = true;
                Err(storage(error))
            }
        }
    }

    fn room(&self) -> Result<(), Error> {
        if self.cursor >= MAX_RECORDS {
            return Err(Error::Capacity("graph journal record count"));
        }
        Ok(())
    }

    // The caller has already checked the cursor. Any append failure may be a
    // lost acknowledgement and therefore permanently fences this writer.
    fn append(&mut self, payload: Vec<u8>, timestamp: i64) -> Result<(), Error> {
        self.room()?;
        let sequence = self.cursor + 1;
        let record = Record {
            sequence,
            timestamp,
            revision: FORMAT,
            payload,
        };
        if let Err(error) = self.journal.append(&self.stream, &[record]) {
            self.closed = true;
            return Err(storage(error));
        }
        self.cursor = sequence;
        Ok(())
    }
}

/// A durable graph owner. Only confirmed state is exposed; reopen after any
/// journal failure or a conflicting writer.
pub struct RecordedGraph<'a> {
    writer: Writer<'a>,
    graph: BoundGraph<'a>,
    unreadable: bool,
}

impl<'a> RecordedGraph<'a> {
    pub fn open(journal: &'a dyn Journal, initial: BoundGraph<'a>) -> Result<Self, Error> {
        if initial.candidate.is_some()
            || initial.previous.is_some()
            || !initial.history.is_empty()
            || !initial.values.is_empty()
            || initial.last_activation.is_some()
        {
            return Err(Error::Invalid(
                "graph journal requires a fresh initial owner",
            ));
        }
        let stream = format!(
            "graph.v1:{}:{}:{}",
            initial.owner.namespace.len(),
            initial.owner.namespace,
            initial.owner.instance
        );
        let end = journal.cursor(&stream).map_err(storage)?;
        if end > MAX_RECORDS {
            return Err(Error::Capacity("graph journal record count"));
        }
        let mut owner = Self {
            writer: Writer {
                journal,
                stream,
                cursor: 0,
                closed: false,
            },
            graph: initial,
            unreadable: false,
        };
        let expected_seed = encode(&seed(&owner.graph.active)?)?;
        if end == 0 {
            owner.writer.current()?;
            owner.writer.append(expected_seed, 0)?;
            return Ok(owner);
        }
        while owner.writer.cursor < end {
            let page = journal
                .read(&owner.writer.stream, owner.writer.cursor, PAGE)
                .map_err(storage)?;
            if page.is_empty() || page.len() > PAGE {
                return Err(Error::Invalid("incomplete graph journal"));
            }
            for record in page {
                if owner.writer.cursor.checked_add(1) != Some(record.sequence)
                    || record.sequence > end
                    || record.revision != FORMAT
                    || record.payload.len() > MAX_RECORD
                {
                    return Err(Error::Invalid("invalid graph journal record"));
                }
                if record.sequence == 1 {
                    if record.timestamp != 0 || record.payload != expected_seed {
                        return Err(Error::Invalid("graph journal seed mismatch"));
                    }
                } else {
                    owner.restore(&record)?;
                }
                owner.writer.cursor = record.sequence;
            }
        }
        owner.writer.current()?;
        Ok(owner)
    }

    fn restore(&mut self, record: &Record) -> Result<(), Error> {
        let entry: Entry = serde_json::from_slice(&record.payload).map_err(storage)?;
        if encode(&entry)? != record.payload {
            return Err(Error::Invalid("noncanonical graph journal record"));
        }
        match entry {
            Entry::Seed { .. } => Err(Error::Invalid("duplicate graph journal seed")),
            Entry::Input {
                trigger,
                sequence,
                time,
                revision,
                values,
            } => {
                if values.len() > crate::declarative::MAX_INPUTS {
                    return Err(Error::Capacity("graph journal input values"));
                }
                let time = number::<i64>(&time)?;
                if record.timestamp != time {
                    return Err(Error::Invalid("graph journal input timestamp"));
                }
                let values: Vec<Value> = values.into_iter().map(Value::from).collect();
                self.graph.ingest(
                    TriggerId(trigger),
                    number(&sequence)?,
                    time,
                    number(&revision)?,
                    &values,
                    Mode::Replay,
                )
            }
            Entry::Activated {
                previous,
                document,
                identity,
                ..
            } => {
                if identity.len() > MAX_IDENTITY {
                    return Err(Error::Capacity("graph journal identity"));
                }
                let previous = number::<u64>(&previous)?;
                if record.timestamp != self.timestamp() {
                    return Err(Error::Invalid("graph journal activation timestamp"));
                }
                if self.graph.previous.as_deref() == Some(document.as_bytes()) {
                    self.graph.prepare_rollback(previous)?;
                } else {
                    self.graph.prepare(previous, document.as_bytes())?;
                }
                self.graph.catch_up(crate::declarative::MAX_EVENTS)?;
                self.graph.activate_with(previous, |receipt, candidate| {
                    if encode(&activation(receipt, candidate)?)? != record.payload {
                        return Err(Error::Invalid("graph journal activation mismatch"));
                    }
                    Ok(())
                })?;
                Ok(())
            }
        }
    }

    fn timestamp(&self) -> i64 {
        self.graph.history.last().map_or(0, |step| step.time)
    }

    pub fn graph(&self) -> Result<&BoundGraph<'a>, Error> {
        if self.unreadable {
            Err(Error::Closed)
        } else {
            Ok(&self.graph)
        }
    }

    pub fn push(
        &mut self,
        trigger: TriggerId,
        sequence: u64,
        time: i64,
        revision: u64,
        values: &[Value],
    ) -> Result<(), Error> {
        self.writer.current()?;
        self.writer.room()?;
        if self.graph.history.len() >= self.graph.capacity {
            return Err(Error::Capacity("graph history or input limit"));
        }
        if values.len() > crate::declarative::MAX_INPUTS {
            return Err(Error::Capacity("graph journal input values"));
        }
        self.graph
            .active
            .plan
            .validate_inputs(
                StepContext {
                    trigger,
                    sequence,
                    time,
                    revision,
                    generation: self.graph.generation(),
                    mode: Mode::Live,
                    journal_record: None,
                },
                values,
                0,
            )
            .map_err(crate::computation)?;
        let entry = Entry::Input {
            trigger: trigger.0,
            sequence: sequence.to_string(),
            time: time.to_string(),
            revision: revision.to_string(),
            values: values.iter().copied().map(WireValue::from).collect(),
        };
        let payload = encode(&entry)?;
        if let Err(error) = self.writer.append(payload, time) {
            self.unreadable = true;
            return Err(error);
        }
        if let Err(error) = self.graph.push(trigger, sequence, time, revision, values) {
            self.writer.closed = true;
            self.unreadable = true;
            return Err(error);
        }
        Ok(())
    }

    pub fn prepare(&mut self, expected: u64, document: &[u8]) -> Result<(), Error> {
        self.writer.current()?;
        self.graph.prepare(expected, document)
    }

    pub fn prepare_rollback(&mut self, expected: u64) -> Result<(), Error> {
        self.writer.current()?;
        self.graph.prepare_rollback(expected)
    }

    pub fn catch_up(&mut self, max_steps: usize) -> Result<usize, Error> {
        self.writer.current()?;
        self.graph.catch_up(max_steps)
    }

    pub fn activate(&mut self, expected: u64) -> Result<ConfigActivated, Error> {
        self.writer.current()?;
        self.writer.room()?;
        let timestamp = self.timestamp();
        let writer = &mut self.writer;
        self.graph.activate_with(expected, |receipt, candidate| {
            let payload = encode(&activation(receipt, candidate)?)?;
            writer.append(payload, timestamp)
        })
    }

    pub fn cancel(&mut self) -> Result<(), Error> {
        self.writer.current()?;
        self.graph.cancel();
        Ok(())
    }
}

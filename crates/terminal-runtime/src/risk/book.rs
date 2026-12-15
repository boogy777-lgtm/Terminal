//! One sequencer per namespace and instrument. Activations and evaluations
//! share a sequence so replay sees the exact policy in force at each decision.
use super::{
    valid_label, Capability, Context, Dispatcher, Proposal, Receipt, Rejection, MAX_RECEIPTS,
};
use crate::{
    agent::{Denial, Trace},
    storage, Error,
};
use serde::{Deserialize, Serialize};
use terminal_analytics::risk::RiskPolicy;
use terminal_application::journal::{Journal, Record};

const FORMAT: u32 = 1;
const MAX_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyVersion {
    pub config: u64,
    pub policy: RiskPolicy,
}

/// Only constructed by config_diff. The owner approves these exact before/after
/// values; a proposal cannot decode into an activation or grant authority.
#[derive(Debug, Eq, PartialEq)]
pub struct Change {
    stream: String,
    before: Option<PolicyVersion>,
    after: PolicyVersion,
}

impl Change {
    pub fn before(&self) -> Option<&PolicyVersion> {
        self.before.as_ref()
    }

    pub fn after(&self) -> &PolicyVersion {
        &self.after
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Entry {
    Activated(PolicyVersion),
    Evaluated(Box<Receipt>),
    Model {
        trace: Box<Trace>,
        outcome: Result<String, Denial>,
        original: Option<Box<Receipt>>,
    },
}

pub struct Book<'a> {
    journal: &'a dyn Journal,
    stream: String,
    instrument: String,
    cursor: u64,
    active: Option<PolicyVersion>,
    dispatcher: Dispatcher,
}

fn rejected(reason: Rejection) -> Error {
    Error::Conflict(format!("risk rejected: {reason:?}"))
}

impl<'a> Book<'a> {
    pub fn open(
        journal: &'a dyn Journal,
        namespace: &str,
        instrument: &str,
    ) -> Result<Self, Error> {
        if !valid_label(namespace) || !valid_label(instrument) {
            return Err(rejected(Rejection::InvalidLabel));
        }
        let stream = format!("risk.v1:{}:{namespace}:{instrument}", namespace.len());
        let end = journal.cursor(&stream).map_err(storage)?;
        let mut book = Self {
            journal,
            stream,
            instrument: instrument.to_owned(),
            cursor: 0,
            active: None,
            dispatcher: Dispatcher::new(MAX_RECEIPTS).map_err(rejected)?,
        };
        while book.cursor < end {
            let page = journal
                .read(&book.stream, book.cursor, 32)
                .map_err(storage)?;
            if page.is_empty() {
                return Err(Error::Invalid("incomplete risk journal"));
            }
            for record in page {
                if book.cursor.checked_add(1) != Some(record.sequence)
                    || record.sequence > end
                    || record.timestamp <= 0
                    || record.revision != FORMAT
                    || record.payload.len() > MAX_BYTES
                {
                    return Err(Error::Invalid("invalid risk journal record"));
                }
                let entry = serde_json::from_slice(&record.payload).map_err(storage)?;
                book.restore(entry, record.timestamp)?;
                book.cursor = record.sequence;
            }
        }
        Ok(book)
    }

    pub fn config_diff(&self, candidate: PolicyVersion) -> Result<Change, Error> {
        candidate
            .policy
            .validate()
            .map_err(|why| Error::Conflict(format!("invalid policy: {why:?}")))?;
        if candidate.config == 0
            || self.active.as_ref().is_some_and(|active| {
                candidate.config < active.config
                    || candidate.policy.revision <= active.policy.revision
            })
        {
            return Err(rejected(Rejection::StaleRevision));
        }
        Ok(Change {
            stream: self.stream.clone(),
            before: self.active.clone(),
            after: candidate,
        })
    }

    /// Host control path only. `Change` is the previously reviewed value,
    /// not a second read of the candidate after approval.
    pub fn activate(&mut self, change: Change, at: i64) -> Result<(), Error> {
        if change.stream != self.stream || change.before != self.active {
            return Err(rejected(Rejection::StaleRevision));
        }
        self.append(&Entry::Activated(change.after.clone()), at)?;
        self.active = Some(change.after);
        Ok(())
    }

    pub fn dispatch(
        &mut self,
        proposal: &Proposal,
        context: Context<'_>,
    ) -> Result<Receipt, Error> {
        let receipt = self.prepare(proposal, context)?;
        if receipt.replayed {
            self.ensure_current()?;
        } else {
            self.append(
                &Entry::Evaluated(Box::new(receipt.clone())),
                receipt.evaluated_at,
            )?;
            self.dispatcher.remember(&receipt);
        }
        Ok(receipt)
    }

    pub(crate) fn scope(&self) -> &str {
        &self.stream
    }

    pub(crate) fn check_context(&self, context: &Context<'_>) -> Result<(), Error> {
        let active = self
            .active
            .as_ref()
            .ok_or(Error::Invalid("risk policy not activated"))?;
        if self.instrument != context.portfolio.instrument
            || active.config != context.revisions.config
            || active.policy != *context.policy
        {
            return Err(rejected(Rejection::StaleRevision));
        }
        Ok(())
    }

    fn prepare(&self, proposal: &Proposal, context: Context<'_>) -> Result<Receipt, Error> {
        self.check_context(&context)?;
        self.dispatcher.prepare(proposal, context).map_err(rejected)
    }

    /// One record commits the tool result and its audit link together. Never
    /// persist a raw prompt, news story, backend error or rejected model text.
    pub(crate) fn model_call(
        &mut self,
        trace: Trace,
        proposal: Result<Proposal, Denial>,
        context: Context<'_>,
    ) -> Result<Result<Receipt, Denial>, Error> {
        let at = context.now;
        let decision = proposal.and_then(|proposal| {
            self.prepare(&proposal, context)
                .map_err(|_| Denial::Admission)
        });
        let original = decision
            .as_ref()
            .ok()
            .filter(|r| !r.replayed)
            .cloned()
            .map(Box::new);
        self.append(
            &Entry::Model {
                trace: Box::new(trace),
                outcome: decision
                    .as_ref()
                    .map(|r| r.result_id.clone())
                    .map_err(|e| *e),
                original,
            },
            at,
        )?;
        if let Ok(receipt) = &decision {
            if !receipt.replayed {
                self.dispatcher.remember(receipt);
            }
        }
        Ok(decision)
    }

    fn restore(&mut self, entry: Entry, at: i64) -> Result<(), Error> {
        match entry {
            Entry::Activated(version) => self.active = Some(self.config_diff(version)?.after),
            Entry::Evaluated(saved) => {
                // Verify the stored answer at its original time, never at restart time.
                let expected = self.prepare(
                    &saved.proposal,
                    Context {
                        revisions: &saved.revisions,
                        portfolio: &saved.portfolio,
                        policy: &saved.policy,
                        now: at,
                        capability: Capability::EvaluateRisk,
                    },
                )?;
                if expected.replayed || expected != *saved {
                    return Err(Error::Invalid("inconsistent risk receipt"));
                }
                self.dispatcher.remember(&expected);
            }
            Entry::Model {
                trace,
                outcome,
                original,
            } => {
                if let Some(saved) = original {
                    if outcome.as_ref().ok() != Some(&saved.result_id)
                        || saved.proposal.key != trace.key
                    {
                        return Err(Error::Invalid("inconsistent model decision"));
                    }
                    self.restore(Entry::Evaluated(saved), at)?;
                }
                if let Ok(id) = outcome {
                    let linked = self
                        .dispatcher
                        .receipts
                        .get(&trace.key)
                        .ok_or(Error::Invalid("missing model receipt"))?;
                    if !trace.matches(linked, &id, at) {
                        return Err(Error::Invalid("inconsistent model result link"));
                    }
                }
            }
        }
        Ok(())
    }

    fn ensure_current(&self) -> Result<(), Error> {
        if self.journal.cursor(&self.stream).map_err(storage)? != self.cursor {
            return Err(Error::Conflict(
                "risk journal advanced; reopen owner".into(),
            ));
        }
        Ok(())
    }

    fn append(&mut self, entry: &Entry, timestamp: i64) -> Result<(), Error> {
        if timestamp <= 0 {
            return Err(rejected(Rejection::InvalidTime));
        }
        self.ensure_current()?;
        let sequence = self
            .cursor
            .checked_add(1)
            .ok_or(Error::Capacity("risk journal"))?;
        let payload = serde_json::to_vec(entry).map_err(storage)?;
        if payload.len() > MAX_BYTES {
            return Err(Error::Capacity("risk record"));
        }
        let record = Record {
            sequence,
            timestamp,
            revision: FORMAT,
            payload,
        };
        self.journal
            .append(&self.stream, &[record])
            .map_err(storage)?;
        self.cursor = sequence;
        Ok(())
    }
}

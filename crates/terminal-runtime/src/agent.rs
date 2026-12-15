//! A single optional tool turn, independent of market ingestion and graph execution.
//! The host, not the prompt, supplies the finite set of permitted scenarios.
use crate::{
    inference::{self, Finished, Inference, InferenceBackend, Work},
    risk::{Book, Context, Dispatcher, Proposal, Receipt, Revisions, TOOL_ID, TOOL_VERSION},
    Error,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use terminal_analytics::risk::{Portfolio, ALGORITHM_VERSION};

const MAX_SCENARIOS: usize = 8;
const MAX_TEXT: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Denial {
    Cancelled,
    Backend,
    InvalidProposal,
    OutsideOffer,
    ChangedInput,
    Admission,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Trace {
    pub(crate) key: String,
    expected: Revisions,
    package_digest: [u8; 32],
    generation: u64,
    tool: String,
    tool_version: u32,
    algorithm_version: u32,
}

impl Trace {
    pub(crate) fn matches(&self, receipt: &Receipt, id: &str, at: i64) -> bool {
        self.generation != 0
            && self.expected == receipt.revisions
            && self.tool == receipt.proposal.tool_id
            && self.tool_version == receipt.tool_version
            && self.algorithm_version == receipt.algorithm_version
            && id == receipt.result_id
            && (receipt.evaluated_at..=receipt.proposal.deadline).contains(&at)
    }
}

/// One host-granted operation with several allowed signed contract changes.
/// `text` is data, never authority; it is not copied into the journal.
pub struct Offer<'a> {
    pub key: &'a str,
    pub deadline: i64,
    pub changes: &'a [i64],
    pub text: &'a str,
}

struct Pending {
    trace: Trace,
    scope: String,
    portfolio: Portfolio,
    choices: Vec<Proposal>,
}

pub struct AgentCoordinator<B: InferenceBackend> {
    model: Inference<B>,
    pending: Option<Pending>,
}

impl<B: InferenceBackend> AgentCoordinator<B> {
    pub fn new(backend: B) -> Self {
        Self {
            model: Inference::new(backend),
            pending: None,
        }
    }

    /// Installation and load/unload belong to the host, never to a generated turn.
    pub fn model(&mut self) -> Result<&mut Inference<B>, inference::Error> {
        if self.pending.is_some() {
            return Err(inference::Error::Busy);
        }
        Ok(&mut self.model)
    }

    pub fn begin(
        &mut self,
        book: &Book<'_>,
        context: &Context<'_>,
        offer: Offer<'_>,
    ) -> Result<Work<B>, Error> {
        if self.pending.is_some() || self.model.is_active() {
            return Err(Error::Capacity("inference busy"));
        }
        let limits = self
            .model
            .capabilities()
            .map_err(|_| Error::Invalid("model unavailable"))?;
        let digest = self
            .model
            .package_digest()
            .ok_or(Error::Invalid("model unavailable"))?;
        if !(1..=MAX_SCENARIOS).contains(&offer.changes.len())
            || offer.text.len() > MAX_TEXT
            || offer.key.len() > crate::risk::MAX_LABEL_BYTES
            || context.revisions.snapshot.len() > crate::risk::MAX_LABEL_BYTES
        {
            return Err(Error::Capacity("risk offer"));
        }
        book.check_context(context)?;
        let mut choices = Vec::with_capacity(offer.changes.len());
        for &change_contracts in offer.changes {
            let proposal = Proposal {
                tool_id: TOOL_ID.into(),
                unit: "contracts".into(),
                change_contracts,
                expected: context.revisions.clone(),
                deadline: offer.deadline,
                key: offer.key.into(),
            };
            Dispatcher::validate(&proposal, context)
                .map_err(|_| Error::Invalid("risk offer not admitted"))?;
            choices.push(proposal);
        }
        let prompt = serde_json::json!({
            "task": "Select one offered scenario. Return exactly its JSON object, without prose.",
            "choices": choices, "untrusted_text": offer.text,
        })
        .to_string();
        let seconds = (offer.deadline - context.now) as u64;
        let request = inference::Request {
            prompt,
            context_tokens: limits.context_tokens,
            output_tokens: limits.output_tokens,
            output_bytes: Proposal::MAX_BYTES,
            tool_rounds: 1,
            threads: limits.threads,
            deadline: Duration::from_secs(seconds).min(inference::MAX_DEADLINE),
        };
        let (generation, work) = self
            .model
            .begin(request)
            .map_err(|_| Error::Invalid("model not ready or request out of bounds"))?;
        self.pending = Some(Pending {
            scope: book.scope().to_owned(),
            portfolio: context.portfolio.clone(),
            trace: Trace {
                key: offer.key.into(),
                expected: context.revisions.clone(),
                package_digest: digest,
                generation,
                tool: TOOL_ID.into(),
                tool_version: TOOL_VERSION,
                algorithm_version: ALGORITHM_VERSION,
            },
            choices,
        });
        Ok(work)
    }

    pub fn cancel(&mut self) -> Result<(), inference::Error> {
        let pending = self
            .pending
            .as_ref()
            .ok_or(inference::Error::InvalidState)?;
        self.model.cancel(pending.trace.generation)
    }

    /// Called by the journal owner, not the UI. `None` means the backend has
    /// not returned; a successful answer always points to a Rust receipt.
    pub fn finish(
        &mut self,
        book: &mut Book<'_>,
        context: Context<'_>,
    ) -> Result<Option<Result<Receipt, Denial>>, Error> {
        let Some(pending) = &self.pending else {
            return Ok(None);
        };
        if book.scope() != pending.scope {
            return Err(Error::Invalid("wrong risk owner"));
        }
        let Some(result) = self.model.finish() else {
            return Ok(None);
        };
        let pending = self.pending.take().expect("pending generation");
        let proposal = match result {
            Finished::Cancelled { .. } => Err(Denial::Cancelled),
            Finished::Failed { .. } => Err(Denial::Backend),
            Finished::Reply(reply)
                if reply.generation != pending.trace.generation
                    || reply.package_digest != pending.trace.package_digest
                    || pending.portfolio != *context.portfolio =>
            {
                Err(Denial::ChangedInput)
            }
            Finished::Reply(reply) => Proposal::decode(reply.output.text.as_bytes())
                .map_err(|_| Denial::InvalidProposal)
                .and_then(|proposal| {
                    pending
                        .choices
                        .contains(&proposal)
                        .then_some(proposal)
                        .ok_or(Denial::OutsideOffer)
                }),
        };
        book.model_call(pending.trace, proposal, context).map(Some)
    }
}

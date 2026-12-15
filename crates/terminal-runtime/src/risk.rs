//! Proposal admission is separate from the owner's policy activation path.
//! Use a `Book` for durable policy revisions and idempotency across restarts.

mod book;
pub use book::{Book, Change, PolicyVersion};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use terminal_analytics::risk::{self, Assessment, Portfolio, RiskPolicy};

/// Absolute limit, independent of the capacity requested by the host.
pub const MAX_RECEIPTS: usize = 1024;
pub const MAX_LABEL_BYTES: usize = 128;
pub const TOOL_ID: &str = "risk.evaluate";
pub const TOOL_VERSION: u32 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revisions {
    pub snapshot: String,
    pub config: u64,
    pub policy: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub tool_id: String,
    pub unit: String,
    pub change_contracts: i64,
    #[serde(deserialize_with = "crate::input::object")]
    pub expected: Revisions,
    /// Inclusive expiration, in Unix seconds, checked against the host clock.
    pub deadline: i64,
    pub key: String,
}

impl Proposal {
    pub const MAX_BYTES: usize = 4096;

    pub fn decode(bytes: &[u8]) -> Result<Self, crate::Error> {
        if bytes.len() > Self::MAX_BYTES {
            return Err(crate::Error::Capacity("risk proposal exceeds 4 KiB"));
        }
        serde_json::from_slice::<crate::input::Object<Self>>(bytes)
            .map(|record| record.0)
            .map_err(|_| crate::Error::Invalid("invalid risk proposal object"))
    }
}

/// Granted by the host, never derived from a proposal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Capability {
    ReadOnly,
    EvaluateRisk,
}

pub struct Context<'a> {
    pub revisions: &'a Revisions,
    pub portfolio: &'a Portfolio,
    pub policy: &'a RiskPolicy,
    /// Unix seconds from a trusted host clock.
    pub now: i64,
    pub capability: Capability,
}

/// A tool answer and its complete evaluation inputs. `replayed` distinguishes
/// an original answer from a lookup; `evaluated_at` never changes on replay.
///
/// The returned value is an owned copy: changing it cannot modify the stored
/// receipt or make a subsequent lookup produce a new answer.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub result_id: String,
    pub assessment: Assessment,
    pub tool_version: u32,
    pub algorithm_version: u32,
    pub proposal: Proposal,
    pub revisions: Revisions,
    pub portfolio: Portfolio,
    pub policy: RiskPolicy,
    pub evaluated_at: i64,
    pub replayed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rejection {
    InvalidCapacity,
    InvalidLabel,
    UnknownTool,
    InvalidUnit,
    Forbidden,
    InvalidTime,
    Expired,
    StaleRevision,
    KeyConflict,
    Capacity,
}

/// No eviction: when full, new keys are refused while existing keys remain
/// reserved for the lifetime of this instance.
pub struct Dispatcher {
    capacity: usize,
    receipts: BTreeMap<String, Receipt>,
}

fn valid_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_LABEL_BYTES
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

impl Dispatcher {
    pub fn new(capacity: usize) -> Result<Self, Rejection> {
        if capacity == 0 || capacity > MAX_RECEIPTS {
            return Err(Rejection::InvalidCapacity);
        }
        Ok(Self {
            capacity,
            receipts: BTreeMap::new(),
        })
    }

    pub fn dispatch(
        &mut self,
        proposal: &Proposal,
        context: Context<'_>,
    ) -> Result<Receipt, Rejection> {
        let receipt = self.prepare(proposal, context)?;
        if !receipt.replayed {
            self.remember(&receipt);
        }
        Ok(receipt)
    }

    fn remember(&mut self, receipt: &Receipt) {
        self.receipts
            .insert(receipt.proposal.key.clone(), receipt.clone());
    }

    pub(crate) fn validate(proposal: &Proposal, context: &Context<'_>) -> Result<(), Rejection> {
        if proposal.tool_id != TOOL_ID {
            return Err(Rejection::UnknownTool);
        }
        if proposal.unit != "contracts" {
            return Err(Rejection::InvalidUnit);
        }
        if context.capability != Capability::EvaluateRisk {
            return Err(Rejection::Forbidden);
        }
        if !valid_label(&proposal.key)
            || !valid_label(&proposal.expected.snapshot)
            || !valid_label(&context.revisions.snapshot)
            || !valid_label(&context.portfolio.instrument)
        {
            return Err(Rejection::InvalidLabel);
        }
        if context.now <= 0 || proposal.deadline <= 0 {
            return Err(Rejection::InvalidTime);
        }
        if context.now > proposal.deadline {
            return Err(Rejection::Expired);
        }
        if proposal.expected != *context.revisions
            || context.revisions.policy != context.policy.revision
        {
            return Err(Rejection::StaleRevision);
        }
        Ok(())
    }

    fn prepare(&self, proposal: &Proposal, context: Context<'_>) -> Result<Receipt, Rejection> {
        Self::validate(proposal, &context)?;
        if let Some(original) = self.receipts.get(&proposal.key) {
            if original.proposal != *proposal
                || original.revisions != *context.revisions
                || original.portfolio != *context.portfolio
                || original.policy != *context.policy
            {
                return Err(Rejection::KeyConflict);
            }
            if context.now < original.evaluated_at {
                return Err(Rejection::InvalidTime);
            }
            let mut answer = original.clone();
            answer.replayed = true;
            return Ok(answer);
        }
        if self.receipts.len() == self.capacity {
            return Err(Rejection::Capacity);
        }

        let assessment = risk::evaluate(
            context.portfolio,
            context.policy,
            proposal.change_contracts,
            context.now,
        );
        // A one-shot host starts with an empty ledger every time. Address the
        // result by pinned inputs and request, not by an instance-local counter.
        let revisions = context.revisions;
        let instrument = &context.portfolio.instrument;
        let receipt = Receipt {
            result_id: format!(
                "risk:{TOOL_VERSION}:{}:{}:{instrument}:{}:{}:{}:{}:{}:{}:{}",
                risk::ALGORITHM_VERSION,
                instrument.len(),
                revisions.snapshot.len(),
                revisions.snapshot,
                revisions.config,
                revisions.policy,
                proposal.change_contracts,
                context.now,
                proposal.key,
            ),
            assessment,
            tool_version: TOOL_VERSION,
            algorithm_version: risk::ALGORITHM_VERSION,
            proposal: proposal.clone(),
            revisions: context.revisions.clone(),
            portfolio: context.portfolio.clone(),
            policy: context.policy.clone(),
            evaluated_at: context.now,
            replayed: false,
        };
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_analytics::risk::{Money, Observed, Origin};

    fn observed<T>(value: T) -> Observed<T> {
        Observed {
            value,
            origin: Origin::LocalEntry,
            as_of: 100,
        }
    }

    fn money(minor: i64) -> Money {
        Money {
            minor,
            currency: *b"USD",
        }
    }

    fn inputs() -> (Proposal, Revisions, Portfolio, RiskPolicy) {
        let revisions = Revisions {
            snapshot: "snapshot-1".into(),
            config: 2,
            policy: 3,
        };
        (
            Proposal {
                tool_id: TOOL_ID.into(),
                unit: "contracts".into(),
                change_contracts: 2,
                expected: revisions.clone(),
                deadline: 200,
                key: "key-1".into(),
            },
            revisions,
            Portfolio {
                instrument: "TEST".into(),
                contracts: Some(observed(1)),
                price: Some(observed(money(100))),
                multiplier: Some(observed(1)),
                equity: Some(observed(money(10_000))),
                available_margin: Some(observed(money(1_000))),
            },
            RiskPolicy {
                revision: 3,
                max_age_seconds: 10,
                max_gross: money(5_000),
                max_equity_bps: 10_000,
                min_available_margin: None,
            },
        )
    }

    fn context<'a>(
        revisions: &'a Revisions,
        portfolio: &'a Portfolio,
        policy: &'a RiskPolicy,
        now: i64,
    ) -> Context<'a> {
        Context {
            revisions,
            portfolio,
            policy,
            now,
            capability: Capability::EvaluateRisk,
        }
    }

    #[test]
    fn fresh_is_the_direct_engine_answer_and_unknown_is_not_inferred() {
        let (p, r, mut portfolio, policy) = inputs();
        let mut dispatcher = Dispatcher::new(1).unwrap();
        portfolio.contracts = None;
        let answer = dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .unwrap();
        assert_eq!(
            answer.assessment,
            risk::evaluate(&portfolio, &policy, p.change_contracts, 100)
        );
        assert!(matches!(answer.assessment, Assessment::Unknown(_)));
        assert_eq!(answer.algorithm_version, risk::ALGORITHM_VERSION);
        assert_eq!(answer.portfolio, portfolio);
        assert!(!answer.replayed);
    }

    #[test]
    fn replay_is_original_not_a_fresh_evaluation() {
        let (p, r, portfolio, policy) = inputs();
        let mut dispatcher = Dispatcher::new(1).unwrap();
        let first = dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .unwrap();
        let replay = dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 120))
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.result_id, first.result_id);
        assert_eq!(replay.assessment, first.assessment);
        assert_eq!(replay.evaluated_at, 100);
        assert!(matches!(
            risk::evaluate(&portfolio, &policy, p.change_contracts, 120),
            Assessment::Unknown(_)
        ));
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 99)),
            Err(Rejection::InvalidTime)
        );
    }

    #[test]
    fn returned_copy_cannot_change_stored_receipt() {
        let (p, r, portfolio, policy) = inputs();
        let mut dispatcher = Dispatcher::new(1).unwrap();
        let mut answer = dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .unwrap();
        let original_id = answer.result_id.clone();
        answer.result_id.clear();
        answer.portfolio.instrument.clear();
        let replay = dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 101))
            .unwrap();
        assert_eq!(replay.result_id, original_id);
        assert_eq!(replay.portfolio, portfolio);
    }

    #[test]
    fn key_is_reserved_even_if_same_revision_hides_changed_inputs() {
        let (mut p, r, mut portfolio, mut policy) = inputs();
        let mut dispatcher = Dispatcher::new(1).unwrap();
        dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .unwrap();
        p.change_contracts += 1;
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::KeyConflict)
        );
        p.change_contracts -= 1;
        portfolio.contracts = Some(observed(99));
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::KeyConflict)
        );
        portfolio.contracts = Some(observed(1));
        policy.max_equity_bps -= 1;
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::KeyConflict)
        );
    }

    #[test]
    fn admission_is_rechecked_before_replay() {
        let (mut p, mut r, portfolio, mut policy) = inputs();
        let mut dispatcher = Dispatcher::new(1).unwrap();
        dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .unwrap();
        let mut denied = context(&r, &portfolio, &policy, 100);
        denied.capability = Capability::ReadOnly;
        assert_eq!(dispatcher.dispatch(&p, denied), Err(Rejection::Forbidden));
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 201)),
            Err(Rejection::Expired)
        );
        r.config += 1;
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::StaleRevision)
        );
        r.config -= 1;
        policy.revision += 1;
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::StaleRevision)
        );
        policy.revision -= 1;
        p.tool_id = "order.place".into();
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::UnknownTool)
        );
        p.tool_id = TOOL_ID.into();
        p.unit = "lots".into();
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::InvalidUnit)
        );
    }

    #[test]
    fn key_cannot_be_reused_even_after_revision_changes() {
        let (mut p, mut r, portfolio, policy) = inputs();
        let mut dispatcher = Dispatcher::new(2).unwrap();
        dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .unwrap();
        r.snapshot = "snapshot-2".into();
        p.expected = r.clone();
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::KeyConflict)
        );
        p.key = "key-2".into();
        assert!(dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .is_ok());
    }

    #[test]
    fn capacity_is_hard_and_does_not_evict_or_consume_on_rejection() {
        assert!(matches!(
            Dispatcher::new(0),
            Err(Rejection::InvalidCapacity)
        ));
        assert!(matches!(
            Dispatcher::new(MAX_RECEIPTS + 1),
            Err(Rejection::InvalidCapacity)
        ));
        let (mut p, r, portfolio, policy) = inputs();
        let mut dispatcher = Dispatcher::new(1).unwrap();
        p.key = "x".repeat(MAX_LABEL_BYTES + 1);
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::InvalidLabel)
        );
        p.key = "key-1".into();
        let first = dispatcher
            .dispatch(&p, context(&r, &portfolio, &policy, 100))
            .unwrap();
        p.key = "key-2".into();
        assert_eq!(
            dispatcher.dispatch(&p, context(&r, &portfolio, &policy, 100)),
            Err(Rejection::Capacity)
        );
        p.key = "key-1".into();
        assert_eq!(
            dispatcher
                .dispatch(&p, context(&r, &portfolio, &policy, 100))
                .unwrap()
                .result_id,
            first.result_id
        );
    }
}

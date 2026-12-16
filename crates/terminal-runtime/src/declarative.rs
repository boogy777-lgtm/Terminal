//! Declarative graph compilation, activation, and bounded offline replay.
mod document;
mod group;
mod owner;

pub use group::{Group, Member};
pub use owner::{BoundGraph, ConfigActivated, OutputDependencies, Preparation, RecordedGraph};

use crate::{graph_call, input::Object, Error};
use document::WireValue;
use serde::{
    de::{Error as _, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::fmt;
use terminal_analytics::{
    group::{AnchorFactory, LinearFactory},
    positioning_graph::PositionFactory,
};
use terminal_ema_spread::SpreadFactory;
use terminal_graph::{
    Admission, DelayFactory, EmaFactory, Mode, Plan, Registry, StepContext, TriggerId, Value,
};

pub const CONFIG_BYTES: usize = 64 * 1024;
pub const EVENTS_BYTES: usize = 1024 * 1024;
pub const MAX_EVENTS: usize = 4096;
pub const MAX_INPUTS: usize = 64;
const PLAN_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    trigger: String,
    #[serde(deserialize_with = "integer")]
    sequence: u64,
    #[serde(deserialize_with = "integer")]
    time: i64,
    #[serde(deserialize_with = "integer")]
    revision: u64,
    #[serde(deserialize_with = "bounded_values")]
    values: Vec<WireValue>,
}

fn bounded_values<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<WireValue>, D::Error> {
    struct ValuesVisitor;

    impl<'de> Visitor<'de> for ValuesVisitor {
        type Value = Vec<WireValue>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an array of at most 64 input values")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Self::Value, A::Error> {
            let mut values = Vec::new();
            while let Some(value) = sequence.next_element()? {
                if values.len() == MAX_INPUTS {
                    return Err(A::Error::custom("graph inputs exceed 64 values"));
                }
                values.push(value);
            }
            Ok(values)
        }
    }

    deserializer.deserialize_seq(ValuesVisitor)
}

struct EventsVisitor<'a> {
    plan: &'a mut Plan,
    triggers: &'a [String],
    inputs: &'a mut Vec<Value>,
}

impl<'de> Visitor<'de> for EventsVisitor<'_> {
    type Value = usize;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of graph events")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<usize, A::Error> {
        let mut steps = 0;
        loop {
            let event = sequence
                .next_element::<Object<Event>>()
                .map_err(|error| A::Error::custom(format!("graph step {steps}: {error}")))?;
            let Some(Object(event)) = event else {
                return Ok(steps);
            };
            if steps == MAX_EVENTS {
                return Err(A::Error::custom("graph events exceed 4096 steps"));
            }
            let trigger = self
                .triggers
                .iter()
                .position(|name| name == &event.trigger)
                .map(TriggerId)
                .ok_or_else(|| {
                    A::Error::custom(format!(
                        "graph step {steps}: unknown trigger {:?}",
                        event.trigger
                    ))
                })?;
            self.inputs.clear();
            self.inputs
                .extend(event.values.into_iter().map(terminal_graph::Value::from));
            let context = StepContext {
                trigger,
                sequence: event.sequence,
                journal_record: None,
                time: event.time,
                revision: event.revision,
                generation: self.plan.generation(),
                mode: Mode::Replay,
            };
            graph_call(|| self.plan.step(context, self.inputs, 0).map(|_| ()))
                .map_err(|error| A::Error::custom(format!("graph step {steps}: {error}")))?;
            steps += 1;
        }
    }
}

#[derive(Serialize)]
struct ResultDocument {
    schema: &'static str,
    generation: String,
    plan_hash: String,
    steps: usize,
    sequence: Option<String>,
    values: Vec<WireValue>,
}

fn integer<'de, D: serde::Deserializer<'de>, T: std::str::FromStr + ToString>(
    deserializer: D,
) -> Result<T, D::Error> {
    let text = String::deserialize(deserializer)?;
    let value: T = text
        .parse()
        .map_err(|_| serde::de::Error::custom("invalid integer"))?;
    if value.to_string() != text {
        return Err(serde::de::Error::custom("noncanonical integer"));
    }
    Ok(value)
}

/// Construct the standard registry for declarative graphs.
pub fn registry() -> Result<Registry, Error> {
    let mut registry = Registry::new();
    graph_call(|| registry.register(EmaFactory))?;
    graph_call(|| registry.register(DelayFactory))?;
    graph_call(|| registry.register(PositionFactory))?;
    graph_call(|| registry.register(SpreadFactory))?;
    graph_call(|| registry.register(AnchorFactory))?;
    graph_call(|| registry.register(LinearFactory))?;
    Ok(registry)
}

/// Compile and replay without durable state or side effects.
pub fn replay(config: &[u8], events: &[u8]) -> Result<Vec<u8>, Error> {
    if events.len() > EVENTS_BYTES && config.len() <= CONFIG_BYTES {
        return Err(Error::Capacity("graph events exceed 1 MiB"));
    }
    let registry = registry()?;
    let (mut plan, triggers) = document::compile(config, &registry, Admission::new(PLAN_BYTES))?;
    let generation = plan.generation();
    let plan_hash = format!("{:016x}", plan.plan_hash());
    let mut inputs = Vec::with_capacity(MAX_INPUTS);
    let mut deserializer = serde_json::Deserializer::from_slice(events);
    let steps = (&mut deserializer)
        .deserialize_seq(EventsVisitor {
            plan: &mut plan,
            triggers: &triggers,
            inputs: &mut inputs,
        })
        .map_err(|error| Error::Computation(format!("graph events schema: {error}")))?;
    deserializer
        .end()
        .map_err(|error| Error::Computation(format!("graph events schema: {error}")))?;

    let snapshot = plan.snapshot();
    let result = ResultDocument {
        schema: "terminal.graph.result.v1",
        generation: generation.to_string(),
        plan_hash,
        steps,
        sequence: snapshot.context.map(|context| context.sequence.to_string()),
        values: if steps == 0 {
            Vec::new()
        } else {
            snapshot
                .values
                .iter()
                .copied()
                .map(WireValue::from)
                .collect()
        },
    };
    serde_json::to_vec(&result).map_err(|_| Error::Invalid("graph result encoding"))
}

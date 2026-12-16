//! Strict, bounded configuration envelope for a bound group.
mod lower;

use crate::{computation, Error};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use terminal_graph::{BoundIdentity, CandlePlan, GraphSpec, NodeId, Plan, Registry, SeriesBinding};
use terminal_input::Object;

/// Retained identity and output metadata for an activated group.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Group {
    pub members: Box<[Member]>,
}

/// Retained metadata for one resolved member.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Member {
    pub id: Box<str>,
    pub series: Box<str>,
    pub semantic_hash: Box<str>,
    pub models: Box<[Box<str>]>,
    pub outputs: Box<[Box<str>]>,
    #[serde(skip)]
    warmup_events: usize,
    #[serde(skip)]
    nodes_end: usize,
}

impl Group {
    pub(super) fn set_compiled_warmups(
        &mut self,
        plan: &Plan,
        expected_nodes: usize,
    ) -> Result<usize, Error> {
        let mut start = 0;
        let mut maximum = 0;
        for member in &mut self.members {
            if member.nodes_end < start {
                return Err(Error::Invalid("compiled group node layout"));
            }
            member.warmup_events = 0;
            for index in start..member.nodes_end {
                member.warmup_events = member.warmup_events.max(
                    plan.node_warmup(NodeId(index))
                        .ok_or(Error::Invalid("compiled group node layout"))?,
                );
            }
            maximum = maximum.max(member.warmup_events);
            start = member.nodes_end;
        }
        if start != expected_nodes || plan.node_warmup(NodeId(expected_nodes)).is_some() {
            return Err(Error::Invalid("compiled group node layout"));
        }
        Ok(maximum)
    }

    /// Distinct bound input keys and their maximum declared local cold warmup.
    ///
    /// Counts are minimum readiness requirements, not sufficient trailing
    /// windows for exact state reconstruction: an EMA needs its original seed
    /// history and anchored levels need their exact input sequences.
    pub fn recovery_inputs(&self) -> impl Iterator<Item = (&str, usize)> {
        self.members
            .iter()
            .enumerate()
            .filter_map(|(index, member)| {
                if self.members[..index]
                    .iter()
                    .any(|previous| previous.series == member.series)
                {
                    return None;
                }
                let warmup = self.members[index..]
                    .iter()
                    .filter(|other| other.series == member.series)
                    .map(|other| other.warmup_events)
                    .max()
                    .unwrap_or(0);
                Some((member.series.as_ref(), warmup))
            })
    }

    /// Exact owned heap storage; the `Group` value itself is not heap storage.
    pub fn allocated_bytes(&self) -> usize {
        self.members.len() * size_of::<Member>()
            + self
                .members
                .iter()
                .map(|member| {
                    member.id.len()
                        + member.series.len()
                        + member.semantic_hash.len()
                        + (member.models.len() + member.outputs.len()) * size_of::<Box<str>>()
                        + member.models.iter().map(|s| s.len()).sum::<usize>()
                        + member.outputs.iter().map(|s| s.len()).sum::<usize>()
                })
                .sum::<usize>()
    }
}

// The probe intentionally ignores other fields: graph and group have different
// schemas, and the selected full parser enforces its own unknown-field policy.
#[derive(Deserialize)]
struct Header {
    schema: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    schema: String,
    #[serde(deserialize_with = "super::integer")]
    generation: u64,
    owner: String,
    #[serde(borrow)]
    configuration: &'a RawValue,
    models: Vec<Object<Model>>,
    contexts: Vec<Object<Context>>,
    anchors: Vec<Object<Anchor>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    reference: String,
    instance: String,
    series: String,
    calendar: String,
    features: [String; 2],
    input_contract: InputContract,
    weights: [f64; 2],
    bias: f64,
}

// This versioned contract is intentionally mandatory: a names-only model
// cannot establish the numerical lineage of its training inputs.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct InputContract {
    version: String,
    features: [FeatureContract; 2],
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct FeatureContract {
    name: String,
    context: Option<ContextLineage>,
    producer: ProducerLineage,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ContextLineage {
    reference: String,
    producer: String,
    output: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ModuleLineage {
    id: String,
    version: u32,
    api_version: u32,
    state_version: u32,
    build: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct InputLineage {
    series: String,
    key: String,
    time_policy: String,
    close: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ProducerLineage {
    Ema {
        module: ModuleLineage,
        input: InputLineage,
        period: i32,
    },
    Fibonacci {
        module: ModuleLineage,
        input: InputLineage,
        from: String,
        to: String,
        // Decimal u64 bits preserve the exact f64 and avoid tagged-enum
        // arbitrary-precision float decoding; comparison requires canonical spelling.
        ratio_bits: String,
    },
    Estimate {
        module: ModuleLineage,
        reference: String,
        artifact_hash: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    reference: String,
    producer: String,
    output: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Anchor {
    instance: String,
    region: String,
    #[serde(deserialize_with = "canonical_sequence")]
    from: String,
    #[serde(deserialize_with = "canonical_sequence")]
    to: String,
}

fn canonical_sequence<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value: u64 = super::integer(deserializer)?;
    if value == 0 {
        return Err(serde::de::Error::custom("sequence must be nonzero"));
    }
    Ok(value.to_string())
}

struct Assets {
    models: BTreeMap<String, Model>,
    contexts: BTreeMap<String, Context>,
    anchors: BTreeMap<(String, String), Anchor>,
}

pub(super) fn with_spec<T>(
    bytes: &[u8],
    owner: BoundIdentity<'_>,
    registry: &Registry,
    bindings: &[SeriesBinding<'_>],
    capabilities: &[&str],
    build: impl FnOnce(&GraphSpec<'_>, Option<Group>) -> Result<T, Error>,
) -> Result<T, Error> {
    if bytes.len() > super::CONFIG_BYTES {
        return Err(Error::Capacity("graph configuration exceeds 64 KiB"));
    }
    let Object(header): Object<Header> = serde_json::from_slice(bytes).map_err(computation)?;
    match header.schema.as_str() {
        "terminal.graph.v1" => {
            return super::document::with_spec(bytes, capabilities, |spec| build(spec, None));
        }
        "terminal.group.v1" => {}
        _ => return Err(Error::Invalid("unsupported graph schema")),
    }
    let Object(envelope): Object<Envelope<'_>> =
        serde_json::from_slice(bytes).map_err(computation)?;
    if envelope.schema != "terminal.group.v1"
        || envelope.owner != owner.instance
        || envelope.generation == 0
        || envelope.models.len() > 16
        || envelope.contexts.len() > 64
        || envelope.anchors.len() > 64
        || bindings.len() > 16
    {
        return Err(Error::Invalid("invalid group envelope"));
    }
    let instances = terminal_config::resolve_json_bounded(envelope.configuration.get(), 16)
        .map_err(computation)?;
    if instances.is_empty() {
        return Err(Error::Invalid("invalid group members"));
    }
    let mut models = BTreeMap::new();
    for Object(model) in envelope.models {
        if models.insert(model.reference.clone(), model).is_some() {
            return Err(Error::Invalid("duplicate model"));
        }
    }
    let mut contexts = BTreeMap::new();
    for Object(context) in envelope.contexts {
        if contexts
            .insert(context.reference.clone(), context)
            .is_some()
        {
            return Err(Error::Invalid("duplicate context"));
        }
    }
    let mut anchors = BTreeMap::new();
    for Object(anchor) in envelope.anchors {
        let from = anchor.from.parse::<u64>().map_err(computation)?;
        let to = anchor.to.parse::<u64>().map_err(computation)?;
        if from >= to
            || anchors
                .insert((anchor.instance.clone(), anchor.region.clone()), anchor)
                .is_some()
        {
            return Err(Error::Invalid("invalid or duplicate anchor"));
        }
    }
    terminal_config::verify_assets(&instances, &models, &contexts).map_err(computation)?;

    // The single bar trigger has no alignment operator: all inputs must
    // already refer to the same calendar revision and close policy.
    if bindings.windows(2).any(|pair| {
        pair[0].series.shape.calendar != pair[1].series.shape.calendar
            || pair[0].time_policy != pair[1].time_policy
    }) {
        return Err(Error::Invalid("incompatible group close clocks"));
    }

    let mut supplied = BTreeMap::new();
    for binding in bindings {
        if supplied.insert(binding.input, binding).is_some() {
            return Err(Error::Invalid("duplicate series binding"));
        }
    }
    let mut used_series = BTreeSet::new();
    for instance in &instances {
        let series = instance
            .series_ref()
            .ok_or(Error::Invalid("member requires a series"))?;
        let binding = supplied
            .get(series)
            .ok_or(Error::Invalid("missing series binding"))?;
        if instance.namespace() != owner.namespace
            || instance.revision != envelope.generation
            || instance.frames.as_slice() != ["d1"]
            || instance.intraday_anchor_minutes() != 0
            || instance.instrument != binding.series.shape.instrument.code.as_str()
            || binding
                .series
                .shape
                .calendar
                .as_ref()
                .map(|v| v.id.as_str())
                != Some(instance.calendar())
            || !CandlePlan::accepts_daily_series(binding.series)
            || instance.model_refs().len() > 1
        {
            return Err(computation(format!(
                "instances.{}: member scope or series mismatch",
                instance.id
            )));
        }
        used_series.insert(series);
        for reference in instance.model_refs() {
            let model = models
                .get(reference)
                .ok_or(Error::Invalid("missing model"))?;
            if model.instance != instance.id
                || model.series != series
                || model.calendar != instance.calendar()
                || model.features[0] == model.features[1]
                || !model.weights.iter().all(|weight| weight.is_finite())
                || !model.bias.is_finite()
            {
                return Err(computation(format!(
                    "models.{reference}: invalid model scope or features"
                )));
            }
        }
    }
    if used_series.len() != supplied.len() {
        return Err(Error::Invalid("unused series binding"));
    }
    lower::with_spec(
        envelope.generation,
        &instances,
        &Assets {
            models,
            contexts,
            anchors,
        },
        registry,
        &supplied,
        capabilities,
        |spec, group| build(spec, Some(group)),
    )
}

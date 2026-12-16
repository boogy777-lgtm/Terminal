//! Strict, versioned JSON adapter for the shared graph compiler.
use crate::input::Object;
use serde::{
    de::{
        value::MapAccessDeserializer, Error as _, IgnoredAny, IntoDeserializer, MapAccess, Visitor,
    },
    Deserialize, Deserializer, Serialize, Serializer,
};
use std::{fmt, marker::PhantomData};
use terminal_graph as graph;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", try_from = "Choice<TaggedValue>")]
pub(super) enum WireValue {
    Missing,
    I64(#[serde(serialize_with = "serialize_integer")] i64),
    F64(f64),
    Bool(bool),
}

// A string selects a unit variant; a single-key object selects a payload
// variant. Do not buffer with `untagged`: arbitrary_precision numbers then
// appear to Serde as maps rather than native f64 values.
enum Choice<T> {
    Text(String),
    Tagged(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Choice<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ChoiceVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ChoiceVisitor<T> {
            type Value = Choice<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string or a single-key tagged object")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(Choice::Text(value.to_owned()))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let tagged = T::deserialize(MapAccessDeserializer::new(&mut map))?;
                if map.next_key::<IgnoredAny>()?.is_some() {
                    return Err(A::Error::custom("expected a single-key tagged object"));
                }
                Ok(Choice::Tagged(tagged))
            }
        }

        deserializer.deserialize_any(ChoiceVisitor(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaggedValue {
    I64(#[serde(deserialize_with = "super::integer")] i64),
    F64(f64),
    Bool(bool),
}

impl TryFrom<Choice<TaggedValue>> for WireValue {
    type Error = &'static str;

    fn try_from(value: Choice<TaggedValue>) -> Result<Self, Self::Error> {
        Ok(match value {
            Choice::Text(value) if value == "missing" => Self::Missing,
            Choice::Text(_) => return Err("unknown graph value"),
            Choice::Tagged(TaggedValue::I64(value)) => Self::I64(value),
            Choice::Tagged(TaggedValue::F64(value)) if value.is_finite() => Self::F64(value),
            Choice::Tagged(TaggedValue::F64(_)) => return Err("non-finite graph value"),
            Choice::Tagged(TaggedValue::Bool(value)) => Self::Bool(value),
        })
    }
}

impl From<WireValue> for graph::Value {
    fn from(value: WireValue) -> Self {
        match value {
            WireValue::Missing => Self::Missing,
            WireValue::I64(value) => Self::I64(value),
            WireValue::F64(value) => Self::F64(value),
            WireValue::Bool(value) => Self::Bool(value),
        }
    }
}

impl From<graph::Value> for WireValue {
    fn from(value: graph::Value) -> Self {
        match value {
            graph::Value::Missing => Self::Missing,
            graph::Value::I64(value) => Self::I64(value),
            graph::Value::F64(value) => Self::F64(value),
            graph::Value::Bool(value) => Self::Bool(value),
        }
    }
}

#[derive(Deserialize)]
#[serde(remote = "graph::Scalar", rename_all = "snake_case")]
enum ScalarDef {
    I64,
    F64,
    Bool,
}

#[derive(Deserialize)]
#[serde(remote = "graph::TriggerKind", rename_all = "snake_case")]
enum TriggerKindDef {
    BarClose,
    Quote,
    News,
    Calendar,
    Timer,
    Research,
}

fn serialize_integer<S: Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: String,
    #[serde(deserialize_with = "super::integer")]
    generation: u64,
    triggers: Vec<Object<Trigger>>,
    inputs: Vec<Object<Input>>,
    nodes: Vec<Object<Node>>,
    outputs: Vec<Source>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trigger {
    id: String,
    #[serde(deserialize_with = "trigger_kind")]
    kind: graph::TriggerKind,
}

fn trigger_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<graph::TriggerKind, D::Error> {
    let value = String::deserialize(deserializer)?;
    TriggerKindDef::deserialize(value.into_deserializer())
}

fn scalar<'de, D: Deserializer<'de>>(deserializer: D) -> Result<graph::Scalar, D::Error> {
    let value = String::deserialize(deserializer)?;
    ScalarDef::deserialize(value.into_deserializer())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    id: String,
    trigger: String,
    #[serde(rename = "type")]
    ty: Object<PortType>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PortType {
    #[serde(deserialize_with = "scalar")]
    scalar: graph::Scalar,
    unit: Choice<TaggedUnit>,
    timeframe: Choice<TaggedTimeframe>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaggedUnit {
    FixedPrice(Object<FixedPrice>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixedPrice {
    currency: String,
    scale: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaggedTimeframe {
    Bars(Object<Bars>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bars {
    interval: Choice<TaggedInterval>,
    confirmed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaggedInterval {
    Minutes(u32),
}

impl Choice<TaggedInterval> {
    fn to_graph(&self) -> Result<graph::Interval, crate::Error> {
        match self {
            Self::Text(value) => match value.as_str() {
                "day" => Ok(graph::Interval::Day),
                "week" => Ok(graph::Interval::Week),
                "month" => Ok(graph::Interval::Month),
                _ => Err(crate::computation("unknown interval")),
            },
            Self::Tagged(TaggedInterval::Minutes(value)) => Ok(graph::Interval::Minutes(*value)),
        }
    }
}

impl PortType {
    fn to_graph(&self) -> Result<graph::PortType, crate::Error> {
        let unit = match &self.unit {
            Choice::Text(value) => match value.as_str() {
                "none" => graph::Unit::None,
                "count" => graph::Unit::Count,
                "percent" => graph::Unit::Percent,
                _ => return Err(crate::computation("unknown unit")),
            },
            Choice::Tagged(TaggedUnit::FixedPrice(Object(price))) => {
                let bytes = price.currency.as_bytes();
                if bytes.len() != 3 || !bytes.iter().all(u8::is_ascii_uppercase) {
                    return Err(crate::computation(
                        "currency must be three uppercase ASCII letters",
                    ));
                }
                graph::Unit::FixedPrice {
                    currency: [bytes[0], bytes[1], bytes[2]],
                    scale: price.scale,
                }
            }
        };
        let timeframe = match &self.timeframe {
            Choice::Text(value) if value == "event" => graph::Timeframe::Event,
            Choice::Text(_) => return Err(crate::computation("unknown timeframe")),
            Choice::Tagged(TaggedTimeframe::Bars(Object(bars))) => graph::Timeframe::Bars {
                interval: bars.interval.to_graph()?,
                confirmed: bars.confirmed,
            },
        };
        Ok(graph::PortType {
            scalar: self.scalar,
            unit,
            timeframe,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    id: String,
    module: String,
    version: u32,
    parameters: Vec<Object<Parameter>>,
    bindings: Vec<Object<Binding>>,
    #[serde(default, deserialize_with = "present_string")]
    trigger: Option<String>,
}

fn present_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameter {
    name: String,
    value: Param,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Param {
    Int(#[serde(deserialize_with = "super::integer")] i64),
    Text(String),
    Port(Object<PortType>),
    Value(WireValue),
}

impl Param {
    fn to_graph(&self) -> Result<graph::Param<'_>, crate::Error> {
        Ok(match self {
            Self::Int(value) => graph::Param::Int(*value),
            Self::Text(value) => graph::Param::Text(value),
            Self::Port(Object(value)) => graph::Param::Port(value.to_graph()?),
            Self::Value(value) => graph::Param::Value((*value).into()),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    port: String,
    source: Source,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Source {
    Input(Object<InputSource>),
    Node(Object<NodeSource>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputSource {
    input: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeSource {
    node: String,
    port: String,
}

impl Source {
    fn to_graph(&self) -> graph::Source<'_> {
        match self {
            Self::Input(Object(source)) => graph::Source::Input(&source.input),
            Self::Node(Object(source)) => graph::Source::Node {
                id: &source.node,
                port: &source.port,
            },
        }
    }
}

pub(super) fn with_spec<T>(
    bytes: &[u8],
    capabilities: &[&str],
    build: impl FnOnce(&graph::GraphSpec<'_>) -> Result<T, crate::Error>,
) -> Result<T, crate::Error> {
    if bytes.len() > super::CONFIG_BYTES {
        return Err(crate::Error::Capacity("graph configuration exceeds 64 KiB"));
    }
    let Object(document): Object<Document> =
        serde_json::from_slice(bytes).map_err(crate::computation)?;
    if document.schema != "terminal.graph.v1" {
        return Err(crate::computation("unsupported graph schema"));
    }
    if document.generation == 0 {
        return Err(crate::computation("graph generation must be nonzero"));
    }
    if document.triggers.len() > 16
        || document.inputs.len() > super::MAX_INPUTS
        || document.nodes.len() > 64
        || document.outputs.len() > 64
        || document
            .nodes
            .iter()
            .any(|Object(node)| node.parameters.len() > 32 || node.bindings.len() > 32)
    {
        return Err(crate::computation(
            "graph document exceeds structural limits",
        ));
    }

    let triggers: Vec<_> = document
        .triggers
        .iter()
        .map(|Object(trigger)| graph::TriggerSpec {
            id: &trigger.id,
            kind: trigger.kind,
        })
        .collect();
    let inputs: Vec<_> = document
        .inputs
        .iter()
        .map(|Object(input)| {
            Ok(graph::InputSpec {
                id: &input.id,
                trigger: &input.trigger,
                ty: input.ty.0.to_graph()?,
            })
        })
        .collect::<Result<_, crate::Error>>()?;
    let parameters: Vec<Vec<_>> = document
        .nodes
        .iter()
        .map(|Object(node)| {
            node.parameters
                .iter()
                .map(|Object(parameter)| {
                    Ok(graph::Parameter {
                        name: &parameter.name,
                        value: parameter.value.to_graph()?,
                    })
                })
                .collect()
        })
        .collect::<Result<_, crate::Error>>()?;
    let bindings: Vec<Vec<_>> = document
        .nodes
        .iter()
        .map(|Object(node)| {
            node.bindings
                .iter()
                .map(|Object(binding)| graph::Binding {
                    port: &binding.port,
                    source: binding.source.to_graph(),
                })
                .collect()
        })
        .collect();
    let nodes: Vec<_> = document
        .nodes
        .iter()
        .enumerate()
        .map(|(index, Object(node))| graph::NodeSpec {
            id: &node.id,
            module: graph::ModuleRef {
                id: &node.module,
                version: node.version,
            },
            parameters: &parameters[index],
            bindings: &bindings[index],
            trigger: node.trigger.as_deref(),
        })
        .collect();
    let outputs: Vec<_> = document.outputs.iter().map(Source::to_graph).collect();
    let spec = graph::GraphSpec {
        generation: document.generation,
        triggers: &triggers,
        inputs: &inputs,
        nodes: &nodes,
        outputs: &outputs,
        capabilities,
    };
    build(&spec)
}

pub(super) fn compile(
    bytes: &[u8],
    registry: &graph::Registry,
    admission: graph::Admission,
) -> Result<(graph::Plan, Vec<String>), crate::Error> {
    with_spec(bytes, &[], |spec| {
        let plan = crate::graph_call(|| graph::compile(registry, spec, admission))?;
        let names = spec
            .triggers
            .iter()
            .map(|trigger| trigger.id.to_owned())
            .collect();
        Ok((plan, names))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(json: &str) -> bool {
        serde_json::from_str::<Object<Document>>(json).is_ok()
    }

    #[test]
    fn value_uses_canonical_integer_strings() {
        for value in [i64::MIN, 0, i64::MAX] {
            let json = serde_json::to_string(&WireValue::I64(value)).unwrap();
            assert_eq!(json, format!(r#"{{"i64":"{value}"}}"#));
            let decoded: WireValue = serde_json::from_str(&json).unwrap();
            assert!(matches!(decoded, WireValue::I64(actual) if actual == value));
        }
        for json in [
            r#"{"i64":123}"#,
            r#"{"i64":"01"}"#,
            r#"{"i64":"-0"}"#,
            r#"{"missing":null}"#,
            r#"{"i64":"1","i64":"2"}"#,
            r#"{"i64":"1","bool":true}"#,
            r#"{"f64":{"$serde_json::private::Number":"1.5"}}"#,
            r#"{"f64":"1.5"}"#,
            r#"{"f64":1e400}"#,
        ] {
            assert!(serde_json::from_str::<WireValue>(json).is_err(), "{json}");
        }
        assert!(matches!(
            serde_json::from_str::<WireValue>(r#""missing""#).unwrap(),
            WireValue::Missing
        ));
        assert!(matches!(
            serde_json::from_str::<WireValue>(r#"{"f64":1.5}"#).unwrap(),
            WireValue::F64(value) if value == 1.5
        ));
        assert!(matches!(
            serde_json::from_str::<Param>(r#"{"value":{"f64":1.5}}"#).unwrap(),
            Param::Value(WireValue::F64(value)) if value == 1.5
        ));
    }

    #[test]
    fn records_and_enums_are_strict() {
        let valid = r#"{"schema":"terminal.graph.v1","generation":"1",
            "triggers":[{"id":"tick","kind":"bar_close"}],
            "inputs":[{"id":"close","trigger":"tick","type":{"scalar":"i64",
              "unit":{"fixed_price":{"currency":"RUB","scale":4}},
              "timeframe":{"bars":{"interval":"day","confirmed":true}}}}],
            "nodes":[{"id":"ema","module":"indicator.ema","version":1,
              "parameters":[{"name":"period","value":{"int":"2"}}],
              "bindings":[{"port":"close","source":{"input":"close"}}]}],
            "outputs":[{"node":"ema","port":"ema"}]}"#;
        assert!(document(valid));
        for invalid in [
            valid.replace(r#""generation":"1""#, r#""generation":1"#),
            valid.replace(r#""kind":"bar_close""#, r#""kind":{"bar_close":null}"#),
            valid.replace(r#""interval":"day""#, r#""interval":{"day":null}"#),
            valid.replace(
                r#""interval":"day""#,
                r#""interval":{"minutes":5,"minutes":10}"#,
            ),
            valid.replace(r#""input":"close""#, r#""input":"close","input":"close""#),
            valid.replace(r#""source":{"input":"close"}"#, r#""source":["close"]"#),
            valid.replace(r#""id":"tick""#, r#""id":"tick","extra":0"#),
            valid.replace(r#""int":"2""#, r#""int":2"#),
        ] {
            assert!(!document(&invalid), "{invalid}");
        }
    }
}

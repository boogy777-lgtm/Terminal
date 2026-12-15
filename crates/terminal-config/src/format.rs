use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub const SCHEMA_VERSION: &str = "tit/v1";

type Map<T> = BTreeMap<String, T>;

// serde's normal map deserialization accepts duplicate keys (last write wins).
// Configuration maps must not choose a value based on input order.
fn unique_map<'de, D, T>(deserializer: D) -> Result<Map<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Unique<T> {
        type Value = Map<T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object with unique keys")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut source: A) -> Result<Map<T>, A::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, value)) = source.next_entry::<String, T>()? {
                if result.insert(key.clone(), value).is_some() {
                    return Err(A::Error::custom(format!("duplicate key {key:?}")));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(Unique(std::marker::PhantomData))
}

fn non_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    #[serde(rename = "schema_version")]
    pub _schema_version: String,
    pub templates: Vec<Template>,
    pub instances: Vec<Instance>,
    pub lockfile: Lockfile,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lockfile {
    #[serde(deserialize_with = "unique_map")]
    pub templates: Map<String>,
    #[serde(deserialize_with = "unique_map")]
    pub definitions: Map<String>,
    #[serde(default, deserialize_with = "unique_map")]
    pub contexts: Map<String>,
    #[serde(default, deserialize_with = "unique_map")]
    pub models: Map<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Template {
    pub id: String,
    pub version: String,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub extends: Option<String>,
    #[serde(default, skip_serializing_if = "Layer::is_empty")]
    pub config: Layer,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Instance {
    pub id: String,
    pub template: String,
    pub instrument: String,
    #[serde(default, deserialize_with = "non_null")]
    pub series_ref: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub namespace: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub calendar: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub intraday_anchor_minutes: Option<u16>,
    #[serde(default, deserialize_with = "non_null")]
    pub revision: Option<u64>,
    #[serde(default, deserialize_with = "non_null")]
    pub ui_revision: Option<u64>,
    #[serde(default, deserialize_with = "non_null")]
    pub model_refs: Option<Vec<String>>,
    #[serde(default, deserialize_with = "unique_map")]
    pub bindings: Map<String>,
    #[serde(default)]
    pub config: Layer,
    #[serde(default)]
    pub overrides: Overrides,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Overrides {
    #[serde(default)]
    pub config: Layer,
    #[serde(default)]
    pub binding_operations: Vec<Operation<String>>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Layer {
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub timeframes: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "Map::is_empty"
    )]
    pub regions: Map<RegionPatch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<Operation<RegionPatch>>,
}

impl Layer {
    pub fn is_empty(&self) -> bool {
        self.timeframes.is_none() && self.regions.is_empty() && self.operations.is_empty()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "snake_case")]
pub(crate) enum Operation<T> {
    Add { id: String, value: T },
    Remove { id: String },
    Replace { id: String, value: T },
}

impl<T> Operation<T> {
    pub fn id(&self) -> &str {
        match self {
            Self::Add { id, .. } | Self::Remove { id } | Self::Replace { id, .. } => id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub enum Definition {
    #[serde(rename = "region.ema_stack@1.0.0")]
    Ema,
    #[serde(rename = "region.fibonacci@1.0.0")]
    Fibonacci,
    #[serde(rename = "region.context@1.0.0")]
    Context,
}

impl Definition {
    pub(crate) const fn reference(self) -> &'static str {
        match self {
            Self::Ema => "region.ema_stack@1.0.0",
            Self::Fibonacci => "region.fibonacci@1.0.0",
            Self::Context => "region.context@1.0.0",
        }
    }

    pub(crate) const fn binding_slot(self) -> Option<&'static str> {
        match self {
            Self::Context => Some("context"),
            Self::Ema | Self::Fibonacci => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceBasis {
    Close,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ParameterPatch {
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub periods: Option<Vec<i32>>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub price_basis: Option<PriceBasis>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub ratios: Option<Vec<f64>>,
}

impl ParameterPatch {
    pub fn is_empty(&self) -> bool {
        self.periods.is_none() && self.price_basis.is_none() && self.ratios.is_none()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegionPatch {
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub definition: Option<Definition>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "ParameterPatch::is_empty")]
    pub params: ParameterPatch,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "Map::is_empty"
    )]
    pub bindings: Map<String>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub requires: Option<Vec<String>>,
}

//! Resolve named exports first, then borrow them in one ordinary GraphSpec.
use super::{
    Anchor, Assets, Context, ContextLineage, FeatureContract, Group, InputContract, InputLineage,
    Member, Model, ModuleLineage, ProducerLineage,
};
use crate::{computation, Error};
use std::collections::{BTreeMap, BTreeSet};
use terminal_analytics::group::{AnchorFactory, LinearFactory};
use terminal_config::{RegionParameters, ResolvedInstance};
use terminal_graph::{
    Binding, EmaFactory, GraphSpec, InputSpec, ModuleRef, NodeSpec, Param, Parameter, Registry,
    SeriesBinding, Source, TriggerKind, TriggerSpec, Value,
};

enum Calculation<'a> {
    Ema(i32),
    Level(&'a Anchor, f64),
    Estimate(&'a Model),
    Alias(&'a Context),
}

struct Export<'a> {
    path: String,
    calculation: Calculation<'a>,
}

type Exports<'a> = BTreeMap<&'a str, BTreeMap<String, Export<'a>>>;

impl Export<'_> {
    fn source<'a>(&'a self, exports: &'a Exports<'_>) -> Result<Source<'a>, Error> {
        // Aliases must name a concrete export. No recursion through untrusted links.
        let target = match self.calculation {
            Calculation::Alias(link) => exports
                .get(link.producer.as_str())
                .and_then(|member| member.get(&link.output))
                .ok_or_else(|| {
                    computation(format!(
                        "{}: unknown target of {}",
                        self.path, link.reference
                    ))
                })?,
            _ => self,
        };
        let port = match target.calculation {
            Calculation::Ema(_) => "ema",
            Calculation::Level(..) => "level",
            Calculation::Estimate(_) => "estimate",
            Calculation::Alias(_) => {
                return Err(computation(format!("{}: context chain", self.path)))
            }
        };
        Ok(Source::Node {
            id: &target.path,
            port,
        })
    }
}

fn exports<'a>(
    instances: &'a [ResolvedInstance],
    assets: &'a Assets,
) -> Result<Exports<'a>, Error> {
    let mut result = BTreeMap::new();
    let mut total = 0;
    let mut used_anchors = 0;
    for instance in instances {
        let id = instance.id.as_str();
        let mut outputs = BTreeMap::new();
        let mut aliases = BTreeSet::new();
        let mut add = |name: String, calculation| {
            total += 1;
            if total > 64 {
                return Err(Error::Capacity("group outputs exceed 64"));
            }
            // A slash cannot occur in a tit/v1 identifier.
            let path = format!("{id}/{name}");
            if outputs.insert(name, Export { path, calculation }).is_some() {
                return Err(computation(format!("instances.{id}: duplicate output")));
            }
            Ok(())
        };
        for (region_id, region) in instance.regions().iter().filter(|(_, r)| r.enabled) {
            match &region.params {
                RegionParameters::Ema { periods, .. } => {
                    for &p in periods {
                        add(format!("ema.{p}"), Calculation::Ema(p))?;
                    }
                }
                RegionParameters::Fibonacci { ratios } => {
                    let anchor = assets
                        .anchors
                        .get(&(id.into(), region_id.clone()))
                        .ok_or_else(|| {
                            computation(format!(
                                "instances.{id}.regions.{region_id}: missing anchor"
                            ))
                        })?;
                    used_anchors += 1;
                    for (i, &ratio) in ratios.iter().enumerate() {
                        add(
                            format!("fib.{region_id}.{i}"),
                            Calculation::Level(anchor, ratio),
                        )?;
                    }
                }
                RegionParameters::Context {} => {
                    let alias = region
                        .bindings
                        .get("context")
                        .ok_or(Error::Invalid("missing context alias"))?;
                    let context = instance
                        .bindings()
                        .get(alias)
                        .and_then(|key| assets.contexts.get(key))
                        .ok_or_else(|| {
                            computation(format!("instances.{id}.bindings.{alias}: missing context"))
                        })?;
                    if context.producer == id {
                        return Err(computation(format!(
                            "instances.{id}.bindings.{alias}: self-subscription"
                        )));
                    }
                    aliases.insert(alias);
                    add(format!("context.{region_id}"), Calculation::Alias(context))?;
                }
            }
        }
        if aliases.len() != instance.bindings().len() {
            return Err(computation(format!(
                "instances.{id}: unused context binding"
            )));
        }
        if let Some(key) = instance.model_refs().first() {
            let model = assets
                .models
                .get(key)
                .ok_or(Error::Invalid("missing model"))?;
            add("estimate".into(), Calculation::Estimate(model))?;
        }
        result.insert(id, outputs);
    }
    if used_anchors != assets.anchors.len() {
        return Err(Error::Invalid("unused Fibonacci anchor"));
    }
    Ok(result)
}

fn param<'a>(name: &'static str, value: Param<'a>) -> Parameter<'a> {
    Parameter { name, value }
}

fn module_lineage(registry: &Registry, module: ModuleRef<'_>) -> Result<ModuleLineage, Error> {
    let manifest = registry
        .manifest(module)
        .ok_or(Error::Invalid("missing feature producer manifest"))?;
    Ok(ModuleLineage {
        id: manifest.module.id.into(),
        version: manifest.module.version,
        api_version: manifest.api_version,
        state_version: manifest.state_version,
        build: manifest.build.into(),
    })
}

fn feature_contract(
    name: &str,
    local: &BTreeMap<String, Export<'_>>,
    exports: &Exports<'_>,
    instances: &[ResolvedInstance],
    bindings: &BTreeMap<&str, &SeriesBinding<'_>>,
    registry: &Registry,
) -> Result<FeatureContract, Error> {
    let export = local
        .get(name)
        .ok_or_else(|| computation(format!("unknown feature {name}")))?;
    let (target, context, member) = match export.calculation {
        Calculation::Alias(link) => {
            let target = exports
                .get(link.producer.as_str())
                .and_then(|outputs| outputs.get(&link.output))
                .ok_or_else(|| computation(format!("unknown context target {}", link.output)))?;
            (
                target,
                Some(ContextLineage {
                    reference: link.reference.clone(),
                    producer: link.producer.clone(),
                    output: link.output.clone(),
                }),
                link.producer.as_str(),
            )
        }
        _ => (
            export,
            None,
            export.path.split_once('/').expect("export path").0,
        ),
    };
    let instance = instances
        .iter()
        .find(|instance| instance.id == member)
        .ok_or(Error::Invalid("unknown feature producer"))?;
    let series = instance
        .series_ref()
        .ok_or(Error::Invalid("missing feature series"))?;
    let binding = bindings
        .get(series)
        .ok_or(Error::Invalid("missing feature series binding"))?;
    let input = InputLineage {
        series: series.into(),
        key: binding.series.key(),
        time_policy: binding.time_policy.into(),
        // The group graph declares this exact input type; compile_bound checks it.
        close: "confirmed_daily_i64_rub_scale4".into(),
    };
    let producer = match target.calculation {
        Calculation::Ema(period) => ProducerLineage::Ema {
            module: module_lineage(registry, EmaFactory::MODULE)?,
            input,
            period,
        },
        Calculation::Level(anchor, ratio) => ProducerLineage::Fibonacci {
            module: module_lineage(registry, AnchorFactory::MODULE)?,
            input,
            from: anchor.from.clone(),
            to: anchor.to.clone(),
            ratio_bits: ratio.to_bits().to_string(),
        },
        Calculation::Alias(_) => return Err(Error::Invalid("context chain")),
        // Every referenced model is independently checked when its node is
        // lowered; the hash links to that full artifact without recursive
        // expansion of a potentially exponential feature DAG.
        Calculation::Estimate(model) => ProducerLineage::Estimate {
            module: module_lineage(registry, LinearFactory::MODULE)?,
            reference: model.reference.clone(),
            artifact_hash: terminal_config::content_hash(model).map_err(computation)?,
        },
    };
    Ok(FeatureContract {
        name: name.into(),
        context,
        producer,
    })
}

pub(super) fn with_spec<T>(
    generation: u64,
    instances: &[ResolvedInstance],
    assets: &Assets,
    registry: &Registry,
    bindings: &BTreeMap<&str, &SeriesBinding<'_>>,
    capabilities: &[&str],
    build: impl FnOnce(&GraphSpec<'_>, Group) -> Result<T, Error>,
) -> Result<T, Error> {
    let exports = exports(instances, assets)?;
    let inputs: Vec<_> = bindings
        .keys()
        .map(|&id| InputSpec {
            id,
            trigger: "bar",
            ty: EmaFactory::DEFAULT_CLOSE,
        })
        .collect();
    let mut members = Vec::with_capacity(instances.len());
    let mut definitions = Vec::new();
    let mut outputs = Vec::new();
    for instance in instances {
        let series = instance
            .series_ref()
            .ok_or(Error::Invalid("missing series"))?;
        let local = &exports[instance.id.as_str()];
        let close = Binding {
            port: "close",
            source: Source::Input(series),
        };
        let number = |x| Param::Value(Value::F64(x));
        for export in local.values() {
            outputs.push(export.source(&exports)?);
            let (module, parameters, bindings) = match export.calculation {
                Calculation::Alias(_) => continue,
                Calculation::Ema(period) => (
                    EmaFactory::MODULE,
                    vec![param("period", Param::Int(period.into()))],
                    vec![close],
                ),
                Calculation::Level(anchor, ratio) => (
                    AnchorFactory::MODULE,
                    vec![
                        param("from", Param::Text(&anchor.from)),
                        param("to", Param::Text(&anchor.to)),
                        param("ratio", number(ratio)),
                    ],
                    vec![close],
                ),
                Calculation::Estimate(model) => {
                    let expected = InputContract {
                        version: "terminal.model-inputs.v1".into(),
                        features: [
                            feature_contract(
                                &model.features[0],
                                local,
                                &exports,
                                instances,
                                bindings,
                                registry,
                            )?,
                            feature_contract(
                                &model.features[1],
                                local,
                                &exports,
                                instances,
                                bindings,
                                registry,
                            )?,
                        ],
                    };
                    if model.input_contract != expected {
                        // The computed value is an authoring aid, not an automatic migration.
                        let expected = serde_json::to_string(&expected).map_err(computation)?;
                        return Err(computation(format!(
                            "models.{}: feature lineage mismatch; expected input_contract {expected}",
                            model.reference
                        )));
                    }
                    let feature = |port, key: &str| {
                        let source = local
                            .get(key)
                            .ok_or_else(|| {
                                computation(format!(
                                    "models.{}.features.{port}: unknown feature {key}",
                                    model.reference
                                ))
                            })?
                            .source(&exports)?;
                        Ok::<_, Error>(Binding { port, source })
                    };
                    (
                        LinearFactory::MODULE,
                        vec![
                            param("weights_left", number(model.weights[0])),
                            param("weights_right", number(model.weights[1])),
                            param("bias", number(model.bias)),
                            param("artifact", Param::Text(&model.reference)),
                        ],
                        vec![
                            feature("left", &model.features[0])?,
                            feature("right", &model.features[1])?,
                        ],
                    )
                }
            };
            definitions.push((export.path.as_str(), module, parameters, bindings));
        }
        let anchors: Vec<_> = assets
            .anchors
            .values()
            .filter(|a| a.instance == instance.id)
            .collect();
        let hash = terminal_config::content_hash(&(instance.semantic_hash(), anchors))
            .map_err(computation)?;
        members.push(Member {
            id: instance.id.as_str().into(),
            series: series.into(),
            semantic_hash: hash.into_boxed_str(),
            models: instance
                .model_refs()
                .iter()
                .map(|s| s.as_str().into())
                .collect(),
            outputs: local.keys().map(|s| s.as_str().into()).collect(),
            warmup_events: 0,
            nodes_end: definitions.len(),
        });
    }
    let nodes: Vec<_> = definitions
        .iter()
        .map(|(id, module, parameters, bindings)| NodeSpec {
            id,
            module: *module,
            parameters,
            bindings,
            trigger: None,
        })
        .collect();
    let spec = GraphSpec {
        generation,
        triggers: &[TriggerSpec {
            id: "bar",
            kind: TriggerKind::BarClose,
        }],
        inputs: &inputs,
        nodes: &nodes,
        outputs: &outputs,
        capabilities,
    };
    build(
        &spec,
        Group {
            members: members.into_boxed_slice(),
        },
    )
}

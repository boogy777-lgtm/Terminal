use crate::format::{Definition, Layer, Operation, ParameterPatch, PriceBasis, RegionPatch};
use crate::{
    content_hash, id_check, invalid, ConfigError, RegionParameters, ResolvedRegion, ValueSource,
};
use std::collections::{BTreeMap, BTreeSet};
use terminal_domain::multiscale::{validate_periods, Source};

pub(crate) struct State {
    pub frames: Vec<String>,
    pub regions: BTreeMap<String, ResolvedRegion>,
    pub provenance: BTreeMap<String, ValueSource>,
    pub definitions: BTreeSet<Definition>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            frames: vec!["d1".into()],
            regions: BTreeMap::new(),
            provenance: BTreeMap::from([("/frames".into(), ValueSource::Default)]),
            definitions: BTreeSet::new(),
        }
    }
}

fn defaults(definition: Definition) -> RegionParameters {
    match definition {
        Definition::Ema => RegionParameters::Ema {
            periods: vec![21],
            price_basis: PriceBasis::Close,
        },
        Definition::Fibonacci => RegionParameters::Fibonacci {
            ratios: vec![0.236, 0.382, 0.5, 0.618, 0.786],
        },
        Definition::Context => RegionParameters::Context {},
    }
}

pub(crate) fn module_hash(definition: Definition) -> Result<String, ConfigError> {
    content_hash(&(
        definition,
        true,
        defaults(definition),
        definition.binding_slot(),
    ))
}

type Provenance = BTreeMap<String, ValueSource>;

fn replace<T: Clone>(
    target: &mut T,
    update: &Option<T>,
    key: String,
    provenance: &mut Provenance,
    source: &ValueSource,
) {
    if let Some(value) = update {
        target.clone_from(value);
        provenance.insert(key, source.clone());
    }
}

fn validate_timeframes(frames: &[String], at: &str) -> Result<(), ConfigError> {
    let supported: BTreeSet<_> = Source::ALL
        .iter()
        .copied()
        .flat_map(Source::targets)
        .map(|frame| frame.id())
        .collect();
    if frames.is_empty() {
        return Err(invalid(at, "timeframes cannot be empty"));
    }
    let mut seen = BTreeSet::new();
    for frame in frames {
        if !supported.contains(frame.as_str()) {
            return Err(invalid(at, format!("unknown timeframe {frame:?}")));
        }
        if !seen.insert(frame) {
            return Err(invalid(at, format!("duplicate timeframe {frame:?}")));
        }
    }
    Ok(())
}

pub(crate) fn check_operations<'a, T, V>(
    operations: &'a [Operation<T>],
    current: &BTreeMap<String, V>,
    at: &str,
) -> Result<BTreeMap<&'a str, &'a Operation<T>>, ConfigError> {
    let mut by_id = BTreeMap::new();
    for operation in operations {
        let id = operation.id();
        id_check(at, id)?;
        if by_id.insert(id, operation).is_some() {
            return Err(invalid(at, format!("conflicting operations for {id}")));
        }
    }
    for (id, operation) in &by_id {
        let exists = current.contains_key(*id);
        match operation {
            Operation::Add { .. } if exists => {
                return Err(invalid(at, format!("cannot add existing {id}")));
            }
            Operation::Remove { .. } | Operation::Replace { .. } if !exists => {
                return Err(invalid(
                    at,
                    format!("cannot remove or replace unknown {id}"),
                ));
            }
            _ => {}
        }
    }
    Ok(by_id)
}

pub(crate) fn apply_operations<T, V>(
    by_id: BTreeMap<&str, &Operation<T>>,
    current: &mut BTreeMap<String, V>,
    mut build: impl FnMut(&str, Option<&T>) -> Result<Option<V>, ConfigError>,
) -> Result<(), ConfigError> {
    for (id, operation) in by_id {
        let value = match operation {
            Operation::Add { value, .. } | Operation::Replace { value, .. } => Some(value),
            Operation::Remove { .. } => None,
        };
        if let Some(value) = build(id, value)? {
            current.insert(id.into(), value);
        } else {
            current.remove(id);
        }
    }
    Ok(())
}

fn apply_region(
    region: &mut ResolvedRegion,
    update: &RegionPatch,
    prefix: &str,
    at: &str,
    provenance: &mut Provenance,
    source: &ValueSource,
) -> Result<(), ConfigError> {
    replace(
        &mut region.enabled,
        &update.enabled,
        format!("{prefix}/enabled"),
        provenance,
        source,
    );
    replace(
        &mut region.requires,
        &update.requires,
        format!("{prefix}/requires"),
        provenance,
        source,
    );
    let mut seen = BTreeSet::new();
    for dependency in &region.requires {
        id_check(at, dependency)?;
        if !seen.insert(dependency) {
            return Err(invalid(
                at,
                format!("duplicate required region {dependency}"),
            ));
        }
    }

    for (slot, alias) in &update.bindings {
        if region.definition.binding_slot() != Some(slot) {
            return Err(invalid(at, format!("unknown binding slot {slot:?}")));
        }
        id_check(at, alias)?;
        region.bindings.insert(slot.clone(), alias.clone());
        provenance.insert(format!("{prefix}/bindings/{slot}"), source.clone());
    }

    let ParameterPatch {
        periods,
        price_basis,
        ratios,
    } = &update.params;
    match &mut region.params {
        RegionParameters::Ema {
            periods: current_periods,
            price_basis: current_basis,
        } if ratios.is_none() => {
            if let Some(periods) = periods {
                validate_periods(periods)
                    .map_err(|error| invalid(at, format!("invalid EMA periods: {error}")))?;
            }
            replace(
                current_periods,
                periods,
                format!("{prefix}/params/periods"),
                provenance,
                source,
            );
            replace(
                current_basis,
                price_basis,
                format!("{prefix}/params/price_basis"),
                provenance,
                source,
            );
        }
        RegionParameters::Fibonacci {
            ratios: current_ratios,
        } if periods.is_none() && price_basis.is_none() => {
            if let Some(ratios) = ratios {
                if ratios.is_empty()
                    || ratios.len() > 32
                    || ratios.iter().enumerate().any(|(i, ratio)| {
                        !ratio.is_finite() || *ratio <= 0.0 || ratios[..i].contains(ratio)
                    })
                {
                    return Err(invalid(
                        at,
                        "Fibonacci ratios must contain 1–32 distinct positive finite values",
                    ));
                }
            }
            replace(
                current_ratios,
                ratios,
                format!("{prefix}/params/ratios"),
                provenance,
                source,
            );
        }
        RegionParameters::Context {} if update.params.is_empty() => {}
        _ => {
            return Err(invalid(
                at,
                "parameters do not belong to this region definition",
            ))
        }
    }
    Ok(())
}

impl State {
    pub fn apply(
        &mut self,
        layer: &Layer,
        source: &ValueSource,
        at: &str,
    ) -> Result<(), ConfigError> {
        if let Some(frames) = &layer.timeframes {
            validate_timeframes(frames, at)?;
        }
        replace(
            &mut self.frames,
            &layer.timeframes,
            "/frames".into(),
            &mut self.provenance,
            source,
        );
        let ops = check_operations(&layer.operations, &self.regions, at)?;
        for (id, update) in &layer.regions {
            let update = &update.0;
            id_check(at, id)?;
            if ops.contains_key(id.as_str()) {
                return Err(invalid(
                    at,
                    format!("conflicting patch and operation for region {id}"),
                ));
            }
            if update.definition.is_some() {
                return Err(invalid(
                    at,
                    format!("region {id}: setting definition requires add or replace"),
                ));
            }
            let region = self
                .regions
                .get_mut(id)
                .ok_or_else(|| invalid(at, format!("unknown region {id}; use an add operation")))?;
            apply_region(
                region,
                update,
                &format!("/regions/{id}"),
                &format!("{at} region {id}"),
                &mut self.provenance,
                source,
            )?;
        }
        apply_operations(ops, &mut self.regions, |id, replacement| {
            let prefix = format!("/regions/{id}");
            self.provenance.retain(|key, _| {
                !key.strip_prefix(&prefix)
                    .is_some_and(|tail| tail.starts_with('/'))
            });
            let Some(replacement) = replacement else {
                return Ok(None);
            };
            let replacement = &replacement.0;
            let at = format!("{at} region {id}");
            let definition = replacement
                .definition
                .ok_or_else(|| invalid(&at, "add/replace requires a definition"))?;
            self.definitions.insert(definition);
            let params = defaults(definition);
            let fields: &[&str] = match params {
                RegionParameters::Ema { .. } => &["periods", "price_basis"],
                RegionParameters::Fibonacci { .. } => &["ratios"],
                RegionParameters::Context {} => &[],
            };
            let module = ValueSource::ModuleDefault(definition.reference());
            for field in fields {
                self.provenance
                    .insert(format!("{prefix}/params/{field}"), module.clone());
            }
            self.provenance
                .insert(format!("{prefix}/enabled"), module.clone());
            self.provenance.insert(format!("{prefix}/requires"), module);
            self.provenance
                .insert(format!("{prefix}/definition"), source.clone());
            let mut region = ResolvedRegion {
                definition,
                enabled: true,
                params,
                bindings: BTreeMap::new(),
                requires: Vec::new(),
            };
            apply_region(
                &mut region,
                replacement,
                &prefix,
                &at,
                &mut self.provenance,
                source,
            )?;
            Ok(Some(region))
        })
    }

    pub fn finish(
        &mut self,
        at: &str,
        bindings: &BTreeMap<String, String>,
    ) -> Result<Vec<i32>, ConfigError> {
        let mut indegree = BTreeMap::new();
        let mut consumers = BTreeMap::<&str, Vec<&str>>::new();
        let mut ema = None;
        for (id, region) in &self.regions {
            let id = id.as_str();
            indegree.insert(id, region.requires.len());
            for required in &region.requires {
                let target = self.regions.get(required).ok_or_else(|| {
                    invalid(
                        at,
                        format!("region {id} requires unknown region {required}"),
                    )
                })?;
                if region.enabled && !target.enabled {
                    return Err(invalid(
                        at,
                        format!("enabled region {id} requires disabled region {required}"),
                    ));
                }
                consumers.entry(required).or_default().push(id);
            }
            for (slot, alias) in &region.bindings {
                if !bindings.contains_key(alias) {
                    return Err(invalid(
                        at,
                        format!("region {id} slot {slot} uses unknown binding {alias}"),
                    ));
                }
            }
            if region.enabled {
                if let Some(slot) = region.definition.binding_slot() {
                    if !region.bindings.contains_key(slot) {
                        return Err(invalid(
                            at,
                            format!("region {id} missing required binding slot {slot}"),
                        ));
                    }
                }
                if let RegionParameters::Ema { periods, .. } = &region.params {
                    if ema.replace((id, periods)).is_some() {
                        return Err(invalid(
                            at,
                            "this runtime contract supports exactly one enabled EMA region",
                        ));
                    }
                }
            }
        }
        let mut ready: Vec<_> = indegree
            .iter()
            .filter_map(|(&id, &degree)| (degree == 0).then_some(id))
            .collect();
        let mut visited = 0;
        while let Some(id) = ready.pop() {
            visited += 1;
            if let Some(consumers) = consumers.get(id) {
                for consumer in consumers {
                    let degree = indegree
                        .get_mut(consumer)
                        .expect("all consumers were indexed");
                    *degree -= 1;
                    if *degree == 0 {
                        ready.push(consumer);
                    }
                }
            }
        }
        if visited != self.regions.len() {
            return Err(invalid(at, "cycle in region requirements"));
        }
        let (id, periods) = ema.ok_or_else(|| invalid(at, "missing enabled EMA region"))?;
        let source = self.provenance[&format!("/regions/{id}/params/periods")].clone();
        self.provenance.insert("/periods".into(), source);
        Ok(periods.clone())
    }
}

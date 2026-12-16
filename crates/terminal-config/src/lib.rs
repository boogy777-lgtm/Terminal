//! Portable `tit/v1` configuration resolution. No runtime, IO or activation.

mod format;
mod layer;
mod package;

pub use format::{Definition, Lockfile, PriceBasis, SCHEMA_VERSION};
pub use package::{PackageCatalog, PackageHandle};

use format::{Document, Instance, Template};
use layer::{apply_operations, check_operations, module_hash, State};
use serde::{Deserialize, Serialize};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::{error, fmt};
use terminal_input::Object;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "source", content = "reference", rename_all = "snake_case")]
pub enum ValueSource {
    Document,
    Default,
    ModuleDefault(&'static str),
    Template(String),
    Instance(String),
    Override(String),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ResolvedRegion {
    pub definition: Definition,
    pub enabled: bool,
    pub params: RegionParameters,
    pub bindings: BTreeMap<String, String>,
    pub requires: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RegionParameters {
    Ema {
        periods: Vec<i32>,
        price_basis: PriceBasis,
    },
    Fibonacci {
        ratios: Vec<f64>,
    },
    Context {},
}

/// One owned configuration snapshot. There is no shared mutable state or live
/// configuration handle. The public fields are runtime integration projections;
/// resolve again for an edited document rather than modifying a published snapshot.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ResolvedInstance {
    pub id: String,
    pub instrument: String,
    pub periods: Vec<i32>,
    pub frames: Vec<String>,
    pub revision: u64,
    schema_version: &'static str,
    semantic_hash: String,
    ui_revision: u64,
    series_ref: Option<String>,
    namespace: String,
    calendar: String,
    intraday_anchor_minutes: u16,
    model_refs: Vec<String>,
    bindings: BTreeMap<String, String>,
    regions: BTreeMap<String, ResolvedRegion>,
    provenance: BTreeMap<String, ValueSource>,
    lockfile: Lockfile,
    // Runtime-only ownership; not part of configuration semantics or serialization.
    #[serde(skip)]
    leases: package::Leases,
}

impl ResolvedInstance {
    pub fn schema_version(&self) -> &'static str {
        self.schema_version
    }
    pub fn semantic_hash(&self) -> &str {
        &self.semantic_hash
    }
    pub fn ui_revision(&self) -> u64 {
        self.ui_revision
    }
    pub fn series_ref(&self) -> Option<&str> {
        self.series_ref.as_deref()
    }
    pub fn namespace(&self) -> &str {
        &self.namespace
    }
    pub fn calendar(&self) -> &str {
        &self.calendar
    }
    pub fn intraday_anchor_minutes(&self) -> u16 {
        self.intraday_anchor_minutes
    }
    pub fn model_refs(&self) -> &[String] {
        &self.model_refs
    }
    pub fn bindings(&self) -> &BTreeMap<String, String> {
        &self.bindings
    }
    pub fn regions(&self) -> &BTreeMap<String, ResolvedRegion> {
        &self.regions
    }
    /// Effective source by JSON Pointer. Replaced arrays have one source for the whole array.
    pub fn provenance(&self) -> &BTreeMap<String, ValueSource> {
        &self.provenance
    }
    pub fn lockfile(&self) -> &Lockfile {
        &self.lockfile
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Json(serde_json::Error),
    UnsupportedSchema(String),
    Invalid { path: String, message: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(f, "invalid configuration JSON: {error}"),
            Self::UnsupportedSchema(version) => write!(
                f, "unsupported schema {version:?}; expected {SCHEMA_VERSION}; explicit migration required"
            ),
            Self::Invalid { path, message } => write!(f, "{path}: {message}"),
        }
    }
}

impl error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for ConfigError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

fn invalid(path: impl Into<String>, message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        path: path.into(),
        message: message.into(),
    }
}

fn identifier(text: &str) -> bool {
    text.len() <= 128
        && text.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && text
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}

fn version(text: &str) -> bool {
    text.split('.').count() == 3
        && text.split('.').all(|part| {
            !part.is_empty()
                && (part.len() == 1 || !part.starts_with('0'))
                && part.bytes().all(|c| c.is_ascii_digit())
        })
}

fn reference(text: &str) -> bool {
    text.split_once('@')
        .is_some_and(|(id, rev)| identifier(id) && version(rev))
}

fn id_check(field: &str, value: &str) -> Result<(), ConfigError> {
    if identifier(value) {
        Ok(())
    } else {
        Err(invalid(field, format!("invalid ID {value:?}")))
    }
}

fn ref_check(field: &str, value: &str) -> Result<(), ConfigError> {
    if reference(value) {
        Ok(())
    } else {
        Err(invalid(
            field,
            format!("expected an exact id@MAJOR.MINOR.PATCH, found {value:?}"),
        ))
    }
}

/// Hash the entire serialized value as canonical JSON for compatibility pins.
///
/// This FNV-1a-128 fingerprint is not cryptographic and is not a trust boundary.
pub fn content_hash(value: &impl Serialize) -> Result<String, ConfigError> {
    let mut value = serde_json::to_value(value)?;
    value.sort_all_objects();
    let bytes = serde_json::to_vec(&value)?;
    // FNV-1a-128 over compact UTF-8 JSON with recursively sorted object keys.
    // Portable content identity; not a signature or a trust boundary.
    let hash = bytes.iter().fold(
        0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128,
        |hash, byte| {
            (hash ^ u128::from(*byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
        },
    );
    Ok(format!("fnv1a128:{hash:032x}"))
}

fn check_lock(pins: &BTreeMap<String, String>, kind: &str) -> Result<(), ConfigError> {
    for (key, value) in pins {
        ref_check(kind, key)?;
        let valid = value.strip_prefix("fnv1a128:").is_some_and(|digest| {
            digest.len() == 32
                && digest
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        });
        if !valid {
            return Err(invalid(kind, format!("invalid FNV-1a-128 pin for {key}")));
        }
    }
    Ok(())
}

fn pin(
    pins: &BTreeMap<String, String>,
    kind: &str,
    key: &str,
    actual: Option<String>,
) -> Result<String, ConfigError> {
    let locked = pins.get(key).ok_or_else(|| {
        let hint = actual
            .as_ref()
            .map_or_else(String::new, |hash| format!(" (content hash {hash})"));
        invalid(kind, format!("missing pin for {key}{hint}"))
    })?;
    if let Some(actual) = actual {
        if *locked != actual {
            return Err(invalid(kind, format!(
                "pin mismatch for {key}: lock has {locked}, content has {actual}; explicit migration required"
            )));
        }
    }
    Ok(locked.clone())
}

/// Verify the exact model and context asset closure before runtime use.
///
/// Resolution alone checks metadata, not asset contents. Supply all resolved
/// instances and exactly their referenced assets, keyed by exact reference. The
/// entire serialized value, including any reference field, is hashed. Pins are
/// compatibility fingerprints, not cryptographic authentication.
pub fn verify_assets<M: Serialize, C: Serialize>(
    instances: &[ResolvedInstance],
    models: &BTreeMap<String, M>,
    contexts: &BTreeMap<String, C>,
) -> Result<(), ConfigError> {
    let mut model_pins = BTreeMap::new();
    let mut context_pins = BTreeMap::new();
    for instance in instances {
        instance.verify()?;
        let model_refs: BTreeSet<_> = instance.model_refs.iter().map(String::as_str).collect();
        let context_refs: BTreeSet<_> = instance.bindings.values().map(String::as_str).collect();
        for (refs, pins, kind) in [
            (&model_refs, &instance.lockfile.models, "lockfile.models"),
            (
                &context_refs,
                &instance.lockfile.contexts,
                "lockfile.contexts",
            ),
        ] {
            if refs != &pins.keys().map(String::as_str).collect() {
                return Err(invalid(kind, "references and pins do not match"));
            }
        }
        merge_pins(
            &mut model_pins,
            instance.lockfile.models.clone(),
            "lockfile.models",
        )?;
        merge_pins(
            &mut context_pins,
            instance.lockfile.contexts.clone(),
            "lockfile.contexts",
        )?;
    }
    verify_asset_set(&model_pins, models, "lockfile.models")?;
    verify_asset_set(&context_pins, contexts, "lockfile.contexts")
}

fn verify_asset_set<T: Serialize>(
    pins: &BTreeMap<String, String>,
    assets: &BTreeMap<String, T>,
    kind: &str,
) -> Result<(), ConfigError> {
    for key in pins.keys() {
        let value = assets
            .get(key)
            .ok_or_else(|| invalid(kind, format!("missing asset {key}")))?;
        pin(pins, kind, key, Some(content_hash(value)?))?;
    }
    for key in assets.keys() {
        if !pins.contains_key(key) {
            return Err(invalid(kind, format!("unreferenced asset {key}")));
        }
    }
    Ok(())
}

fn parse_document(document: &str) -> Result<Document, ConfigError> {
    #[derive(Deserialize)]
    struct Header {
        schema_version: String,
    }

    let Object(header): Object<Header> = serde_json::from_str(document)?;
    if header.schema_version != SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedSchema(header.schema_version));
    }
    let Object(document): Object<Document> = serde_json::from_str(document)?;
    Ok(document)
}

/// Resolves all declarations as one unit. Instances are sorted by ID, named
/// entries by key; array order is preserved unless the field is an operation set.
/// This is a metadata resolver; call [`verify_assets`] before runtime use.
pub fn resolve_json(document: &str) -> Result<Vec<ResolvedInstance>, ConfigError> {
    resolve_json_bounded(document, usize::MAX)
}

/// Check the fan-out limit before expanding a shared template for every instance.
pub fn resolve_json_bounded(
    document: &str,
    max_instances: usize,
) -> Result<Vec<ResolvedInstance>, ConfigError> {
    let Document {
        templates,
        instances,
        lockfile,
        ..
    } = parse_document(document)?;
    if instances.len() > max_instances {
        return Err(invalid("instances", "instance limit exceeded"));
    }
    resolve(templates, instances, lockfile)
}

/// Resolves a set of `tit/v1` documents with a shared template catalog and lockfile.
///
/// Every document uses the same fields as [`resolve_json`], but may supply no
/// instances or templates of its own. The set must contain at least one instance.
/// Each template version and instance ID must be declared once across the set.
/// Repeated lock pins must agree. References are resolved only after assembly;
/// the returned snapshots are sorted by instance ID, regardless of document order.
/// Each snapshot records only the pins used by that instance, as in [`resolve_json`].
/// Call [`verify_assets`] before runtime use.
pub fn resolve_documents<'a>(
    documents: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<ResolvedInstance>, ConfigError> {
    let mut templates = Vec::new();
    let mut instances = Vec::new();
    let mut lockfile = Lockfile::default();
    for document in documents {
        let document = parse_document(document)?;
        templates.extend(document.templates);
        instances.extend(document.instances);
        let Lockfile {
            templates,
            definitions,
            contexts,
            models,
        } = document.lockfile;
        merge_pins(&mut lockfile.templates, templates, "lockfile.templates")?;
        merge_pins(
            &mut lockfile.definitions,
            definitions,
            "lockfile.definitions",
        )?;
        merge_pins(&mut lockfile.contexts, contexts, "lockfile.contexts")?;
        merge_pins(&mut lockfile.models, models, "lockfile.models")?;
    }
    resolve(templates, instances, lockfile)
}

fn merge_pins(
    target: &mut BTreeMap<String, String>,
    pins: BTreeMap<String, String>,
    path: &str,
) -> Result<(), ConfigError> {
    for (reference, hash) in pins {
        match target.entry(reference) {
            Entry::Vacant(slot) => {
                slot.insert(hash);
            }
            Entry::Occupied(slot) if slot.get() == &hash => {}
            Entry::Occupied(slot) => {
                return Err(invalid(path, format!("conflicting pin for {}", slot.key())));
            }
        }
    }
    Ok(())
}

fn resolve(
    templates: Vec<Template>,
    instances: Vec<Instance>,
    lockfile: Lockfile,
) -> Result<Vec<ResolvedInstance>, ConfigError> {
    check_lock(&lockfile.templates, "lockfile.templates")?;
    check_lock(&lockfile.definitions, "lockfile.definitions")?;
    check_lock(&lockfile.contexts, "lockfile.contexts")?;
    check_lock(&lockfile.models, "lockfile.models")?;

    if instances.is_empty() {
        return Err(invalid("instances", "expected at least one instance"));
    }

    let mut catalog = BTreeMap::new();
    for template in &templates {
        id_check("template.id", &template.id)?;
        if !version(&template.version) {
            return Err(invalid(
                "template.version",
                format!("invalid exact version {:?}", template.version),
            ));
        }
        let key = format!("{}@{}", template.id, template.version);
        if catalog.insert(key.clone(), template).is_some() {
            return Err(invalid("templates", format!("duplicate declaration {key}")));
        }
        if let Some(parent) = &template.extends {
            ref_check("template.extends", parent)?;
        }
    }
    // Check the whole inheritance graph, without recursion on document input.
    let mut checked = BTreeSet::new();
    for key in catalog.keys() {
        checked.extend(template_chain(key, &catalog, &checked)?);
    }

    let mut by_id = BTreeMap::new();
    for instance in instances {
        id_check("instance.id", &instance.id)?;
        let id = instance.id.clone();
        if by_id.insert(id.clone(), instance).is_some() {
            return Err(invalid("instances", format!("duplicate declaration {id}")));
        }
    }
    by_id
        .into_values()
        .map(|instance| resolve_instance(instance, &catalog, &lockfile))
        .collect()
}

fn template_chain<'a>(
    key: &'a str,
    catalog: &BTreeMap<String, &'a Template>,
    checked: &BTreeSet<&str>,
) -> Result<Vec<&'a str>, ConfigError> {
    let mut path = Vec::new();
    let mut seen = BTreeSet::new();
    let mut current = Some(key);
    while let Some(key) = current {
        if checked.contains(key) {
            break;
        }
        path.push(key);
        if !seen.insert(key) {
            return Err(invalid(
                "template.extends",
                format!("inheritance cycle: {}", path.join(" -> ")),
            ));
        }
        current = catalog
            .get(key)
            .ok_or_else(|| invalid("template reference", format!("unknown template {key}")))?
            .extends
            .as_deref();
    }
    Ok(path)
}

fn resolve_instance(
    instance: Instance,
    catalog: &BTreeMap<String, &Template>,
    pins: &Lockfile,
) -> Result<ResolvedInstance, ConfigError> {
    ref_check("instance.template", &instance.template)?;
    let path = format!("instance {}", instance.id);
    let instance_source = ValueSource::Instance(instance.id.clone());
    let override_source = ValueSource::Override(instance.id.clone());
    let mut state = State::default();
    let mut lockfile = Lockfile::default();
    for key in template_chain(&instance.template, catalog, &BTreeSet::new())?
        .into_iter()
        .rev()
    {
        let template = catalog[key];
        let hash = pin(
            &pins.templates,
            "lockfile.templates",
            key,
            Some(content_hash(template)?),
        )?;
        lockfile.templates.insert(key.to_owned(), hash);
        state.apply(&template.config, &ValueSource::Template(key.into()), key)?;
    }
    state.apply(&instance.config, &instance_source, &path)?;
    state.apply(
        &instance.overrides.config,
        &override_source,
        &format!("{path} overrides"),
    )?;

    if instance.instrument.is_empty()
        || instance.instrument.len() > 64
        || !instance
            .instrument
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
    {
        return Err(invalid(&path, "invalid instrument"));
    }
    let revision = instance.revision.unwrap_or(1);
    if revision == 0 {
        return Err(invalid(&path, "revision must be positive"));
    }
    let ui_revision = instance.ui_revision.unwrap_or_default();
    for (field, explicit) in [
        ("/revision", instance.revision.is_some()),
        ("/ui_revision", instance.ui_revision.is_some()),
        ("/model_refs", instance.model_refs.is_some()),
    ] {
        let source = if explicit {
            instance_source.clone()
        } else {
            ValueSource::Default
        };
        state.provenance.insert(field.into(), source);
    }
    state
        .provenance
        .insert("/schema_version".into(), ValueSource::Document);
    let model_refs = instance.model_refs.unwrap_or_default();
    if let Some(series) = &instance.series_ref {
        id_check("series_ref", series)?;
        state
            .provenance
            .insert("/series_ref".into(), instance_source.clone());
    }
    let namespace = instance.namespace.unwrap_or_else(|| {
        state
            .provenance
            .insert("/namespace".into(), ValueSource::Default);
        "live.main".into()
    });
    id_check("namespace", &namespace)?;
    let calendar = instance.calendar.unwrap_or_else(|| {
        state
            .provenance
            .insert("/calendar".into(), ValueSource::Default);
        "moex".into()
    });
    id_check("calendar", &calendar)?;
    let intraday_anchor_minutes = instance.intraday_anchor_minutes.unwrap_or_else(|| {
        state
            .provenance
            .insert("/intraday_anchor_minutes".into(), ValueSource::Default);
        0
    });
    if intraday_anchor_minutes >= 1440 {
        return Err(invalid(&path, "intraday_anchor_minutes must be in 0..1440"));
    }
    for name in [
        "/id",
        "/instrument",
        "/namespace",
        "/calendar",
        "/intraday_anchor_minutes",
    ] {
        state
            .provenance
            .entry(name.into())
            .or_insert_with(|| instance_source.clone());
    }

    let mut bindings = instance.bindings;
    for (key, target) in &bindings {
        id_check("binding", key)?;
        ref_check("binding target", target)?;
        state
            .provenance
            .insert(format!("/bindings/{key}"), instance_source.clone());
    }
    let override_path = format!("{path} binding overrides");
    let ops = check_operations(
        &instance.overrides.binding_operations,
        &bindings,
        &override_path,
    )?;
    apply_operations(ops, &mut bindings, |id, replacement| {
        let key = format!("/bindings/{id}");
        if let Some(target) = replacement {
            ref_check("binding target", target)?;
            state.provenance.insert(key, override_source.clone());
        } else {
            state.provenance.remove(&key);
        }
        Ok(replacement.cloned())
    })?;
    for target in bindings.values() {
        let hash = pin(
            &pins.contexts,
            "binding target (lockfile.contexts)",
            target,
            None,
        )?;
        lockfile.contexts.insert(target.clone(), hash);
    }

    for model in &model_refs {
        ref_check("model_refs", model)?;
        let hash = pin(&pins.models, "lockfile.models", model, None)?;
        if lockfile.models.insert(model.clone(), hash).is_some() {
            return Err(invalid(&path, format!("duplicate model reference {model}")));
        }
    }
    for &definition in &state.definitions {
        let key = definition.reference();
        let hash = pin(
            &pins.definitions,
            "lockfile.definitions",
            key,
            Some(module_hash(definition)?),
        )?;
        lockfile.definitions.insert(key.into(), hash);
    }
    let periods = state.finish(&path, &bindings)?;
    let mut resolved = ResolvedInstance {
        id: instance.id,
        instrument: instance.instrument,
        periods,
        frames: state.frames,
        revision,
        schema_version: SCHEMA_VERSION,
        semantic_hash: String::new(),
        ui_revision,
        series_ref: instance.series_ref,
        namespace,
        calendar,
        intraday_anchor_minutes,
        model_refs,
        bindings,
        regions: state.regions,
        provenance: state.provenance,
        lockfile,
        leases: package::Leases::default(),
    };
    resolved.semantic_hash = effective_hash(&resolved)?;
    Ok(resolved)
}

impl ResolvedInstance {
    /// Recheck the public compatibility projections before admitting a generation.
    /// A caller editing a cloned projection must resolve its document again.
    pub fn verify(&self) -> Result<(), ConfigError> {
        let periods = self
            .regions
            .values()
            .find_map(|region| match &region.params {
                RegionParameters::Ema { periods, .. } if region.enabled => Some(periods),
                _ => None,
            });
        if self.revision == 0
            || periods != Some(&self.periods)
            || effective_hash(self)? != self.semantic_hash
        {
            return Err(invalid("instance", "inconsistent resolved configuration"));
        }
        Ok(())
    }
}

// Hash only effective analysis semantics; equivalent template moves and
// revision/UI changes do not cause analysis state invalidation.
fn effective_hash(resolved: &ResolvedInstance) -> Result<String, ConfigError> {
    content_hash(&(
        SCHEMA_VERSION,
        &resolved.id,
        &resolved.instrument,
        &resolved.frames,
        &resolved.series_ref,
        &resolved.namespace,
        &resolved.calendar,
        resolved.intraday_anchor_minutes,
        &resolved.model_refs,
        &resolved.bindings,
        &resolved.regions,
        &resolved.lockfile.contexts,
        &resolved.lockfile.models,
        // A definition's defaults are already materialized in `regions`.
        resolved
            .lockfile
            .definitions
            .iter()
            .filter(|(reference, _)| {
                resolved
                    .regions
                    .values()
                    .any(|region| region.definition.reference() == *reference)
            })
            .collect::<BTreeMap<_, _>>(),
    ))
}

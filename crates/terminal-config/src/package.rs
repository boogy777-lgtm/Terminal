//! In-memory ownership for separately supplied declarative template packages.
//!
//! This is not a plugin loader or an activation manager. Keep the resolved
//! instance alive for as long as any graph built from it can use its packages.
//! Unmanaged `resolve_json`/`resolve_documents` results carry no package lease.

use super::{
    check_lock, content_hash, id_check, invalid, merge_pins, parse_document, pin, ref_check,
    resolve_documents, template_chain, version, ConfigError, Lockfile, ResolvedInstance,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Debug)]
struct Lease;

// Leases are deliberately excluded from semantic equality and hashes.
#[derive(Clone, Debug, Default)]
pub(crate) struct Leases(Vec<Arc<Lease>>);

impl PartialEq for Leases {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// Opaque identity of one installation, not merely a reusable package name.
#[derive(Clone, Debug)]
pub struct PackageHandle {
    id: String,
    identity: Arc<()>,
}

#[derive(Debug)]
struct Package {
    document: String,
    templates: BTreeSet<String>,
    extends: BTreeSet<String>,
    identity: Arc<()>,
    lease: Arc<Lease>,
}

/// A single-owner catalog. All mutations require exclusive access; snapshots
/// can be cloned or sent to other threads and retain their package leases.
#[derive(Debug, Default)]
pub struct PackageCatalog {
    packages: BTreeMap<String, Package>,
}

impl PackageCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Install a `tit/v1` document containing templates but no instances.
    /// Parents must already be installed or be in this same package. Every
    /// template needs its exact content pin. Rejection leaves the catalog intact.
    ///
    /// Bundled and user documents use the same path; callers decide where bytes
    /// originate. Only the built-in typed region definitions are executable.
    pub fn install(&mut self, id: &str, document: &str) -> Result<PackageHandle, ConfigError> {
        id_check("package.id", id)?;
        if self.packages.contains_key(id) {
            return Err(invalid("package.id", format!("already installed: {id}")));
        }
        let parsed = parse_document(document)?;
        if !parsed.instances.is_empty() || parsed.templates.is_empty() {
            return Err(invalid("package", "expected templates and no instances"));
        }

        // Validate the candidate together with installed documents before mutation.
        let mut documents = Vec::with_capacity(self.packages.len() + 1);
        for package in self.packages.values() {
            documents.push(parse_document(&package.document)?);
        }
        documents.push(parsed);
        let mut pins = Lockfile::default();
        for doc in &documents {
            merge_pins(
                &mut pins.templates,
                doc.lockfile.templates.clone(),
                "lockfile.templates",
            )?;
            merge_pins(
                &mut pins.definitions,
                doc.lockfile.definitions.clone(),
                "lockfile.definitions",
            )?;
            merge_pins(
                &mut pins.contexts,
                doc.lockfile.contexts.clone(),
                "lockfile.contexts",
            )?;
            merge_pins(
                &mut pins.models,
                doc.lockfile.models.clone(),
                "lockfile.models",
            )?;
        }
        check_lock(&pins.templates, "lockfile.templates")?;
        check_lock(&pins.definitions, "lockfile.definitions")?;
        check_lock(&pins.contexts, "lockfile.contexts")?;
        check_lock(&pins.models, "lockfile.models")?;
        let mut templates = BTreeMap::new();
        for doc in &documents {
            for template in &doc.templates {
                id_check("template.id", &template.id)?;
                if !version(&template.version) {
                    return Err(invalid("template.version", "invalid exact version"));
                }
                let key = format!("{}@{}", template.id, template.version);
                if templates.insert(key.clone(), template).is_some() {
                    return Err(invalid("templates", format!("duplicate declaration {key}")));
                }
                if let Some(parent) = &template.extends {
                    ref_check("template.extends", parent)?;
                }
                pin(
                    &pins.templates,
                    "lockfile.templates",
                    &key,
                    Some(content_hash(template)?),
                )?;
            }
        }
        let mut checked = BTreeSet::new();
        for key in templates.keys() {
            checked.extend(template_chain(key, &templates, &checked)?);
        }
        let candidate = documents.last().expect("candidate was appended");
        let owned = candidate
            .templates
            .iter()
            .map(|t| format!("{}@{}", t.id, t.version))
            .collect();
        let extends = candidate
            .templates
            .iter()
            .filter_map(|t| t.extends.clone())
            .collect();
        let identity = Arc::new(());
        let handle = PackageHandle {
            id: id.into(),
            identity: Arc::clone(&identity),
        };
        self.packages.insert(
            id.into(),
            Package {
                document: document.into(),
                templates: owned,
                extends,
                identity,
                lease: Arc::new(Lease),
            },
        );
        Ok(handle)
    }

    /// Resolve instance-only documents through the existing resolver. The result
    /// leases each package supplying any template in its resolved inheritance chain.
    /// Resolution does not activate a graph or check runtime resource budgets.
    pub fn resolve<'a>(
        &self,
        documents: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<ResolvedInstance>, ConfigError> {
        let documents: Vec<&str> = documents.into_iter().collect();
        for document in &documents {
            if !parse_document(document)?.templates.is_empty() {
                return Err(invalid(
                    "templates",
                    "instance documents cannot declare templates",
                ));
            }
        }
        let sources = self
            .packages
            .values()
            .map(|p| p.document.as_str())
            .chain(documents);
        let mut resolved = resolve_documents(sources)?;
        for instance in &mut resolved {
            for package in self.packages.values() {
                if package
                    .templates
                    .iter()
                    .any(|key| instance.lockfile.templates.contains_key(key))
                {
                    instance.leases.0.push(Arc::clone(&package.lease));
                }
            }
        }
        Ok(resolved)
    }

    /// Reject unload while snapshots or another installed package depend on it.
    /// A handle from another catalog or an earlier installation cannot unload it.
    pub fn unload(&mut self, handle: &PackageHandle) -> Result<(), ConfigError> {
        let package = self
            .packages
            .get(&handle.id)
            .filter(|p| Arc::ptr_eq(&p.identity, &handle.identity))
            .ok_or_else(|| invalid("package", "unknown or stale package handle"))?;
        if Arc::strong_count(&package.lease) != 1 {
            return Err(invalid("package", "package has live resolved dependencies"));
        }
        if self
            .packages
            .iter()
            .any(|(id, other)| id != &handle.id && !package.templates.is_disjoint(&other.extends))
        {
            return Err(invalid("package", "package has installed dependents"));
        }
        self.packages.remove(&handle.id);
        Ok(())
    }
}

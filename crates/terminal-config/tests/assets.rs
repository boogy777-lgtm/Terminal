use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use terminal_config::{
    content_hash, resolve_documents, resolve_json, verify_assets, ResolvedInstance,
};

const EXAMPLES: &str = include_str!("../../../instances/examples.json");
const SHARED: &str = "shared.asset@1.0.0";
const OTHER: &str = "other.asset@1.0.0";

#[derive(Clone, Serialize)]
struct Asset {
    #[serde(rename = "ref")]
    reference: String,
    payload: String,
}

fn asset(reference: &str, payload: &str) -> Asset {
    Asset {
        reference: reference.into(),
        payload: payload.into(),
    }
}

fn fixture() -> (Value, BTreeMap<String, Asset>, BTreeMap<String, Asset>) {
    let mut document: Value = serde_json::from_str(EXAMPLES).unwrap();
    let models = BTreeMap::from([
        (SHARED.into(), asset(SHARED, "shared model")),
        (OTHER.into(), asset(OTHER, "other model")),
    ]);
    // The same key in the other namespace has independent content and pin.
    let contexts = BTreeMap::from([(SHARED.into(), asset(SHARED, "shared context"))]);
    document["instances"][0]["model_refs"] = json!([SHARED, OTHER]);
    document["instances"][0]["bindings"] = json!({"market": SHARED});
    document["instances"][1]["model_refs"] = json!([SHARED]);
    document["instances"][1]["bindings"] = json!({"market": SHARED, "other": SHARED});
    for (key, value) in &models {
        document["lockfile"]["models"][key] = json!(content_hash(value).unwrap());
    }
    for (key, value) in &contexts {
        document["lockfile"]["contexts"][key] = json!(content_hash(value).unwrap());
    }
    (document, models, contexts)
}

fn resolved(document: &Value) -> Vec<ResolvedInstance> {
    resolve_json(&document.to_string()).unwrap()
}

fn rejected(
    instances: &[ResolvedInstance],
    models: &BTreeMap<String, Asset>,
    contexts: &BTreeMap<String, Asset>,
    message: &str,
) {
    let error = verify_assets(instances, models, contexts)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(message),
        "expected {message:?}, got {error:?}"
    );
}

#[test]
fn shared_assets_are_checked_once_per_namespace_across_documents() {
    let (mut library, models, contexts) = fixture();
    let mut instances = json!({
        "schema_version": "tit/v1", "templates": [], "instances": [],
        "lockfile": {"templates": {}, "definitions": {}}
    });
    instances["instances"] = std::mem::replace(&mut library["instances"], json!([]));
    let library = library.to_string();
    let instances = instances.to_string();
    let snapshots = resolve_documents([instances.as_str(), library.as_str()]).unwrap();
    assert_eq!(snapshots.len(), 3);
    verify_assets(&snapshots, &models, &contexts).unwrap();
}

#[test]
fn content_hash_is_canonical_and_includes_the_reference() {
    let a = json!({"z": {"b": 2, "a": 1}, "ref": SHARED});
    let b = json!({"ref": SHARED, "z": {"a": 1, "b": 2}});
    assert_eq!(content_hash(&a).unwrap(), content_hash(&b).unwrap());
    assert_ne!(
        content_hash(&asset(SHARED, "payload")).unwrap(),
        content_hash(&asset(OTHER, "payload")).unwrap()
    );
    assert_eq!(
        content_hash(&json!({})).unwrap(),
        "fnv1a128:0880955dd2ab1be95aa0733055c655b5"
    );
}

#[test]
fn missing_extra_wrong_version_and_forged_assets_are_rejected() {
    let (document, models, contexts) = fixture();
    let snapshots = resolved(&document);
    let mut altered = models.clone();
    altered.get_mut(SHARED).unwrap().payload.push('!');
    rejected(&snapshots, &altered, &contexts, "pin mismatch");

    let mut altered_contexts = contexts.clone();
    altered_contexts.get_mut(SHARED).unwrap().reference = OTHER.into();
    rejected(&snapshots, &models, &altered_contexts, "pin mismatch");

    altered = models.clone();
    altered.remove(SHARED);
    rejected(&snapshots, &altered, &contexts, "missing asset");
    altered = models.clone();
    altered.insert("shared.asset@2.0.0".into(), asset(SHARED, "extra"));
    rejected(&snapshots, &altered, &contexts, "unreferenced asset");
    altered = models.clone();
    let value = altered.remove(SHARED).unwrap();
    altered.insert("shared.asset@2.0.0".into(), value);
    rejected(&snapshots, &altered, &contexts, "missing asset");

    altered_contexts = contexts.clone();
    altered_contexts.clear();
    rejected(&snapshots, &models, &altered_contexts, "missing asset");
    altered_contexts = contexts.clone();
    altered_contexts.insert(OTHER.into(), asset(OTHER, "extra"));
    rejected(&snapshots, &models, &altered_contexts, "unreferenced asset");
}

#[test]
fn inconsistent_projection_and_cross_document_pins_are_rejected() {
    let (document, models, contexts) = fixture();
    let mut snapshots = resolved(&document);
    snapshots[0].instrument = "MODIFIED".into();
    rejected(&snapshots, &models, &contexts, "inconsistent resolved");

    for kind in ["models", "contexts"] {
        let mut changed = document.clone();
        changed["lockfile"][kind][SHARED] = json!("fnv1a128:11111111111111111111111111111111");
        let original = resolved(&document);
        let modified = resolved(&changed);
        let combined = vec![original[1].clone(), modified[2].clone()];
        rejected(&combined, &models, &contexts, "conflicting pin");
    }
}

#[test]
fn empty_closure_requires_empty_asset_maps() {
    let snapshots = resolve_json(EXAMPLES).unwrap();
    let empty: BTreeMap<String, Asset> = BTreeMap::new();
    verify_assets(&snapshots, &empty, &empty).unwrap();
    verify_assets(&[], &empty, &empty).unwrap();
    let extra = BTreeMap::from([(SHARED.into(), asset(SHARED, "extra"))]);
    rejected(&[], &extra, &empty, "unreferenced asset");
}

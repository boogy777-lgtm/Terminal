use serde_json::{json, Value};
use std::collections::BTreeSet;
use terminal_config::{
    resolve_documents, resolve_json, ConfigError, ResolvedInstance, ValueSource,
};
use terminal_domain::multiscale::Source;

const DEFAULT: &str = include_str!("../../../instances/default.json");
const EXAMPLES: &str = include_str!("../../../instances/examples.json");
const BASE: &str = "analysis.base@1.0.0";
const PRESET: &str = "user.multiscale.v1@1.0.0";
const NEW_PRESET: &str = "user.multiscale.v1@2.0.0";
const CONTEXT: &str = "context.moex@1.0.0";
const MODEL: &str = "model.test@1.0.0";
const HASH: &str = "fnv1a128:00000000000000000000000000000000";
const OTHER_HASH: &str = "fnv1a128:11111111111111111111111111111111";

fn fragment() -> Value {
    json!({
        "schema_version": "tit/v1", "templates": [], "instances": [],
        "lockfile": {"templates": {}, "definitions": {}}
    })
}

fn separate_instances(input: &str) -> [Value; 2] {
    let mut library: Value = serde_json::from_str(input).unwrap();
    let mut instances = fragment();
    instances["instances"] = std::mem::replace(&mut library["instances"], json!([]));
    [library, instances]
}

fn fragments(input: &str) -> [Value; 3] {
    let [mut library, instances] = separate_instances(input);
    let mut selected = fragment();
    selected["templates"] = json!([library["templates"].as_array_mut().unwrap().pop().unwrap()]);
    selected["lockfile"]["templates"][PRESET] = library["lockfile"]["templates"]
        .as_object_mut()
        .unwrap()
        .remove(PRESET)
        .unwrap();
    [library, selected, instances]
}

fn resolve<const N: usize>(documents: [&Value; N]) -> Result<Vec<ResolvedInstance>, ConfigError> {
    let documents = documents.map(Value::to_string);
    resolve_documents(documents.iter().map(String::as_str))
}

fn reject<const N: usize>(documents: [&Value; N], message: &str) {
    let error = resolve(documents).unwrap_err().to_string();
    assert!(
        error.contains(message),
        "expected {message:?}, got {error:?}"
    );
}

#[test]
fn two_and_three_documents_share_the_catalog_before_resolution() {
    let expected = resolve_json(EXAMPLES).unwrap();
    let [library, instances] = separate_instances(EXAMPLES);
    assert_eq!(resolve([&instances, &library]).unwrap(), expected);
    assert_eq!(resolve([&library, &instances]).unwrap(), expected);
    assert!(resolve_json(&library.to_string()).is_err());
    assert!(resolve_json(&instances.to_string()).is_err());

    let mut both = resolve_json(DEFAULT).unwrap();
    both.extend(expected.iter().cloned());
    assert_eq!(
        resolve_documents([instances.to_string().as_str(), DEFAULT]).unwrap(),
        both
    );

    let [a, b, c] = fragments(EXAMPLES);
    for docs in [
        [&a, &b, &c],
        [&a, &c, &b],
        [&b, &a, &c],
        [&b, &c, &a],
        [&c, &a, &b],
        [&c, &b, &a],
    ] {
        let actual = resolve(docs).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            actual[1].provenance()["/regions/ema/definition"],
            ValueSource::Template(BASE.into())
        );
        assert_eq!(
            actual[1].provenance()["/regions/ema/params/periods"],
            ValueSource::Template(PRESET.into())
        );
        assert_eq!(
            actual[2].provenance()["/frames"],
            ValueSource::Override("ydex.compact".into())
        );
    }
}

#[test]
fn identical_pins_agree_and_context_and_model_pins_can_be_supplied_separately() {
    let [mut library, mut instances] = separate_instances(DEFAULT);
    instances["instances"][0]["bindings"] = json!({"market": CONTEXT});
    instances["instances"][0]["model_refs"] = json!([MODEL]);
    library["lockfile"]["contexts"] = json!({CONTEXT: HASH});
    library["lockfile"]["models"] = json!({MODEL: OTHER_HASH});
    let mut pins = fragment();
    pins["lockfile"] = library["lockfile"].clone();

    let resolved = resolve([&pins, &instances, &library]).unwrap();
    assert_eq!(resolved, resolve([&library, &instances]).unwrap());
    assert_eq!(resolved[0].bindings()["market"], CONTEXT);
    assert_eq!(resolved[0].model_refs(), [MODEL]);
    assert_eq!(resolved[0].lockfile().contexts[CONTEXT], HASH);
    assert_eq!(resolved[0].lockfile().models[MODEL], OTHER_HASH);

    instances["instances"][0]["model_refs"] = json!([MODEL, MODEL]);
    reject([&library, &instances], "duplicate model reference");
    instances["instances"][0]["model_refs"] = json!(["model.test@2.0.0"]);
    reject([&instances, &library], "missing pin for model.test@2.0.0");
}

#[test]
fn conflicting_pins_in_any_category_are_errors_regardless_of_document_order() {
    let [library, instances] = separate_instances(DEFAULT);
    for kind in ["templates", "definitions", "contexts", "models"] {
        let mut a = fragment();
        let mut b = fragment();
        a["lockfile"][kind] = json!({"conflict.test@1.0.0": HASH});
        b["lockfile"][kind] = json!({"conflict.test@1.0.0": OTHER_HASH});
        let error = format!("lockfile.{kind}: conflicting pin for conflict.test@1.0.0");
        reject([&a, &b, &library, &instances], &error);
        reject([&instances, &library, &b, &a], &error);
    }
}

#[test]
fn rejects_duplicates_instead_of_choosing_an_instance_or_template() {
    let [library, selected, instances] = fragments(DEFAULT);
    reject(
        [&library, &selected, &instances, &instances],
        "instances: duplicate declaration main",
    );
    reject(
        [&library, &selected, &selected, &instances],
        "templates: duplicate declaration user.multiscale.v1@1.0.0",
    );
    let mut conflicting = selected.clone();
    conflicting["templates"][0]["config"]["timeframes"] = json!(["w1"]);
    reject(
        [&conflicting, &library, &selected, &instances],
        "templates: duplicate declaration user.multiscale.v1@1.0.0",
    );
    let double = DEFAULT.replace("\"revision\": 1", "\"revision\": 1,\"revision\": 2");
    assert!(matches!(
        resolve_documents([double.as_str()]),
        Err(ConfigError::Json(_))
    ));
}

#[test]
fn cross_document_cycles_stale_refs_and_override_conflicts_are_rejected() {
    let [library, selected, mut instances] = fragments(DEFAULT);
    let mut cyclic = library.clone();
    cyclic["templates"][0]["extends"] = json!(PRESET);
    reject([&selected, &instances, &cyclic], "inheritance cycle");
    reject(
        [&library, &instances],
        "unknown template user.multiscale.v1",
    );
    let mut stale = selected.clone();
    stale["lockfile"]["templates"] = json!({});
    reject([&stale, &instances, &library], "missing pin");
    stale["lockfile"]["templates"][PRESET] = json!(HASH);
    reject([&library, &instances, &stale], "pin mismatch");

    instances["instances"][0]["overrides"] = json!({"config": {
        "operations": [
            {"op": "remove", "id": "fibonacci"},
            {"op": "replace", "id": "fibonacci", "value": {"definition": "region.fibonacci@1.0.0"}}
        ]
    }});
    reject([&instances, &selected, &library], "conflicting operations");
}

#[test]
fn library_upgrade_does_not_change_the_pinned_snapshot_and_needs_explicit_migration() {
    let [library, instances] = separate_instances(DEFAULT);
    let old = resolve([&library, &instances]).unwrap().remove(0);
    let mut new_library = fragment();
    let mut template = library["templates"][1].clone();
    template["version"] = json!("2.0.0");
    template["config"]["regions"]["ema"]["params"]["periods"] = json!([13, 144]);
    new_library["templates"] = json!([template]);
    new_library["lockfile"]["templates"][NEW_PRESET] =
        json!("fnv1a128:a219ba7b6b1510c4e831edd9fa3006fb");

    let mut new_instance = instances["instances"][0].clone();
    new_instance["id"] = json!("new");
    new_instance["template"] = json!(NEW_PRESET);
    let mut both_instances = instances.clone();
    both_instances["instances"]
        .as_array_mut()
        .unwrap()
        .push(new_instance);
    let resolved = resolve([&new_library, &both_instances, &library]).unwrap();
    assert_eq!(resolved[0], old); // Includes values, semantic hash, provenance and subset lock.
    assert_eq!(resolved[1].periods, [13, 144]);
    assert!(resolved[1].lockfile().templates.contains_key(NEW_PRESET));
    assert!(!resolved[0].lockfile().templates.contains_key(NEW_PRESET));

    let [base, _, _] = fragments(DEFAULT);
    reject(
        [&instances, &new_library, &base],
        "unknown template user.multiscale.v1@1.0.0",
    );
    new_library["schema_version"] = json!("tit/v2");
    assert!(matches!(
        resolve([&library, &instances, &new_library]),
        Err(ConfigError::UnsupportedSchema(version)) if version == "tit/v2"
    ));
}

#[test]
fn malformed_envelopes_and_empty_sets_are_errors() {
    reject([], "expected at least one instance");
    reject([&fragment()], "expected at least one instance");
    let missing_lockfile = r#"{"schema_version":"tit/v1","templates":[],"instances":[]}"#;
    assert!(matches!(
        resolve_documents([DEFAULT, missing_lockfile]),
        Err(ConfigError::Json(_))
    ));
}

#[test]
fn planned_integrations_cannot_enter_the_executable_catalog() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Inventory {
        schema_version: String,
        integrations: Vec<Planned>,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Planned {
        id: String,
        status: String,
        role: (),
        automatic_ingest: bool,
        automatic_backfill: bool,
    }

    let text = include_str!("../../../instances/planned-integrations.json");
    let inventory: Inventory = serde_json::from_str(text).unwrap();
    assert_eq!(inventory.schema_version, "tit/planned-integrations/v1");
    let mut ids = BTreeSet::new();
    for entry in inventory.integrations {
        let () = entry.role;
        assert!(ids.insert(entry.id));
        assert_eq!(entry.status, "EXPERIMENTAL/ACCESS_UNCONFIRMED");
        assert!(!entry.automatic_ingest && !entry.automatic_backfill);
    }
    assert!(ids.contains("tradingview"));
    assert!(resolve_json(text).is_err());
    assert!(resolve_documents([DEFAULT, text]).is_err());
}

#[test]
fn timeframes_match_the_domain_target_catalog() {
    let [library, mut instances] = separate_instances(DEFAULT);
    let frames: BTreeSet<_> = Source::ALL
        .iter()
        .copied()
        .flat_map(Source::targets)
        .map(|frame| frame.id())
        .collect();
    instances["instances"][0]["config"] = json!({"timeframes": frames});
    let resolved = resolve([&instances, &library]).unwrap();
    assert_eq!(resolved[0].frames, frames.into_iter().collect::<Vec<_>>());
    instances["instances"][0]["config"]["timeframes"] = json!(["unknown"]);
    reject([&library, &instances], "unknown timeframe");
    instances["instances"][0]["config"]["timeframes"] = json!(["d1", "d1"]);
    reject([&instances, &library], "duplicate timeframe");
}

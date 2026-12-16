use serde_json::{json, Value};
use terminal_config::{resolve_json, ConfigError, ResolvedInstance, ValueSource};

const DEFAULT: &str = include_str!("../../../instances/default.json");
const EXAMPLES: &str = include_str!("../../../instances/examples.json");
const BASE: &str = "analysis.base@1.0.0";
const PRESET: &str = "user.multiscale.v1@1.0.0";
const CONTEXT: &str = "context.moex@1.0.0";
const MODEL: &str = "model.test@1.0.0";

fn default_document() -> Value {
    serde_json::from_str(DEFAULT).unwrap()
}

fn resolve(document: &Value) -> Result<Vec<ResolvedInstance>, ConfigError> {
    resolve_json(&document.to_string())
}

fn reject(document: &Value, message: &str) {
    let error = resolve(document).unwrap_err().to_string();
    assert!(
        error.contains(message),
        "expected {message:?}, got {error:?}"
    );
}

#[test]
fn supplied_default_is_the_nine_by_five_sber_preset() {
    let instances = resolve_json(DEFAULT).unwrap();
    assert_eq!(instances.len(), 1);
    let main = &instances[0];
    assert_eq!(main.id, "main");
    assert_eq!(main.instrument, "SBER");
    assert_eq!(main.revision, 1);
    assert_eq!(main.schema_version(), "tit/v1");
    assert_eq!(
        main.frames,
        ["mo1", "w1", "d1", "h12", "h4", "h1", "m30", "m15", "m5"]
    );
    assert_eq!(main.periods, [9, 21, 50, 100, 200]);
    assert_eq!(main.frames.len() * main.periods.len(), 45);
    assert!(main.regions()["fibonacci"].enabled);
    assert_eq!(main.lockfile().templates.len(), 2);
    assert_eq!(
        main.provenance()["/revision"],
        ValueSource::Instance("main".into())
    );
    assert_eq!(main.provenance()["/ui_revision"], ValueSource::Default);
    assert_eq!(
        main.provenance()["/periods"],
        main.provenance()["/regions/ema/params/periods"]
    );

    let document = default_document();
    for (index, declaration) in [
        include_str!("../../../templates/analysis.base-1.0.0.json"),
        include_str!("../../../templates/user.multiscale.v1-1.0.0.json"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            serde_json::from_str::<Value>(declaration).unwrap(),
            document["templates"][index]
        );
    }
}

#[test]
fn instances_share_declarations_without_sharing_values_and_have_provenance() {
    let examples = resolve_json(EXAMPLES).unwrap();
    assert_eq!(
        examples
            .iter()
            .map(|instance| instance.id.as_str())
            .collect::<Vec<_>>(),
        ["sber.daily", "sber.full", "ydex.compact"]
    );
    let [daily, full, compact] = examples.as_slice() else {
        panic!("expected 3 instances")
    };
    assert_eq!(daily.frames, ["d1"]);
    assert_eq!(daily.periods, [21, 50]);
    assert!(!daily.regions().contains_key("fibonacci"));
    assert!(!daily
        .provenance()
        .contains_key("/regions/fibonacci/definition"));
    assert_eq!(daily.provenance()["/frames"], ValueSource::Default);
    assert_eq!(
        daily.provenance()["/regions/ema/params/periods"],
        ValueSource::Instance(daily.id.clone())
    );

    assert_eq!(full.frames.len() * full.periods.len(), 45);
    assert_eq!(compact.frames, ["d1", "h4", "h1", "m15"]);
    assert_eq!(compact.periods, [8, 21, 55, 233]);
    assert_eq!(compact.frames.len() * compact.periods.len(), 16);
    assert!(full.regions()["fibonacci"].enabled);
    assert!(!compact.regions()["fibonacci"].enabled);
    assert_eq!(
        compact.provenance()["/regions/fibonacci/enabled"],
        ValueSource::Override(compact.id.clone())
    );
    assert_eq!(
        full.provenance()["/regions/ema/definition"],
        ValueSource::Template(BASE.into())
    );
    assert_eq!(
        full.provenance()["/regions/ema/params/periods"],
        ValueSource::Template(PRESET.into())
    );
    assert_eq!(
        full.provenance()["/regions/ema/params/price_basis"],
        ValueSource::ModuleDefault("region.ema_stack@1.0.0")
    );
    assert_eq!(
        compact.provenance()["/frames"],
        ValueSource::Override(compact.id.clone())
    );
    assert_ne!(daily.semantic_hash(), full.semantic_hash());
}

#[test]
fn collection_order_and_json_whitespace_do_not_affect_resolution() {
    let mut document: Value = serde_json::from_str(EXAMPLES).unwrap();
    document["templates"].as_array_mut().unwrap().reverse();
    document["instances"].as_array_mut().unwrap().reverse();
    let reordered = serde_json::to_string_pretty(&document).unwrap();
    assert_eq!(
        resolve_json(EXAMPLES).unwrap(),
        resolve_json(&reordered).unwrap()
    );
}

#[test]
fn validates_inheritance_and_references_before_publishing() {
    let mut document = default_document();
    document["templates"][0]["extends"] = json!(PRESET);
    reject(&document, "inheritance cycle");
    document["templates"][0]["extends"] = json!("unknown@1.0.0");
    reject(&document, "unknown template");
    document["templates"][0]
        .as_object_mut()
        .unwrap()
        .remove("extends");
    document["instances"][0]["template"] = json!("user.multiscale.v1@latest");
    reject(&document, "expected an exact");
}

#[test]
fn library_upgrade_does_not_replace_a_pinned_version() {
    let mut document = default_document();
    let original = resolve(&document).unwrap();
    let mut newer = document["templates"][1].clone();
    newer["version"] = json!("2.0.0");
    newer["config"]["regions"]["ema"]["params"]["periods"] = json!([13, 144]);
    document["templates"].as_array_mut().unwrap().push(newer);
    assert_eq!(resolve(&document).unwrap(), original);

    document["templates"][1]["config"]["regions"]["ema"]["params"]["periods"] = json!([9, 21, 233]);
    reject(&document, "pin mismatch");
    document["templates"].as_array_mut().unwrap().remove(1);
    reject(&document, "unknown template");
    document["schema_version"] = json!("tit/v2");
    assert!(matches!(
        resolve(&document),
        Err(ConfigError::UnsupportedSchema(_))
    ));
}

#[test]
fn direct_and_structural_operations_conflict_for_the_same_id() {
    let mut document = default_document();
    document["instances"][0]["overrides"] = json!({"config": {
        "operations": [
            {"op": "remove", "id": "fibonacci"},
            {"op": "replace", "id": "fibonacci", "value": {"definition": "region.fibonacci@1.0.0"}}
        ]
    }});
    reject(&document, "conflicting operations");
    document["instances"][0]["overrides"]["config"]["operations"]
        .as_array_mut()
        .unwrap()
        .pop();
    document["instances"][0]["overrides"]["config"]["regions"] =
        json!({"fibonacci":{"enabled":false}});
    reject(&document, "conflicting patch and operation");
    document["instances"][0]["overrides"]["config"]["regions"] = json!({});
    document["instances"][0]["overrides"]["config"]["operations"][0]["id"] = json!("missing");
    reject(&document, "cannot remove or replace unknown");
}

#[test]
fn replacement_restores_defaults_and_removes_prior_provenance() {
    let mut document = default_document();
    document["instances"][0]["config"] = json!({"regions":{"ema":{"params":{"periods":[42]}}}});
    document["instances"][0]["overrides"] = json!({"config":{"operations":[
        {"op":"replace","id":"ema","value":{"definition":"region.ema_stack@1.0.0"}}
    ]}});
    let resolved = resolve(&document).unwrap().remove(0);
    assert_eq!(resolved.periods, [21]);
    assert_eq!(
        resolved.provenance()["/regions/ema/params/periods"],
        ValueSource::ModuleDefault("region.ema_stack@1.0.0")
    );
    assert_eq!(
        resolved.provenance()["/regions/ema/definition"],
        ValueSource::Override("main".into())
    );
}

#[test]
fn fibonacci_can_only_be_disabled_or_removed_if_consumers_remain_valid() {
    let mut document = default_document();
    document["instances"][0]["config"] = json!({"regions":{"ema":{"requires":["fibonacci"]}}});
    document["instances"][0]["overrides"] =
        json!({"config":{"regions":{"fibonacci":{"enabled":false}}}});
    reject(&document, "requires disabled region fibonacci");

    document["instances"][0]["overrides"]["config"] =
        json!({"operations":[{"op":"remove","id":"fibonacci"}]});
    reject(&document, "requires unknown region fibonacci");
    document["instances"][0]["overrides"]["config"]["regions"] = json!({"ema":{"requires":[]}});
    assert!(resolve(&document).is_ok());

    document["instances"][0]["overrides"]["config"] =
        json!({"regions":{"fibonacci":{"requires":["ema"]}}});
    reject(&document, "cycle in region requirements");
}

#[test]
fn invalid_params_are_not_silently_truncated_or_ignored() {
    let mut document = default_document();
    for value in [json!([]), json!([0]), json!([4097]), json!([21, 21])] {
        document["instances"][0]["overrides"] =
            json!({"config":{"regions":{"ema":{"params":{"periods":value}}}}});
        reject(&document, "invalid EMA periods");
    }
    document["instances"][0]["overrides"] =
        json!({"config":{"regions":{"ema":{"params":{"ratios":[0.5]}}}}});
    reject(&document, "parameters do not belong");
    document["instances"][0]["overrides"] =
        json!({"config":{"regions":{"fibonacci":{"params":{"ratios":[0.0]}}}}});
    reject(&document, "Fibonacci ratios");
    document["instances"][0]["overrides"] = json!({"config":{"timeframes":["1M"]}});
    reject(&document, "unknown timeframe");
    document["instances"][0]["overrides"]["config"]["timeframes"] = json!(["d1", "d1"]);
    reject(&document, "duplicate timeframe");
}

#[test]
fn distinguishes_bound_contexts_from_unknown_slots_aliases_and_targets() {
    let mut document = default_document();
    document["lockfile"]["definitions"]["region.context@1.0.0"] =
        json!("fnv1a128:7f5765dcc41038ea8d407d067385dbc0");
    document["instances"][0]["config"] = json!({"operations":[
        {"op":"add","id":"macro","value":{"definition":"region.context@1.0.0","bindings":{"context":"shared.macro"}}}
    ]});
    reject(&document, "unknown binding shared.macro");
    document["instances"][0]["bindings"] = json!({"shared.macro": CONTEXT});
    reject(&document, "missing pin for context.moex");
    document["lockfile"]["contexts"] = json!({CONTEXT:"fnv1a128:467cbb7bff5a5285691000136905937b"});
    let resolved = resolve(&document).unwrap().remove(0);
    assert_eq!(
        resolved.regions()["macro"].bindings["context"],
        "shared.macro"
    );
    assert_eq!(resolved.bindings()["shared.macro"], CONTEXT);
    assert_eq!(resolved.lockfile().contexts.len(), 1);

    document["instances"][0]["overrides"] =
        json!({"binding_operations":[{"op":"remove","id":"shared.macro"}]});
    reject(&document, "unknown binding shared.macro");
    document["instances"][0]["overrides"] = json!({
        "binding_operations":[{"op":"replace","id":"shared.macro","value":CONTEXT}]
    });
    assert_eq!(
        resolve(&document).unwrap()[0].provenance()["/bindings/shared.macro"],
        ValueSource::Override("main".into())
    );
    document["instances"][0]["config"]["operations"][0]["value"]["bindings"] =
        json!({"unrecognized":"shared.macro"});
    reject(&document, "unknown binding slot");
}

#[test]
fn revision_only_edits_do_not_change_semantics_but_effective_config_does() {
    let mut document = default_document();
    let baseline = resolve(&document).unwrap().remove(0);
    document["instances"][0]["revision"] = json!(2);
    document["instances"][0]["ui_revision"] = json!(19);
    let ui_edit = resolve(&document).unwrap().remove(0);
    assert_eq!(ui_edit.ui_revision(), 19);
    assert_eq!(ui_edit.revision, 2);
    assert_eq!(ui_edit.semantic_hash(), baseline.semantic_hash());
    document["instances"][0]["config"] =
        json!({"regions":{"ema":{"params":{"periods":[9,21,50,100,233]}}}});
    assert_ne!(
        resolve(&document).unwrap()[0].semantic_hash(),
        baseline.semantic_hash()
    );
    document["instances"][0]
        .as_object_mut()
        .unwrap()
        .remove("config");
    document["instances"][0]["model_refs"] = json!([MODEL]);
    reject(&document, "missing pin for model.test");
    document["lockfile"]["models"] = json!({MODEL:"fnv1a128:8e73bbf6abcdf245492ff7c6acd09a22"});
    let bound_model = resolve(&document).unwrap().remove(0);
    assert_eq!(bound_model.model_refs(), [MODEL]);
    assert_ne!(bound_model.semantic_hash(), baseline.semantic_hash());
}

#[test]
fn rejects_null_duplicate_members_and_unknown_fields() {
    let mut document = default_document();
    document["instances"][0]["overrides"] =
        json!({"config":{"regions":{"fibonacci":{"enabled":null}}}});
    assert!(matches!(resolve(&document), Err(ConfigError::Json(_))));
    document["instances"][0]["overrides"] = json!({"config":{"unknown":true}});
    reject(&document, "unknown field");
    let duplicate = DEFAULT.replace(
        "\"revision\": 1",
        "\"bindings\":{\"x\":\"context.test@1.0.0\",\"x\":\"context.test@2.0.0\"},\"revision\": 1",
    );
    assert!(resolve_json(&duplicate)
        .unwrap_err()
        .to_string()
        .contains("duplicate key"));
    let duplicate = DEFAULT.replace("\"revision\": 1", "\"revision\": 1,\"revision\":2");
    assert!(resolve_json(&duplicate)
        .unwrap_err()
        .to_string()
        .contains("duplicate field"));
}

#[test]
fn operation_decimals_keep_their_type_and_remove_cannot_carry_a_patch() {
    let mut document = default_document();
    let mut config = json!({"operations":[{
        "value":{"definition":"region.fibonacci@1.0.0","params":{"ratios":[0.25, 1.618]}},
        "id":"leg","op":"add"
    }]});
    for (op, id) in [("add", "leg"), ("replace", "fibonacci")] {
        config["operations"][0]["op"] = json!(op);
        config["operations"][0]["id"] = json!(id);
        document["instances"][0]["config"] = config.clone();
        let snapshot = resolve(&document).unwrap();
        assert_eq!(
            snapshot[0].regions()[id].params,
            terminal_config::RegionParameters::Fibonacci {
                ratios: vec![0.25, 1.618]
            }
        );
    }
    let op = &mut document["instances"][0]["config"]["operations"][0];
    op["op"] = json!("remove");
    reject(&document, "remove cannot carry a value");
    document["instances"][0]["config"]["operations"][0] = json!({"id":"fibonacci", "op":"replace"});
    reject(&document, "missing field");
}

#[test]
fn positional_structs_are_rejected_at_every_configuration_boundary() {
    let mut base = default_document();
    base["templates"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"unused", "version":"1.0.0", "config":{}}));
    base["instances"][0]["bindings"] = json!({"market": CONTEXT});
    base["instances"][0]["config"] = json!({});
    base["instances"][0]["overrides"] = json!({"config": {}});
    base["lockfile"]["contexts"] = json!({CONTEXT: "fnv1a128:467cbb7bff5a5285691000136905937b"});
    let cases = [
        (
            "/templates/2",
            json!({"id":"unused", "version":"1.0.0"}),
            json!(["unused", "1.0.0"]),
        ),
        ("/templates/2/config", json!({}), json!([])),
        (
            "/instances/0",
            json!({"id":"main", "template":PRESET, "instrument":"SBER"}),
            json!(["main", PRESET, "SBER"]),
        ),
        ("/instances/0/config", json!({}), json!([])),
        ("/instances/0/overrides", json!({}), json!([])),
        ("/instances/0/overrides", json!({"config":{}}), json!([{}])),
        ("/instances/0/overrides/config", json!({}), json!([])),
        (
            "/instances/0/config",
            json!({"regions":{"ema":{}}}),
            json!({"regions":{"ema":[]}}),
        ),
        (
            "/instances/0/config",
            json!({"regions":{"ema":{"params":{}}}}),
            json!({"regions":{"ema":{"params":[]}}}),
        ),
        (
            "/instances/0/config",
            json!({"operations":[{"op":"replace","id":"ema",
                "value":{"definition":"region.ema_stack@1.0.0"}}]}),
            json!({"operations":[{"op":"replace","id":"ema",
                "value":["region.ema_stack@1.0.0"]}]}),
        ),
        (
            "/instances/0/config",
            json!({"operations":[{"op":"remove","id":"fibonacci"}]}),
            json!({"operations":[["remove","fibonacci"]]}),
        ),
        (
            "/instances/0/overrides",
            json!({"binding_operations":[{"op":"remove","id":"market"}]}),
            json!({"binding_operations":[["remove","market"]]}),
        ),
    ];
    for (path, object, array) in cases {
        let mut document = base.clone();
        *document
            .pointer_mut(path)
            .unwrap_or_else(|| panic!("{path}")) = object;
        assert!(resolve(&document).is_ok(), "valid object at {path}");
        *document.pointer_mut(path).unwrap() = array;
        assert!(
            matches!(resolve(&document), Err(ConfigError::Json(_))),
            "positional record at {path}"
        );
    }

    let mut document = default_document();
    let lock = &document["lockfile"];
    let positional = json!([lock["templates"], lock["definitions"]]);
    document["lockfile"] = positional;
    assert!(matches!(resolve(&document), Err(ConfigError::Json(_))));
    assert!(matches!(
        resolve_json(r#"["tit/v1"]"#),
        Err(ConfigError::Json(_))
    ));
}

#[test]
fn object_wrappers_preserve_duplicate_errors_and_template_hashes() {
    // Both template pins include nested region operations and parameter patches.
    let resolved = resolve_json(DEFAULT).unwrap();
    assert_eq!(
        resolved[0].lockfile().templates[BASE],
        "fnv1a128:a680e181c08171fb3ae88086dcd48e15"
    );
    assert_eq!(
        resolved[0].lockfile().templates[PRESET],
        "fnv1a128:aad421cfff5ae501ef33ae20a9aa86c7"
    );
    let duplicate = DEFAULT.replace(
        "\"params\": {\"periods\": [9, 21, 50, 100, 200]}",
        "\"params\": {\"periods\": [9, 21], \"periods\": [9, 21, 50, 100, 200]}",
    );
    assert_ne!(duplicate, DEFAULT);
    assert!(resolve_json(&duplicate)
        .unwrap_err()
        .to_string()
        .contains("duplicate field"));

    let duplicate = DEFAULT.replace(
        "\"regions\": {\"ema\": {\"params\"",
        "\"regions\": {\"ema\": {}, \"ema\": {\"params\"",
    );
    assert_ne!(duplicate, DEFAULT);
    assert!(resolve_json(&duplicate)
        .unwrap_err()
        .to_string()
        .contains("duplicate key"));
}

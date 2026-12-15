use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use terminal_application::fixture;
use terminal_config::{PackageCatalog, ResolvedInstance};
use terminal_runtime::preset::{History, Preset};

const EXAMPLES: &str = include_str!("../../../instances/examples.json");
const BASE: &str = "analysis.base@1.0.0";
const USER: &str = "user.multiscale.v1@1.0.0";

fn packages() -> (String, String) {
    let mut bundled: Value = serde_json::from_str(EXAMPLES).unwrap();
    bundled["instances"] = json!([]);
    let user_template = bundled["templates"].as_array_mut().unwrap().pop().unwrap();
    let user_pin = bundled["lockfile"]["templates"]
        .as_object_mut()
        .unwrap()
        .remove(USER)
        .unwrap();
    let user = json!({
        "schema_version": "tit/v1", "templates": [user_template], "instances": [],
        "lockfile": {"templates": {USER: user_pin}, "definitions": {}}
    });
    (bundled.to_string(), user.to_string())
}

fn resolve(
    catalog: &PackageCatalog,
    template: &str,
    id: &str,
    instrument: &str,
    revision: u64,
    periods: &[i32],
) -> ResolvedInstance {
    let input = json!({
        "schema_version": "tit/v1", "templates": [],
        "instances": [{
            "id": id, "instrument": instrument, "template": template, "revision": revision,
            "config": {"timeframes": ["d1"], "regions": {"ema": {"params": {"periods": periods}}}}
        }],
        "lockfile": {"templates": {}, "definitions": {}}
    });
    catalog
        .resolve([input.to_string().as_str()])
        .unwrap()
        .remove(0)
}

#[test]
fn preset_activation_transfers_package_leases_only_after_success() {
    let (bundled, user) = packages();
    let mut catalog = PackageCatalog::new();
    let base = catalog.install("bundled", &bundled).unwrap();
    let first_user = catalog.install("user", &user).unwrap();
    let initial = resolve(&catalog, BASE, "main", "SBER", 1, &[9, 21]);
    let history = History {
        instrument: "SBER".into(),
        series_ref: None,
        calendar: "moex".into(),
        sources: BTreeMap::from([("d1".into(), fixture::daily(1, 30))]),
    };
    let mut preset = Preset::new(initial, &history).unwrap();
    let original = preset.snapshot();
    let wrong_owner = resolve(&catalog, USER, "other", "SBER", 2, &[8, 21]);
    assert!(preset.activate(wrong_owner).is_err());
    assert!(Arc::ptr_eq(&original, &preset.snapshot()));
    assert_eq!(preset.config().revision, 1);
    // The failed candidate is released; the active generation is not.
    catalog.unload(&first_user).unwrap();
    assert!(catalog.unload(&base).is_err());

    let user_handle = catalog.install("user", &user).unwrap();
    assert!(catalog.unload(&first_user).is_err());
    let next = resolve(&catalog, USER, "main", "SBER", 2, &[8, 21]);
    preset.activate(next).unwrap();
    assert_eq!(preset.config().revision, 2);
    assert!(!Arc::ptr_eq(&original, &preset.snapshot()));
    assert!(catalog.unload(&user_handle).is_err());

    // Preparation failure after owner/revision validation also leaves the old
    // generation and its leases intact.
    let before_failure = preset.snapshot();
    let stale_revision = resolve(&catalog, BASE, "main", "SBER", 4, &[7, 21]);
    assert!(preset.activate(stale_revision).is_err());
    assert!(Arc::ptr_eq(&before_failure, &preset.snapshot()));
    assert!(catalog.unload(&user_handle).is_err());
    let wrong_history = resolve(&catalog, BASE, "main", "YDEX", 3, &[7, 21]);
    assert!(preset.activate(wrong_history).is_err());
    assert!(Arc::ptr_eq(&before_failure, &preset.snapshot()));
    assert_eq!(preset.config().revision, 2);
    assert!(catalog.unload(&user_handle).is_err());
    let old_config = preset.config().clone();
    let replacement = resolve(&catalog, BASE, "main", "SBER", 3, &[7, 21]);
    preset.activate(replacement).unwrap();
    assert_eq!(preset.config().revision, 3);
    assert!(catalog.unload(&user_handle).is_err());
    drop(old_config);
    catalog.unload(&user_handle).unwrap();
    assert!(catalog.unload(&base).is_err());
    drop(preset);
    catalog.unload(&base).unwrap();
}

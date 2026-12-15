use serde_json::{json, Value};
use terminal_config::{resolve_json, PackageCatalog};

const EXAMPLES: &str = include_str!("../../../instances/examples.json");
const BASE: &str = "analysis.base@1.0.0";
const USER: &str = "user.multiscale.v1@1.0.0";

fn fragments() -> (Value, Value, Value) {
    let mut bundled: Value = serde_json::from_str(EXAMPLES).unwrap();
    let instances = json!({
        "schema_version": "tit/v1", "templates": [],
        "instances": std::mem::replace(&mut bundled["instances"], json!([])),
        "lockfile": {"templates": {}, "definitions": {}}
    });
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
    (bundled, user, instances)
}

#[test]
fn bundled_and_user_packages_resolve_identically_and_lease_each_snapshot() {
    let (bundled, user, instances) = fragments();
    let mut catalog = PackageCatalog::new();
    let base = catalog.install("bundled", &bundled.to_string()).unwrap();
    let custom = catalog.install("user", &user.to_string()).unwrap();
    let mut snapshots = catalog.resolve([instances.to_string().as_str()]).unwrap();
    assert_eq!(snapshots, resolve_json(EXAMPLES).unwrap());
    assert!(snapshots
        .iter()
        .any(|s| s.lockfile().templates.contains_key(BASE)));
    assert!(snapshots
        .iter()
        .any(|s| s.lockfile().templates.contains_key(USER)));
    assert!(catalog.unload(&base).is_err());
    assert!(catalog.unload(&custom).is_err());

    // Both the original and a clone can outlive a prepared generation.
    let held = snapshots
        .iter()
        .find(|s| s.lockfile().templates.contains_key(USER))
        .unwrap()
        .clone();
    snapshots.clear();
    assert!(catalog.unload(&custom).is_err());
    assert!(catalog.unload(&base).is_err());
    drop(held);
    // Installed dependent packages also prevent removing their parents.
    assert!(catalog.unload(&base).is_err());
    catalog.unload(&custom).unwrap();
    catalog.unload(&base).unwrap();
}

#[test]
fn failed_install_and_resolution_are_atomic_and_do_not_shadow() {
    let (bundled, user, instances) = fragments();
    let mut catalog = PackageCatalog::new();
    assert!(catalog.install("user", &user.to_string()).is_err());
    let base = catalog.install("bundled", &bundled.to_string()).unwrap();
    assert!(catalog.install("duplicate", &bundled.to_string()).is_err());
    let mut corrupt = user.clone();
    corrupt["templates"][0]["id"] = json!("different");
    assert!(catalog.install("bad", &corrupt.to_string()).is_err());
    let mut wrong_pin = user.clone();
    wrong_pin["lockfile"]["templates"][USER] = json!("fnv1a128:00000000000000000000000000000000");
    assert!(catalog.install("bad", &wrong_pin.to_string()).is_err());
    let mut incompatible = user.clone();
    incompatible["schema_version"] = json!("tit/v999");
    assert!(catalog.install("bad", &incompatible.to_string()).is_err());
    let mut code = user.clone();
    code["templates"][0]["eval"] = json!("arbitrary code");
    assert!(catalog.install("bad", &code.to_string()).is_err());
    let mut unknown_definition = user.clone();
    unknown_definition["templates"][0]["config"]["regions"]["evil"] =
        json!({"definition": "region.unknown@1.0.0"});
    assert!(catalog
        .install("bad", &unknown_definition.to_string())
        .is_err());
    assert!(catalog.install("bad", &instances.to_string()).is_err());
    let custom = catalog.install("user", &user.to_string()).unwrap();
    let mut shadow = instances.clone();
    shadow["templates"] = bundled["templates"].clone();
    assert!(catalog.resolve([shadow.to_string().as_str()]).is_err());
    let mut bad_instance = instances.clone();
    bad_instance["instances"][0]["template"] = json!("unknown@1.0.0");
    assert!(catalog
        .resolve([bad_instance.to_string().as_str()])
        .is_err());
    // A failed resolution must not hold any leases.
    catalog.unload(&custom).unwrap();
    catalog.unload(&base).unwrap();
}

#[test]
fn stale_and_foreign_handles_cannot_unload_a_replacement() {
    let (bundled, _, instances) = fragments();
    let mut first = PackageCatalog::new();
    let mut other = PackageCatalog::new();
    let old = first.install("same", &bundled.to_string()).unwrap();
    let foreign = other.install("same", &bundled.to_string()).unwrap();
    assert!(first.unload(&foreign).is_err());
    first.unload(&old).unwrap();
    let current = first.install("same", &bundled.to_string()).unwrap();
    assert!(first.unload(&old).is_err());
    // The failed stale unload did not remove the new generation.
    let mut only_base = instances;
    only_base["instances"]
        .as_array_mut()
        .unwrap()
        .retain(|i| i["template"] == BASE);
    let snapshots = first.resolve([only_base.to_string().as_str()]).unwrap();
    assert!(first.unload(&current).is_err());
    drop(snapshots);
    first.unload(&current).unwrap();
    other.unload(&foreign).unwrap();
}

#[test]
fn independent_snapshot_leases_do_not_pin_unrelated_user_package() {
    let (bundled, user, mut instances) = fragments();
    instances["instances"]
        .as_array_mut()
        .unwrap()
        .retain(|i| i["template"] == BASE);
    let mut catalog = PackageCatalog::new();
    let base = catalog.install("bundled", &bundled.to_string()).unwrap();
    let custom = catalog.install("user", &user.to_string()).unwrap();
    let snapshots = catalog.resolve([instances.to_string().as_str()]).unwrap();
    catalog.unload(&custom).unwrap();
    assert!(catalog.unload(&base).is_err());
    drop(snapshots);
    catalog.unload(&base).unwrap();
}

#[test]
fn cloned_snapshot_held_on_another_thread_blocks_unload() {
    let (bundled, _, mut instances) = fragments();
    instances["instances"]
        .as_array_mut()
        .unwrap()
        .retain(|i| i["template"] == BASE);
    let mut catalog = PackageCatalog::new();
    let handle = catalog.install("bundled", &bundled.to_string()).unwrap();
    let mut snapshots = catalog.resolve([instances.to_string().as_str()]).unwrap();
    let clone = snapshots.pop().unwrap().clone();
    drop(snapshots);
    let (send, receive) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        send.send(()).unwrap();
        wait.recv().unwrap();
        drop(clone);
    });
    receive.recv().unwrap();
    assert!(catalog.unload(&handle).is_err());
    release.send(()).unwrap();
    thread.join().unwrap();
    catalog.unload(&handle).unwrap();
}

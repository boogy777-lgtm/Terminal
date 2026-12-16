//! AT-40 Desktop guard, round 8; Rust 1.100.1, dependency pins in Cargo.lock.
//! cargo test --manifest-path apps/desktop/Cargo.toml --locked --test workspace
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_desktop::{
    Symbol,
    model::{Pane, Workspace},
    profile::Profile,
    workspace,
};
use terminal_protocol::{MAX_RESPONSE, workspace as wire};

fn scratch(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("portable-{name}-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn cli(home: &Path, flag: &str, path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terminal-desktop"))
        .env("LOCALAPPDATA", home)
        .arg(flag)
        .arg(path)
        .output()
        .unwrap()
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn default_fixture_is_stable_and_uses_the_canonical_demo_bindings() {
    let profile = Workspace::default();
    let bytes = workspace::encode(&profile).unwrap();
    let doc = wire::decode(&bytes).unwrap();
    assert_eq!(doc.id, "desktop.demo");
    assert_eq!(doc.version, 1);
    assert_eq!(doc.active, 0);
    assert_eq!(doc.tabs.len(), 2);
    let b = Symbol::Sber.binding();
    let widgets = &doc.tabs[0].widgets;
    let binding = &widgets[0].binding;
    assert_eq!(
        (
            &binding.namespace,
            &binding.instance,
            &binding.instrument,
            &binding.series,
            &binding.timeframe
        ),
        (
            &b.namespace,
            &b.instance,
            &b.instrument,
            &b.series,
            &b.timeframe
        )
    );
    assert_eq!(widgets[0].group.as_deref(), Some("primary"));
    assert_eq!(widgets[1].group.as_deref(), Some("primary"));
    assert_eq!(widgets[2].renderer, "desktop.journal");
    assert_eq!(
        (
            &*widgets[3].id,
            &*widgets[3].renderer,
            widgets[3].renderer_version,
            &*widgets[3].output,
            &*widgets[3].time_mode,
            widgets[3].group.as_deref()
        ),
        (
            "spread",
            "ema.spread",
            1,
            "spread",
            "latest",
            Some("primary")
        )
    );
    assert_eq!(widgets[3].binding, widgets[0].binding);
    assert_eq!(doc.tabs[1].widgets.len(), 3);
    assert_eq!(doc.tabs[1].widgets[1].group, None);
    assert_eq!(doc.tabs[1].widgets[1].binding.instrument, "GAZP");
    assert_eq!(workspace::decode(&bytes).unwrap(), profile);
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        json["tabs"][0]["widgets"][0]
            .get("renderer_version")
            .is_some()
    );
    for private in [
        "columns",
        "cursor",
        "first",
        "count",
        "ema",
        "volume",
        "grid",
        "layout",
        "checkpoint",
    ] {
        assert!(!String::from_utf8_lossy(&bytes).contains(&format!("\"{private}\"")));
    }

    let dir = scratch("export");
    let default = dir.join("fixture.json");
    let current = dir.join("current.json");
    success(cli(&dir, "--export-default-workspace", &default));
    success(cli(&dir, "--export-workspace", &current));
    assert_eq!(fs::read(&default).unwrap(), bytes);
    assert_eq!(fs::read(&current).unwrap(), bytes);
    assert!(
        !dir.join("Terminal").exists(),
        "read-only export wrote to the profile"
    );
    assert!(
        !cli(&dir, "--export-default-workspace", &default)
            .status
            .success()
    );
    assert_eq!(
        fs::read(&default).unwrap(),
        bytes,
        "existing export was overwritten"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_profiles_and_all_optional_widget_layouts_round_trip() {
    let default = Workspace::default();
    assert!(default.tabs()[0].spread);
    assert!(!default.tabs()[1].spread);

    let mut legacy = serde_json::to_value(&default).unwrap();
    for tab in legacy["tabs"].as_array_mut().unwrap() {
        tab.as_object_mut().unwrap().remove("spread");
    }
    let legacy: Workspace = serde_json::from_value(legacy).unwrap();
    assert!(legacy.tabs().iter().all(|tab| !tab.spread));

    for events in [false, true] {
        for spread in [false, true] {
            let mut profile = default.clone();
            profile.tab_mut().events = events;
            profile.tab_mut().spread = spread;
            let bytes = workspace::encode(&profile).unwrap();
            let doc = wire::decode(&bytes).unwrap();
            let ids: Vec<_> = doc.tabs[0].widgets.iter().map(|w| w.id.as_str()).collect();
            let mut expected = vec!["fast", "slow"];
            if events {
                expected.push("journal");
            }
            if spread {
                expected.push("spread");
            }
            assert_eq!(ids, expected);
            let decoded = workspace::decode(&bytes).unwrap();
            assert_eq!(decoded.tab().events, events);
            assert_eq!(decoded.tab().spread, spread);
            assert_eq!(workspace::encode(&decoded).unwrap(), bytes);
        }
    }
    let bytes = workspace::encode(&legacy).unwrap();
    assert_eq!(
        workspace::encode(&workspace::decode(&bytes).unwrap()).unwrap(),
        bytes
    );
}

#[test]
fn spread_rejects_bad_settings_bindings_order_and_duplicates() {
    let valid = workspace::encode(&Workspace::default()).unwrap();
    let original = wire::decode(&valid).unwrap();
    for field in 0..7 {
        let mut bad = original.clone();
        let w = &mut bad.tabs[0].widgets[3];
        match field {
            0 => w.renderer = "ema.other".into(),
            1 => w.renderer_version += 1,
            2 => w.output = "other".into(),
            3 => w.time_mode = "history".into(),
            4 => w.group = None,
            5 => w.binding.instrument = "GAZP".into(),
            6 => w.id = "other".into(),
            _ => unreachable!(),
        }
        assert!(
            workspace::decode(&serde_json::to_vec(&bad).unwrap()).is_err(),
            "field {field}"
        );
    }
    let mut reordered = original.clone();
    reordered.tabs[0].widgets.swap(2, 3);
    assert!(workspace::decode(&serde_json::to_vec(&reordered).unwrap()).is_err());
    let mut duplicate = original;
    duplicate.tabs[0].widgets[2] = duplicate.tabs[0].widgets[3].clone();
    assert!(workspace::decode(&serde_json::to_vec(&duplicate).unwrap()).is_err());
}

fn changed() -> Workspace {
    let mut profile = Workspace::default();
    profile.activate(1);
    profile.tab_mut().events = false;
    profile.tab_mut().columns = false;
    profile.tab_mut().ema = false;
    profile.tab_mut().view_mut(Pane::Fast).latest(30);
    profile.tab_mut().view_mut(Pane::Fast).reveal(42);
    profile.tab_mut().select(Symbol::Lkoh);
    profile.rename("Анализ");
    profile.move_tab(-1);
    profile.add(false);
    profile.rename("Связанные");
    profile.tab_mut().select(Symbol::Ydex);
    profile.toggle_symbol(Symbol::Gazp);
    profile.toggle_symbol(Symbol::Mgnt);
    profile.toggle_symbol(Symbol::Mgnt);
    profile
}

#[test]
fn round_trip_preserves_order_active_watchlist_and_binding_not_presentation_or_analytics() {
    let dir = scratch("roundtrip");
    let profile_dir = dir.join("Terminal/Demo");
    let source = dir.join("changed.json");
    let default = dir.join("default.json");
    let exported = dir.join("export.json");
    let profile = changed();
    let bytes = workspace::encode(&profile).unwrap();
    fs::write(&source, &bytes).unwrap();
    success(cli(&dir, "--export-default-workspace", &default));
    success(cli(&dir, "--import-workspace", &default));
    let checkpoint = profile_dir.join("unrelated-checkpoint");
    fs::write(&checkpoint, b"analytic checkpoint outside the workspace").unwrap();

    success(cli(&dir, "--import-workspace", &source));
    let (loaded, guard) = Profile::open(&profile_dir).unwrap();
    assert_eq!(
        loaded
            .tabs()
            .iter()
            .map(|tab| tab.name.as_str())
            .collect::<Vec<_>>(),
        ["Анализ", "Связанные", "Обзор"]
    );
    assert_eq!(loaded.active(), 1);
    assert_eq!(loaded.watch(), profile.watch());
    assert_eq!(loaded.watch().last(), Some(&Symbol::Mgnt));
    assert!(!loaded.watch().contains(&Symbol::Gazp));
    assert!(loaded.tabs()[0].pinned() && loaded.tabs()[0].columns);
    assert!(!loaded.tabs()[0].events && loaded.tabs()[0].ema);
    assert_eq!(loaded.tabs()[0].symbol(), Symbol::Lkoh);
    assert_eq!(loaded.tabs()[0].view(Pane::Slow).symbol, Symbol::Gazp);
    assert_eq!(loaded.tabs()[0].view(Pane::Fast).range(), 188..260);
    assert_eq!(loaded.tabs()[0].view(Pane::Fast).cursor, None);
    assert!(!loaded.tab().pinned());
    assert_eq!(loaded.tab().view(Pane::Fast), loaded.tab().view(Pane::Slow));
    assert_eq!(loaded.tab().symbol(), Symbol::Ydex);

    assert!(
        !cli(&dir, "--import-workspace", &source).status.success(),
        "second writer accepted"
    );
    drop(guard);
    success(cli(&dir, "--export-workspace", &exported));
    assert_eq!(fs::read(&exported).unwrap(), bytes);
    let deterministic = dir.join("deterministic.json");
    success(cli(&dir, "--export-default-workspace", &deterministic));
    assert_eq!(
        fs::read(&deterministic).unwrap(),
        fs::read(&default).unwrap()
    );
    assert_eq!(
        fs::read(&checkpoint).unwrap(),
        b"analytic checkpoint outside the workspace"
    );
    assert!(!profile_dir.join("workspace.pending").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn incompatible_or_oversized_input_leaves_the_existing_profile_unchanged() {
    let dir = scratch("reject");
    let source = dir.join("input.json");
    let profile_dir = dir.join("Terminal/Demo");
    let native = profile_dir.join("workspace.json");
    fs::write(&source, workspace::encode(&changed()).unwrap()).unwrap();
    success(cli(&dir, "--import-workspace", &source));
    let original = fs::read(&native).unwrap();
    let valid: serde_json::Value =
        serde_json::from_slice(&workspace::encode(&Workspace::default()).unwrap()).unwrap();

    for (pointer, value) in [
        ("/id", "other".into()),
        ("/tabs/0/widgets/0/renderer", "unknown.chart".into()),
        ("/tabs/0/widgets/0/renderer_version", 2.into()),
        ("/tabs/0/widgets/0/time_mode", "history".into()),
        ("/tabs/0/widgets/1/output", "rsi".into()),
        ("/tabs/0/widgets/0/binding/series", "live".into()),
        ("/tabs/1/widgets/1/group", "primary".into()),
        ("/tabs/0/widgets/2/group", serde_json::Value::Null),
        ("/watchlist/0/timeframe", "m1".into()),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        fs::write(&source, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(
            !cli(&dir, "--import-workspace", &source).status.success(),
            "accepted {pointer}"
        );
        assert_eq!(fs::read(&native).unwrap(), original);
    }
    let mut extra = valid.clone();
    extra["tabs"][0]["widgets"][0]["pixel_width"] = 200.into();
    for invalid in [
        serde_json::to_vec(&extra).unwrap(),
        vec![b' '; MAX_RESPONSE + 1],
    ] {
        fs::write(&source, invalid).unwrap();
        assert!(!cli(&dir, "--import-workspace", &source).status.success());
        assert_eq!(fs::read(&native).unwrap(), original);
    }
    assert!(!profile_dir.join("workspace.pending").exists());
    fs::remove_dir_all(dir).unwrap();
}

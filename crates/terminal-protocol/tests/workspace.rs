use serde_json::{json, Value};
use terminal_protocol::{
    workspace::{decode, encode, Context, Tab, Widget, Workspace},
    ProtocolError, MAX_RESPONSE,
};

fn context() -> Context {
    Context {
        namespace: "demo".into(),
        instance: "main".into(),
        instrument: "SBER".into(),
        series: "fixture.daily.v1:1".into(),
        timeframe: "d1".into(),
    }
}

fn widget(id: &str, renderer: &str, group: Option<&str>, binding: Context) -> Widget {
    Widget {
        id: id.into(),
        renderer: renderer.into(),
        renderer_version: 1,
        group: group.map(str::to_owned),
        binding,
        output: "ohlcv".into(),
        time_mode: "latest".into(),
    }
}

fn desktop() -> Workspace {
    let binding = context();
    let pinned = Context {
        instrument: "$BTC/USDT • рынок_日本".into(),
        series: "биржа/спот:cash".into(),
        ..binding.clone()
    };
    let mut journal = widget("journal", "desktop.journal", None, pinned.clone());
    journal.output = "observations".into();
    Workspace {
        version: 1,
        id: "desktop.demo".into(),
        active: 0,
        tabs: vec![Tab {
            name: "Инструмент 📈".into(),
            widgets: vec![
                widget("fast", "candles.fast", Some("primary"), binding.clone()),
                widget("slow", "candles.slow", Some("primary"), binding.clone()),
                journal,
            ],
        }],
        watchlist: vec![binding, pinned],
    }
}

fn wire(workspace: &Workspace) -> Value {
    serde_json::from_slice(&encode(workspace).unwrap()).unwrap()
}

fn unwire(value: &Value) -> Result<Workspace, ProtocolError> {
    decode(&serde_json::to_vec(value).unwrap())
}

fn rejects_both(workspace: &Workspace) {
    assert!(matches!(encode(workspace), Err(ProtocolError::Invalid(_))));
    let bytes = serde_json::to_vec(workspace).unwrap();
    assert!(matches!(decode(&bytes), Err(ProtocolError::Invalid(_))));
}

#[test]
fn desktop_round_trip_preserves_unicode_pinning_and_unsupported_renderers() {
    let mut original = desktop();
    let mut future = widget(
        "experimental:future-v2",
        "future:vendor.heat_map-v2",
        None,
        original.watchlist[1].clone(),
    );
    future.renderer_version = u16::MAX;
    future.output = "market:depth_histogram".into();
    future.time_mode = "replay-mode".into();
    original.tabs[0].widgets.push(future.clone());

    let encoded = encode(&original).unwrap();
    let decoded = decode(&encoded).unwrap();
    assert_eq!(decoded, original);
    assert_eq!(decoded.tabs[0].widgets[3], future);
    assert_eq!(encode(&decoded).unwrap(), encoded);
    let fields = wire(&decoded);
    assert_eq!(fields["tabs"][0]["widgets"][0]["renderer_version"], 1);
    assert_eq!(fields["tabs"][0]["widgets"][0]["time_mode"], "latest");
    assert_eq!(
        fields["tabs"][0]["widgets"][0]["binding"]["series"],
        "fixture.daily.v1:1"
    );
    assert_eq!(fields["tabs"][0]["widgets"][2]["group"], Value::Null);

    let mut omitted = fields;
    omitted["tabs"][0]["widgets"][2]
        .as_object_mut()
        .unwrap()
        .remove("group");
    assert_eq!(unwire(&omitted).unwrap(), original);
}

#[test]
fn ids_and_groups_are_tab_local_but_group_binding_is_exact() {
    let mut original = desktop();
    let mut other = original.tabs[0].clone();
    other.name = "Comparison".into();
    // Same widget and group identities on a different tab, another instrument.
    for member in &mut other.widgets[..2] {
        member.binding = original.watchlist[1].clone();
    }
    original.tabs.push(other);
    original.active = 1;
    assert_eq!(decode(&encode(&original).unwrap()).unwrap(), original);

    let mut wrong = original.clone();
    wrong.tabs[0].widgets[1].binding.timeframe = "m5".into();
    rejects_both(&wrong);

    let mut duplicate = original.clone();
    duplicate.tabs[0].widgets[1].id = duplicate.tabs[0].widgets[0].id.clone();
    rejects_both(&duplicate);

    // No watchlist-membership requirement for pinned widgets; and two pinned
    // widgets are not implicitly assigned to a single group.
    let mut pinned = original;
    pinned.tabs[0].widgets[1].id = "independent:chart".into();
    pinned.tabs[0].widgets[1].group = None;
    pinned.tabs[0].widgets[1].binding.timeframe = "m5".into();
    assert_eq!(decode(&encode(&pinned).unwrap()).unwrap(), pinned);
}

#[test]
fn validates_version_ranges_watchlist_and_zero_based_active_index() {
    let original = desktop();
    let mut wrong = original.clone();
    wrong.version = 2;
    assert_eq!(encode(&wrong), Err(ProtocolError::Version));
    assert_eq!(
        decode(&serde_json::to_vec(&wrong).unwrap()),
        Err(ProtocolError::Version)
    );

    let mut largest = original;
    let binding = context();
    let widgets = (0..16)
        .map(|i| {
            widget(
                &format!("w{i}"),
                "candles.fast",
                Some("primary"),
                binding.clone(),
            )
        })
        .collect();
    largest.tabs = vec![
        Tab {
            name: "界🦀".repeat(12),
            widgets
        };
        12
    ];
    largest.active = 11;
    largest.watchlist = (0..64)
        .map(|i| Context {
            timeframe: format!("tf{i}"),
            ..binding.clone()
        })
        .collect();
    assert_eq!(decode(&encode(&largest).unwrap()).unwrap(), largest);

    for change in [
        |w: &mut Workspace| w.active = 12,
        |w: &mut Workspace| w.tabs.clear(),
        |w: &mut Workspace| w.tabs.push(w.tabs[0].clone()),
        |w: &mut Workspace| w.tabs[0].name.push('界'),
        |w: &mut Workspace| w.tabs[0].name.clear(),
        |w: &mut Workspace| w.tabs[0].widgets.clear(),
        |w: &mut Workspace| {
            w.tabs[0]
                .widgets
                .push(widget("extra", "next", None, context()))
        },
        |w: &mut Workspace| w.watchlist.clear(),
        |w: &mut Workspace| w.watchlist.push(context()),
        |w: &mut Workspace| w.watchlist[1] = w.watchlist[0].clone(),
    ] {
        let mut bad = largest.clone();
        change(&mut bad);
        rejects_both(&bad);
    }
}

#[test]
fn rejects_layout_checkpoints_aliases_and_other_fields_even_in_future_widgets() {
    let mut base = wire(&desktop());
    base["tabs"][0]["widgets"][2]["renderer"] = json!("foreign.renderer");
    for (path, key, value) in [
        ("", "checkpoint", json!({"ema": 100})),
        ("", "layout", json!({"DockArea": "local"})),
        ("/tabs/0", "bounds", json!([0, 0, 20, 20])),
        ("/tabs/0/widgets/2", "x", json!(5)),
        ("/tabs/0/widgets/2", "rendererVersion", json!(2)),
        ("/tabs/0/widgets/2/binding", "cursor", json!(62)),
        ("/watchlist/0", "checkpoint", json!("internal")),
    ] {
        let mut injected = base.clone();
        injected
            .pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(key.into(), value);
        assert!(
            matches!(unwire(&injected), Err(ProtocolError::Invalid(_))),
            "accepted {path}/{key}"
        );
    }

    let mut omitted = base.clone();
    omitted["tabs"][0]["widgets"][2]
        .as_object_mut()
        .unwrap()
        .remove("binding");
    assert!(unwire(&omitted).is_err());
    let mut wrong_type = base;
    wrong_type["active"] = json!("0");
    assert!(unwire(&wrong_type).is_err());
    let raw = String::from_utf8(encode(&desktop()).unwrap()).unwrap();
    let duplicate = raw.replacen("\"version\":1", "\"version\":1,\"version\":1", 1);
    assert!(decode(duplicate.as_bytes()).is_err());
}

#[test]
fn context_text_and_identifier_rules_do_not_coerce_inputs() {
    for invalid in ["", " contains space", "path/part", "café", "line\n", "a@1"] {
        let mut bad = desktop();
        bad.tabs[0].widgets[1].renderer = invalid.into();
        rejects_both(&bad);
    }
    for invalid in ["", "\u{2003}", "series\u{82}", "line\n"] {
        let mut bad = desktop();
        bad.watchlist[0].series = invalid.into();
        rejects_both(&bad);
    }
    let mut bad = desktop();
    bad.tabs[0].widgets[0].renderer_version = 0;
    rejects_both(&bad);
    let mut size = desktop();
    size.watchlist[0].series = "界".repeat(341);
    assert!(encode(&size).is_ok());
    size.watchlist[0].series.push('界');
    rejects_both(&size);
}

#[test]
fn byte_limit_is_inclusive_and_applies_to_both_directions() {
    let mut original = desktop();
    let current = encode(&original).unwrap().len();
    original.tabs[0].widgets[0]
        .renderer
        .push_str(&"x".repeat(MAX_RESPONSE - current));
    let encoded = encode(&original).unwrap();
    assert_eq!(encoded.len(), MAX_RESPONSE);
    assert_eq!(decode(&encoded).unwrap(), original);
    original.tabs[0].widgets[0].renderer.push('z');
    assert_eq!(encode(&original), Err(ProtocolError::TooLarge));
    let mut oversized = encoded;
    oversized.push(b' '); // Valid JSON without the limit; even whitespace is counted.
    assert_eq!(decode(&oversized), Err(ProtocolError::TooLarge));
}

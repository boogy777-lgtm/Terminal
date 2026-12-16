//! P0 desktop guard, round 8. Windows / Rust 1.100.1, versions in ../Cargo.lock.
//! cargo test --manifest-path apps/desktop/Cargo.toml --locked --no-default-features
use std::{fs, path::PathBuf};
use terminal_application::fixture;
use terminal_desktop::{
    BARS, PERIODS, Snapshots, Symbol,
    model::{MAX_TABS, MIN_SPAN, Pane::*, Workspace},
    profile::{Profile, Status},
};
use terminal_runtime::analyze_reviewed_v1;

#[test]
fn shared_fixture_is_the_application_result_not_a_view_calculation() {
    let data = Snapshots::demo().unwrap();
    let ws = Workspace::default();
    let a = data.get(ws.tab().view(Fast).symbol);
    let b = data.get(ws.tab().view(Slow).symbol);
    assert!(std::ptr::eq(a, b));
    let first = data.snapshot(ws.tab().view(Fast).symbol);
    let second = data.snapshot(ws.tab().view(Slow).symbol);
    assert!(std::sync::Arc::ptr_eq(first, second));
    assert_eq!(first.binding.series, "fixture.daily.v1:1");
    assert_eq!(first.seq, 260);
    assert_eq!(first.close, 867090);
    assert_eq!(first.as_of, "2024-09-16");
    assert!(first.rsi.is_some() && first.atr.is_some());
    let expected = analyze_reviewed_v1("d1", &fixture::daily(1, 260), &PERIODS).unwrap();
    assert_eq!(a, &expected[0]);
    assert_eq!(a.series.points[198].ema[4], None);
    assert!(a.series.points[199].ema[4].is_some());
    assert_ne!(a, data.get(Symbol::Gazp));
}

#[test]
fn link_and_unlink_both_directions_without_mutating_other_tab() {
    let mut ws = Workspace::default();
    let comparison = ws.tabs()[1].clone();
    let tab = ws.tab_mut();
    tab.view_mut(Slow).zoom(true, 0.4);
    tab.view_mut(Fast).reveal(80);
    assert_eq!(tab.view(Slow).cursor, Some(80));
    assert_eq!(tab.view(Slow), tab.view(Fast));
    tab.toggle_pin();
    let frozen = tab.view(Slow);
    tab.select(Symbol::Ydex);
    tab.view_mut(Fast).latest(45);
    assert_eq!(tab.view(Slow), frozen);
    tab.view_mut(Slow).zoom(true, 0.1);
    assert_eq!(tab.view(Fast).range().len(), 45);
    tab.toggle_pin();
    assert_eq!(tab.view(Slow), tab.view(Fast));
    assert_eq!(ws.tabs()[1], comparison);
}

#[test]
fn pointer_zoom_preserves_anchor_and_pan_is_bounded_even_at_edges() {
    let mut ws = Workspace::default();
    let view = ws.tab_mut().view_mut(Fast);
    for fraction in [0., 0.125, 0.5, 0.921, 1.] {
        view.latest(BARS);
        let before = view.index(fraction);
        for _ in 0..50 {
            view.zoom(true, fraction);
            assert_eq!(view.index(fraction), before);
        }
        assert_eq!(view.range().len(), MIN_SPAN);
        view.pan_from(*view, 100.);
        assert_eq!(view.range().start, 0);
        view.pan_from(*view, -100.);
        assert_eq!(view.range().end, BARS);
        for _ in 0..60 {
            view.zoom(false, fraction);
        }
        assert_eq!(view.range(), 0..BARS);
    }
}

fn scratch(test: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("{test}-{}", nonce.as_nanos()))
}

#[test]
fn newest_profile_survives_reload_tabs_layout_watchlist_and_binding() {
    let path = scratch("roundtrip");
    let (mut ws, guard) = Profile::open(&path).unwrap();
    assert!(Profile::open(&path).is_err());
    let writer = guard.writer();
    ws.add(true);
    assert!(!ws.rename("  "));
    assert!(ws.rename("Анализ"));
    ws.move_tab(1);
    ws.tab_mut().toggle_pin();
    ws.tab_mut().columns = true;
    ws.tab_mut().ema = false;
    ws.toggle_symbol(Symbol::Sber);
    assert_eq!(ws.tab().symbol(), Symbol::Gazp);
    assert_eq!(ws.tab().view(Slow).symbol, Symbol::Sber);
    for n in MIN_SPAN..BARS {
        ws.tab_mut().view_mut(Fast).latest(n);
        writer.submit(&ws);
    }
    drop(guard);
    let (mut loaded, guard) = Profile::open(&path).unwrap();
    assert_eq!(loaded, ws);
    assert_eq!(loaded.tab().name, "Анализ");
    loaded.close();
    guard.writer().submit(&loaded);
    drop(guard);
    assert_eq!(Profile::open(&path).unwrap().0, loaded);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn rejected_oversized_workspace_preserves_accepted_work() {
    let path = scratch("rejected-workspace");
    let (mut ws, guard) = Profile::open(&path).unwrap();
    let writer = guard.writer();
    let mut invalid = ws.clone();
    invalid.tab_mut().name = "x".repeat(4 * 1024 * 1024);
    assert!(!writer.submit(&invalid));
    assert!(matches!(writer.status(), Status::Ready));

    assert!(ws.rename(&"🦀".repeat(24)));
    assert!(writer.submit(&ws));
    assert!(!writer.submit(&invalid));

    drop(guard);
    assert!(matches!(writer.status(), Status::Ready));
    let (loaded, guard) = Profile::open(&path).unwrap();
    assert_eq!(loaded, ws);
    drop(guard);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn writer_handle_rejects_submissions_after_profile_shutdown() {
    let path = scratch("closed-writer");
    let (mut ws, guard) = Profile::open(&path).unwrap();
    let writer = guard.writer();
    assert!(writer.submit(&ws));
    let saved = ws.clone();
    drop(guard);
    assert!(matches!(writer.status(), Status::Ready));

    assert!(ws.rename("Too late"));
    assert!(!writer.submit(&ws));
    assert!(matches!(writer.status(), Status::Ready));
    let (loaded, guard) = Profile::open(&path).unwrap();
    assert_eq!(loaded, saved);
    drop(guard);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn invalid_or_unknown_profile_never_gets_overwritten() {
    let path = scratch("invalid");
    fs::create_dir_all(&path).unwrap();
    let file = path.join("workspace.json");
    let profile = serde_json::to_value(Workspace::default()).unwrap();
    for (pointer, value) in [
        ("/version", 99),
        ("/active", 12),
        ("/tabs/0/linked/count", 0),
        ("/tabs/1/pinned/first", 9999),
    ] {
        let mut bad = profile.clone();
        *bad.pointer_mut(pointer).unwrap() = value.into();
        let bytes = serde_json::to_vec(&bad).unwrap();
        fs::write(&file, &bytes).unwrap();
        assert!(Profile::open(&path).is_err());
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn tab_and_watchlist_bounds_always_leave_a_usable_view() {
    let mut ws = Workspace::default();
    for _ in 0..30 {
        ws.add(false);
    }
    assert_eq!(ws.tabs().len(), MAX_TABS);
    for _ in 0..30 {
        ws.close();
    }
    for symbol in Symbol::ALL {
        ws.toggle_symbol(symbol);
    }
    assert_eq!(ws.tabs().len(), 1);
    assert_eq!(ws.watch(), &[ws.tab().symbol()]);
}

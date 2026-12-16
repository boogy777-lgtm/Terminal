//! Native-window smoke test. Uses public GPUI event dispatch, never the system cursor or user profile.
use super::{CandleChart, Desktop, Pane, View, Workspace};
use gpui::{
    App, Entity, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    ScrollDelta, ScrollEvent, Window, point, px,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Weak},
    time::Instant,
};
use terminal_desktop::{BARS, PERIODS, Publication, Symbol};

const LOAD_START: usize = 4;
const WARMUP: usize = 8;
const LOAD_FRAMES: usize = 31;
const FIRST_MEASURED: usize = LOAD_START + WARMUP + 1;
const LOAD_END: usize = FIRST_MEASURED + LOAD_FRAMES - 1;
const OPEN_SETTINGS: usize = LOAD_END + 1;
const OPEN_COMPARISON: usize = OPEN_SETTINGS + 1;
const SELECT_GAZP: usize = OPEN_COMPARISON + 1;
const SWITCH_SAMPLES: usize = 32;
const CHECK_RETURN: usize = SELECT_GAZP + WARMUP + SWITCH_SAMPLES;
const DUPLICATE_LINKED: usize = CHECK_RETURN + 1;
const CLOSE_DUPLICATE: usize = DUPLICATE_LINKED + 1;
const CHECK_CLOSE: usize = CLOSE_DUPLICATE + 1;
const CHECK_LINKED: usize = CHECK_CLOSE + 1;
const VISIBLE_BARS: usize = 72;

type PaintReceipt = (CandleChart, Instant);
pub(super) type PaintedCharts = Rc<[Cell<Option<PaintReceipt>>; 2]>;

pub(super) fn start(
    view: Entity<Desktop>,
    window: &mut Window,
    cx: &mut App,
    success: Rc<Cell<bool>>,
) {
    let painted = PaintedCharts::default();
    let spread = Rc::new(RefCell::new(None));
    view.update(cx, |view, _| {
        view.paint_probe = Some(painted.clone());
        view.spread_probe = Some(spread.clone());
    });
    Probe {
        view,
        painted,
        spread,
        success,
        frame: 0,
        before: 0..0,
        pinned: None,
        pending_hover: None,
        times: Vec::with_capacity(LOAD_FRAMES),
        selected_at: None,
        snapshot_times: Vec::with_capacity(SWITCH_SAMPLES),
        before_close: None,
    }
    .next(window);
}

struct Probe {
    view: Entity<Desktop>,
    painted: PaintedCharts,
    spread: Rc<RefCell<Option<String>>>,
    success: Rc<Cell<bool>>,
    frame: usize,
    before: std::ops::Range<usize>,
    pinned: Option<View>,
    pending_hover: Option<(Instant, usize)>,
    times: Vec<u128>,
    selected_at: Option<Instant>,
    snapshot_times: Vec<u128>,
    before_close: Option<(Workspace, Weak<Publication>)>,
}

impl Probe {
    fn check_painted(
        &mut self,
        desktop: &Desktop,
        expected: [Symbol; 2],
    ) -> Result<(), &'static str> {
        let tab = desktop.ws.tab();
        let painted_spread = self.spread.borrow_mut().take();
        if tab.spread {
            let last = desktop
                .data
                .get(tab.symbol())
                .series
                .points
                .last()
                .ok_or("missing history")?;
            let expected = terminal_runtime::widgets::ema_spread(&PERIODS, &last.ema)
                .map(super::price)
                .unwrap_or_else(|| "—".into());
            if painted_spread.as_deref() != Some(format!("Ширина EMA 21/50  {expected} ₽").as_str())
            {
                return Err("spread row did not paint the primary latest value");
            }
        } else if painted_spread.is_some() {
            return Err("disabled spread row painted");
        }
        let mut elapsed = 0;
        for ((slot, pane), symbol) in self
            .painted
            .iter()
            .zip([Pane::Fast, Pane::Slow])
            .zip(expected)
        {
            let (chart, painted_at) = slot.take().ok_or("missing fresh CandleChart paint")?;
            if let Some(selected_at) = self.selected_at {
                let duration = painted_at
                    .checked_duration_since(selected_at)
                    .ok_or("paint receipt predates the binding switch")?;
                elapsed = elapsed.max(duration.as_micros());
            }
            let view = chart.view();
            let current = tab.view(pane);
            if chart.pane() != pane {
                return Err("CandleChart painted the wrong pane");
            }
            if view.symbol != symbol || view.symbol != current.symbol {
                return Err("CandleChart painted the wrong binding");
            }
            if view != current {
                return Err(if view.range() != current.range() {
                    "CandleChart painted the wrong viewport range"
                } else if view.cursor != current.cursor {
                    "CandleChart painted the wrong viewport cursor"
                } else {
                    "CandleChart painted the wrong viewport"
                });
            }
            let publication = chart.publication();
            // Exact allocation identity guarantees both the snapshot and the owned
            // history match the frozen source, not just equal values from a replay.
            if !Arc::ptr_eq(publication, desktop.data.publication(symbol))
                || publication.snapshot().binding != symbol.binding()
            {
                return Err("CandleChart did not paint the original binding publication");
            }
            if let Some((_, original)) = &self.before_close
                && !original.ptr_eq(&Arc::downgrade(publication))
            {
                return Err("tab edit replaced the shared snapshot/history publication");
            }
        }
        if self.selected_at.take().is_some() && self.frame > SELECT_GAZP + WARMUP {
            self.snapshot_times.push(elapsed);
        }
        Ok(())
    }

    fn next(mut self, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            if let Err(message) = self.step(window, cx) {
                eprintln!("Desktop smoke step {}: {message}", self.frame);
                cx.quit();
                return;
            }
            if self.success.get() {
                cx.quit();
                return;
            }
            self.frame += 1;
            self.next(window);
        });
    }

    fn step(&mut self, window: &mut Window, cx: &mut App) -> Result<(), &'static str> {
        let now = Instant::now();
        let view = self.view.clone();
        let desktop = view.read(cx);
        let [fast, slow] = desktop.bounds.each_ref().map(|b| b.get());
        if [fast, slow]
            .iter()
            .any(|b| b.size.width < px(120.) || b.size.height < px(50.))
        {
            return Err("missing or collapsed chart canvas");
        }
        let tab = desktop.ws.tab();
        let a = tab.view(Pane::Fast);
        let b = tab.view(Pane::Slow);
        if self.frame <= OPEN_COMPARISON && a != b {
            return Err("linked context diverged");
        }
        if let Some((previous, expected)) = self.pending_hover.take() {
            if a.cursor != Some(expected) || b.cursor != Some(expected) {
                return Err("GPUI hover did not update both chart cursors to the expected bar");
            }
            if self.frame > FIRST_MEASURED && self.frame <= OPEN_SETTINGS {
                let elapsed = now.duration_since(previous).as_micros();
                if elapsed == 0 {
                    return Err("zero hover frame interval");
                }
                self.times.push(elapsed);
            }
        }
        let move_mouse = |position, pressed_button| {
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button,
                ..Default::default()
            })
        };
        match self.frame {
            0 => {
                if super::spread_text(&[None; PERIODS.len()]) != "Ширина EMA 21/50  — ₽" {
                    return Err("unready spread did not show warmup");
                }
                let points = &desktop.data.get(Symbol::Sber).series.points;
                let last = points.last().ok_or("missing SBER history")?;
                let spread = terminal_runtime::widgets::ema_spread(&PERIODS, &last.ema)
                    .ok_or("missing SBER latest spread")?;
                // Independent Decimal(prec=60) reference, SBER seed=1, scale 4.
                if points.len() != 260
                    || Symbol::Sber.identity().2 != 1
                    || !spread.is_finite()
                    || (spread - 2778.626452916306).abs() > 1e-8
                    || super::spread_text(&last.ema) != "Ширина EMA 21/50  0.28 ₽"
                {
                    return Err("SBER latest spread differs from the independent reference");
                }
                let (position, expected) = [
                    fast.center(),
                    fast.center() + point(fast.size.width / 4., px(0.)),
                ]
                .into_iter()
                .find_map(|p| {
                    let index = a.index(crate::chart::fraction(fast, p.x));
                    (a.cursor != Some(index) && index != BARS - 1).then_some((p, index))
                })
                .ok_or("initial hover input does not target a new non-latest bar")?;
                for slot in self.painted.iter() {
                    slot.take();
                }
                self.spread.borrow_mut().take();
                self.pending_hover = Some((now, expected));
                window.dispatch_event(move_mouse(position, None), cx);
            }
            1 => {
                if b.cursor.is_none() || b.cursor == Some(BARS - 1) {
                    return Err("hover did not select a non-latest bar");
                }
                self.check_painted(desktop, [Symbol::Sber; 2])?;
                self.before = b.range();
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: slow.center(),
                        delta: ScrollDelta::Lines(point(0., 1.)),
                        ..Default::default()
                    }),
                    cx,
                );
            }
            2 => {
                if a.range().len() >= self.before.len() {
                    return Err("wheel did not zoom");
                }
                self.before = a.range();
                let position = fast.center();
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        button: MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                let end = position + point(px(88.), px(0.));
                window.dispatch_event(move_mouse(end, Some(MouseButton::Left)), cx);
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: end,
                        button: MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
            }
            3 => {
                if a.range().start >= self.before.start || a.range().len() != self.before.len() {
                    eprintln!("drag: {:?} -> {:?}", self.before, a.range());
                    return Err("drag did not pan earlier at the same scale");
                }
                self.check_painted(desktop, [Symbol::Sber; 2])?;
                // Reset the zoom/pan, then sweep the newest 24 bars as ChartLoadTest does.
                self.view.update(cx, |view, cx| {
                    // No paint receipts during the existing cursor benchmark.
                    view.paint_probe = None;
                    view.spread_probe = None;
                    view.ws.tab_mut().view_mut(Pane::Fast).latest(VISIBLE_BARS);
                    cx.notify();
                });
            }
            LOAD_START..=LOAD_END => {
                if a.symbol != Symbol::Sber
                    || a.range() != (BARS - VISIBLE_BARS..BARS)
                    || !tab.ema
                    || tab.pinned()
                {
                    return Err("chart profile requires the linked SBER viewport with EMAs");
                }
                let i = self.frame - LOAD_START;
                let bounds = if i.is_multiple_of(2) { fast } else { slow };
                let plot_fraction = |x| crate::chart::fraction(bounds, x);
                let left = plot_fraction(bounds.origin.x);
                let right = plot_fraction(bounds.origin.x + bounds.size.width);
                let expected = BARS - 1 - i % 24;
                let position = ((expected - a.range().start) as f32 + 0.5) / VISIBLE_BARS as f32;
                let x = bounds.origin.x + bounds.size.width * ((position - left) / (right - left));
                if a.cursor == Some(expected) || a.index(plot_fraction(x)) != expected {
                    return Err("hover input does not target a new bar");
                }
                self.pending_hover = Some((now, expected));
                window.dispatch_event(move_mouse(point(x, bounds.center().y), None), cx);
            }
            OPEN_SETTINGS => {
                if slow.origin.y <= fast.origin.y || slow.origin.x != fast.origin.x {
                    return Err("expected stacked charts before UI-only columns edit");
                }
                self.view.update(cx, |view, cx| {
                    view.paint_probe = Some(self.painted.clone());
                    view.spread_probe = Some(self.spread.clone());
                    view.settings = true;
                    view.ws.tab_mut().columns = true;
                    view.save(cx);
                });
            }
            OPEN_COMPARISON => {
                if slow.origin.x <= fast.origin.x {
                    return Err("UI-only columns edit did not change the chart layout");
                }
                self.check_painted(desktop, [Symbol::Sber; 2])?;
                self.view.update(cx, |view, cx| {
                    view.settings = false;
                    view.edit(window, cx, |ws| {
                        ws.activate(1);
                        ws.tab_mut().spread = true;
                    });
                });
            }
            SELECT_GAZP..=CHECK_RETURN => {
                if !tab.pinned() || slow.origin.x <= fast.origin.x {
                    return Err("comparison layout or pinned context missing");
                }
                if *self.pinned.get_or_insert(b) != b {
                    return Err("selecting a different binding changed the pinned view");
                }
                let (current, next) = if (self.frame - SELECT_GAZP).is_multiple_of(2) {
                    (Symbol::Sber, Symbol::Gazp)
                } else {
                    (Symbol::Gazp, Symbol::Sber)
                };
                self.check_painted(desktop, [current, Symbol::Gazp])?;
                if self.frame < CHECK_RETURN {
                    // Both publications already exist. Stop at the later chart paint,
                    // not at the next frame callback or at GPU presentation.
                    self.selected_at = Some(Instant::now());
                    self.view.update(cx, |view, cx| {
                        view.edit(window, cx, |ws| ws.tab_mut().select(next));
                    });
                    return Ok(());
                }
                if current != Symbol::Sber || self.snapshot_times.len() != SWITCH_SAMPLES {
                    return Err("incomplete ready-snapshot profile");
                }
                self.snapshot_times.sort_unstable();
                let [median, tail, worst] = [50, 95, 99]
                    .map(|p| self.snapshot_times[(SWITCH_SAMPLES * p).div_ceil(100) - 1]);
                println!(
                    "ready_snapshot_paint: warmup={WARMUP} samples={SWITCH_SAMPLES} p50={median}us p95={tail}us p99={worst}us"
                );
                if median == 0 || tail > 250_000 {
                    return Err("ready snapshot paint time invalid or p95 above 250 ms");
                }
                // Put the linked tab last so closing its duplicate naturally returns to it.
                self.view.update(cx, |view, cx| {
                    view.edit(window, cx, |ws| {
                        ws.activate(0);
                        ws.move_tab(1);
                    });
                });
            }
            DUPLICATE_LINKED => {
                if tab.pinned() || a != b || desktop.ws.active() + 1 != desktop.ws.tabs().len() {
                    return Err("tab-close setup did not activate the last linked tab");
                }
                self.check_painted(desktop, [Symbol::Sber; 2])?;
                self.before_close = Some((
                    desktop.ws.clone(),
                    Arc::downgrade(desktop.data.publication(Symbol::Sber)),
                ));
                self.view.update(cx, |view, cx| {
                    view.edit(window, cx, |ws| ws.add(true));
                });
            }
            CLOSE_DUPLICATE => {
                self.check_painted(desktop, [Symbol::Sber; 2])?;
                let (before, _) = self.before_close.as_ref().ok_or("missing tab baseline")?;
                let mut expected = before.tab().clone();
                if tab.name == expected.name {
                    return Err("the duplicate has no distinct tab name");
                }
                expected.name.clone_from(&tab.name);
                if desktop.ws.active() != before.tabs().len()
                    || desktop.ws.tabs().split_last() != Some((&expected, before.tabs()))
                {
                    return Err("the active tab is not a new copy of the linked tab");
                }
                self.view
                    .update(cx, |view, cx| view.edit(window, cx, Workspace::close));
            }
            CHECK_CLOSE => {
                self.check_painted(desktop, [Symbol::Sber; 2])?;
                let (before, _) = self.before_close.as_ref().ok_or("missing tab baseline")?;
                if &desktop.ws != before {
                    return Err("closing the duplicate did not restore the linked workspace");
                }
                let (position, expected) = [
                    slow.center(),
                    slow.center() + point(slow.size.width / 4., px(0.)),
                ]
                .into_iter()
                .find_map(|p| {
                    let index = b.index(crate::chart::fraction(slow, p.x));
                    (b.cursor != Some(index)).then_some((p, index))
                })
                .ok_or("post-close hover input does not target a new bar")?;
                self.pending_hover = Some((now, expected));
                window.dispatch_event(move_mouse(position, None), cx);
            }
            CHECK_LINKED => {
                self.check_painted(desktop, [Symbol::Sber; 2])?;
                let seed = Symbol::Sber.identity().2;
                let points = &desktop.data.get(Symbol::Sber).series.points;
                let close = points.last().ok_or("missing SBER history")?.bar.bar.close;
                let ema =
                    [Pane::Fast, Pane::Slow].map(|pane| &PERIODS[crate::chart::studies(pane)]);
                if points.len() != 260
                    || close != 867_090
                    || seed != 1
                    || ema != [&[9, 21, 50][..], &[100, 200]]
                {
                    return Err("unexpected SBER chart profile fixture");
                }
                if self.times.len() != LOAD_FRAMES {
                    return Err("incomplete chart profile intervals");
                }
                let mut ordered = self.times.clone();
                ordered.sort_unstable();
                let p95 = ordered[(ordered.len() * 95).div_ceil(100) - 1];
                let size = window.viewport_size();
                println!(
                    "desktop smoke OK: {:?} × {:?}; linked hover/zoom/pan; settings; pinned comparison; tab duplicate/close; {} cursor frame intervals, p95={} us",
                    size.width,
                    size.height,
                    self.times.len(),
                    p95
                );
                println!(
                    "desktop local publication OK: two CandleCharts share snapshot and series; stable across pan, layout, pinned switch/return, and duplicate/close with linked hover"
                );
                println!(
                    "chart_profile={}",
                    serde_json::json!({
                        "samples_us": self.times,
                        "bars": points.len(),
                        "charts": ema.len(),
                        "close": close,
                        "symbol": Symbol::Sber.ticker(),
                        "seed": seed,
                        "fixture": desktop.data.snapshot(Symbol::Sber).binding.series,
                        "ema": ema,
                        "warmup_frames": WARMUP,
                        "visible_bars": VISIBLE_BARS,
                        "viewport_logical_px": [f32::from(size.width), f32::from(size.height)],
                        "clock": "consecutive GPUI on_next_frame callbacks with linked hover, not GPU/display timing",
                    })
                );
                self.success.set(true);
            }
            _ => return Err("unexpected GPUI smoke step"),
        }
        Ok(())
    }
}

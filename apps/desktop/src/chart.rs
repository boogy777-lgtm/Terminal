//! GPUI presentation adapter. Only maps a bounded slice of the published series to pixels.
use gpui::{
    App, Bounds, PathBuilder, Pixels, Point, TextAlign, TextRun, Window, fill, font, point, px,
    rgb, size,
};
use std::sync::Arc;
use terminal_desktop::{
    Publication, Snapshots, Symbol,
    model::{Pane, Tab, View},
};

pub const UP: u32 = 0x55c5a5;
pub const DOWN: u32 = 0xe38387;
pub const STUDIES: [u32; 5] = [0xe3b56c, 0x79aceb, 0xc499dd, 0x72bccc, 0xe4ac87];
const GRID: u32 = 0x242f3c;
const TICK: u32 = 0x91a1b5;
const LEFT: f32 = 10.;
const RIGHT: f32 = 66.;
const AXIS: f32 = 22.;

pub fn fraction(bounds: Bounds<Pixels>, x: Pixels) -> f32 {
    (f32::from(x - bounds.origin.x) - LEFT) / (f32::from(bounds.size.width) - RIGHT - LEFT).max(1.)
}

pub fn studies(pane: Pane) -> std::ops::Range<usize> {
    match pane {
        Pane::Fast => 0..3,
        Pane::Slow => 3..5,
    }
}

pub fn price(value: f64) -> String {
    format!("{:.2}", value / 10_000.)
}

pub struct CandleChart {
    view: View,
    publication: Arc<Publication>,
    pane: Pane,
    ema: bool,
    volume: bool,
    grid: bool,
    events: bool,
}

// Resolve by binding (a Symbol in this demo), not by pane or link state.
fn resolve_pair<T: Clone>(
    [fast, slow]: [Symbol; 2],
    mut resolve: impl FnMut(Symbol) -> T,
) -> [T; 2] {
    let first = resolve(fast);
    let second = if fast == slow {
        first.clone()
    } else {
        resolve(slow)
    };
    [first, second]
}

impl CandleChart {
    pub fn pair(tab: &Tab, data: &Snapshots) -> [Self; 2] {
        let panes = [Pane::Fast, Pane::Slow];
        let views = panes.map(|pane| tab.view(pane));
        let [fast, slow] = resolve_pair(views.map(|view| view.symbol), |symbol| {
            Arc::clone(data.publication(symbol))
        });
        [
            Self::new(tab, panes[0], views[0], fast),
            Self::new(tab, panes[1], views[1], slow),
        ]
    }

    fn new(tab: &Tab, pane: Pane, view: View, publication: Arc<Publication>) -> Self {
        Self {
            view,
            publication,
            pane,
            ema: tab.ema,
            volume: tab.volume && pane == Pane::Slow,
            grid: tab.grid,
            events: tab.events && pane == Pane::Fast,
        }
    }

    pub fn publication(&self) -> &Arc<Publication> {
        &self.publication
    }

    pub fn view(&self) -> View {
        self.view
    }

    pub fn pane(&self) -> Pane {
        self.pane
    }

    pub fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) -> bool {
        let w = f32::from(bounds.size.width) - RIGHT - LEFT;
        let h = f32::from(bounds.size.height) - AXIS;
        if w < 40. || h < 36. {
            return false;
        }
        let mut brush = Brush {
            origin: bounds.origin,
            window,
            cx,
        };
        let range = self.view.range();
        let daily = self.publication.reviewed();
        let points = &daily.series.points[range.clone()];
        let step = w / points.len() as f32;
        let x = |slot: usize| LEFT + (slot as f32 + 0.5) * step;
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        let mut volume = 1;
        let slots = if self.ema { studies(self.pane) } else { 0..0 };
        for sample in points {
            let bar = &sample.bar.bar;
            low = low.min(bar.low as f64);
            high = high.max(bar.high as f64);
            volume = volume.max(bar.volume);
            for value in sample.ema[slots.clone()].iter().flatten() {
                low = low.min(*value);
                high = high.max(*value);
            }
        }
        let vh = if self.volume { (h * 0.21).min(92.) } else { 0. };
        let ph = h - vh;
        let padding = (high - low).max(1.) * 0.11;
        low -= padding;
        high += padding;
        let y = |value: f64| ph * ((high - value) / (high - low)) as f32;
        let index = self.view.cursor.unwrap_or(range.end - 1);
        let selected = index - range.start;
        let selected_bar = &points[selected].bar.bar;
        let cy = y(selected_bar.close as f64);
        let label_y = cy.clamp(9., ph - 9.);
        let date_x = (x(selected) - 36.).clamp(0., (LEFT + w - 74.).max(0.));
        let levels = (ph / 43.).clamp(2., 8.) as usize;
        for i in 0..levels {
            let ratio = (i as f32 + 0.5) / levels as f32;
            let tick = high - (high - low) * f64::from(ratio);
            if self.grid {
                brush.rect(LEFT, ph * ratio, w, 1., GRID);
            }
            if (ph * ratio - label_y).abs() >= 17. {
                brush.text(LEFT + w + 8., ph * ratio - 7., price(tick), TICK);
            }
        }
        let dates = ((w / 138.) as usize).clamp(2, 10);
        for i in 0..dates {
            let slot = i * (points.len() - 1) / (dates - 1);
            let date = &points[slot].bar.bar.date;
            if self.grid {
                brush.rect(x(slot), 0., 1., h, GRID);
            }
            let left = (x(slot) - 16.).clamp(LEFT, LEFT + w - 35.);
            if self.view.cursor.is_none() || left + 36. < date_x || left > date_x + 78. {
                brush.text(
                    left,
                    h + 4.,
                    format!("{}.{}", &date[8..], &date[5..7]),
                    TICK,
                );
            }
        }
        brush.rect(LEFT, h, w, 1., GRID);
        if self.volume {
            brush.rect(LEFT, ph, w, 1., GRID);
        }
        let body = (step * 0.66).clamp(1., 28.);
        for (slot, sample) in points.iter().enumerate() {
            let b = &sample.bar.bar;
            let (color, dim) = if b.close >= b.open {
                (UP, 0x235049)
            } else {
                (DOWN, 0x58363f)
            };
            let center = x(slot);
            let open = y(b.open as f64);
            let close = y(b.close as f64);
            let top = y(b.high as f64);
            brush.rect(
                center - 0.5,
                top,
                1.,
                (y(b.low as f64) - top).max(1.),
                color,
            );
            brush.rect(
                center - body / 2.,
                open.min(close),
                body,
                (close - open).abs().max(1.),
                color,
            );
            if self.volume {
                let height = (vh - 3.) * b.volume as f32 / volume as f32;
                brush.rect(center - body / 2., h - height, body, height, dim);
            }
        }
        for study in slots {
            let mut line = PathBuilder::stroke(px(1.4));
            let mut connected = false;
            let mut segments = 0;
            for (slot, sample) in points.iter().enumerate() {
                if let Some(value) = sample.ema[study] {
                    let p = brush.at(x(slot), y(value));
                    if connected {
                        line.line_to(p);
                        segments += 1;
                    } else {
                        line.move_to(p);
                    }
                    connected = true;
                } else {
                    connected = false;
                }
            }
            if segments > 0
                && let Ok(path) = line.build()
            {
                brush.window.paint_path(path, rgb(STUDIES[study]));
            }
        }
        if self.events
            && let Some(brief) = &daily.brief
        {
            for event in &brief.events {
                if range.contains(&event.index) {
                    let slot = event.index - range.start;
                    let top = y(points[slot].bar.bar.high as f64);
                    brush.rect(x(slot) - 2., (top - 8.).max(0.), 4., 4., STUDIES[0]);
                }
            }
        }
        if self.view.cursor.is_some() {
            brush.rect(x(selected), 0., 1., h, 0x95abbd);
            brush.rect(date_x, h + 1., 74., AXIS, 0x33465a);
            brush.text(date_x + 5., h + 4., selected_bar.date.clone(), 0xffffff);
        }
        let tag = if selected_bar.close >= selected_bar.open {
            UP
        } else {
            DOWN
        };
        brush.rect(
            LEFT,
            cy,
            w,
            1.,
            if self.view.cursor.is_some() {
                0x95abbd
            } else {
                0x435769
            },
        );
        brush.rect(LEFT + w + 1., label_y - 9., RIGHT - 4., 18., tag);
        brush.text(
            LEFT + w + 8.,
            label_y - 7.,
            price(selected_bar.close as f64),
            0x101821,
        );
        true
    }
}

struct Brush<'a> {
    origin: Point<Pixels>,
    window: &'a mut Window,
    cx: &'a mut App,
}

impl Brush<'_> {
    fn at(&self, x: f32, y: f32) -> Point<Pixels> {
        self.origin + point(px(x), px(y))
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        let bounds = Bounds::new(
            self.at(x.round(), y.round()),
            size(px(w.round()), px(h.round())),
        );
        self.window.paint_quad(fill(bounds, rgb(color)));
    }

    fn text(&mut self, x: f32, y: f32, label: String, color: u32) {
        let run = TextRun {
            len: label.len(),
            font: font("Consolas"),
            color: rgb(color).into(),
            ..Default::default()
        };
        let line = self
            .window
            .text_system()
            .shape_line(label.into(), px(11.5), &[run], None);
        if let Err(error) = line.paint(
            self.at(x, y),
            px(14.),
            TextAlign::Left,
            None,
            self.window,
            self.cx,
        ) {
            eprintln!("Chart label: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Symbol, resolve_pair};

    #[test]
    fn chart_pair_resolves_each_binding_once() {
        use Symbol::{Gazp, Sber};

        for (requested, expected_reads) in [
            ([Sber, Sber], &[Sber][..]),
            ([Sber, Gazp], &[Sber, Gazp][..]),
            ([Gazp, Gazp], &[Gazp][..]),
        ] {
            let mut reads = Vec::new();
            let result = resolve_pair(requested, |symbol| {
                reads.push(symbol);
                symbol
            });
            assert_eq!(result, requested);
            assert_eq!(reads, expected_reads);
        }
    }
}

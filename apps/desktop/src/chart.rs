//! GPUI presentation adapter for the visible part of an immutable publication.
use gpui::{Bounds, Corners, Pixels, RenderImage, Window, point, px, size};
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

/// `bounds` is the actual plot area, not the surrounding canvas.
pub fn fraction(bounds: Bounds<Pixels>, x: Pixels) -> f32 {
    f32::from(x - bounds.origin.x) / f32::from(bounds.size.width).max(1.)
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

#[derive(Clone)]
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

/// One live image per pane. GPUI defers eviction of an image still used by a frame.
#[derive(Default)]
pub struct Cache(Option<Cached>);

struct Cached {
    chart: CandleChart,
    size: gpui::Size<Pixels>,
    scale: u32,
    image: Arc<RenderImage>,
    left: f32,
    width: f32,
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

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.publication, &other.publication)
            && self.view == other.view
            && self.pane == other.pane
            && self.ema == other.ema
            && self.volume == other.volume
            && self.grid == other.grid
            && self.events == other.events
    }

    fn render(&self, bounds: Bounds<Pixels>, scale: f32) -> Result<Cached, String> {
        let width = (f32::from(bounds.size.width) * scale).round() as u32;
        let height = (f32::from(bounds.size.height) * scale).round() as u32;
        let range = self.view.range();
        let daily = self.publication.reviewed();
        let points = &daily.series.points[range.clone()];
        let overlays: Vec<_> = if self.ema {
            studies(self.pane).map(|i| (i, STUDIES[i])).collect()
        } else {
            Vec::new()
        };
        let view = terminal_chart::View {
            width,
            height,
            density: scale,
            background: 0x141b25,
            text: TICK,
            grid: self.grid.then_some(GRID),
            up: UP,
            down: DOWN,
            cursor: 0x95abbd,
            selected: self
                .view
                .cursor
                .and_then(|i| i.checked_sub(range.start))
                .filter(|&i| i < points.len()),
            volume: self.volume,
            overlays: &overlays,
            levels: None,
        };
        let samples = points
            .iter()
            .enumerate()
            .map(|(slot, sample)| terminal_chart::Sample {
                ema: &sample.ema,
                event: self.events
                    && daily.brief.as_ref().is_some_and(|brief| {
                        brief
                            .events
                            .iter()
                            .any(|event| event.index == range.start + slot)
                    }),
                ..terminal_chart::Sample::from(&sample.bar)
            });
        let mut frame = terminal_chart::render(&view, samples).map_err(|e| e.to_string())?;
        // GPUI's RenderImage stores BGRA; the shared renderer returns opaque RGBA.
        for pixel in frame.rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let image = image::RgbaImage::from_raw(width, height, frame.rgba)
            .ok_or("FerroChart returned an invalid image size")?;
        Ok(Cached {
            chart: self.clone(),
            size: bounds.size,
            scale: scale.to_bits(),
            image: Arc::new(RenderImage::new([image::Frame::new(image)])),
            left: frame.left,
            width: frame.width,
        })
    }

    /// Paint and return the actual logical plot bounds for hit testing.
    pub fn paint(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cache: &mut Cache,
    ) -> Result<Option<Bounds<Pixels>>, String> {
        let scale = window.scale_factor();
        if f32::from(bounds.size.width) < 116. || f32::from(bounds.size.height) < 58. {
            return Ok(None);
        }
        if !scale.is_finite() || scale <= 0. {
            return Err("Invalid window scale factor".into());
        }
        let changed = cache.0.as_ref().is_none_or(|old| {
            !self.matches(&old.chart) || old.size != bounds.size || old.scale != scale.to_bits()
        });
        let replacement = if changed {
            Some(self.render(bounds, scale)?)
        } else {
            None
        };
        let rendered = replacement
            .as_ref()
            .or(cache.0.as_ref())
            .expect("chart cache");
        window
            .paint_image(
                bounds,
                bounds,
                Corners::default(),
                Arc::clone(&rendered.image),
                0,
                false,
            )
            .map_err(|error| format!("GPUI chart image: {error}"))?;
        let plot = Bounds::new(
            bounds.origin + point(px(rendered.left / scale), px(0.)),
            size(px(rendered.width / scale), bounds.size.height),
        );
        if let Some(replacement) = replacement
            && let Some(old) = cache.0.replace(replacement)
        {
            window
                .drop_image(old.image)
                .map_err(|error| format!("GPUI chart image eviction: {error}"))?;
        }
        Ok(Some(plot))
    }
}

#[cfg(test)]
mod tests {
    use super::{Symbol, fraction, resolve_pair};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn plot_fraction_uses_content_bounds() {
        let plot = Bounds::new(point(px(140.), px(20.)), size(px(400.), px(200.)));
        assert_eq!(fraction(plot, px(140.)), 0.);
        assert_eq!(fraction(plot, px(340.)), 0.5);
        assert_eq!(fraction(plot, px(540.)), 1.);
    }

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

//! FerroChart on original, Moscow-labelled bars. Rendering gets a viewport;
//! studies use the full reviewed series once and retain causal, unshifted columns.
#[cfg(feature = "raster")]
use ferrochart_core::{
    appearance::GridLines,
    geom::{Css, PointCss, SizeCss},
    interaction::{InputEvent, Modifiers, PointerKind},
    render::Renderer,
    theme::Theme,
    time_scale::FixedOffset,
};
use ferrochart_core::{
    chart::{BandOptions, Marker, SeriesOptions},
    data::{DataChange, OhlcColumns, SeriesId, ValueColumns},
    frame::SeriesKind,
    geom::Rgba,
    plugin::{Indicator, IndicatorInput, IndicatorOutputs, OutputKind, OutputSpec, Placement},
    Chart, ChartOptions,
};
use ferrochart_indicators::{named, Builtin};
#[cfg(feature = "raster")]
use ferrochart_render_cpu::CpuRenderer;
use terminal_domain::multiscale::{TimedBar, MAX_INPUT_BARS, MAX_PERIOD, MAX_PERIODS};

pub use ferrochart_indicators::named::NAMES;
pub const ALGORITHM: &str = "ferrochart-indicators/0.8.0";
#[cfg(test)]
mod tests;
const MOSCOW_MS: i64 = 3 * 3_600_000;
const SCALE: f64 = 10_000.;

pub struct Sample<'a> {
    pub date: &'a str,
    pub minute: i32,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: i64,
    pub ema: &'a [Option<f64>],
    pub event: bool,
}

impl<'a> From<&'a TimedBar> for Sample<'a> {
    fn from(row: &'a TimedBar) -> Self {
        let b = &row.bar;
        Self {
            date: &b.date,
            minute: row.minute,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
            ema: &[],
            event: false,
        }
    }
}

/// Physical pixels; colours are 0xRRGGBB. All indices are local to the slice.
#[cfg(feature = "raster")]
pub struct View<'a> {
    pub width: u32,
    pub height: u32,
    pub density: f32,
    pub background: u32,
    pub text: u32,
    pub grid: Option<u32>,
    pub up: u32,
    pub down: u32,
    pub cursor: u32,
    pub selected: Option<usize>,
    pub volume: bool,
    pub overlays: &'a [(usize, u32)],
    pub levels: Option<(i64, i64)>,
}

#[cfg(feature = "raster")]
pub struct Frame {
    /// Opaque, tightly packed RGBA8.
    pub rgba: Vec<u8>,
    pub left: f32,
    pub width: f32,
}

// Keep the price conversion and time index identical in the two paths.
fn candles<'a>(
    chart: &mut Chart,
    points: impl ExactSizeIterator<Item = Sample<'a>>,
    overlays: &[(usize, u32)],
    levels: Option<(i64, i64)>,
) -> Result<SeriesId, Box<dyn std::error::Error>> {
    let n = points.len();
    if !(1..=MAX_INPUT_BARS).contains(&n) || overlays.len() > MAX_PERIODS {
        return Err("invalid candle or overlay count".into());
    }
    let mut bars = OhlcColumns {
        time: Vec::with_capacity(n),
        open: Vec::with_capacity(n),
        high: Vec::with_capacity(n),
        low: Vec::with_capacity(n),
        close: Vec::with_capacity(n),
        volume: None,
    };
    let mut volumes = Vec::with_capacity(n);
    let mut markers = Vec::new();
    let mut lines: Vec<_> = overlays.iter().map(|_| Vec::with_capacity(n)).collect();
    for p in points {
        if !(0..1440).contains(&p.minute)
            || p.low <= 0
            || p.volume < 0
            || p.high.max(p.volume) > 1 << 53
            || p.low > p.open.min(p.close)
            || p.high < p.open.max(p.close)
        {
            return Err("invalid or imprecise OHLCV".into());
        }
        let time = terminal_domain::date_label_unix_seconds(p.date)? * 1000
            + i64::from(p.minute) * 60_000
            - MOSCOW_MS;
        bars.time.push(time);
        bars.open.push(p.open as f64 / SCALE);
        bars.high.push(p.high as f64 / SCALE);
        bars.low.push(p.low as f64 / SCALE);
        bars.close.push(p.close as f64 / SCALE);
        volumes.push(p.volume as f64);
        if p.event {
            markers.push(Marker {
                time,
                ..Default::default()
            });
        }
        for (&(slot, _), line) in overlays.iter().zip(&mut lines) {
            // Sparse times would interpolate. Explicit NaN breaks the line.
            let value = p.ema.get(slot).ok_or("unknown EMA slot")?;
            line.push(
                value
                    .filter(|v| v.is_finite())
                    .map_or(f64::NAN, |v| v / SCALE),
            );
        }
    }
    bars.volume = Some(volumes);
    let pane = chart.main_pane();
    let id = chart.add_series(pane, SeriesKind::Candlestick, SeriesOptions::default())?;
    let times = (!overlays.is_empty() || levels.is_some()).then(|| bars.time.clone());
    chart.set_data(id, bars)?;
    if !markers.is_empty() {
        chart.set_markers(id, markers)?;
    }
    if let Some(time) = times {
        let mut line = |value, color| {
            let line = chart.add_series(
                pane,
                SeriesKind::Line,
                SeriesOptions {
                    color,
                    last_value_visible: false,
                    price_line_visible: false,
                    ..Default::default()
                },
            )?;
            chart.set_data(
                line,
                ValueColumns {
                    time: time.clone(),
                    value,
                    color: None,
                },
            )?;
            Ok::<_, ferrochart_core::Error>(line)
        };
        for (&(_, color), values) in overlays.iter().zip(lines) {
            line(values, Some(Rgba::hex(color)))?;
        }
        if let Some((upper, lower)) = levels {
            let mut edge = |price: i64| {
                let mut values = vec![f64::NAN; n];
                values[n.saturating_sub(21)..].fill(price as f64 / SCALE);
                line(values, None)
            };
            let (top, bottom) = (edge(upper)?, edge(lower)?);
            chart.add_band(top, bottom, BandOptions::default())?;
        }
    }
    Ok(id)
}

pub struct Study {
    pub title: String,
    pub warmup: usize,
    pub outputs: Vec<Output>,
}

pub struct Output {
    pub name: &'static str,
    /// Presentation metadata only, never move the observation to a different instant.
    pub shift: i32,
    pub values: Vec<Option<f64>>,
}

pub const MAX_STEPS: usize = 8;
pub const MAX_STUDY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    /// None only at the root; otherwise an exact name from the preceding output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub period: Option<u32>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    algorithm: String,
    steps: Vec<terminal_input::Object<Step>>,
}

/// Decode and validate the same candle study document used by the CLI and Android.
pub fn decode_study(bytes: &[u8]) -> Result<Vec<Step>, Box<dyn std::error::Error>> {
    if bytes.len() > MAX_STUDY_BYTES {
        return Err("study exceeds 64 KiB".into());
    }
    use terminal_input::Object;

    let Object(definition) = serde_json::from_slice::<Object<Definition>>(bytes)?;
    if definition.algorithm != ALGORITHM {
        return Err("unsupported study algorithm".into());
    }
    let steps: Vec<_> = definition
        .steps
        .into_iter()
        .map(|Object(step)| step)
        .collect();
    prepare(&steps, StudySource::Candles)?;
    Ok(steps)
}

/// Encode only complete, valid studies in the versioned document contract.
pub fn encode_study(steps: &[Step]) -> Result<String, Box<dyn std::error::Error>> {
    prepare(steps, StudySource::Candles)?;
    #[derive(serde::Serialize)]
    struct Document<'a> {
        algorithm: &'static str,
        steps: &'a [Step],
    }
    let document = serde_json::to_string(&Document {
        algorithm: ALGORITHM,
        steps,
    })?;
    if document.len() > MAX_STUDY_BYTES {
        return Err("study exceeds 64 KiB".into());
    }
    Ok(document)
}

/// Line numbers are UI metadata; the saved input remains the exact output name.
pub fn study_input_lines(steps: &[Step]) -> Result<Vec<Option<u32>>, Box<dyn std::error::Error>> {
    let prepared = prepare(steps, StudySource::Candles)?;
    let mut lines = vec![None; steps.len()];
    for (index, item) in prepared
        .iter()
        .enumerate()
        .take(steps.len().saturating_sub(1))
    {
        if item.block.outputs().len() > 1 {
            lines[index + 1] = item.next.map(|line| line as u32 + 1);
        }
    }
    Ok(lines)
}

// Use the upstream parameter reader for both discovery and construction.
// The convenience by_name() silently ignores parameters not used by a study.
fn block(name: &str, period: Option<u32>) -> Result<(Builtin, bool), Box<dyn std::error::Error>> {
    if !NAMES.contains(&name) || period.is_some_and(|p| !(1..=MAX_PERIOD as u32).contains(&p)) {
        return Err("unknown indicator or invalid period".into());
    }
    let accepts_period = std::cell::Cell::new(false);
    let indicator = named::build(name, |key| match key {
        "n" => {
            accepts_period.set(true);
            period.map_or(named::Value::Missing, |p| f64::from(p).into())
        }
        "utcOffsetMs" => (MOSCOW_MS as f64).into(),
        _ => named::Value::Missing,
    })?;
    if period.is_some() && !accepts_period.get() {
        return Err(format!("{name} has no n parameter").into());
    }
    Ok((indicator, accepts_period.get()))
}

pub struct Choice {
    pub name: &'static str,
    pub accepts_period: bool,
    pub needs_volume: bool,
}

pub fn catalogue() -> impl Iterator<Item = Choice> {
    NAMES.into_iter().map(|name| {
        let (indicator, accepts_period) = block(name, None).expect("pinned catalogue defaults");
        Choice {
            name,
            accepts_period,
            needs_volume: indicator.needs_volume(),
        }
    })
}

// A Line store interpolates missing source bars using the *next* observation.
// Points preserve gaps in every intermediate column. Delegate all calculations
// to the original indicator; omit purely visual fills.
struct Observations {
    block: Builtin,
    outputs: Vec<OutputSpec>,
}

impl Indicator for Observations {
    fn name(&self) -> &str {
        self.block.name()
    }
    fn outputs(&self) -> &[OutputSpec] {
        &self.outputs
    }
    fn default_placement(&self) -> Placement {
        Placement::Overlay
    }
    fn warmup(&self) -> usize {
        self.block.warmup()
    }
    fn needs_volume(&self) -> bool {
        self.block.needs_volume()
    }
    fn update(
        &mut self,
        input: &IndicatorInput<'_>,
        change: DataChange,
        out: &mut IndicatorOutputs,
    ) {
        self.block.update(input, change, out);
    }
}

enum StudySource {
    Candles,
    Counts,
}

struct Prepared {
    block: Builtin,
    next: Option<usize>,
}

// Derived Points contain neither source OHLC bars nor volume: FerroChart's
// value-series view supplies the same scalar as O/H/L/C for the next block.
fn prepare(
    steps: &[Step],
    source: StudySource,
) -> Result<Vec<Prepared>, Box<dyn std::error::Error>> {
    if !(1..=MAX_STEPS).contains(&steps.len()) || steps[0].input.is_some() {
        return Err("expected 1..8 steps starting with the source series".into());
    }
    steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let (block, _) = block(&step.name, step.period)?;
            if block.needs_volume() && (i > 0 || matches!(source, StudySource::Counts)) {
                return Err("the indicator needs volume".into());
            }
            let outputs = block.outputs();
            if outputs.is_empty() {
                return Err("the indicator has no outputs".into());
            }
            let next = steps
                .get(i + 1)
                .map(|next| {
                    let input = next
                        .input
                        .as_deref()
                        .ok_or("select an output of the previous step")?;
                    outputs
                        .iter()
                        .position(|output| output.name == input)
                        .ok_or("unknown indicator output")
                })
                .transpose()?;
            Ok(Prepared { block, next })
        })
        .collect()
}

/// Validate a chain against the same scalar, volume-free source as `study_counts`.
/// No samples are computed or required.
pub fn validate_count_steps(steps: &[Step]) -> Result<(), Box<dyn std::error::Error>> {
    prepare(steps, StudySource::Counts).map(|_| ())
}

/// One FerroChart instance owns all intermediates. Each step reads the named
/// level-zero output, never a plot bucket, visual shift or interpolated overlay.
pub fn study<'a>(
    steps: &[Step],
    points: impl ExactSizeIterator<Item = Sample<'a>>,
) -> Result<Study, Box<dyn std::error::Error>> {
    let mut chart = Chart::new(ChartOptions::default());
    let count = points.len();
    let source = candles(&mut chart, points, &[], None)?;
    evaluate(chart, source, count, prepare(steps, StudySource::Candles)?)
}

/// One contiguous run of signed counts, UTC seconds. A scalar series
/// has no volume. Never convert exchange counters through a rounded f64.
pub fn study_counts(
    steps: &[Step],
    samples: impl ExactSizeIterator<Item = (i64, i64)>,
) -> Result<Study, Box<dyn std::error::Error>> {
    let count = samples.len();
    if !(1..=MAX_INPUT_BARS).contains(&count) {
        return Err("invalid count series length".into());
    }
    let mut time = Vec::with_capacity(count);
    let mut value = Vec::with_capacity(count);
    for (t, x) in samples {
        let t = t
            .checked_mul(1000)
            .ok_or("timestamp outside UTC millisecond range")?;
        if time.last().is_some_and(|&prev| prev >= t) || x.unsigned_abs() > 1 << 53 {
            return Err("unordered or imprecise count series".into());
        }
        time.push(t);
        value.push(x as f64);
    }
    let mut chart = Chart::new(ChartOptions::default());
    let source = chart.add_series(
        chart.main_pane(),
        SeriesKind::Points,
        SeriesOptions::default(),
    )?;
    chart.set_data(
        source,
        ValueColumns {
            time,
            value,
            color: None,
        },
    )?;
    evaluate(chart, source, count, prepare(steps, StudySource::Counts)?)
}

fn evaluate(
    mut chart: Chart,
    mut source: SeriesId,
    count: usize,
    prepared: Vec<Prepared>,
) -> Result<Study, Box<dyn std::error::Error>> {
    let mut title = String::new();
    let mut warmup = 0;
    let mut outputs = Vec::new();
    for Prepared {
        block: indicator,
        next,
    } in prepared
    {
        title.push_str(indicator.name());
        warmup += indicator.warmup();
        let specs = indicator.outputs();
        if let Some(slot) = next {
            if specs.len() > 1 {
                title.push('.');
                title.push_str(specs[slot].name);
            }
            title.push_str(" → ");
        } else {
            outputs = specs
                .iter()
                .map(|spec| Output {
                    name: spec.name,
                    shift: spec.shift,
                    values: Vec::new(),
                })
                .collect();
        }
        let point_specs: Vec<_> = specs
            .iter()
            .map(|&spec| OutputSpec {
                kind: OutputKind::Points,
                fill_to: None,
                ..spec
            })
            .collect();
        let output_count = point_specs.len();
        let indicator = Observations {
            block: indicator,
            outputs: point_specs,
        };
        let id = chart.add_indicator(source, Box::new(indicator), Placement::Overlay)?;
        let series = chart.indicator_series(id).ok_or("missing indicator")?;
        if series.len() != output_count {
            return Err("indicator output count mismatch".into());
        }
        if let Some(slot) = next {
            source = series[slot];
            continue;
        }
        for (&series, output) in series.iter().zip(&mut outputs) {
            output.values.resize(count, None);
            let column = chart.data_view().ohlc(series, 0).ok_or("missing output")?;
            if column.is_empty() {
                continue;
            }
            // Derived stores can omit the leading/trailing gaps of their
            // source. Restore the original candle slots, never compact time.
            let first =
                usize::try_from(column.first - chart.data_view().time_index().first_index())?;
            if first > count || column.len() > count - first {
                return Err("misaligned indicator output".into());
            }
            for (i, slot) in output.values[first..first + column.len()]
                .iter_mut()
                .enumerate()
            {
                *slot = column.close.get(i).filter(|v| v.is_finite());
            }
        }
    }
    Ok(Study {
        title,
        warmup,
        outputs,
    })
}

#[cfg(feature = "raster")]
pub fn render<'a>(
    view: &View<'_>,
    points: impl ExactSizeIterator<Item = Sample<'a>>,
) -> Result<Frame, Box<dyn std::error::Error>> {
    let n = points.len();
    let d = view.density;
    if !(1..=8192).contains(&view.width)
        || !(1..=8192).contains(&view.height)
        || view.width * view.height > 4_194_304
        || !(0.5..=8.).contains(&d)
        || view.selected.is_some_and(|i| i >= n)
        || view.levels.is_some_and(|(upper, lower)| {
            !(1..=1 << 53).contains(&upper) || !(1..=upper).contains(&lower)
        })
    {
        return Err("invalid chart viewport".into());
    }
    let up = Rgba::hex(view.up);
    let down = Rgba::hex(view.down);
    let mut options = ChartOptions {
        theme: Theme {
            background: Rgba::hex(view.background),
            text: Rgba::hex(view.text),
            crosshair: Rgba::hex(view.cursor),
            grid: Rgba::hex(view.grid.unwrap_or(view.background)),
            axis_line: Rgba::hex(view.grid.unwrap_or(view.background)),
            up,
            down,
            up_wick: up,
            down_wick: down,
            volume_up: up.with_alpha(110),
            volume_down: down.with_alpha(110),
            ..Theme::default()
        },
        time_zone: Box::new(FixedOffset(MOSCOW_MS)),
        max_bar_spacing: Css(16384.),
        ..Default::default()
    };
    if view.grid.is_none() {
        options.appearance.grid = GridLines::NONE;
    }
    options.appearance.price_axis = view.width as f32 >= 132. * d;
    options.appearance.time_axis = view.height as f32 >= 60. * d;
    let mut chart = Chart::new(options);
    chart.resize(
        SizeCss {
            w: view.width as f32 / d,
            h: view.height as f32 / d,
        },
        d,
    );
    let id = candles(&mut chart, points, view.overlays, view.levels)?;
    if view.volume {
        chart.add_series(
            chart.main_pane(),
            SeriesKind::Volume,
            SeriesOptions::volume_of(id),
        )?;
    }
    chart.fit_content();
    let mut cpu = CpuRenderer::new();
    chart.build_frame(0., &cpu.measurer());
    let plot = chart.layout().plot;
    if plot.w <= 0. || plot.h <= 0. {
        return Err("chart has no drawable area".into());
    }
    if let Some(i) = view.selected {
        let close = chart
            .data_view()
            .ohlc(id, 0)
            .and_then(|b| b.close.get(i))
            .ok_or("missing close")?;
        let y = chart
            .price_to_coordinate(id, close)
            .ok_or("missing price scale")?;
        let x = plot.x + chart.time_scale().index_to_x(i as f64).0;
        chart.handle_input(InputEvent::PointerMove {
            id: 0,
            kind: PointerKind::Mouse,
            pos: PointCss { x: x / d, y: y.0 },
            mods: Modifiers::default(),
            time_ms: 0.,
        });
        chart.build_frame(0., &cpu.measurer());
    }
    cpu.render(chart.frame(), &chart.data_view())?;
    let pixels = cpu.pixmap().ok_or("empty frame")?;
    Ok(Frame {
        rgba: pixels.data().to_vec(),
        left: plot.x,
        width: plot.w,
    })
}

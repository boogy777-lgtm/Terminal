use crate::{BarV2, PointV2};
use terminal_chart::{Sample, View};

#[derive(uniffi::Record)]
pub struct ChartStyleV1 {
    pub width: u32,
    pub height: u32,
    pub density: f32,
    pub background: u32,
    pub text: u32,
    pub grid: u32,
    pub up: u32,
    pub down: u32,
    pub cursor: u32,
    pub selected: Option<u32>,
    pub overlays: Vec<u32>,
    pub colors: Vec<u32>,
    pub upper: Option<i64>,
    pub lower: Option<i64>,
}

#[derive(uniffi::Record)]
pub struct ChartFrameV1 {
    pub rgba: Vec<u8>,
    pub left: f32,
    pub width: f32,
}

#[derive(Debug, uniffi::Error)]
pub enum ChartError {
    Invalid { reason: String },
}

impl std::fmt::Display for ChartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self::Invalid { reason } = self;
        f.write_str(reason)
    }
}

impl std::error::Error for ChartError {}

impl From<Box<dyn std::error::Error>> for ChartError {
    fn from(error: Box<dyn std::error::Error>) -> Self {
        Self::Invalid {
            reason: error.to_string(),
        }
    }
}

fn sample<'a>(bar: &'a BarV2, ema: &'a [Option<f64>]) -> Sample<'a> {
    Sample {
        date: &bar.date,
        minute: bar.minute,
        open: bar.open,
        high: bar.high,
        low: bar.low,
        close: bar.close,
        volume: bar.volume,
        ema,
        event: false,
    }
}

#[uniffi::export]
pub fn render_chart_v1(
    points: Vec<PointV2>,
    style: ChartStyleV1,
) -> Result<ChartFrameV1, ChartError> {
    if style.overlays.len() != style.colors.len()
        || style.overlays.len() > terminal_domain::multiscale::MAX_PERIODS
        || style.upper.is_some() != style.lower.is_some()
    {
        return Err(ChartError::Invalid {
            reason: "incomplete chart style".into(),
        });
    }
    let overlays: Vec<_> = style
        .overlays
        .into_iter()
        .map(|i| i as usize)
        .zip(style.colors)
        .collect();
    let frame = terminal_chart::render(
        &View {
            width: style.width,
            height: style.height,
            density: style.density,
            background: style.background,
            text: style.text,
            grid: Some(style.grid),
            up: style.up,
            down: style.down,
            cursor: style.cursor,
            selected: style.selected.map(|i| i as usize),
            volume: true,
            overlays: &overlays,
            levels: style.upper.zip(style.lower),
        },
        points.iter().map(|p| sample(&p.bar, &p.ema)),
    )?;
    Ok(ChartFrameV1 {
        rgba: frame.rgba,
        left: frame.left,
        width: frame.width,
    })
}

#[derive(uniffi::Record)]
pub struct IndicatorOutputV1 {
    pub name: String,
    pub shift: i32,
    pub values: Vec<Option<f64>>,
}

#[derive(uniffi::Record)]
pub struct IndicatorSeriesV1 {
    pub title: String,
    pub warmup: u32,
    pub outputs: Vec<IndicatorOutputV1>,
}

#[derive(uniffi::Record)]
pub struct IndicatorChoiceV1 {
    pub name: String,
    pub accepts_period: bool,
    pub needs_volume: bool,
}

#[derive(uniffi::Record)]
pub struct IndicatorStepV1 {
    pub name: String,
    pub input: Option<String>,
    pub period: Option<u32>,
}

#[derive(uniffi::Record)]
pub struct SavedIndicatorStepV1 {
    pub name: String,
    pub input: Option<String>,
    pub period: Option<u32>,
    pub input_line: Option<u32>,
}

fn chart_steps(steps: Vec<IndicatorStepV1>) -> Vec<terminal_chart::Step> {
    steps
        .into_iter()
        .map(|s| terminal_chart::Step {
            name: s.name,
            input: s.input,
            period: s.period,
        })
        .collect()
}

#[uniffi::export]
pub fn encode_indicator_study_v1(steps: Vec<IndicatorStepV1>) -> Result<String, ChartError> {
    Ok(terminal_chart::encode_study(&chart_steps(steps))?)
}

#[uniffi::export]
pub fn decode_indicator_study_v1(
    document: String,
) -> Result<Vec<SavedIndicatorStepV1>, ChartError> {
    let steps = terminal_chart::decode_study(document.as_bytes())?;
    let lines = terminal_chart::study_input_lines(&steps)?;
    Ok(steps
        .into_iter()
        .zip(lines)
        .map(|(step, input_line)| SavedIndicatorStepV1 {
            name: step.name,
            input: step.input,
            period: step.period,
            input_line,
        })
        .collect())
}

#[uniffi::export]
pub fn indicator_steps_v1() -> Vec<IndicatorChoiceV1> {
    terminal_chart::catalogue()
        .map(|choice| IndicatorChoiceV1 {
            name: choice.name.into(),
            accepts_period: choice.accepts_period,
            needs_volume: choice.needs_volume,
        })
        .collect()
}

#[uniffi::export]
pub fn indicator_series_v1(
    steps: Vec<IndicatorStepV1>,
    bars: Vec<BarV2>,
) -> Result<IndicatorSeriesV1, ChartError> {
    let steps = chart_steps(steps);
    let reading = terminal_chart::study(&steps, bars.iter().map(|bar| sample(bar, &[])))?;
    Ok(IndicatorSeriesV1 {
        title: reading.title,
        warmup: reading.warmup as u32,
        outputs: reading
            .outputs
            .into_iter()
            .map(|output| IndicatorOutputV1 {
                name: output.name.into(),
                shift: output.shift,
                values: output.values,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_indicator_document_preserves_the_selected_output() {
        let steps = vec![
            IndicatorStepV1 {
                name: "boll".into(),
                input: None,
                period: Some(20),
            },
            IndicatorStepV1 {
                name: "sma".into(),
                input: Some("mid".into()),
                period: Some(3),
            },
        ];
        let text = encode_indicator_study_v1(steps).unwrap();
        assert_eq!(
            text,
            r#"{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"boll","period":20},{"name":"sma","input":"mid","period":3}]}"#
        );
        let restored = decode_indicator_study_v1(text).unwrap();
        assert_eq!(restored[1].input.as_deref(), Some("mid"));
        assert_eq!(restored[1].input_line, Some(2));
        assert!(decode_indicator_study_v1(
            r#"{"algorithm":"future","steps":[{"name":"ema"}]}"#.into()
        )
        .is_err());
    }
}

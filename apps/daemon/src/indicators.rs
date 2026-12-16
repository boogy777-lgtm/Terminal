use crate::{
    input::{read_limited, Object},
    preset::load_history,
    Failure,
};
use clap::Args;
use serde::Serialize;
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use terminal_chart::{Sample, Step, ALGORITHM, MAX_STEPS, MAX_STUDY_BYTES, NAMES};
use terminal_domain::multiscale::Source;

#[derive(Args)]
pub(crate) struct Options {
    /// List the available indicator names.
    #[arg(long, conflicts_with_all = ["history", "source", "step", "study"])]
    list: bool,
    /// Normalized history document.
    #[arg(long)]
    history: Option<PathBuf>,
    /// Native source in the history, e.g. d1.
    #[arg(long)]
    source: Option<String>,
    /// JSON indicator step; repeat to compose up to eight steps.
    #[arg(long, conflicts_with = "study")]
    step: Vec<String>,
    /// Versioned JSON definition of an indicator chain.
    #[arg(long)]
    study: Option<PathBuf>,
}

#[derive(Serialize)]
pub(crate) struct Reading {
    name: &'static str,
    shift: i32,
    value: Option<f64>,
}

pub(crate) fn steps(input: &[String]) -> Result<Vec<Step>, Failure> {
    if !(1..=MAX_STEPS).contains(&input.len()) {
        return Err("expected 1 to 8 --step arguments".into());
    }
    input
        .iter()
        .map(|text| {
            let Object(step) = serde_json::from_str::<Object<Step>>(text)?;
            Ok(step)
        })
        .collect()
}

pub(crate) fn definition(path: &Path) -> Result<Vec<Step>, Failure> {
    let bytes = read_limited(path, MAX_STUDY_BYTES, "study exceeds 64 KiB")?;
    terminal_chart::decode_study(&bytes)
}

pub(crate) fn readings(study: &terminal_chart::Study) -> Vec<Reading> {
    study
        .outputs
        .iter()
        .map(|output| Reading {
            name: output.name,
            shift: output.shift,
            value: output.values.last().copied().flatten(),
        })
        .collect()
}

pub(crate) fn run(options: Options) -> Result<(), Failure> {
    if options.list
        || (options.history.is_none()
            && options.source.is_none()
            && options.step.is_empty()
            && options.study.is_none())
    {
        return print(&serde_json::json!({"algorithm": ALGORITHM, "indicators": NAMES}));
    }
    let path = options.history.ok_or("--history is required")?;
    let source_name = options.source.ok_or("--source is required")?;
    let steps = match options.study {
        Some(path) => definition(&path)?,
        None => steps(&options.step)?,
    };
    let source = Source::parse(&source_name)?;
    let history = load_history(&path)?;
    if history.instrument.trim().is_empty() || history.calendar != "moex" {
        return Err("history requires an instrument and moex calendar".into());
    }
    for name in history.sources.keys() {
        Source::parse(name)?;
    }
    let bars = history
        .sources
        .get(&source_name)
        .ok_or("missing source history")?;
    source.validate(bars)?;
    let last = bars.last().ok_or("empty source history")?;

    let study = terminal_chart::study(&steps, bars.iter().map(Sample::from))?;
    print(&serde_json::json!({
        "algorithm": ALGORITHM,
        "instrument": history.instrument,
        "series_ref": history.series_ref,
        "calendar": history.calendar,
        "source": source_name,
        "gap_policy": "observed_bars_only",
        "steps": steps,
        "title": study.title,
        "warmup": study.warmup,
        "bar": {"date": last.bar.date, "minute": last.minute},
        "outputs": readings(&study),
    }))
}

fn print(value: &impl Serialize) -> Result<(), Failure> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

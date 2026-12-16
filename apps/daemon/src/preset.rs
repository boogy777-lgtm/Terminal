use crate::{
    input::{read_limited, Object},
    Failure,
};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{
    collections::{btree_map::Entry, BTreeMap},
    io::Write,
    path::{Path, PathBuf},
};
use terminal_config::{resolve_documents, PackageCatalog, ResolvedInstance};
use terminal_domain::{
    multiscale::{TimedBar, MAX_INPUT_BARS},
    Bar,
};
use terminal_runtime::preset::{History, Preset};

const CONFIG_BYTES: usize = 1024 * 1024;
const MAX_CONFIG_DOCUMENTS: usize = 32;
const HISTORY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Args)]
pub(crate) struct Options {
    /// A tit/v1 configuration document; repeat to share templates and lock pins.
    #[arg(long, required = true)]
    config: Vec<PathBuf>,
    /// Declarative template package; repeat in dependency order, before its users.
    /// With packages, --config documents must contain instances only.
    #[arg(long)]
    package: Vec<PathBuf>,
    /// Exact ID of the instance to inspect or replay.
    #[arg(long)]
    instance: String,
    /// Optional JSON document containing normalized history for the selected instance.
    #[arg(long)]
    history: Option<PathBuf>,
    /// Earlier normalized history of the same series, strictly before the supplied cut.
    #[arg(long, requires = "history")]
    seed: Option<PathBuf>,
}

pub(crate) fn resolve_instance(paths: &[PathBuf], id: &str) -> Result<ResolvedInstance, Failure> {
    let mut remaining = CONFIG_BYTES;
    let documents = read_documents(paths, &mut remaining)?;
    let resolved = if paths.is_empty() {
        resolve_documents([include_str!("../../../instances/default.json")])
    } else {
        resolve_documents(documents.iter().map(String::as_str))
    }
    .map_err(|error| error.to_string())?;
    select_instance(resolved, id)
}

fn read_documents(paths: &[PathBuf], remaining: &mut usize) -> Result<Vec<String>, Failure> {
    if paths.len() > MAX_CONFIG_DOCUMENTS {
        return Err(
            format!("expected at most {MAX_CONFIG_DOCUMENTS} configuration documents").into(),
        );
    }
    let mut documents = Vec::with_capacity(paths.len());
    for path in paths {
        let bytes = read_limited(
            path,
            *remaining,
            "configuration documents exceed 1 MiB in total",
        )?;
        *remaining -= bytes.len();
        documents.push(String::from_utf8(bytes).map_err(|error| {
            format!("invalid configuration UTF-8 at {}: {error}", path.display())
        })?);
    }
    Ok(documents)
}

fn select_instance(resolved: Vec<ResolvedInstance>, id: &str) -> Result<ResolvedInstance, Failure> {
    resolved
        .into_iter()
        .find(|instance| instance.id == id)
        .ok_or_else(|| format!("unknown instance {id:?}").into())
}

pub(crate) fn run(options: Options) -> Result<(), Failure> {
    let (config, _catalog) = if options.package.is_empty() {
        (resolve_instance(&options.config, &options.instance)?, None)
    } else {
        if options.config.len() + options.package.len() > MAX_CONFIG_DOCUMENTS {
            return Err(
                format!("expected at most {MAX_CONFIG_DOCUMENTS} configuration documents").into(),
            );
        }
        let mut remaining = CONFIG_BYTES;
        let packages = read_documents(&options.package, &mut remaining)?;
        let documents = read_documents(&options.config, &mut remaining)?;
        let mut catalog = PackageCatalog::new();
        for (index, package) in packages.iter().enumerate() {
            catalog.install(&format!("package.{index}"), package)?;
        }
        let resolved = catalog.resolve(documents.iter().map(String::as_str))?;
        (select_instance(resolved, &options.instance)?, Some(catalog))
    };
    let Some(history) = options.history else {
        return print::<()>(&config, None);
    };
    let mut history = load_history(&history)?;
    if let Some(path) = options.seed {
        history = history.with_seed(load_history(&path)?)?;
    }
    let preset = Preset::new(config, &history)?;
    print(preset.config(), Some(preset.snapshot().as_ref()))
}

fn print<T: Serialize>(config: &ResolvedInstance, matrix: Option<&T>) -> Result<(), Failure> {
    #[derive(Serialize)]
    struct Output<'a, T> {
        config: &'a ResolvedInstance,
        matrix: Option<&'a T>,
    }
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &Output { config, matrix })?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NormalizedHistory {
    instrument: String,
    series_ref: Option<String>,
    calendar: String,
    sources: Vec<Object<NormalizedSource>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NormalizedSource {
    source: String,
    bars: Vec<Object<NormalizedBar>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NormalizedBar {
    date: String,
    minute: i32,
    open: i64,
    high: i64,
    low: i64,
    close: i64,
    volume: i64,
}

pub(crate) fn load_history(path: &Path) -> Result<History, Failure> {
    let bytes = read_limited(path, HISTORY_BYTES, "normalized history exceeds 16 MiB")?;
    let Object(input): Object<NormalizedHistory> = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid normalized history {}: {error}", path.display()))?;
    let mut sources = BTreeMap::new();
    for Object(source) in input.sources {
        if source.bars.len() > MAX_INPUT_BARS {
            return Err(format!(
                "source {:?}: {} bars exceeds the limit of {MAX_INPUT_BARS}",
                source.source,
                source.bars.len(),
            )
            .into());
        }
        match sources.entry(source.source) {
            Entry::Occupied(slot) => {
                return Err(format!("duplicate source {:?}", slot.key()).into())
            }
            Entry::Vacant(slot) => {
                slot.insert(
                    source
                        .bars
                        .into_iter()
                        .map(|Object(row)| TimedBar {
                            bar: Bar {
                                date: row.date,
                                open: row.open,
                                high: row.high,
                                low: row.low,
                                close: row.close,
                                volume: row.volume,
                            },
                            minute: row.minute,
                        })
                        .collect(),
                );
            }
        }
    }
    Ok(History {
        instrument: input.instrument,
        series_ref: input.series_ref,
        calendar: input.calendar,
        sources,
    })
}

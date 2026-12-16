//! Offline, explicitly supplied daily closes for one local group owner.
use crate::{input::read_limited, Failure};
use clap::{Args, Subcommand};
use serde::Serialize;
use std::{io::Write, path::PathBuf};
use terminal_domain::identity::{Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned};
use terminal_graph::{BoundIdentity, EmaFactory, Interval, SeriesBinding, Value};
use terminal_runtime::declarative::{
    registry, BoundGraph, ConfigActivated, Member, RecordedGraph, CONFIG_BYTES, MAX_EVENTS,
};
use terminal_storage::SqliteJournal;

pub(super) const BUDGET: usize = 8 * 1024 * 1024;

#[derive(Args)]
pub(crate) struct Options {
    /// Original seed document, including when reopening an existing store.
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    store: PathBuf,
    #[arg(long)]
    namespace: String,
    #[arg(long)]
    owner: String,
    #[arg(long)]
    symbol: String,
    #[arg(long)]
    series: String,
    #[arg(long)]
    calendar: String,
    /// Explicitly grant the local linear model capability.
    #[arg(long)]
    allow_linear: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Status,
    /// Record one explicitly supplied confirmed daily close (RUB, scale 4).
    Close {
        #[arg(long)]
        sequence: u64,
        #[arg(long, allow_hyphen_values = true)]
        time: i64,
        #[arg(long)]
        revision: u64,
        #[arg(long, allow_hyphen_values = true)]
        value: i64,
    },
    /// Prepare and replay a candidate without activating it.
    Preview(Candidate),
    /// Prepare, replay and activate a candidate at the current boundary.
    Activate(Candidate),
    /// Recompile and activate the previous document.
    Rollback {
        #[arg(long)]
        expected: u64,
    },
}

#[derive(Args)]
struct Candidate {
    #[arg(long)]
    expected: u64,
    #[arg(long)]
    candidate: PathBuf,
}

impl Candidate {
    fn prepare(&self, recorded: &mut RecordedGraph<'_>) -> Result<(), Failure> {
        let document = document(&self.candidate)?;
        recorded.prepare(self.expected, &document)?;
        recorded.catch_up(MAX_EVENTS)?;
        Ok(())
    }
}

#[derive(Serialize)]
struct Activation {
    previous: String,
    generation: String,
    through: Option<String>,
    plan_hash: String,
}

impl From<ConfigActivated> for Activation {
    fn from(receipt: ConfigActivated) -> Self {
        Self {
            previous: receipt.previous.to_string(),
            generation: receipt.generation.to_string(),
            through: receipt.through.map(|sequence| sequence.to_string()),
            plan_hash: receipt.plan_hash.to_string(),
        }
    }
}

#[derive(Serialize)]
struct Preparation<'a> {
    generation: String,
    plan_hash: String,
    through: Option<String>,
    warmup_events: usize,
    remaining: usize,
    allocated_bytes: usize,
    members: &'a [Member],
}

#[derive(Serialize)]
pub(super) struct Output<'a> {
    schema: &'static str,
    generation: String,
    plan_hash: String,
    through: Option<String>,
    warmup_events: usize,
    members: &'a [Member],
    values: Vec<Option<f64>>,
    activation: Option<Activation>,
    preparation: Option<Preparation<'a>>,
}

pub(super) fn document(path: &std::path::Path) -> Result<Vec<u8>, Failure> {
    read_limited(path, CONFIG_BYTES, "group configuration exceeds 64 KiB")
}

pub(crate) fn run(options: Options) -> Result<(), Failure> {
    let seed = document(&options.config)?;
    let mut series = SeriesId::stock("LOCAL", "DAILY", &options.symbol, "local.owner")?;
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB")?);
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: Label::new(&options.calendar)?,
        version: 1,
    });
    let bindings = [SeriesBinding {
        input: &options.series,
        series: &series,
        ty: EmaFactory::DEFAULT_CLOSE,
        calendar_interval: Some(Interval::Day),
        time_policy: "owner.daily.v1",
    }];
    let capabilities: &[&str] = if options.allow_linear {
        &["model.linear"]
    } else {
        &[]
    };
    let registry = registry()?;
    let initial = BoundGraph::open(
        &registry,
        BoundIdentity {
            namespace: &options.namespace,
            instance: &options.owner,
        },
        &bindings,
        capabilities,
        &seed,
        MAX_EVENTS,
        BUDGET,
    )?;
    if initial.group().is_none() {
        return Err("group command requires a group document".into());
    }
    let journal = SqliteJournal::open(&options.store)?;
    let mut recorded = RecordedGraph::open(&journal, initial)?;
    match options.command {
        Command::Status => {}
        Command::Close {
            sequence,
            time,
            revision,
            value,
        } => {
            let trigger = recorded
                .graph()?
                .trigger_id("bar")
                .ok_or("group has no bar trigger")?;
            recorded.push(trigger, sequence, time, revision, &[Value::I64(value)])?;
        }
        Command::Preview(candidate) => candidate.prepare(&mut recorded)?,
        Command::Activate(candidate) => {
            candidate.prepare(&mut recorded)?;
            recorded.activate(candidate.expected)?;
        }
        Command::Rollback { expected } => {
            recorded.prepare_rollback(expected)?;
            recorded.catch_up(MAX_EVENTS)?;
            recorded.activate(expected)?;
        }
    }

    let graph = recorded.graph()?;
    let output = output(graph)?;
    let bytes = serde_json::to_vec(&output)?;
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&bytes)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

pub(super) fn output<'a>(graph: &'a BoundGraph<'_>) -> Result<Output<'a>, Failure> {
    let group = graph.group().ok_or("active graph is not a group")?;
    let snapshot = graph.snapshot();
    let values = snapshot
        .values
        .iter()
        .map(|value| match value {
            Value::Missing => Ok(None),
            Value::F64(number) if number.is_finite() => Ok(Some(*number)),
            _ => Err("invalid group output value"),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if values.len()
        != group
            .members
            .iter()
            .map(|member| member.outputs.len())
            .sum::<usize>()
    {
        return Err("group output layout mismatch".into());
    }
    let preparation = graph
        .preparation()
        .map(|candidate| -> Result<_, Failure> {
            Ok(Preparation {
                generation: candidate.generation.to_string(),
                plan_hash: candidate.plan_hash.to_string(),
                through: candidate.through.map(|sequence| sequence.to_string()),
                warmup_events: candidate.warmup_events,
                remaining: candidate.remaining,
                allocated_bytes: candidate.allocated_bytes,
                members: &candidate.group.ok_or("candidate is not a group")?.members,
            })
        })
        .transpose()?;
    Ok(Output {
        schema: "terminal.group.result.v1",
        generation: graph.generation().to_string(),
        plan_hash: graph.plan_hash().to_string(),
        through: snapshot.context.map(|context| context.sequence.to_string()),
        warmup_events: graph.warmup_events(),
        members: &group.members,
        values,
        activation: graph.last_activation().map(Activation::from),
        preparation,
    })
}

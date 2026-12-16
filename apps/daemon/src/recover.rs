//! One-shot, store-free group recovery from an independently supplied schedule.
#[cfg(test)]
mod tests;
mod window;

use crate::{group, Failure};
use clap::Args;
use serde_json::{json, Value as Json};
use std::{collections::BTreeMap, io::Write, path::PathBuf};
use terminal_data::{
    provider::{InputStatus, ReadTransport},
    recovery::readiness::required_status,
};
use terminal_domain::identity::TimeRange;
use terminal_graph::{BoundIdentity, EmaFactory, Interval, SeriesBinding, Value};
use terminal_provider_moex::{daily_tqbr_series, DailyHistoryError, PreparedDaily};
use terminal_runtime::declarative::{registry, BoundGraph};

#[derive(Args)]
pub(crate) struct Options {
    /// Original group seed document.
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    namespace: String,
    #[arg(long)]
    owner: String,
    /// Map a group input key to an uppercase MOEX TQBR symbol.
    #[arg(long = "bind", required = true)]
    bind: Vec<String>,
    /// Independently supplied exhaustive session dates, in ascending order.
    #[arg(long, value_delimiter = ',', required = true)]
    sessions: Vec<String>,
    /// Last date in the verified prefix.
    #[arg(long)]
    cut: String,
    /// Number of prefix sessions repeated in the second read.
    #[arg(long)]
    overlap: usize,
    /// Explicitly grant the local linear model capability.
    #[arg(long)]
    allow_linear: bool,
}

pub(crate) fn run(options: Options) -> Result<(), Failure> {
    let result = execute(options, terminal_provider_moex::prepare_daily_tqbr)?;
    let degraded = result.get("status").and_then(serde_json::Value::as_str) == Some("DEGRADED");
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &result)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    if degraded {
        return Err("group recovery degraded".into());
    }
    Ok(())
}

fn execute<T: ReadTransport>(
    options: Options,
    mut prepare: impl FnMut(&str, &[&str], u32) -> Result<PreparedDaily<T>, DailyHistoryError>,
) -> Result<serde_json::Value, Failure> {
    let mut requested = BTreeMap::new();
    for binding in &options.bind {
        let (input, symbol) = binding
            .split_once('=')
            .ok_or("expected --bind input=symbol")?;
        if input.is_empty() || symbol.is_empty() || symbol.contains('=') {
            return Err("expected --bind input=symbol".into());
        }
        if requested.insert(input, symbol).is_some() {
            return Err("duplicate group input binding".into());
        }
    }
    if requested.is_empty() || requested.len() > 16 {
        return Err("recovery requires 1 to 16 input bindings".into());
    }
    if options.sessions.is_empty() || options.sessions.len() > 730 {
        return Err("recovery requires 1 to 730 sessions".into());
    }
    // PreparedDaily validates this exact schedule before issuing any request.
    let dates: Vec<_> = options.sessions.iter().map(String::as_str).collect();
    let cut = options
        .sessions
        .iter()
        .position(|date| date == &options.cut)
        .ok_or("cut must be a session")?;
    let prefix = cut + 1;
    if prefix >= dates.len() {
        return Err("cut must precede the final session".into());
    }
    if !(1..=prefix).contains(&options.overlap) {
        return Err("overlap must be within the prefix".into());
    }

    // Construct all identities and compile before any provider preparation.
    let series = requested
        .values()
        .map(|symbol| daily_tqbr_series(symbol))
        .collect::<Result<Vec<_>, _>>()?;
    let bindings = requested
        .keys()
        .zip(&series)
        .map(|(input, series)| SeriesBinding {
            input,
            series,
            ty: EmaFactory::DEFAULT_CLOSE,
            calendar_interval: Some(Interval::Day),
            time_policy: "iss.tqbr.closed.v1",
        })
        .collect::<Vec<_>>();
    let capabilities: &[&str] = if options.allow_linear {
        &["model.linear"]
    } else {
        &[]
    };
    let seed = group::document(&options.config)?;
    let registry = registry()?;
    let open = || {
        BoundGraph::open(
            &registry,
            BoundIdentity {
                namespace: &options.namespace,
                instance: &options.owner,
            },
            &bindings,
            capabilities,
            &seed,
            dates.len(),
            group::BUDGET,
        )
    };
    let mut graph = open()?;
    let group = graph.group().ok_or("recover requires a group document")?;
    let warmups: BTreeMap<_, _> = group.recovery_inputs().collect();
    if !warmups.keys().eq(requested.keys()) {
        return Err("bindings must exactly match group inputs".into());
    }
    if warmups.values().any(|warmup| *warmup > prefix) {
        return Err("verified prefix is shorter than a group input warmup".into());
    }
    let trigger = graph.trigger_id("bar").ok_or("group has no bar trigger")?;
    let sources = requested
        .iter()
        .map(|(input, symbol)| Ok((*input, warmups[*input], prepare(symbol, &dates, 3600)?)))
        .collect::<Result<Vec<_>, DailyHistoryError>>()?;
    let mut values = Vec::with_capacity(bindings.len());
    window::recover(
        &sources,
        prefix,
        options.overlap,
        |columns, slots: &[TimeRange], correction, cut| {
            // An unchanged prefix is the exact state at the earlier cut.
            // A correction invalidates it, including every recursive kernel.
            if correction.is_some_and(|at| at < slots[prefix - 1].end())
                && graph.snapshot().context.is_some()
            {
                graph = open()?;
            }
            let applied = graph.snapshot().context.map_or(0, |c| c.sequence as usize);
            if columns.len() != bindings.len()
                || columns.iter().any(|column| column.len() != slots.len())
            {
                return Err("recovery input layout mismatch".into());
            }
            for (index, slot) in slots.iter().enumerate().skip(applied) {
                values.clear();
                values.extend(columns.iter().map(|column| Value::I64(column[index])));
                graph.replay_step(trigger, u64::try_from(index + 1)?, slot.end(), 1, &values)?;
            }
            if graph.snapshot().values.contains(&Value::Missing) {
                return Err("group outputs are still warming up at this cut".into());
            }
            Ok((
                serde_json::to_value(group::output(&graph)?)?,
                output_readiness(&graph, cut)?,
            ))
        },
    )
}

fn output_readiness(graph: &BoundGraph<'_>, cut: &window::Cut<'_>) -> Result<Vec<Json>, Failure> {
    let members = &graph.group().ok_or("missing recovery group")?.members;
    let names = members
        .iter()
        .flat_map(|member| member.outputs.iter().map(|name| (&member.id, name)));
    let dependencies = graph.output_dependencies()?;
    if dependencies.len()
        != members
            .iter()
            .map(|member| member.outputs.len())
            .sum::<usize>()
    {
        return Err("recovery output layout mismatch".into());
    }
    let generation = graph.generation().to_string();
    names
        .zip(dependencies)
        .map(|((member, name), dependency)| {
            let inputs: Vec<_> = dependency
                .inputs
                .iter()
                .map(|&name| {
                    cut.inputs
                        .iter()
                        .find(|input| input.name == name)
                        .ok_or("recovery output depends on an unassessed input")
                })
                .collect::<Result<_, _>>()?;
            let reconstruction = required_status(
                inputs.iter().map(|input| (input.required, input.readiness.reconstruction)),
            );
            let current = if inputs.is_empty() {
                InputStatus::NotApplicable
            } else {
                required_status(inputs.iter().map(|input| (input.required, input.readiness.current)))
            };
            let gaps: Vec<_> = inputs
                .iter()
                .filter(|input| !input.readiness.gaps.is_empty())
                .map(|input| json!({"input": input.name, "count": input.readiness.gaps.len()}))
                .collect();
            let verified_bars = inputs
                .iter()
                .filter(|input| input.required)
                .map(|input| input.readiness.verified_bars)
                .min()
                .unwrap_or(0);
            let delay = inputs
                .first()
                .and_then(|input| input.readiness.source_delay())
                .filter(|&delay| inputs.iter().all(|input| input.readiness.source_delay() == Some(delay)));
            Ok(json!({
                "member":member, "output":name, "dependencies":dependency.inputs,
                "recovery_generation":generation, "as_of":cut.as_of.to_string(),
                "expected_as_of":cut.expected_as_of.map(|at| at.to_string()),
                "age_seconds":cut.evaluated_at.abs_diff(cut.as_of).to_string(),
                "source_delay":delay.map(|seconds| seconds.to_string()),
                "calculation_readiness":"ready_from_verified_cut",
                "current_readiness":current,
                "reconstruction_readiness":reconstruction,
                "historical_completeness":if gaps.is_empty() { "verified_scheduled_candles" } else { "partial_scheduled_candles" },
                "freshness":match current {
                    InputStatus::Ready => "fresh",
                    InputStatus::Stale => "stale",
                    _ => "unknown",
                },
                "model_suitability":"not_assessed",
                "coverage_gaps":gaps,
                "reason":match (reconstruction, current) {
                    (InputStatus::Missing, _) => Some("scheduled_candles_not_in_published_cut"),
                    (_, InputStatus::NotApplicable) => Some("historical_delivery"),
                    _ => None,
                },
                "progress":{"verified_bars":verified_bars, "required_bars":dependency.warmup_events}
            }))
        })
        .collect()
}

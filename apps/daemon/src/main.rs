mod import;
mod input;
mod positioning;
mod preset;
mod risk;

use clap::{Parser, Subcommand};
use std::{
    io::Write,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use terminal_application::{
    fixture,
    snapshot::{AnalysisQueries, Binding, Quality},
};
use terminal_runtime::{ClosedBar, Profile, Runtime, BATCH};
use terminal_runtime_api::{ReadApi, UiRoute};
use terminal_storage::SqliteJournal;

type Failure = Box<dyn std::error::Error>;

/// Replay confirmed daily candles and optionally expose one read-only snapshot on loopback.
#[derive(Parser)]
#[command(
    version,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Options {
    /// Path to a private, single-writer SQLite store.
    #[arg(long, required = true)]
    store: Option<PathBuf>,
    /// Versioned template/instance documents; the built-in profile uses SBER.
    #[arg(long)]
    config: Vec<PathBuf>,
    #[arg(long, default_value = "main")]
    instance: String,
    /// Full historical series identity including venue, board, basis and adjustment.
    /// With neither a series nor a MOEX date range, run the synthetic fixture.
    #[arg(long)]
    series: Option<String>,
    /// First Moscow day of public TQBR history (YYYY-MM-DD, inclusive).
    #[arg(long, requires = "moex_through", conflicts_with_all = ["series", "demo_tick_ms"])]
    moex_from: Option<String>,
    /// Last confirmed Moscow day (inclusive, strictly before today).
    #[arg(long, requires = "moex_from")]
    moex_through: Option<String>,
    /// Import normalized CSV from a permitted source. Prices are scaled integers.
    #[arg(long, requires = "series")]
    import: Option<PathBuf>,
    /// Write a separate historical OHLCV summary to a new JSON file.
    #[arg(long)]
    recovery_report: Option<PathBuf>,
    /// Exclude inputs up to this journal cursor from the recovery summary.
    #[arg(long, requires = "recovery_report")]
    recovery_after: Option<u64>,
    /// Serve GET /v1/snapshot using TERMINAL_READ_TOKEN; port 0 chooses a free port.
    #[arg(long)]
    serve: Option<u16>,
    /// Demonstrate continuous progression with synthetic samples only.
    #[arg(long, requires = "serve", conflicts_with = "series", value_parser = clap::value_parser!(u64).range(50..))]
    demo_tick_ms: Option<u64>,
    /// Atomically change the period set, e.g. --periods 21,50,233 --expected 1.
    #[arg(
        long,
        requires = "expected",
        conflicts_with = "rollback",
        value_delimiter = ','
    )]
    periods: Option<Vec<i32>>,
    #[arg(long, requires = "expected")]
    rollback: bool,
    #[arg(long)]
    expected: Option<u64>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect a resolved instance, optionally replaying explicit normalized history without a store.
    Preset(preset::Options),
    /// Read public, delayed MOEX participant positioning without a store.
    Positioning(positioning::Options),
    /// Evaluate a local single-contract scenario, optionally against a durable policy.
    Risk(risk::Options),
    /// Review a policy change or explicitly activate the reviewed file as local owner.
    RiskPolicy(risk::PolicyOptions),
}

fn main() -> Result<(), Failure> {
    let options = Options::parse();
    if let Some(command) = options.command {
        return match command {
            Command::Preset(options) => preset::run(options),
            Command::Positioning(options) => positioning::run(options),
            Command::Risk(options) => risk::run(options),
            Command::RiskPolicy(options) => risk::policy(options),
        };
    }
    let store = options
        .store
        .ok_or("--store is required for daemon launch")?;
    let instance = preset::resolve_instance(&options.config, &options.instance)?;
    if !instance.frames.iter().any(|frame| frame == "d1") {
        return Err("daily profile requires the d1 frame".into());
    }
    let history = options
        .moex_from
        .zip(options.moex_through)
        .map(|(from, through)| {
            terminal_provider_moex::daily_tqbr(&instance.instrument, &from, &through)
        })
        .transpose()?;
    let series = history
        .as_ref()
        .map(|h| h.series.clone())
        .or(options.series);
    let demo = series.is_none();
    let profile = Profile {
        binding: Binding {
            namespace: if demo { "demo" } else { "history" }.into(),
            instance: instance.id,
            instrument: instance.instrument,
            series: series.unwrap_or_else(|| "fixture.daily.v1:1".into()),
            timeframe: "d1".into(),
        },
        revision: instance.revision,
        periods: instance.periods,
        quality: if demo {
            Quality::Demo
        } else {
            Quality::Historical
        },
        budget: 64 * 1024 * 1024,
    };
    let journal = SqliteJournal::open(&store)?;
    let mut engine = Runtime::open(journal, profile)?;
    if let Some(history) = history {
        let mut changed = 0;
        for batch in history.bars.chunks(BATCH) {
            changed += engine.reconcile(batch, history.received_at)?;
        }
        eprintln!("MOEX ISS: {} observed daily bars, {changed} new or corrected; calendar coverage not asserted", history.bars.len());
    }
    if demo && engine.bar_count() < 260 {
        let seed = fixture::daily(1, 260)
            .into_iter()
            .enumerate()
            .skip(engine.bar_count())
            .map(|(i, b)| ClosedBar {
                bar: b.bar,
                revision: 1,
                available_at: sample_time(i),
            })
            .collect::<Vec<_>>();
        for batch in seed.chunks(BATCH) {
            engine.ingest(batch)?;
        }
    }
    if let Some(path) = options.import {
        let file = std::io::BufReader::new(std::fs::File::open(path)?);
        import::load(file, |batch| engine.ingest(batch))?;
    }
    if let Some(expected) = options.expected {
        let now = engine
            .snapshot()
            .ok_or("activate after importing data")?
            .available_at;
        if options.rollback {
            engine.rollback(expected, now)?;
        } else {
            engine.configure(
                expected,
                options.periods.ok_or("choose --periods or --rollback")?,
                now,
            )?;
        }
    }
    let snapshot = engine
        .snapshot()
        .ok_or("no history: provide --import for the selected series")?;
    let bytes = terminal_protocol::encode(&snapshot)?;
    if let Some(path) = options.recovery_report {
        let detected_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let report =
            engine.recovery_report(options.recovery_after.unwrap_or(0), detected_at.try_into()?)?;
        // The destination may alias the live SQLite database or an earlier receipt.
        let mut output = std::fs::File::create_new(path)?;
        output.write_all(&report)?;
        output.sync_all()?;
    }
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&bytes)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    drop(stdout);
    if let Some(port) = options.serve {
        let page_size = terminal_protocol::alerts::LIMIT + 1;
        let (alerts, page) = tokio::sync::watch::channel(engine.pending_alerts(page_size)?);
        let read_token = std::env::var("TERMINAL_READ_TOKEN").map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid TERMINAL_READ_TOKEN",
            )
        })?;
        let mut api = ReadApi::new(read_token.clone(), engine.reader())?.with_alerts(page);
        let vars = [
            "TERMINAL_UI_RUNTIME",
            "TERMINAL_UI_CLIENTS",
            "TERMINAL_UI_OPEN_TOKEN",
        ]
        .map(std::env::var_os);
        match vars {
            [None, None, None] => {}
            [Some(runtime), Some(clients), Some(sender)] => {
                let invalid = || {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "invalid UI route configuration",
                    )
                };
                let runtime = runtime.into_string().map_err(|_| invalid())?;
                let clients = clients.into_string().map_err(|_| invalid())?;
                let sender = sender.into_string().map_err(|_| invalid())?;
                api = api.with_ui(UiRoute::new(runtime, &clients, sender, &read_token)?);
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "incomplete UI route configuration",
                )
                .into())
            }
        }
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        executor.block_on(async move {
            let serve = api.serve(port);
            tokio::pin!(serve);
            let mut ticks = options.demo_tick_ms.map(|ms| tokio::time::interval(Duration::from_millis(ms)));
            if let Some(timer) = &mut ticks {
                timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                timer.tick().await;
            }
            let mut index = engine.bar_count();
            let mut samples = if ticks.is_some() {
                fixture::daily(1, terminal_domain::multiscale::MAX_INPUT_BARS)
            } else { Vec::new() }.into_iter().skip(index);
            loop {
                tokio::select! {
                    result = &mut serve => break result?,
                    result = tokio::signal::ctrl_c() => break result?,
                    _ = async { if let Some(t) = &mut ticks { t.tick().await; } }, if ticks.is_some() => {
                        if let Some(input) = samples.next() {
                            let next = ClosedBar { bar: input.bar, revision: 1, available_at: sample_time(index) };
                            let detected_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
                            engine.ingest_observed(&next, detected_at.try_into()?)?;
                            // No await between the two publications on this single-threaded executor.
                            alerts.send_replace(engine.pending_alerts(page_size)?);
                            index += 1;
                        } else {
                            ticks = None;
                            eprintln!("Synthetic input exhausted. Serving the last complete snapshot.");
                        }
                    }
                }
            }
            Ok::<_, Failure>(())
        })?;
    }
    Ok(())
}

fn sample_time(index: usize) -> i64 {
    // 2024-01-02T00:00:00Z is the first availability boundary, not wall time.
    1_704_153_600 + index as i64 * 86_400
}

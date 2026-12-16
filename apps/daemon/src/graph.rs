use crate::{input::read_limited, Failure};
use clap::Args;
use std::{io::Write, path::PathBuf};
use terminal_runtime::declarative::{replay, CONFIG_BYTES, EVENTS_BYTES};

#[derive(Args)]
pub(crate) struct Options {
    /// Versioned graph configuration document.
    #[arg(long)]
    config: PathBuf,
    /// Optional JSON array of replay events.
    #[arg(long)]
    events: Option<PathBuf>,
}

pub(crate) fn run(options: Options) -> Result<(), Failure> {
    let config = read_limited(
        &options.config,
        CONFIG_BYTES,
        "graph configuration exceeds 64 KiB",
    )?;
    let events = match options.events {
        Some(path) => read_limited(&path, EVENTS_BYTES, "graph events exceed 1 MiB")?,
        None => b"[]".to_vec(),
    };
    let result = replay(&config, &events)?;
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&result)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

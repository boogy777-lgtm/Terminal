#[cfg(feature = "gui")]
mod chart;
#[cfg(any(feature = "gui", test))]
mod chat;
#[cfg(feature = "gui")]
mod ui;

use std::path::Path;
use terminal_desktop::{BARS, PERIODS, Snapshots, Symbol, profile, workspace};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    if let Some(
        flag @ ("--export-workspace" | "--export-default-workspace" | "--import-workspace"),
    ) = command.as_deref().and_then(|arg| arg.to_str())
    {
        let path = args.next().ok_or("Expected a workspace file path")?;
        if args.next().is_some() {
            return Err("Expected exactly one workspace file path".into());
        }
        let path = Path::new(&path);
        return match flag {
            "--export-workspace" => workspace::export_profile(&profile::default_dir()?, path),
            "--export-default-workspace" => workspace::export_default(path),
            _ => workspace::import_profile(&profile::default_dir()?, path),
        };
    }
    if command.as_deref() == Some("--snapshot".as_ref()) && args.next().is_none() {
        let data = Snapshots::demo()?;
        let daily = data.get(Symbol::Sber);
        let snapshot = data.snapshot(Symbol::Sber);
        let point = daily.series.points.last().unwrap();
        let brief = daily.brief.as_ref().unwrap();
        println!(
            "{}",
            serde_json::json!({
                "source": "fixture.daily", "seed": 1, "count": BARS,
                "timeframe": daily.series.timeframe, "periods": PERIODS,
                "date": snapshot.as_of, "close": snapshot.close, "ema": point.ema,
                "atr": snapshot.atr, "rsi": snapshot.rsi, "quality": format!("{:?}", snapshot.quality),
                "seq": snapshot.seq, "config_revision": snapshot.config_revision,
                "available_at": snapshot.available_at, "series": snapshot.binding.series,
                "change_pct": point.change_pct, "bias": format!("{:?}", brief.bias),
                "upper": brief.upper, "lower": brief.lower, "events": brief.events.len()
            })
        );
        return Ok(());
    }

    #[cfg(feature = "gui")]
    match command.as_deref().and_then(|v| v.to_str()) {
        None if command.is_none() => return ui::run(Snapshots::demo()?, false),
        Some("--smoke") if args.next().is_none() => return ui::run(Snapshots::demo()?, true),
        Some("--dsh-chat") => match (args.next(), args.next()) {
            (None, None) => return ui::chat::run(false),
            (Some(flag), None) if flag == "--smoke" => return ui::chat::run(true),
            _ => {}
        },
        Some("--remote") => {
            use ui::remote::{Mode, run};
            match (args.next(), args.next()) {
                (None, None) => return run(Mode::Live),
                (Some(flag), None) if flag == "--smoke" => return run(Mode::SnapshotSmoke),
                (Some(flag), None) if flag == "--smoke-ui" => return run(Mode::UiSmoke),
                _ => {}
            }
        }
        _ => {}
    }
    Err(concat!(
        "Usage: terminal-desktop [--snapshot | --smoke | --dsh-chat [--smoke] | --remote [--smoke | --smoke-ui] | ",
        "--export-workspace <path> | --export-default-workspace <path> | --import-workspace <path>]",
        " (GUI requires feature gui)"
    ).into())
}

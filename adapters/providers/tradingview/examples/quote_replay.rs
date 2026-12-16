//! Offline synthetic replay; no provider connection or authentication.
//!
//! cargo run --locked --offline -p terminal-provider-tradingview --features vnquants --example quote_replay -- qs_demo MOEX:SBER < adapters/providers/tradingview/fixtures/quotes.txt

use std::io::{self, Read, Write};
use terminal_provider_tradingview::{vnquants::QuoteFeed, Limits, STATUS};

const MAX_INPUT: usize = 1024 * 1024;
const MAX_FRAME: usize = 64 * 1024;
const MAX_FRAMES: usize = 4096;

fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() != 3 {
        return Err("expected session and instrument arguments".into());
    }
    let session = args[1].to_str().ok_or("invalid session argument")?;
    let instrument = args[2].to_str().ok_or("invalid instrument argument")?;
    let limits = Limits {
        frame_bytes: MAX_FRAME,
        message_bytes: MAX_FRAME,
        batch: 256,
        slots: 32,
        label_bytes: 256,
        subscriptions: 1,
    };
    let mut feed =
        QuoteFeed::new(session, instrument, limits).map_err(|_| "invalid replay configuration")?;
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut input)
        .map_err(|_| "stdin read failed")?;
    if input.len() > MAX_INPUT {
        return Err("input exceeds 1 MiB".into());
    }

    let mut updates = 0usize;
    let mut frames = 0usize;
    let input = input.strip_suffix(b"\n").unwrap_or(&input);
    for line in input.split(|&byte| byte == b'\n') {
        frames += 1;
        if frames > MAX_FRAMES {
            return Err("too many frames".into());
        }
        let frame = line.strip_suffix(b"\r").unwrap_or(line);
        let accepted = feed
            .apply_frame(frame)
            .map_err(|_| format!("frame {frames} rejected"))?;
        updates = updates
            .checked_add(accepted)
            .ok_or("update count overflow")?;
    }

    let quote = feed.quote();
    let result = serde_json::json!({
        "status": STATUS,
        "updates": updates,
        "open": quote.open,
        "high": quote.high,
        "low": quote.low,
        "close": quote.close,
        "change": quote.change,
        "volume": quote.volume,
        "exchange_time": quote.exchange_time.map(|time| time.to_string()),
    });
    let mut output = serde_json::to_vec(&result).map_err(|_| "JSON serialization failed")?;
    output.push(b'\n');
    io::stdout()
        .lock()
        .write_all(&output)
        .map_err(|_| "stdout write failed")?;
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

use crate::Failure;
use std::io::{BufRead, Read};
use terminal_domain::Bar;
use terminal_runtime::{ClosedBar, Error, BATCH};

const HEADER: &str = "date,open,high,low,close,volume,revision,available_at";

/// Terminal interchange format: decimal integer fields, no quoting, LF or CRLF.
/// A failed batch is retryable by resubmitting the file, including its committed prefix.
pub fn load(
    mut input: impl BufRead,
    mut accept: impl FnMut(&[ClosedBar]) -> Result<usize, Error>,
) -> Result<(), Failure> {
    let mut line = String::new();
    let mut batch = Vec::with_capacity(BATCH);
    for row in 1_u64.. {
        line.clear();
        let n = input.by_ref().take(1025).read_line(&mut line)?;
        if n == 0 {
            if row == 1 {
                return Err("missing CSV header".into());
            }
            break;
        }
        if n > 1024 {
            return Err(format!("line {row} exceeds 1024 bytes").into());
        }
        let text = line.trim_end_matches(['\r', '\n']);
        if row == 1 {
            if text != HEADER {
                return Err(format!("expected {HEADER}").into());
            }
            continue;
        }
        let columns = text.split(',').collect::<Vec<_>>();
        let [date, open, high, low, close, volume, revision, available_at] = columns.as_slice()
        else {
            return Err(format!("line {row}: expected 8 fields").into());
        };
        let parse = |value: &str| {
            value
                .parse::<i64>()
                .map_err(|_| format!("line {row}: invalid integer"))
        };
        batch.push(ClosedBar {
            bar: Bar {
                date: (*date).into(),
                open: parse(open)?,
                high: parse(high)?,
                low: parse(low)?,
                close: parse(close)?,
                volume: parse(volume)?,
            },
            revision: u32::try_from(parse(revision)?)?,
            available_at: parse(available_at)?,
        });
        if batch.len() == BATCH {
            accept(&batch)?;
            batch.clear();
        }
    }
    if !batch.is_empty() {
        accept(&batch)?;
    }
    Ok(())
}

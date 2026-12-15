//! Portable, deterministic synthetic input for client parity and replay.
//! Dates are consecutive calendar days in a synthetic 24/7 session.
use terminal_domain::{multiscale::TimedBar, Bar};

pub fn daily(seed: u32, count: usize) -> Vec<TimedBar> {
    assert!(count <= terminal_domain::multiscale::MAX_INPUT_BARS);
    let mut random = u64::from(seed);
    let mut open = 1_000_000 + i64::from(seed % 101) * 10_000;
    let (mut year, mut month, mut day) = (2024, 1, 1);
    (0..count)
        .map(|_| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            let delta = ((random >> 32) % 20_001) as i64 - 10_000;
            let close = (open + delta).max(10_000);
            let bar = Bar {
                date: format!("{year:04}-{month:02}-{day:02}"),
                open,
                high: open.max(close) + 1_300,
                low: open.min(close) - 1_100,
                close,
                volume: 5_000 + (random % 200_000) as i64,
            };
            open = close;
            day += 1;
            // The fixture's bounded horizon ends well before 2100.
            let days = match month {
                2 if year % 4 == 0 => 29,
                2 => 28,
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            if day > days {
                day = 1;
                month += 1;
                if month > 12 {
                    month = 1;
                    year += 1;
                }
            }
            TimedBar { bar, minute: 0 }
        })
        .collect()
}

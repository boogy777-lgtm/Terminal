//! Round 8, AT-82 / NFR-10: synthetic local backfill, one caller and one SQLite worker.
//! cargo run --release --offline --locked -j 2 -p terminal-storage --example backfill_profile -- [1|10|100]
//! Rust requested heap only: excludes SQLite's C heap, stacks, allocator overhead and RSS.

use std::{fs, mem::size_of, path::PathBuf, time::Instant};
use terminal_application::journal::{
    EventMetadata, Finality, HistoryCursor, HistoryRange, HistoryView, Journal, JournalEntry,
    Record, RecoveryJournal,
};
use terminal_storage::{
    SqliteJournal, MAX_BATCH_RECORDS, MAX_COMMAND_BYTES, MAX_PAGE_RECORDS, MAX_PAYLOAD_BYTES,
};

#[path = "../../../TESTS/performance/meter.rs"]
mod meter;

const BASE_ROWS: u64 = 1_024;
const BATCH: usize = 128;
const PAGE: usize = 127; // splits timestamp ties and produces a short final page
const PAYLOAD: usize = 256;
const EVENT_TYPE: &str = "BarUpdated";
const QUALITY: &str = "synthetic";
const TEXT: usize = 16 + EVENT_TYPE.len() + QUALITY.len();
// Conservatively include all SQL columns.
const ROW_BYTES: usize = PAYLOAD + TEXT + 15 * 8;
// Append holds the generated batch and its worker copy; scans hold one page.
// Allow 2x string length for capacity and 64 KiB for worker/command/cache overhead.
const LIVE_ROWS: usize = if PAGE > 2 * BATCH { PAGE } else { 2 * BATCH };
const HEAP_LIMIT: usize = LIVE_ROWS * (size_of::<JournalEntry>() + PAYLOAD + 2 * TEXT) + 64 * 1024;
const _: () = {
    assert!(BATCH <= MAX_BATCH_RECORDS && PAGE <= MAX_PAGE_RECORDS);
    assert!(PAYLOAD <= MAX_PAYLOAD_BYTES);
    assert!(BATCH * ROW_BYTES <= MAX_COMMAND_BYTES && PAGE * ROW_BYTES <= MAX_COMMAND_BYTES);
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn timestamp(sequence: u64) -> i64 {
    // Pairs share timestamps; swap adjacent pairs to distinguish the two scan orders.
    (((sequence - 1) / 2) ^ 1) as i64
}

fn event(sequence: u64) -> JournalEntry {
    let mut payload = vec![0; PAYLOAD];
    payload[..8].copy_from_slice(&(3 * sequence + 7).to_le_bytes());
    JournalEntry {
        record: Record {
            sequence,
            timestamp: timestamp(sequence),
            revision: 0,
            payload,
        },
        metadata: Some(EventMetadata {
            event_id: format!("{sequence:016x}"),
            event_type: EVENT_TYPE.into(),
            schema_version: 1,
            normalization_version: 1,
            received_at: sequence as i64,
            available_at: Some(sequence as i64),
            source_sequence: Some(sequence),
            causation_id: None,
            correlation_id: None,
            quality: QUALITY.into(),
            finality: Finality::Final,
        }),
    }
}

const STREAM: &str = "backfill-profile";

fn append(journal: &impl RecoveryJournal, rows: u64) {
    let mut source = (1..=rows).map(event);
    let mut batch = Vec::with_capacity(BATCH);
    loop {
        batch.extend(source.by_ref().take(BATCH));
        if batch.is_empty() {
            break;
        }
        journal.append_events(STREAM, &batch).expect("append batch");
        batch.clear();
    }
}

#[derive(Clone, Copy, Debug)]
enum Order {
    Ingest,
    Corrected,
}

fn scan(journal: &impl RecoveryJournal, rows: u64, order: Order) -> (usize, u64, u64, [u128; 2]) {
    let mut range = HistoryRange {
        from: 0,
        to: (rows / 2) as i64,
        after: None,
        ingested_through: Some(rows),
        view: HistoryView::Corrected,
    };
    let mut page = Vec::with_capacity(PAGE);
    let buffer = page.as_ptr();
    // Nearest-rank upper bounds: 10 µs bins to 10 ms, then 1 ms bins.
    // The final, overflow bin uses the observed maximum.
    const FINE: u128 = 1_000;
    const FINE_US: u128 = 10;
    const COARSE_US: u128 = 1_000;
    const SPLIT_US: u128 = FINE * FINE_US;
    let mut bins = [0u64; 2048];
    let (mut pages, mut count, mut bytes, mut checksum, mut max_us) = (0, 0, 0, 0, 0);
    loop {
        let start = Instant::now();
        match order {
            Order::Ingest => journal.read_events_into(
                STREAM,
                range.after.map_or(0, |cursor| cursor.sequence),
                PAGE,
                &mut page,
            ),
            Order::Corrected => journal.history_into(STREAM, range, PAGE, &mut page),
        }
        .expect("scan page");
        let us = start.elapsed().as_nanos().div_ceil(1_000);
        assert_eq!(page.as_ptr(), buffer, "result page reallocated");
        assert_eq!(page.len() as u64, (rows - count).min(PAGE as u64));
        if page.is_empty() {
            break;
        }
        let bin = if us <= SPLIT_US {
            us.div_ceil(FINE_US)
        } else {
            FINE + (us - SPLIT_US).div_ceil(COARSE_US)
        };
        let last_bin = bins.len() - 1;
        bins[bin.min(last_bin as u128) as usize] += 1;
        max_us = max_us.max(us);
        pages += 1;
        for entry in &page {
            let record = &entry.record;
            let expected = match order {
                Order::Ingest => count,
                Order::Corrected => count ^ 2,
            } + 1;
            assert_eq!(record.sequence, expected, "{order:?} order");
            assert_eq!(record.timestamp, timestamp(expected));
            assert_eq!(
                entry
                    .metadata
                    .as_ref()
                    .and_then(|meta| meta.source_sequence),
                Some(expected)
            );
            bytes += record.payload.len() as u64;
            checksum += u64::from_le_bytes(record.payload[..8].try_into().unwrap());
            range.after = Some(HistoryCursor {
                timestamp: record.timestamp,
                sequence: record.sequence,
            });
            count += 1;
        }
    }
    let last = match order {
        Order::Ingest => rows,
        Order::Corrected => rows - 2,
    };
    assert_eq!(
        range.after,
        Some(HistoryCursor {
            timestamp: timestamp(last),
            sequence: last
        })
    );
    assert_eq!(count, rows);
    assert_eq!(bytes, rows * PAYLOAD as u64);
    assert_eq!(checksum, 3 * rows * (rows + 1) / 2 + 7 * rows);
    let tails = [95, 99].map(|percent| {
        let rank = (pages as u64 * percent).div_ceil(100);
        let mut seen = 0;
        let bin = bins
            .iter()
            .position(|n| {
                seen += n;
                seen >= rank
            })
            .unwrap();
        let bin = bin as u128;
        let upper = if bin == (bins.len() - 1) as u128 {
            max_us
        } else if bin <= FINE {
            bin * FINE_US
        } else {
            SPLIT_US + (bin - FINE) * COARSE_US
        };
        upper.min(max_us)
    });
    (pages, bytes, checksum, tails)
}

fn profile(scale: u64) {
    let root = std::env::temp_dir();
    let approved = root.join("opencode");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = if approved.is_dir() { approved } else { root }
        .join(format!("terminal-backfill-{}-{nonce}", std::process::id()));
    fs::create_dir(&path).expect("create profile directory");
    let scratch = Scratch(path);
    let db = scratch.0.join("journal.sqlite");
    let rows = BASE_ROWS * scale;
    let orders = [Order::Ingest, Order::Corrected];

    // Initialize launcher thread state outside the measurement.
    drop(std::thread::current());
    // Reset before either thread starts; join the SQLite worker and the caller
    // (including its channel TLS) before taking the final snapshot.
    let mark = meter::Counts::begin_peak();
    let (durable, write, scans) = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let journal = SqliteJournal::open(&db).expect("open profile journal");
                let start = Instant::now();
                append(&journal, rows);
                let write = start.elapsed();
                let durable = journal.cursor(STREAM).expect("durable cursor");
                assert_eq!(durable, rows);
                (
                    durable,
                    write,
                    orders.map(|order| scan(&journal, durable, order)),
                )
            })
            .join()
            .expect("profile thread")
    });
    let (peak, retained) = (mark.peak_since(), mark.since().retained_delta);
    assert!(
        peak <= HEAP_LIMIT,
        "{scale}x peak Rust heap {peak} > {HEAP_LIMIT}"
    );
    assert_eq!(retained, 0, "{scale}x retained Rust heap");
    println!("{scale}x rows={rows} durable_cursor={durable} input_payload_bytes={} append={write:?} peak_rust_bytes={peak} retained_rust_bytes={retained} rust_limit={HEAP_LIMIT}",
        rows * PAYLOAD as u64);
    for (order, (pages, bytes, checksum, [p95, p99])) in orders.into_iter().zip(scans) {
        println!("  {order:?} pages={pages} payload_bytes={bytes} checksum={checksum} p95_us_le={p95} p99_us_le={p99}");
    }
}

fn main() {
    if cfg!(debug_assertions) {
        panic!("use cargo run --release");
    }
    let scales = [1, 10, 100];
    let mut args = std::env::args().skip(1);
    if let Some(scale) = args.next() {
        let scale = scale.parse().expect("expected 1, 10 or 100");
        assert!(
            scales.contains(&scale) && args.next().is_none(),
            "expected 1, 10 or 100"
        );
        profile(scale);
    } else {
        scales.into_iter().for_each(profile);
    }
}

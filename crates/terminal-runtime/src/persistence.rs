//! A checkpoint is a compact reference to a pinned, immutable revision view.
//! It never copies the growing OHLCV history on every append. Reconstruct the
//! latest price per date once, then apply just the uncommitted journal tail.
use crate::{storage, Error, Event, Profile, State, BATCH, MAX_INPUT_BARS, MAX_RECORD_BYTES};
use serde::{Deserialize, Serialize};
use terminal_application::{
    journal::{
        ApplyOutcome, Checkpoint, EventMetadata, Finality, HistoryCursor, HistoryRange,
        HistoryView, JournalEntry, OutboxMessage, ProjectionKey, Record, RecoveryJournal,
    },
    snapshot::Quality,
};

/// Calendar day key expressed as Unix seconds at midnight UTC. This is a label
/// for a daily bar, not a claim about exchange opening time or availability.
fn day_key(date: &str) -> Result<i64, Error> {
    terminal_domain::validate_date(date, 0).map_err(crate::computation)?;
    let year: i64 = date[..4].parse().map_err(|_| Error::Invalid("year"))?;
    let month: usize = date[5..7].parse().map_err(|_| Error::Invalid("month"))?;
    let day: i64 = date[8..].parse().map_err(|_| Error::Invalid("day"))?;
    let prior = year - 1;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let start = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334][month - 1];
    let days = prior * 365 + prior / 4 - prior / 100
        + prior / 400
        + start
        + i64::from(leap && month > 2)
        + day
        - 1;
    Ok((days - 719_162) * 86_400)
}

pub(super) fn candle(
    event: &crate::ClosedBar,
    sequence: u64,
    payload: Vec<u8>,
    quality: Quality,
    correction: bool,
) -> Result<JournalEntry, Error> {
    let date = &event.bar.date;
    Ok(JournalEntry {
        record: Record {
            sequence,
            timestamp: day_key(date)?,
            revision: event.revision,
            payload,
        },
        metadata: Some(EventMetadata {
            event_id: format!("daily:{date}"),
            event_type: if correction {
                "DataCorrected"
            } else {
                "CandleClosed"
            }
            .into(),
            schema_version: 1,
            normalization_version: 1,
            received_at: event.available_at,
            available_at: Some(event.available_at),
            source_sequence: None,
            causation_id: None,
            correlation_id: Some(format!("daily:{date}")),
            quality: format!("{quality:?}"),
            finality: Finality::Final,
        }),
    })
}

pub(super) fn activation(record: Record, revision: u64) -> JournalEntry {
    JournalEntry {
        metadata: Some(EventMetadata {
            event_id: format!("activation:{revision}"),
            event_type: "ConfigActivated".into(),
            schema_version: 1,
            normalization_version: 1,
            received_at: record.timestamp,
            available_at: Some(record.timestamp),
            source_sequence: None,
            causation_id: None,
            correlation_id: Some(format!("generation:{revision}")),
            quality: "local".into(),
            finality: Finality::NotApplicable,
        }),
        record,
    }
}

pub(super) fn availability(entry: &JournalEntry) -> Result<i64, Error> {
    let meta = entry
        .metadata
        .as_ref()
        .ok_or(Error::Invalid("missing envelope"))?;
    if meta.schema_version != 1 || meta.normalization_version != 1 {
        return Err(Error::Invalid("journal schema"));
    }
    meta.available_at
        .ok_or(Error::Invalid("missing availability"))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DailyCheckpoint {
    version: u16,
    seed: Vec<i32>,
    periods: Vec<i32>,
    revision: u64,
    previous: Option<Vec<i32>>,
    available_at: i64,
    rows: usize,
}

pub(super) fn commit<J: RecoveryJournal>(
    journal: &J,
    key: &ProjectionKey,
    expected: u64,
    profile: &Profile,
    state: &State,
    outbox: &[OutboxMessage],
) -> Result<(), Error> {
    let saved = DailyCheckpoint {
        version: 1,
        seed: profile.periods.clone(),
        periods: state.periods.clone(),
        revision: state.revision,
        previous: state.previous.clone(),
        available_at: state.available_at,
        rows: state.bars.len(),
    };
    let checkpoint = Checkpoint {
        applied_cursor: state.seq,
        state: serde_json::to_vec(&saved).map_err(|_| Error::Invalid("checkpoint encoding"))?,
    };
    match journal
        .commit(key, expected, &checkpoint, outbox)
        .map_err(storage)?
    {
        ApplyOutcome::Committed => Ok(()),
        ApplyOutcome::AlreadyApplied => Err(Error::Conflict("unexpected second writer".into())),
    }
}

pub(super) fn restore<J: RecoveryJournal>(
    journal: &J,
    profile: &Profile,
    key: &ProjectionKey,
    through: u64,
) -> Result<(State, u64), Error> {
    let scoped = journal.checkpoint(key, Some(through)).map_err(storage)?;
    let applied = scoped
        .as_ref()
        .map_or(0, |checkpoint| checkpoint.applied_cursor);
    let checkpoint = match scoped {
        Some(checkpoint) => Some(checkpoint),
        None => {
            // Legacy runtimes had no alert origin and used the public binding
            // namespace. Reuse that seed, but start the new projection at 0.
            let legacy = ProjectionKey {
                namespace: profile.binding.namespace.clone(),
                ..key.clone()
            };
            journal
                .checkpoint(&legacy, Some(through))
                .map_err(storage)?
        }
    };
    let Some(checkpoint) = checkpoint else {
        return Ok((State::new(profile)?, applied));
    };
    let saved: DailyCheckpoint = serde_json::from_slice(&checkpoint.state)
        .map_err(|_| Error::Invalid("checkpoint schema"))?;
    if saved.version != 1
        || saved.rows > MAX_INPUT_BARS
        || saved.seed != profile.periods
        || saved.revision < profile.revision
        || checkpoint.applied_cursor > through
    {
        return Err(Error::Invalid("incompatible generation or seed"));
    }
    let mut active = profile.clone();
    active.revision = saved.revision;
    active.periods = saved.periods;
    let mut state = State::new(&active)?;
    state.previous = saved.previous;
    state.bars.reserve_exact(saved.rows);
    state.revisions.reserve_exact(saved.rows);
    let mut range = HistoryRange {
        from: i64::MIN,
        to: i64::MAX,
        after: None,
        ingested_through: Some(checkpoint.applied_cursor),
        view: HistoryView::Corrected,
    };
    let mut page = Vec::with_capacity(BATCH);
    loop {
        journal
            .history_into(&key.stream, range, BATCH, &mut page)
            .map_err(storage)?;
        if page.is_empty() {
            break;
        }
        for item in &page {
            let record = &item.record;
            if record.payload.len() > MAX_RECORD_BYTES
                || availability(item)? > saved.available_at
                || record.sequence > checkpoint.applied_cursor
            {
                return Err(Error::Invalid("checkpoint input"));
            }
            let cursor = HistoryCursor {
                timestamp: record.timestamp,
                sequence: record.sequence,
            };
            if range
                .after
                .is_some_and(|p| (p.timestamp, p.sequence) >= (cursor.timestamp, cursor.sequence))
            {
                return Err(Error::Invalid("history page order"));
            }
            range.after = Some(cursor);
            let event: Event = serde_json::from_slice(&record.payload)
                .map_err(|_| Error::Invalid("checkpoint history"))?;
            if let Event::CandleClosed {
                date,
                open,
                high,
                low,
                close,
                volume,
                ..
            } = event
            {
                if day_key(&date)? != record.timestamp
                    || state.bars.len() >= saved.rows
                    || state
                        .bars
                        .last()
                        .is_some_and(|prior| prior.bar.date >= date)
                {
                    return Err(Error::Invalid("checkpoint date"));
                }
                let bar = terminal_domain::Bar {
                    date,
                    open,
                    high,
                    low,
                    close,
                    volume,
                };
                terminal_domain::validate_daily_bars(std::slice::from_ref(&bar))
                    .map_err(crate::computation)?;
                state
                    .plan
                    .step(
                        state.bars.len() as u64 + 1,
                        close,
                        terminal_graph::Mode::Replay,
                    )
                    .map_err(crate::computation)?;
                state
                    .bars
                    .push(terminal_domain::multiscale::TimedBar { bar, minute: 0 });
                state.revisions.push(record.revision);
            }
        }
    }
    if state.bars.len() != saved.rows {
        return Err(Error::Invalid("incomplete checkpoint"));
    }
    state.seq = checkpoint.applied_cursor;
    state.available_at = saved.available_at;
    Ok((state, applied))
}

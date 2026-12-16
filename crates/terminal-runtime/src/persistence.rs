//! A checkpoint is a compact reference to a pinned, immutable revision view.
//! It never copies the growing OHLCV history on every append. Reconstruct the
//! latest price per date once, then apply just the uncommitted journal tail.
use crate::{
    storage, BarMetadata, Error, Event, Profile, State, BATCH, MAX_INPUT_BARS, MAX_RECORD_BYTES,
};
use serde::{Deserialize, Serialize};
use terminal_application::{
    journal::{
        ApplyOutcome, Checkpoint, EventMetadata, Finality, HistoryCursor, HistoryRange,
        HistoryView, JournalEntry, OutboxMessage, ProjectionKey, Record, RecoveryJournal,
    },
    snapshot::Quality,
};
use terminal_input::Object;

/// Calendar day key expressed as Unix seconds at midnight UTC. This is a label
/// for a daily bar, not a claim about exchange opening time or availability.
pub(super) fn day_key(date: &str) -> Result<i64, Error> {
    terminal_domain::date_label_unix_seconds(date).map_err(crate::computation)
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

// All versions must retain this common seed before they can be skipped.
#[derive(Deserialize)]
struct CheckpointSeed {
    version: u16,
    seed: Vec<i32>,
}

pub(super) struct Restored {
    pub state: State,
    pub applied: u64,
    pub suppress_through: u64,
}

fn checkpoint_predecessor(cursor: u64, ceiling: u64) -> Result<u64, Error> {
    cursor
        .checked_sub(1)
        .filter(|_| cursor <= ceiling)
        .ok_or(Error::Invalid("checkpoint position"))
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
    series: Option<&terminal_domain::identity::SeriesId>,
    key: &ProjectionKey,
    through: u64,
) -> Result<Restored, Error> {
    let scoped = journal.checkpoint(key, Some(through)).map_err(storage)?;
    let applied = scoped
        .as_ref()
        .map_or(0, |checkpoint| checkpoint.applied_cursor);
    // On the first projection for this graph, every existing source event is
    // historical. Do not turn migration replay into newly observed alerts.
    let migrating = scoped.is_none();
    let (source, mut candidate) = match scoped {
        Some(checkpoint) => (key.clone(), Some(checkpoint)),
        None => {
            // Version 1 used this exact alert scope and consumer. Its pinned
            // inputs can be recomputed, but its projection/outbox stay separate.
            let mut legacy = ProjectionKey {
                namespace: format!("daily-alerts.v1:{}", key.stream),
                consumer_id: "daily.v1".into(),
                ..key.clone()
            };
            let mut checkpoint = journal
                .checkpoint(&legacy, Some(through))
                .map_err(storage)?;
            if checkpoint.is_none() {
                // Earlier v1 runtimes used the public binding namespace.
                legacy.namespace = profile.binding.namespace.clone();
                checkpoint = journal
                    .checkpoint(&legacy, Some(through))
                    .map_err(storage)?;
            }
            (legacy, checkpoint)
        }
    };
    let suppress_through = if migrating {
        through
    } else {
        candidate.as_ref().map_or(0, |c| c.applied_cursor)
    };
    let mut ceiling = through;
    let (checkpoint, saved) = loop {
        let Some(checkpoint) = candidate else {
            return Ok(Restored {
                state: State::new(profile, series)?,
                applied,
                suppress_through,
            });
        };
        let predecessor = checkpoint_predecessor(checkpoint.applied_cursor, ceiling)?;
        let Object(seed): Object<CheckpointSeed> = serde_json::from_slice(&checkpoint.state)
            .map_err(|_| Error::Invalid("checkpoint schema"))?;
        if seed.seed != profile.periods {
            return Err(Error::Invalid("incompatible generation or seed"));
        }
        if seed.version == 1 {
            let Object(saved): Object<DailyCheckpoint> = serde_json::from_slice(&checkpoint.state)
                .map_err(|_| Error::Invalid("checkpoint schema"))?;
            break (checkpoint, saved);
        }
        ceiling = predecessor;
        candidate = journal
            .checkpoint(&source, Some(ceiling))
            .map_err(storage)?;
    };
    if saved.rows > MAX_INPUT_BARS || saved.revision < profile.revision {
        return Err(Error::Invalid("incompatible generation or seed"));
    }
    let mut active = profile.clone();
    active.revision = saved.revision;
    active.periods = saved.periods.clone();
    let mut state = State::new(&active, series)?;
    state.previous = saved.previous.clone();
    state.bars.reserve_exact(saved.rows);
    state.metadata.reserve_exact(saved.rows);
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
                let evaluation = crate::graph_call(|| {
                    state.plan.step_record(
                        state.bars.len() as u64 + 1,
                        record.sequence,
                        record.revision,
                        close,
                        terminal_graph::Mode::Replay,
                    )
                })?;
                if evaluation.generation != saved.revision || evaluation.sequence != record.sequence
                {
                    return Err(Error::Invalid("graph evaluation identity"));
                }
                state
                    .bars
                    .push(terminal_domain::multiscale::TimedBar { bar, minute: 0 });
                state.metadata.push(BarMetadata {
                    revision: record.revision,
                    sequence: record.sequence,
                });
            }
        }
    }
    if state.bars.len() != saved.rows {
        return Err(Error::Invalid("incomplete checkpoint"));
    }
    verify_checkpoint(
        journal,
        profile,
        key,
        checkpoint.applied_cursor,
        &saved,
        &state,
    )?;
    state.seq = checkpoint.applied_cursor;
    state.available_at = saved.available_at;
    Ok(Restored {
        state,
        applied,
        suppress_through,
    })
}

// Check the small checkpoint's generation and corrected history against the
// actual pinned journal, without serializing an ever-growing per-bar blob.
fn verify_checkpoint<J: RecoveryJournal>(
    journal: &J,
    profile: &Profile,
    key: &ProjectionKey,
    through: u64,
    saved: &DailyCheckpoint,
    state: &State,
) -> Result<(), Error> {
    let mut cursor = 0;
    let mut available = i64::MIN;
    let mut revision = profile.revision;
    let mut periods = profile.periods.clone();
    let mut previous = None;
    let mut matched = 0usize;
    let mut page = Vec::with_capacity(BATCH);
    while cursor < through {
        let n = (through - cursor).min(BATCH as u64) as usize;
        journal
            .read_events_into(&key.stream, cursor, n, &mut page)
            .map_err(storage)?;
        if page.is_empty() || page.len() > n {
            return Err(Error::Invalid("checkpoint journal page"));
        }
        for item in &page {
            let record = &item.record;
            let at = availability(item)?;
            if cursor.checked_add(1) != Some(record.sequence)
                || at < available
                || record.payload.len() > MAX_RECORD_BYTES
            {
                return Err(Error::Invalid("checkpoint journal continuity"));
            }
            match serde_json::from_slice(&record.payload)
                .map_err(|_| Error::Invalid("checkpoint journal event"))?
            {
                Event::CandleClosed {
                    date,
                    open,
                    high,
                    low,
                    close,
                    volume,
                    ..
                } => {
                    let i = state
                        .lookup(&date)
                        .map_err(|_| Error::Invalid("checkpoint missing bar"))?;
                    let metadata = state.metadata[i];
                    if record.timestamp != day_key(&date)?
                        || record.sequence > metadata.sequence
                        || record.revision > metadata.revision
                        || (record.sequence != metadata.sequence
                            && record.revision >= metadata.revision)
                    {
                        return Err(Error::Invalid("checkpoint bar revision"));
                    }
                    if record.sequence == metadata.sequence {
                        matched += 1;
                        let bar = &state.bars[i].bar;
                        if record.revision != metadata.revision
                            || (open, high, low, close, volume)
                                != (bar.open, bar.high, bar.low, bar.close, bar.volume)
                        {
                            return Err(Error::Invalid("checkpoint bar mismatch"));
                        }
                    }
                }
                Event::ConfigActivated {
                    revision: next,
                    periods: next_periods,
                } => {
                    if revision.checked_add(1) != Some(next) {
                        return Err(Error::Invalid("checkpoint activation"));
                    }
                    terminal_domain::multiscale::validate_periods(&next_periods)
                        .map_err(crate::computation)?;
                    previous = Some(std::mem::replace(&mut periods, next_periods));
                    revision = next;
                }
            }
            cursor = record.sequence;
            available = at;
        }
    }
    if matched != state.bars.len()
        || revision != saved.revision
        || periods != saved.periods
        || previous != saved.previous
        || available != saved.available_at
    {
        return Err(Error::Invalid("checkpoint state mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        journal_fixture::{close, profile},
        pressure_journal::{Fault, Operation, PressureJournal},
        Runtime,
    };
    use terminal_application::journal::Journal;
    use terminal_storage::memory::MemoryJournal;

    struct Fixture {
        profile: Profile,
        key: ProjectionKey,
        events: Vec<JournalEntry>,
        checkpoints: Vec<Checkpoint>,
        alerts: Vec<OutboxMessage>,
    }

    fn fixture() -> Fixture {
        let journal = MemoryJournal::default();
        let mut profile = profile();
        profile.periods = vec![21];
        let mut runtime = Runtime::open(journal.clone(), profile.clone()).unwrap();
        runtime
            .ingest(&(0..21).map(close).collect::<Vec<_>>())
            .unwrap();
        let mut checkpoints = vec![journal.checkpoint(&runtime.key, None).unwrap().unwrap()];
        for (index, price) in [(21, 1), (22, 10_000), (23, 1)] {
            let mut bar = close(index);
            bar.bar.open = price;
            bar.bar.high = price;
            bar.bar.low = price;
            bar.bar.close = price;
            runtime.ingest_observed(&bar, index as i64 * 1000).unwrap();
            checkpoints.push(journal.checkpoint(&runtime.key, None).unwrap().unwrap());
        }
        let alerts = runtime.pending_alerts(10).unwrap();
        assert_eq!(alerts.len(), 3);
        let mut correction = close(0);
        correction.revision = 2;
        correction.available_at = 25;
        correction.bar.open = 50;
        correction.bar.high = 50;
        correction.bar.low = 50;
        correction.bar.close = 50;
        runtime.ingest(&[correction]).unwrap();
        runtime.configure(1, vec![21, 3], 26).unwrap();
        let mut events = Vec::new();
        journal
            .read_events_into(&runtime.key.stream, 0, 100, &mut events)
            .unwrap();
        Fixture {
            profile,
            key: runtime.key,
            events,
            checkpoints,
            alerts,
        }
    }

    fn with_version(checkpoint: &Checkpoint, version: u16) -> Checkpoint {
        let mut result = checkpoint.clone();
        let mut state: serde_json::Value = serde_json::from_slice(&result.state).unwrap();
        state["version"] = version.into();
        state["future_field"] = true.into();
        result.state = serde_json::to_vec(&state).unwrap();
        result
    }

    fn target(
        f: &Fixture,
        checkpoints: &[Checkpoint],
        legacy: bool,
        retained: bool,
    ) -> MemoryJournal {
        let journal = MemoryJournal::default();
        journal.append_events(&f.key.stream, &f.events).unwrap();
        let mut key = f.key.clone();
        if legacy {
            key.namespace = f.profile.binding.namespace.clone();
            key.consumer_id = "daily.v1".into();
        }
        let mut expected = 0;
        for checkpoint in checkpoints {
            let messages = if retained && checkpoint.applied_cursor == 23 {
                &f.alerts[..2]
            } else {
                &[]
            };
            journal
                .commit(&key, expected, checkpoint, messages)
                .unwrap();
            expected = checkpoint.applied_cursor;
        }
        journal
    }

    #[test]
    fn fallback_replays_tail_without_repeating_applied_crossings() {
        let f = fixture();
        for all_unsupported in [false, true] {
            for legacy in [false, true] {
                let mut checkpoints = Vec::new();
                if !all_unsupported {
                    checkpoints.push(f.checkpoints[0].clone());
                }
                checkpoints.push(with_version(&f.checkpoints[1], 2));
                checkpoints.push(with_version(&f.checkpoints[2], 3));
                let journal = target(&f, &checkpoints, legacy, !legacy);
                let before = restore(&journal, &f.profile, None, &f.key, 26).unwrap();
                assert_eq!(before.state.seq, if all_unsupported { 0 } else { 21 });
                assert_eq!(before.applied, if legacy { 0 } else { 23 });
                assert_eq!(before.suppress_through, if legacy { 26 } else { 23 });
                let runtime = Runtime::open(journal.clone(), f.profile.clone()).unwrap();
                assert_eq!(runtime.revision(), 2);
                assert_eq!(runtime.bar_count(), 24);
                assert_eq!(runtime.state.bars[0].bar.close, 50);
                let pending = runtime.pending_alerts(10).unwrap();
                let expected = if legacy {
                    &f.alerts[..0]
                } else {
                    &f.alerts[..]
                };
                assert_eq!(pending, expected);
                let historic = runtime.historical(23).unwrap().unwrap();
                assert_eq!(historic.seq, 23);
                assert_eq!(historic.close, 10_000);
                assert_eq!(historic.config_revision, 1);
                drop(runtime);
                let reopened = Runtime::open(journal.clone(), f.profile.clone()).unwrap();
                assert_eq!(reopened.pending_alerts(10).unwrap(), expected);
                assert_eq!(reopened.state.bars[0].bar.close, 50);
                if !legacy {
                    journal
                        .acknowledge_outbox(&f.key.namespace, &f.alerts[2].id)
                        .unwrap();
                }
                drop(reopened);
                let reopened = Runtime::open(journal, f.profile.clone()).unwrap();
                assert!(!reopened
                    .pending_alerts(10)
                    .unwrap()
                    .iter()
                    .any(|m| m.id == f.alerts[2].id));
            }
        }
    }

    #[test]
    fn migration_reuses_v1_inputs_without_replaying_v1_outbox_or_tail_alerts() {
        let f = fixture();
        let journal = MemoryJournal::default();
        journal.append_events(&f.key.stream, &f.events).unwrap();
        let old_key = ProjectionKey {
            namespace: format!("daily-alerts.v1:{}", f.key.stream),
            consumer_id: "daily.v1".into(),
            config_generation: f.key.config_generation,
            stream: f.key.stream.clone(),
        };
        let old_alert = OutboxMessage {
            id: "daily-alert.v1:legacy:23".into(),
            payload: b"old numerical profile".to_vec(),
        };
        journal
            .commit(
                &old_key,
                0,
                &f.checkpoints[2],
                std::slice::from_ref(&old_alert),
            )
            .unwrap();

        let runtime = Runtime::open(journal.clone(), f.profile.clone()).unwrap();
        assert_eq!(runtime.bar_count(), 24);
        assert_eq!(runtime.revision(), 2);
        assert_eq!(runtime.state.bars[0].bar.close, 50);
        assert!(runtime
            .state
            .snapshot(&f.profile)
            .unwrap()
            .unwrap()
            .id()
            .starts_with("v2:"));
        assert!(runtime.pending_alerts(10).unwrap().is_empty());
        assert_eq!(
            journal.pending_outbox(&old_key.namespace, 10).unwrap(),
            std::slice::from_ref(&old_alert)
        );
        assert_eq!(journal.cursor(&f.key.stream).unwrap(), 26);
        assert_eq!(
            journal.checkpoint(&old_key, None).unwrap(),
            Some(f.checkpoints[2].clone())
        );
        assert_eq!(
            journal
                .checkpoint(&runtime.key, None)
                .unwrap()
                .unwrap()
                .applied_cursor,
            26
        );
        drop(runtime);

        let mut reopened = Runtime::open(journal.clone(), f.profile).unwrap();
        assert!(reopened.pending_alerts(10).unwrap().is_empty());
        assert_eq!(
            journal.pending_outbox(&old_key.namespace, 10).unwrap(),
            [old_alert]
        );
        assert_eq!(journal.cursor(&f.key.stream).unwrap(), 26);
        let mut next = close(24);
        let last = reopened.state.bars.last().unwrap().bar.close;
        let ema = reopened.state.plan.values()[0].unwrap();
        let price = if (last as f64) < ema { 100_000 } else { 1 };
        next.bar.open = price;
        next.bar.high = price;
        next.bar.low = price;
        next.bar.close = price;
        next.available_at = 27;
        reopened.ingest_observed(&next, 27_000).unwrap();
        let pending = reopened.pending_alerts(10).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].id.starts_with("daily-alert.v2:"));
        assert_eq!(journal.cursor(&f.key.stream).unwrap(), 27);
    }

    #[test]
    fn migration_without_any_old_checkpoint_suppresses_existing_source_events() {
        let f = fixture();
        let journal = MemoryJournal::default();
        journal.append_events(&f.key.stream, &f.events).unwrap();
        let runtime = Runtime::open(journal.clone(), f.profile).unwrap();
        assert_eq!(runtime.bar_count(), 24);
        assert!(runtime.pending_alerts(10).unwrap().is_empty());
        assert_eq!(journal.cursor(&f.key.stream).unwrap(), 26);
    }

    #[test]
    fn fallback_rejects_bad_seed_and_malformed_v1() {
        let f = fixture();
        let mut invalid_seed = with_version(&f.checkpoints[2], 2);
        let mut state: serde_json::Value = serde_json::from_slice(&invalid_seed.state).unwrap();
        state["seed"] = serde_json::json!([2]);
        invalid_seed.state = serde_json::to_vec(&state).unwrap();
        let journal = target(&f, &[f.checkpoints[0].clone(), invalid_seed], false, false);
        assert!(Runtime::open(journal, f.profile.clone()).is_err());
        let mut malformed = f.checkpoints[2].clone();
        malformed.state = br#"{"version":1,"seed":[21]}"#.to_vec();
        let journal = target(&f, &[f.checkpoints[0].clone(), malformed], false, false);
        assert!(Runtime::open(journal, f.profile.clone()).is_err());

        let journal = target(&f, &[with_version(&f.checkpoints[2], 2)], false, false);
        let mut other_profile = f.profile.clone();
        other_profile.periods = vec![2];
        assert!(Runtime::open(journal, other_profile).is_err());

        let mut bad_older = with_version(&f.checkpoints[1], 2);
        bad_older.state = br#"{"version":2,"seed":[2]}"#.to_vec();
        let journal = target(
            &f,
            &[bad_older, with_version(&f.checkpoints[2], 3)],
            false,
            false,
        );
        assert!(Runtime::open(journal, f.profile.clone()).is_err());

        let mut unknown_seed = with_version(&f.checkpoints[2], 2);
        unknown_seed.state = br#"{"version":2}"#.to_vec();
        let journal = target(&f, &[unknown_seed], false, false);
        assert!(Runtime::open(journal, f.profile).is_err());
    }

    #[test]
    fn fallback_rejects_positional_checkpoint_arrays() {
        let f = fixture();
        let v1 = br#"[1,[21],[21],1,null,23,23]"#;
        assert!(serde_json::from_slice::<Object<DailyCheckpoint>>(v1).is_err());
        for bytes in [v1.as_slice(), br#"[2,[21]]"#.as_slice()] {
            let mut checkpoint = f.checkpoints[2].clone();
            checkpoint.state = bytes.to_vec();
            let journal = target(&f, &[f.checkpoints[0].clone(), checkpoint], false, false);
            assert!(matches!(
                Runtime::open(journal, f.profile.clone()),
                Err(Error::Invalid("checkpoint schema"))
            ));
        }
    }

    #[test]
    fn fallback_preserves_bound_series_identity() {
        use terminal_domain::identity::{
            Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned,
        };

        let mut series = SeriesId::stock("MOEX", "TQBR", "test", "provider").unwrap();
        series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
        series.shape.quantity_unit = QuantityUnit::Shares;
        series.shape.adjustment = Adjustment::Raw;
        series.shape.calendar = Some(Versioned {
            id: Label::new("MOEX").unwrap(),
            version: 1,
        });
        let mut profile = profile();
        profile.binding.series = series.key();
        let source = MemoryJournal::default();
        let mut runtime =
            Runtime::open_bound(source.clone(), profile.clone(), series.clone()).unwrap();
        runtime.ingest(&[close(0)]).unwrap();
        let older = source.checkpoint(&runtime.key, None).unwrap().unwrap();
        runtime.ingest(&[close(1)]).unwrap();
        let newer = source.checkpoint(&runtime.key, None).unwrap().unwrap();
        let mut events = Vec::new();
        source
            .read_events_into(&runtime.key.stream, 0, 10, &mut events)
            .unwrap();
        for include_older in [false, true] {
            let target = MemoryJournal::default();
            target.append_events(&runtime.key.stream, &events).unwrap();
            let mut expected = 0;
            if include_older {
                target.commit(&runtime.key, 0, &older, &[]).unwrap();
                expected = older.applied_cursor;
            }
            target
                .commit(&runtime.key, expected, &with_version(&newer, 2), &[])
                .unwrap();
            let restored = Runtime::open_bound(target, profile.clone(), series.clone()).unwrap();
            let expected = State::compile(
                &profile.binding,
                Some(&series),
                &profile.periods,
                profile.revision,
                crate::plan_budget(profile.budget),
            )
            .unwrap();
            assert!(restored.state.plan.state_compatible(&expected));
            assert_eq!(restored.bar_count(), 2);
            assert_eq!(restored.historical(1).unwrap().unwrap().seq, 1);
        }
    }

    #[test]
    fn fallback_rejects_corrupt_replayed_history() {
        let mut f = fixture();
        f.events[0].record.timestamp += 1;
        f.events[24].record.timestamp += 1;
        let journal = target(&f, &[with_version(&f.checkpoints[2], 2)], false, false);
        assert!(matches!(
            Runtime::open(journal, f.profile),
            Err(Error::Invalid("journal date"))
        ));
    }

    #[test]
    fn fallback_rejects_corrupt_positions_and_storage_failures() {
        let f = fixture();
        assert_eq!(checkpoint_predecessor(23, 23).unwrap(), 22);
        assert!(matches!(
            checkpoint_predecessor(0, 23),
            Err(Error::Invalid("checkpoint position"))
        ));
        assert!(matches!(
            checkpoint_predecessor(23, 22),
            Err(Error::Invalid("checkpoint position"))
        ));
        for operation in [Operation::Checkpoint, Operation::ReadEvents] {
            let inner = target(&f, &[with_version(&f.checkpoints[2], 2)], false, false);
            let journal = PressureJournal::from(inner);
            journal.reject_next(operation, Fault::Nack);
            assert!(matches!(
                Runtime::open(journal, f.profile.clone()),
                Err(Error::Storage(_))
            ));
        }
    }

    #[test]
    fn pinned_checkpoint_rejects_tampered_generation_and_history() {
        let journal = MemoryJournal::default();
        let profile = profile();
        let mut runtime = Runtime::open(journal.clone(), profile.clone()).unwrap();
        runtime.ingest(&[close(0), close(1)]).unwrap();
        runtime.configure(1, vec![3], 3).unwrap();
        let checkpoint = journal.checkpoint(&runtime.key, None).unwrap().unwrap();
        let mut saved: DailyCheckpoint = serde_json::from_slice(&checkpoint.state).unwrap();
        verify_checkpoint(
            &journal,
            &profile,
            &runtime.key,
            checkpoint.applied_cursor,
            &saved,
            &runtime.state,
        )
        .unwrap();
        saved.periods = vec![4];
        assert!(verify_checkpoint(
            &journal,
            &profile,
            &runtime.key,
            checkpoint.applied_cursor,
            &saved,
            &runtime.state
        )
        .is_err());
        saved.periods = vec![3];
        saved.previous = None;
        assert!(verify_checkpoint(
            &journal,
            &profile,
            &runtime.key,
            checkpoint.applied_cursor,
            &saved,
            &runtime.state
        )
        .is_err());
        saved.previous = Some(vec![2]);
        runtime.state.metadata[0].sequence = checkpoint.applied_cursor;
        assert!(verify_checkpoint(
            &journal,
            &profile,
            &runtime.key,
            checkpoint.applied_cursor,
            &saved,
            &runtime.state
        )
        .is_err());
    }
}

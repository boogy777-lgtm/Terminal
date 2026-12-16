//! Read-only, point-in-time recovery summary for the daily OHLCV projection.
use crate::analyze_reviewed_v1;
use crate::{
    computation, persistence, replay, storage, Error, Event, Runtime, State, BATCH,
    MAX_RECORD_BYTES,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use terminal_application::{
    journal::{Finality, JournalEntry, RecoveryJournal},
    MultiscalePoint, ObservationKind, ReviewedSeries,
};

const DAY: &str = "d1";
const INPUT_LIMIT: u64 = 4096;
const GAP_LIMIT: usize = 64;
const CONDITION_LIMIT: usize = 60;
const BYTE_LIMIT: usize = 1024 * 1024;
const DETECTOR: &str = "reviewed.ferrochart-0.8.0.v2";

/// Readiness of one output in the reconstructed daily slice, not a freshness
/// or exchange-session coverage assertion.
#[derive(Serialize)]
struct OutputReadiness<'a> {
    output: Output,
    period: Option<String>,
    recovery_generation: &'a str,
    applicability: &'static str,
    data_availability: &'static str,
    current_readiness: Readiness,
    model_suitability: &'static str,
    freshness: &'static str,
    historical_completeness: &'static str,
    as_of: Option<&'a str>,
    as_of_basis: &'static str,
    expected_as_of: Option<&'a str>,
    age_seconds: Option<String>,
    source_delay: Option<String>,
    coverage_gaps: CoverageGaps,
    reason: Option<&'static str>,
    progress: Option<Progress>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Output {
    Close,
    Ema,
    Atr,
    Rsi,
    ReviewedScenario,
    HistoricalTicks,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Readiness {
    ReadyFromObservedBars,
    NoObservedBars,
    WarmingUp,
    NotConfigured,
    Unavailable,
}

#[derive(Serialize)]
struct Progress {
    observed_bars: String,
    required_bars: String,
}

#[derive(Serialize)]
struct CoverageGaps {
    status: &'static str,
    details_ref: &'static str,
}

#[derive(Clone, Copy)]
struct DailyCut<'a> {
    observed: usize,
    as_of: Option<&'a str>,
    generation: &'a str,
}

impl<'a> DailyCut<'a> {
    fn output(
        self,
        output: Output,
        period: Option<usize>,
        required: usize,
        available: bool,
        configured: bool,
    ) -> OutputReadiness<'a> {
        let (current_readiness, reason) = if !configured {
            (Readiness::NotConfigured, Some("disabled_by_configuration"))
        } else if available {
            (Readiness::ReadyFromObservedBars, None)
        } else if self.observed == 0 {
            (Readiness::NoObservedBars, Some("no_observed_daily_bars"))
        } else if self.observed < required {
            (Readiness::WarmingUp, Some("insufficient_observed_bars"))
        } else {
            (Readiness::Unavailable, Some("calculated_value_unavailable"))
        };
        OutputReadiness {
            output,
            period: period.map(|p| p.to_string()),
            recovery_generation: self.generation,
            applicability: if configured { "applicable" } else { "disabled" },
            data_availability: if self.observed == 0 {
                "missing"
            } else {
                "observed_daily_ohlcv"
            },
            current_readiness,
            model_suitability: "not_assessed",
            freshness: "unknown",
            historical_completeness: "unverified_session_coverage",
            as_of: self.as_of,
            as_of_basis: "last_observed_daily_bar",
            expected_as_of: None,
            age_seconds: None,
            source_delay: None,
            coverage_gaps: CoverageGaps {
                status: "unverified_session_coverage",
                details_ref: "coverage_gaps",
            },
            reason,
            progress: configured.then(|| Progress {
                observed_bars: self.observed.to_string(),
                required_bars: required.to_string(),
            }),
        }
    }
}

fn output_readiness<'a>(
    state: &State,
    snapshot: Option<&terminal_application::snapshot::Snapshot>,
    review: &ReviewedSeries,
    generation: &'a str,
    as_of: Option<&'a str>,
) -> Vec<OutputReadiness<'a>> {
    let cut = DailyCut {
        observed: state.bars.len(),
        as_of,
        generation,
    };
    let mut outputs = Vec::with_capacity(state.periods.len() + 5);
    outputs.push(cut.output(Output::Close, None, 1, as_of.is_some(), true));
    for (&period, value) in state.periods.iter().zip(state.plan.values()) {
        let period = period as usize; // Profile validation requires positive periods.
        outputs.push(cut.output(Output::Ema, Some(period), period, value.is_some(), true));
    }
    let indicator_period = terminal_analytics::Settings::default().indicator_period;
    for (output, available) in [
        (Output::Atr, snapshot.is_some_and(|s| s.atr.is_some())),
        (Output::Rsi, snapshot.is_some_and(|s| s.rsi.is_some())),
    ] {
        outputs.push(cut.output(
            output,
            Some(indicator_period),
            indicator_period + 1,
            available,
            true,
        ));
    }
    outputs.push(cut.output(
        Output::ReviewedScenario,
        None,
        50,
        review.brief.is_some(),
        state.periods.contains(&21) && state.periods.contains(&50),
    ));
    outputs.push(OutputReadiness {
        output: Output::HistoricalTicks,
        period: None,
        recovery_generation: generation,
        applicability: "unknown",
        data_availability: "unsupported",
        current_readiness: Readiness::Unavailable,
        model_suitability: "not_assessed",
        freshness: "unknown",
        historical_completeness: "no_intraday_tick_evidence",
        as_of: None,
        as_of_basis: "no_intraday_tick_evidence",
        expected_as_of: None,
        age_seconds: None,
        source_delay: None,
        coverage_gaps: CoverageGaps {
            status: "no_intraday_evidence",
            details_ref: "coverage_gaps",
        },
        reason: Some("daily_ohlcv_cannot_reconstruct_tick_path_order_book_or_cascade"),
        progress: None,
    });
    outputs
}

impl<J: RecoveryJournal> Runtime<J> {
    /// Summarize changed inputs after `after` and known by `detected_at` (Unix
    /// seconds). This view never commits state or consults the delivery queue.
    /// A large range scans only its bounded suffix; the report says which range
    /// was scanned and explicitly marks the omitted prefix.
    pub fn recovery_report(&self, after: u64, detected_at: i64) -> Result<Vec<u8>, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        if after > self.applied {
            return Err(Error::Invalid("future recovery cursor"));
        }
        let through = self.known_through(detected_at)?;
        if after > through {
            return Err(Error::Invalid("recovery cursor not known at detection"));
        }
        let scanned_after = after.max(through.saturating_sub(INPUT_LIMIT));
        let changes = self.recovery_changes(scanned_after, through, detected_at)?;
        let reconstructed;
        let state = if through == self.applied {
            &self.state
        } else {
            reconstructed = replay(
                &self.journal,
                &self.profile,
                self.state.series.as_ref(),
                &self.key,
                through,
                None,
            )?
            .0;
            &reconstructed
        };
        let current = review(state)?;
        let baseline =
            if scanned_after > 0 && changes.first_date.is_some() && current.brief.is_some() {
                let (before, _) = replay(
                    &self.journal,
                    &self.profile,
                    self.state.series.as_ref(),
                    &self.key,
                    scanned_after,
                    None,
                )?;
                observations(&review(&before)?)
                    .map(|(point, kind, reference)| {
                        (
                            (point.bar.bar.date.clone(), kind),
                            signature(point, reference),
                        )
                    })
                    .collect()
            } else {
                BTreeMap::new()
            };

        let binding = &self.profile.binding;
        let quality = format!("{:?}", self.profile.quality).to_lowercase();
        let scope = key(&[
            &binding.namespace,
            &binding.instance,
            &binding.instrument,
            &binding.series,
            &binding.timeframe,
            &quality,
            DETECTOR,
        ]);
        let mut ids = BTreeSet::new();
        let mut conditions = Vec::new();
        let mut conditions_omitted = 0_usize;
        if let Some(first_changed_date) = changes.first_date.as_deref() {
            for (point, kind, reference) in observations(&current) {
                let bar = &point.bar.bar;
                if bar.date.as_str() < first_changed_date {
                    continue;
                }
                let prior = baseline.get(&(bar.date.clone(), kind));
                if prior == Some(&signature(point, reference)) {
                    continue;
                }
                let id = format!("recovery.condition.v1:{scope}:{kind}:{}", bar.date);
                if !ids.insert(id.clone()) {
                    continue;
                }
                if conditions.len() == CONDITION_LIMIT {
                    conditions_omitted += 1;
                    continue;
                }
                conditions.push(json!({
                    "id": id, "kind": kind,
                    "origin": "retrospectively_reconstructed",
                    "reconstruction_quality": "observed_daily_ohlcv_only",
                    "status": if prior.is_some() { "revised" } else { "new_in_view" },
                    "event_time": bar.date, "event_time_basis": "daily_bar_date_only",
                    "detected_at": detected_at.to_string(), "available_at": detected_at.to_string(),
                    "close": bar.close.to_string(), "volume": bar.volume.to_string(),
                    "notification_delivery": "not_enqueued",
                }));
            }
        }
        let (gaps, gaps_omitted) = calendar_gaps(state);
        let snapshot = state.snapshot(&self.profile)?;
        let last = state.bars.last().map(|last| &last.bar);
        let reviewed_enabled = state.periods.contains(&21) && state.periods.contains(&50);
        let review_readiness = if !reviewed_enabled {
            "not_configured"
        } else if current.brief.is_some() {
            "ready_from_observed_bars"
        } else if last.is_none() {
            "no_observed_bars"
        } else {
            "warming_up"
        };
        let ema_readiness = if last.is_none() {
            "no_observed_bars"
        } else if state.plan.values().iter().all(Option::is_some) {
            "ready_from_observed_bars"
        } else {
            "warming_up"
        };
        let current_readiness = match (review_readiness, ema_readiness) {
            (_, "no_observed_bars") => "no_observed_bars",
            ("warming_up", _) | (_, "warming_up") => "warming_up",
            _ => "ready_from_observed_bars",
        };
        let ema: Vec<_> = state.periods.iter().zip(state.plan.values()).map(|(period, value)| {
            json!({"period":period.to_string(), "value":value.map(|price| price.to_string())})
        }).collect();
        let generation = format!("recovery.view.v1:{scope}:{through}");
        let outputs = output_readiness(
            state,
            snapshot.as_ref(),
            &current,
            &generation,
            last.map(|bar| bar.date.as_str()),
        );
        let payload = json!({
            "schema_version": "tit/recovery-report/v1",
            "scope": {
                "namespace": binding.namespace, "instance": binding.instance,
                "instrument": binding.instrument, "series": binding.series,
                "timeframe": binding.timeframe, "source_quality": quality,
                "price_scale": "4", "detector_version": DETECTOR,
                "numerical_contract": terminal_analytics::NUMERICAL_CONTRACT,
                "graph_version": terminal_application::snapshot::GRAPH_VERSION,
            },
            "recovery_generation": generation,
            "config_revision": state.revision.to_string(),
            "detected_at": detected_at.to_string(), "available_at": detected_at.to_string(),
            "cursor": {
                "after": after.to_string(), "scanned_after": scanned_after.to_string(),
                "through_ingested": through.to_string(), "through_applied": state.seq.to_string(),
                "omitted_prefix": (scanned_after - after).to_string(),
                "view_input_available_at": (through != 0).then(|| state.available_at.to_string()),
            },
            "changed_inputs": {
                "daily_closes": changes.closes.to_string(),
                "daily_corrections": changes.corrections.to_string(),
                "config_activations": changes.activations.to_string(),
                "first_affected_bar_date": changes.first_date,
                "last_affected_bar_date": changes.last_date,
                "first_input_available_at": changes.first_available.map(|time| time.to_string()),
                "last_input_available_at": changes.last_available.map(|time| time.to_string()),
            },
            "candle_context": {
                "current_readiness": current_readiness,
                "review_readiness": review_readiness, "ema_readiness": ema_readiness,
                "readiness_basis": "observed_bars_not_market_freshness",
                "historical_completeness": "unverified_session_coverage",
                "as_of": last.map(|bar| bar.date.as_str()),
                "expected_as_of": null, "source_delay": null,
                "observed_bar_count": state.bars.len().to_string(),
                "close": last.map(|bar| bar.close.to_string()),
                "ema": ema,
                "atr": snapshot.as_ref().and_then(|s| s.atr).map(|value| value.to_string()),
                "rsi": snapshot.as_ref().and_then(|s| s.rsi).map(|value| value.to_string()),
            },
            "tick_context": {
                "current_readiness": "unavailable",
                "historical_completeness": "no_intraday_tick_evidence",
                "reason": "daily_ohlcv_cannot_reconstruct_tick_path_order_book_or_cascade",
            },
            "output_readiness": outputs,
            "coverage_gaps": gaps,
            "calendar_gaps_omitted": gaps_omitted.to_string(),
            "conditions": conditions, "conditions_omitted": conditions_omitted.to_string(),
            "notification_policy": {
                "mode": "summary_only", "enqueue_live_alerts": false,
                "prior_delivery_status": "not_inspected", "condition_identity": "stable_within_scope",
            },
            "limits": {
                "input_records": INPUT_LIMIT.to_string(), "calendar_gaps": GAP_LIMIT.to_string(),
                "conditions": CONDITION_LIMIT.to_string(), "response_bytes": BYTE_LIMIT.to_string(),
                "review_window": "bounded_reviewed_v1_tail_not_an_exhaustive_alert_log",
                "calendar_note": "calendar intervals may be non-trading days; no calendar or provider freshness verification",
            },
        });
        let bytes =
            serde_json::to_vec(&payload).map_err(|_| Error::Invalid("recovery report encoding"))?;
        if bytes.len() > BYTE_LIMIT {
            return Err(Error::Capacity("recovery report bytes"));
        }
        Ok(bytes)
    }

    fn known_through(&self, detected_at: i64) -> Result<u64, Error> {
        if self.state.available_at <= detected_at {
            return Ok(self.applied);
        }
        // Availability is monotone in this runtime's ingest order, including
        // ties. The event date/timestamp is deliberately not the search key.
        let mut page = Vec::with_capacity(1);
        let (mut low, mut high) = (0, self.applied);
        while low < high {
            let sequence = low + (high - low).div_ceil(2);
            self.journal
                .read_events_into(&self.key.stream, sequence - 1, 1, &mut page)
                .map_err(storage)?;
            let [entry] = page.as_slice() else {
                return Err(Error::Invalid("missing recovery cursor"));
            };
            if entry.record.sequence != sequence {
                return Err(Error::Invalid("recovery cursor discontinuity"));
            }
            if persistence::availability(entry)? <= detected_at {
                low = sequence;
            } else {
                high = sequence - 1;
            }
        }
        Ok(low)
    }

    fn recovery_changes(
        &self,
        mut after: u64,
        through: u64,
        detected_at: i64,
    ) -> Result<Changes, Error> {
        let mut changes = Changes::default();
        let mut page = Vec::<JournalEntry>::with_capacity(BATCH);
        while after < through {
            let limit = (through - after).min(BATCH as u64) as usize;
            self.journal
                .read_events_into(&self.key.stream, after, limit, &mut page)
                .map_err(storage)?;
            if page.is_empty() || page.len() > limit {
                return Err(Error::Invalid("missing recovery change page"));
            }
            for entry in &page {
                let record = &entry.record;
                let available = persistence::availability(entry)?;
                if after.checked_add(1) != Some(record.sequence)
                    || available > detected_at
                    || changes
                        .last_available
                        .is_some_and(|prior| prior > available)
                    || record.payload.len() > MAX_RECORD_BYTES
                {
                    return Err(Error::Invalid("recovery change continuity"));
                }
                let event: Event = serde_json::from_slice(&record.payload)
                    .map_err(|_| Error::Invalid("recovery change schema"))?;
                let kind = entry
                    .metadata
                    .as_ref()
                    .ok_or(Error::Invalid("missing recovery envelope"))?;
                match (event, kind.event_type.as_str(), kind.finality) {
                    (
                        Event::CandleClosed { date, .. },
                        "CandleClosed" | "DataCorrected",
                        Finality::Final,
                    ) => {
                        if kind.event_type == "DataCorrected" {
                            changes.corrections += 1;
                        } else {
                            changes.closes += 1;
                        }
                        changes.add_date(date);
                    }
                    (Event::ConfigActivated { .. }, "ConfigActivated", Finality::NotApplicable) => {
                        changes.activations += 1
                    }
                    _ => return Err(Error::Invalid("recovery envelope kind")),
                }
                changes.first_available.get_or_insert(available);
                changes.last_available = Some(available);
                after = record.sequence;
            }
        }
        Ok(changes)
    }
}

#[derive(Default)]
struct Changes {
    closes: usize,
    corrections: usize,
    activations: usize,
    first_date: Option<String>,
    last_date: Option<String>,
    first_available: Option<i64>,
    last_available: Option<i64>,
}

impl Changes {
    fn add_date(&mut self, date: String) {
        if self.first_date.as_ref().is_none_or(|first| &date < first) {
            self.first_date = Some(date.clone());
        }
        if self.last_date.as_ref().is_none_or(|last| &date > last) {
            self.last_date = Some(date);
        }
    }
}

fn review(state: &State) -> Result<ReviewedSeries, Error> {
    analyze_reviewed_v1(DAY, &state.bars, &state.periods)
        .map_err(computation)?
        .into_iter()
        .next()
        .ok_or(Error::Invalid("missing daily review"))
}

fn observations(
    review: &ReviewedSeries,
) -> impl Iterator<Item = (&MultiscalePoint, &'static str, f64)> {
    review
        .brief
        .iter()
        .flat_map(|brief| &brief.events)
        .map(|event| {
            let kind = match event.kind {
                ObservationKind::CrossUp => "close_cross_up",
                ObservationKind::CrossDown => "close_cross_down",
                ObservationKind::BreakHigh => "close_break_high",
                ObservationKind::BreakLow => "close_break_low",
                ObservationKind::Volume => "daily_volume",
            };
            (&review.series.points[event.index], kind, event.reference)
        })
}

fn signature(point: &MultiscalePoint, reference: f64) -> (i64, i64, u64) {
    let bar = &point.bar.bar;
    (bar.close, bar.volume, reference.to_bits())
}

fn key(parts: &[&str]) -> String {
    let mut result = String::new();
    for part in parts {
        result.push_str(&format!("{}:{part}", part.len()));
    }
    result
}

fn calendar_gaps(state: &State) -> (Vec<Value>, usize) {
    let mut gaps = vec![json!({"channel":"ticks", "kind":"no_intraday_evidence"})];
    let mut omitted = 0;
    for pair in state.bars.windows(2) {
        let left = &pair[0].bar.date;
        let right = &pair[1].bar.date;
        if next_date(left).as_deref() != Some(right.as_str()) {
            if gaps.len() == GAP_LIMIT + 1 {
                omitted += 1;
            } else {
                gaps.push(json!({
                    "channel": "daily_ohlcv", "kind": "unverified_calendar_interval",
                    "after_bar_date": left, "before_bar_date": right,
                }));
            }
        }
    }
    (gaps, omitted)
}

fn next_date(date: &str) -> Option<String> {
    let year: u32 = date.get(..4)?.parse().ok()?;
    let month: u32 = date.get(5..7)?.parse().ok()?;
    let day: u32 = date.get(8..10)?.parse().ok()?;
    let next = format!("{year:04}-{month:02}-{:02}", day + 1);
    if terminal_domain::validate_date(&next, 0).is_ok() {
        Some(next)
    } else if month == 12 {
        Some(format!("{:04}-01-01", year + 1))
    } else {
        Some(format!("{year:04}-{:02}-01", month + 1))
    }
}

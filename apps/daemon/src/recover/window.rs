//! Two cuts of an independently scheduled daily group. ISS has no event
//! sequence here: only the requested, re-observed candles can be attested.
use crate::Failure;
use serde_json::{json, Value};
use std::{
    num::{NonZeroU32, NonZeroU64, NonZeroUsize},
    time::{Duration, Instant},
};
use terminal_data::{
    coverage::{
        GapKind, HistoryCoverage, HistoryRequest, PullStatus, PullWait, RecordedBackfill,
        RecordedPull,
    },
    identity::{Adjustment, Label, TimeRange},
    provider::{InputRequirement, MarketDataProvider, Operation, ReadTransport},
    recovery::{
        plan::{Dependency, Evidence, Plan},
        readiness::{Readiness, ScheduledInput},
        CandleLedger, RevisionEffect, RevisionPolicy,
    },
};
use terminal_provider_moex::PreparedDaily;
use terminal_storage::memory::MemoryJournal;

type Source<'a, T> = (&'a str, usize, PreparedDaily<T>);
const MAX_HISTORY_CALLS: usize = 128;
const MAX_BATCH: usize = 128;

struct Input {
    ledger: CandleLedger,
    coverage: Vec<HistoryCoverage>,
    observed_at: Option<i64>,
    first_correction: Option<i64>,
}

pub(super) struct Cut<'a> {
    pub as_of: i64,
    pub expected_as_of: Option<i64>,
    pub evaluated_at: i64,
    pub inputs: Vec<InputCut<'a>>,
}

pub(super) struct InputCut<'a> {
    pub name: &'a str,
    pub required: bool,
    pub readiness: Readiness,
}

impl Input {
    fn new(request: &HistoryRequest) -> Self {
        Self {
            ledger: CandleLedger::new(request.series().clone(), request.scope().clone()),
            coverage: Vec::new(),
            observed_at: None,
            first_correction: None,
        }
    }

    fn read<T: ReadTransport>(
        &mut self,
        source: &PreparedDaily<T>,
        request: HistoryRequest,
        calls: &mut usize,
    ) -> Result<(), Failure> {
        // Public ISS does not establish a right to retain a market archive.
        // One ephemeral partition is enough for the current page sequence.
        let journal = MemoryJournal::default();
        let job = RecordedBackfill::open(
            &journal,
            request,
            &Label::new("iss-replay")?,
            NonZeroU32::MIN,
            NonZeroU64::MIN,
        )?;
        let mut pull = RecordedPull::new(
            job,
            NonZeroUsize::new(12).unwrap(),
            Duration::from_millis(250),
        );
        let start = Instant::now();
        loop {
            if *calls >= MAX_HISTORY_CALLS {
                return Err("ISS group history request limit".into());
            }
            let now = start.elapsed();
            let before = pull.attempts();
            pull.step(source.provider(), now)?;
            *calls += pull.attempts() - before;
            match pull.status() {
                PullStatus::Complete => break,
                PullStatus::Ready => continue,
                // This one-shot CLI can wait for a short provider hint. Do
                // not truncate a longer one, or spin on an incomplete cut.
                PullStatus::Waiting {
                    until,
                    reason: PullWait::Provider(_),
                } if *until <= Duration::from_secs(2) => {
                    std::thread::sleep(until.saturating_sub(now));
                }
                status => {
                    let job = pull.recorded().job();
                    return Err(format!(
                        "ISS {:?}: {status:?}; first unconfirmed slot {:?}",
                        job.request().range(),
                        job.coverage().gaps.first()
                    )
                    .into());
                }
            }
        }
        let job = pull.published().ok_or("unapplied ISS batch")?;
        for candle in job.candles() {
            let observed = candle.provenance.observed_at;
            if self.observed_at.is_some_and(|last| observed < last) {
                return Err("regressing ISS receipt time".into());
            }
            self.observed_at = Some(observed);
            let effect = self
                .ledger
                .record(
                    job.request().series(),
                    candle.clone(),
                    RevisionPolicy::AuthoritativeRefetch,
                )
                .map_err(|error| format!("ISS revision at {}: {error:?}", candle.slot.start()))?;
            if let RevisionEffect::ReplayFrom(at) = effect {
                self.first_correction = Some(self.first_correction.map_or(at, |old| old.min(at)));
            }
        }
        self.coverage.push(job.coverage());
        Ok(())
    }
}

/// Nothing reads from a partially recomputed group. The JSON snapshot owns
/// the first result before any input is touched by the second pass.
pub(super) fn recover<T: ReadTransport>(
    sources: &[Source<'_, T>],
    prefix: usize,
    overlap: usize,
    mut evaluate: impl FnMut(
        &[Vec<i64>],
        &[TimeRange],
        Option<i64>,
        &Cut<'_>,
    ) -> Result<(Value, Vec<Value>), Failure>,
) -> Result<Value, Failure> {
    let start = Instant::now();
    let slots = sources.first().ok_or("no ISS input")?.2.request().slots();
    if !(1..slots.len()).contains(&prefix) || !(1..=prefix).contains(&overlap) {
        return Err("invalid ISS prefix or overlap".into());
    }
    let mut inputs = Vec::with_capacity(sources.len());
    let mut initial = Vec::with_capacity(sources.len());
    for (_, _, prepared) in sources {
        let request = prepared.request();
        if request.slots() != slots {
            return Err("incompatible group session schedules".into());
        }
        initial.push(
            HistoryRequest::new(
                request.series().clone(),
                request.scope().clone(),
                TimeRange::new(slots[0].start(), slots[prefix - 1].end())?,
                slots[..prefix].to_vec(),
            )
            .map_err(|err| format!("invalid ISS window: {err:?}"))?,
        );
        inputs.push(Input::new(request));
    }
    let mut calls = 0;
    let mut read =
        |requests: Vec<&HistoryRequest>, correction_bars: usize| -> Result<Value, Failure> {
            let expected = requests[0].slots();
            // There are no persisted computational checkpoints in this command.
            let key = Label::new("iss-replay")?;
            let dependencies = sources
                .iter()
                .zip(&inputs)
                .zip(requests.iter())
                .map(|(((_, warmup_bars, prepared), input), &desired)| {
                    let shape = &desired.series().shape;
                    Ok((
                        Dependency {
                            desired,
                            warmup_bars: *warmup_bars,
                            state_key: &key,
                            checkpoints: &[],
                        },
                        Evidence {
                            catalog: prepared.catalog(),
                            symbol: &shape.instrument.code,
                            calendar: shape.calendar.as_ref().ok_or("missing calendar")?,
                            adjustment: &Adjustment::Raw,
                            previous: &input.coverage,
                            interrupted_slot: None,
                            correction_bars,
                        },
                    ))
                })
                .collect::<Result<Vec<_>, Failure>>()?;
            let plan = Plan::build(&dependencies, NonZeroUsize::new(MAX_BATCH).unwrap())
                .map_err(|err| format!("ISS recovery plan: {err:?}"))?;
            let mut columns = Vec::with_capacity(sources.len());
            for ((input, (name, _, prepared)), planned) in
                inputs.iter_mut().zip(sources).zip(plan.inputs())
            {
                let first = input.coverage.len();
                for batch in planned.batches() {
                    input
                        .read(prepared, batch, &mut calls)
                        .map_err(|err| format!("{name}: {err}"))?;
                }
                // Count each boundary candle only once, even when two adjacent
                // batches both attest it. Old coverage cannot attest a fresh read.
                let from = if correction_bars == 0 {
                    0
                } else {
                    expected.len() - correction_bars
                };
                let mut verified = expected[from..].iter().peekable();
                for slot in input.coverage[first..]
                    .iter()
                    .flat_map(|part| &part.verified_slots)
                {
                    verified.next_if_eq(&slot);
                }
                if verified.peek().is_some()
                    || !input
                        .ledger
                        .latest()
                        .map(|c| c.slot)
                        .eq(expected.iter().copied())
                {
                    return Err(format!("{name}: incomplete ISS candle cut").into());
                }
                let closes = input
                    .ledger
                    .latest()
                    .map(|c| prepared.bar(c).map(|bar| bar.close))
                    .collect::<Result<Vec<_>, _>>()?;
                columns.push(closes);
            }
            let evaluated_at = inputs
                .iter()
                .filter_map(|input| input.observed_at)
                .max()
                .ok_or("no verified ISS receipt")?;
            let mut cut = Cut {
                as_of: expected.last().unwrap().end(),
                expected_as_of: None,
                evaluated_at,
                inputs: Vec::with_capacity(sources.len()),
            };
            let mut evidence = Vec::with_capacity(sources.len());
            for ((name, warmup, prepared), input) in sources.iter().zip(&inputs) {
                let request = prepared.request();
                let capability = prepared
                    .provider()
                    .describe_capabilities(request.series(), request.range().start());
                let requirement = InputRequirement {
                    shape: request.series().shape.clone(),
                    operation: Operation::History,
                    history: None, // Depth is proven by the supplied schedule and the published cut.
                    warmup_bars: *warmup,
                    required: true,
                    require_realtime: false,
                };
                let readiness = ScheduledInput {
                    request,
                    published: &input.ledger,
                    capability: &capability,
                    finality: prepared.finality_policy(),
                    at: evaluated_at,
                    sla_seconds: None, // Public ISS history has no verified current-delivery SLA.
                }
                .assess(&requirement)
                .map_err(|error| format!("{name}: scheduled readiness {error:?}"))?;
                if readiness.as_of != Some(cut.as_of) || readiness.verified_bars != expected.len() {
                    return Err(format!("{name}: inconsistent published cut evidence").into());
                }
                if cut.inputs.is_empty() {
                    cut.expected_as_of = readiness.expected_as_of;
                } else if cut.expected_as_of != readiness.expected_as_of {
                    return Err("incompatible group readiness targets".into());
                }
                let gaps: Vec<_> = readiness
                    .gaps
                    .iter()
                    .map(|(slot, kind)| {
                        json!({
                            "start":slot.start().to_string(), "end":slot.end().to_string(),
                            "reason":match kind {
                                GapKind::MissingBar => "not_in_published_cut",
                                GapKind::ProvisionalBar => "provisional_bar",
                            },
                        })
                    })
                    .collect();
                evidence.push(json!({
                "input":name, "series":request.series().key(), "warmup_bars":warmup,
                "required":requirement.required,
                "as_of":readiness.as_of.map(|at| at.to_string()),
                "expected_as_of":readiness.expected_as_of.map(|at| at.to_string()),
                "current_readiness":readiness.current,
                "reconstruction_readiness":readiness.reconstruction,
                "source_delay":readiness.source_delay().map(|seconds| seconds.to_string()),
                "received_at":input.observed_at.map(|v| v.to_string()),
                "correction_from":input.first_correction.map(|v| v.to_string()),
                "verified_bars":readiness.verified_bars, "expected_bars":readiness.expected_bars,
                "coverage_gaps":gaps,
                "reread_bars":correction_bars.saturating_sub(slots.len()-prefix)
            }));
                cut.inputs.push(InputCut {
                    name,
                    required: requirement.required,
                    readiness,
                });
            }
            let correction = inputs
                .iter()
                .filter_map(|input| input.first_correction)
                .min();
            let (snapshot, output_readiness) = evaluate(&columns, expected, correction, &cut)?;
            Ok(json!({
                "schema":"terminal.group.recovery.v1", "mode":"REPLAY",
                "as_of":cut.as_of.to_string(),
                "expected_as_of":cut.expected_as_of.map(|at| at.to_string()),
                "requested_as_of":slots.last().unwrap().end().to_string(),
                "evaluated_at":evaluated_at.to_string(),
                "event_completeness":"UNKNOWN", "inputs":evidence,
                "snapshot":snapshot, "output_readiness":output_readiness,
            }))
        };
    let mut last = read(initial.iter().collect(), 0)?;
    let first_ms = start.elapsed().as_millis();
    let now = sources.iter().map(|(_, _, p)| p.request()).collect();
    match read(now, slots.len() - prefix + overlap) {
        Ok(mut complete) => {
            complete["status"] = json!("OVERLAP_ONLY");
            last = complete;
        }
        Err(error) => {
            last["status"] = json!("DEGRADED");
            last["reason"] = json!(error.to_string());
        }
    }
    last["history_calls"] = json!(calls);
    last["first_cut_ms"] = json!(first_ms.to_string());
    last["elapsed_ms"] = json!(start.elapsed().as_millis().to_string());
    Ok(last)
}

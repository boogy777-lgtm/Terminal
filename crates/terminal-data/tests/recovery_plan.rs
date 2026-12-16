use std::{collections::HashMap, num::NonZeroUsize};
use terminal_data::{
    catalog::AdmissionError,
    coverage::{GapKind, HistoryCoverage, HistoryRequest},
    identity::{catalog::*, *},
    provider::{StreamScope, Terminator},
    recovery::{
        plan::{Dependency, ErrorKind, Evidence, Plan, MAX_EVIDENCE, MAX_INPUTS, MAX_SLOTS},
        Checkpoint,
    },
};

#[path = "../../../TESTS/performance/meter.rs"]
pub mod meter;

fn l(s: &str) -> Label {
    Label::new(s).unwrap()
}
fn r(a: i64, b: i64) -> TimeRange {
    TimeRange::new(a, b).unwrap()
}
fn v(id: &str, version: u32) -> Versioned {
    Versioned { id: l(id), version }
}

struct Fixture {
    request: HistoryRequest,
    catalog: Catalog,
    calendar: Versioned,
    adjustment: Adjustment,
    symbol: Label,
    key: Label,
}

impl Fixture {
    fn new(starts: &[i64]) -> Self {
        let calendar = v("moscow", 1);
        let adjustment = Adjustment::CorporateActions(v("splits", 1));
        let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", "moex").unwrap();
        series.shape.price_unit = PriceUnit::Currency(l("RUB"));
        series.shape.quantity_unit = QuantityUnit::Shares;
        series.shape.calendar = Some(calendar.clone());
        series.shape.adjustment = adjustment.clone();
        let scope = StreamScope {
            connection: l("conn"),
            stream: l("candles"),
            epoch: 7,
            mapping_version: 1,
        };
        let slots: Vec<_> = starts.iter().map(|&s| r(s, s + 60)).collect();
        let range = r(slots[0].start(), slots.last().unwrap().end());
        let request = HistoryRequest::new(series.clone(), scope, range, slots).unwrap();
        let mut catalog = Catalog::default();
        catalog
            .insert_instrument(CatalogInstrument {
                terms: InstrumentTerms {
                    instrument: series.shape.instrument.clone(),
                    display_symbol: l("SBER"),
                    base: None,
                    quote: l("RUB"),
                    calendar: calendar.clone(),
                    price_step: "0.01".parse().unwrap(),
                    quantity_step: "1".parse().unwrap(),
                    contract_size: None,
                },
                price_unit: PriceUnit::Currency(l("RUB")),
                quantity_unit: QuantityUnit::Shares,
                fields: HashMap::new(),
            })
            .unwrap();
        catalog
            .insert_mapping(ProviderSymbolMapping {
                provider: l("moex"),
                instrument: series.shape.instrument.clone(),
                symbol: l("native"),
                version: 1,
                valid: range,
            })
            .unwrap();
        Self {
            request,
            catalog,
            calendar,
            adjustment,
            symbol: l("native"),
            key: l("ema-seed-v1"),
        }
    }
    fn input<'a, 'b>(
        &'a self,
        previous: &'b [HistoryCoverage],
        checkpoints: &'a [Checkpoint],
        warmup_bars: usize,
        correction_bars: usize,
        interrupted_slot: Option<i64>,
    ) -> (Dependency<'a>, Evidence<'b>)
    where
        'a: 'b,
    {
        (
            Dependency {
                desired: &self.request,
                warmup_bars,
                state_key: &self.key,
                checkpoints,
            },
            Evidence {
                catalog: &self.catalog,
                symbol: &self.symbol,
                calendar: &self.calendar,
                adjustment: &self.adjustment,
                previous,
                interrupted_slot,
                correction_bars,
            },
        )
    }
    fn checkpoint(&self, at: i64) -> Checkpoint {
        Checkpoint {
            state_key: self.key.clone(),
            series: self.request.series().clone(),
            route_epoch: self.request.scope().epoch,
            applied_through: at,
        }
    }
    fn coverage(
        &self,
        verified: &[usize],
        gaps: &[(usize, GapKind)],
        terminal: bool,
    ) -> HistoryCoverage {
        HistoryCoverage {
            series: self.request.series().clone(),
            scope: self.request.scope().clone(),
            requested: self.request.range(),
            pagination: terminal.then_some(Terminator::UnpaginatedResponse),
            verified_slots: verified.iter().map(|&i| self.request.slots()[i]).collect(),
            gaps: gaps
                .iter()
                .map(|&(i, k)| (self.request.slots()[i], k))
                .collect(),
        }
    }
}

fn starts(plan: &Plan<'_>, input: usize) -> Vec<Vec<i64>> {
    plan.inputs()[input]
        .batches()
        .map(|b| b.slots().iter().map(|s| s.start()).collect())
        .collect()
}
fn max(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).unwrap()
}

#[test]
fn positional_inputs_keep_exact_cold_seeds_and_overlap_within_runs() {
    let a = Fixture::new(&[0, 60, 120, 300, 360]);
    let b = Fixture::new(&[0, 60, 120, 180]);
    let plan = Plan::build(
        &[a.input(&[], &[], 4, 0, None), b.input(&[], &[], 2, 0, None)],
        max(2),
    )
    .unwrap();
    assert_eq!(
        starts(&plan, 0),
        vec![vec![0, 60], vec![60, 120], vec![300, 360]]
    );
    assert_eq!(
        starts(&plan, 1),
        vec![vec![0, 60], vec![60, 120], vec![120, 180]]
    );
    assert_eq!(
        plan.inputs()
            .iter()
            .map(|p| p.warmup_bars)
            .collect::<Vec<_>>(),
        [4, 2]
    );
    assert_eq!(
        starts(
            &Plan::build(&[a.input(&[], &[], 5, 0, None)], max(1)).unwrap(),
            0
        ),
        vec![vec![0], vec![60], vec![120], vec![300], vec![360]]
    );
    assert_eq!(
        Plan::build(&[a.input(&[], &[], 6, 0, None)], max(3))
            .unwrap_err()
            .kind,
        ErrorKind::InsufficientWarmup
    );
}

#[test]
fn checkpoint_is_exact_and_precedes_correction_and_holes() {
    let f = Fixture::new(&[0, 60, 120, 180, 240, 300]);
    let checkpoints = [
        f.checkpoint(0),
        f.checkpoint(120),
        f.checkpoint(240),
        f.checkpoint(241),
    ];
    let coverage = [f.coverage(&[0, 1, 3, 4, 5], &[(2, GapKind::MissingBar)], true)];
    let p = Plan::build(&[f.input(&coverage, &checkpoints, 5, 2, None)], max(4)).unwrap();
    assert_eq!(p.inputs()[0].checkpoint, Some(&checkpoints[0]));
    assert_eq!(p.inputs()[0].warmup_bars, 0);
    assert_eq!(starts(&p, 0), vec![vec![120], vec![240, 300]]);
    let p = Plan::build(&[f.input(&[], &checkpoints, 5, 0, None)], max(4)).unwrap();
    assert_eq!(p.inputs()[0].checkpoint, Some(&checkpoints[2]));
    assert_eq!(starts(&p, 0), vec![vec![300]]);
    let p = Plan::build(&[f.input(&[], &checkpoints, 5, 0, Some(120))], max(10)).unwrap();
    assert_eq!(p.inputs()[0].checkpoint, Some(&checkpoints[0]));
}

#[test]
fn stale_and_unfinished_coverage_cannot_prove_slots_or_hide_a_provisional() {
    let f = Fixture::new(&[0, 60, 120, 180]);
    let mut stale = f.coverage(&[0, 1, 2, 3], &[], true);
    stale.scope.epoch += 1;
    let open = f.coverage(&[0, 1, 2, 3], &[(2, GapKind::ProvisionalBar)], false);
    let cps = [f.checkpoint(60), f.checkpoint(120)];
    let p = Plan::build(&[f.input(&[stale, open], &cps, 4, 0, None)], max(10)).unwrap();
    assert_eq!(p.inputs()[0].checkpoint, Some(&cps[0]));
    assert_eq!(starts(&p, 0), vec![vec![120, 180]]);
    let explicit_hole = f.coverage(&[0, 2, 3], &[], true);
    let p = Plan::build(&[f.input(&[explicit_hole], &cps, 4, 0, None)], max(10)).unwrap();
    assert!(p.inputs()[0].checkpoint.is_none());
    assert_eq!(starts(&p, 0), vec![vec![60]]);
}

#[test]
fn identity_admission_and_errors_identify_input() {
    let a = Fixture::new(&[0, 60, 120]);
    let b = Fixture::new(&[0, 60, 120]);
    let mut bad = b.input(&[], &[], 1, 0, None);
    let calendar = v("moscow", 2);
    bad.1.calendar = &calendar;
    let e = Plan::build(&[a.input(&[], &[], 1, 0, None), bad], max(3)).unwrap_err();
    assert_eq!((e.index, e.kind), (1, ErrorKind::MetadataMismatch));
    let bad_action = Adjustment::CorporateActions(v("other-splits", 1));
    let mut bad = b.input(&[], &[], 1, 0, None);
    bad.1.adjustment = &bad_action;
    assert_eq!(
        Plan::build(&[bad], max(3)).unwrap_err().kind,
        ErrorKind::MetadataMismatch
    );
    let symbol = l("wrong");
    let mut bad = b.input(&[], &[], 1, 0, None);
    bad.1.symbol = &symbol;
    assert_eq!(
        Plan::build(&[bad], max(3)).unwrap_err().kind,
        ErrorKind::Admission(AdmissionError::SymbolMismatch)
    );
    assert_eq!(
        Plan::build(&[b.input(&[], &[], 1, 0, Some(1))], max(3))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidInterruptedSlot
    );
    let mut old = b.checkpoint(120);
    old.state_key = l("ema-seed-v0");
    let old = [old];
    let p = Plan::build(&[b.input(&[], &old, 3, 0, None)], max(4)).unwrap();
    assert!(p.inputs()[0].checkpoint.is_none());
    assert_eq!(starts(&p, 0), vec![vec![0, 60, 120]]);
}

#[test]
fn shared_limits_reject_unbounded_input() {
    let f = Fixture::new(&[0, 60, 120]);
    let inputs: Vec<_> = (0..=MAX_INPUTS)
        .map(|_| f.input(&[], &[], 1, 0, None))
        .collect();
    let e = Plan::build(&inputs, max(2)).unwrap_err();
    assert_eq!((e.index, e.kind), (MAX_INPUTS, ErrorKind::TooManyInputs));
    let starts: Vec<_> = (0..=MAX_SLOTS).map(|n| n as i64 * 60).collect();
    let big = Fixture::new(&starts);
    assert_eq!(
        Plan::build(&[big.input(&[], &[], 1, 0, None)], max(1))
            .unwrap_err()
            .kind,
        ErrorKind::LimitExceeded
    );
    let checkpoints = vec![f.checkpoint(0); MAX_EVIDENCE + 1];
    assert_eq!(
        Plan::build(&[f.input(&[], &checkpoints, 1, 0, None)], max(1))
            .unwrap_err()
            .kind,
        ErrorKind::LimitExceeded
    );
}

#[test]
fn each_identity_and_mapping_is_checked_and_foreign_state_is_never_used() {
    let f = Fixture::new(&[0, 60, 120]);
    let mut stale = f.coverage(&[0, 1, 2], &[], true);
    stale.scope.mapping_version += 1;
    let mut other_series = f.coverage(&[0, 1, 2], &[], true);
    other_series.series.shape.adjustment = Adjustment::CorporateActions(v("splits", 2));
    let mut other_epoch = f.checkpoint(120);
    other_epoch.route_epoch += 1;
    let mut other_action = f.checkpoint(120);
    other_action.series.shape.adjustment = Adjustment::CorporateActions(v("splits", 2));
    let checkpoints = [other_epoch, other_action];
    let plan = Plan::build(
        &[f.input(&[stale, other_series], &checkpoints, 3, 0, None)],
        max(4),
    )
    .unwrap();
    assert!(plan.inputs()[0].checkpoint.is_none());
    assert_eq!(starts(&plan, 0), vec![vec![0, 60, 120]]);

    let mut bad_scope = f.request.scope().clone();
    bad_scope.mapping_version += 1;
    let bad_request = HistoryRequest::new(
        f.request.series().clone(),
        bad_scope,
        f.request.range(),
        f.request.slots().to_vec(),
    )
    .unwrap();
    let mut bad = f.input(&[], &[], 1, 0, None);
    bad.0.desired = &bad_request;
    assert_eq!(
        Plan::build(&[bad], max(2)).unwrap_err().kind,
        ErrorKind::Admission(AdmissionError::MappingNotValidForRange)
    );
}

#[test]
fn terminal_unnamed_trailing_and_empty_holes_invalidate_checkpoints() {
    let f = Fixture::new(&[0, 60, 120, 180]);
    let checkpoints = [f.checkpoint(60), f.checkpoint(120), f.checkpoint(180)];
    let trailing = [f.coverage(&[0, 1], &[], true)];
    let p = Plan::build(&[f.input(&trailing, &checkpoints, 4, 0, None)], max(4)).unwrap();
    assert_eq!(p.inputs()[0].checkpoint, Some(&checkpoints[0]));
    assert_eq!(starts(&p, 0), vec![vec![120, 180]]);

    let empty = [f.coverage(&[], &[], true)];
    let p = Plan::build(&[f.input(&empty, &checkpoints, 4, 0, None)], max(4)).unwrap();
    assert!(p.inputs()[0].checkpoint.is_none());
    assert_eq!(starts(&p, 0), vec![vec![0, 60, 120, 180]]);

    let uncovered = Plan::build(&[f.input(&[], &checkpoints, 4, 0, None)], max(4)).unwrap();
    assert_eq!(uncovered.inputs()[0].checkpoint, Some(&checkpoints[2]));
    assert_eq!(uncovered.inputs()[0].batches().len(), 0);
}

#[test]
#[ignore = "process-wide allocator: run this exact test alone"]
fn pages_materialize_lazily_and_checkpoint_is_borrowed() {
    use meter::Counts;
    const LONG_ID: usize = 1_000_003;
    let starts: Vec<_> = (0..96).map(|i| i * 60).collect();
    let f = Fixture::new(&starts);
    let mut scope = f.request.scope().clone();
    scope.connection = l(&"x".repeat(LONG_ID));
    let request = HistoryRequest::new(
        f.request.series().clone(),
        scope,
        f.request.range(),
        f.request.slots().to_vec(),
    )
    .unwrap();
    let checkpoints = [f.checkpoint(0)];
    let mut previous = Vec::new();
    let mut input = f.input(&previous, &checkpoints, 1, 0, None);
    input.0.desired = &request;
    let before = Counts::begin_peak();
    let plan = Plan::build(&[input], max(1)).unwrap();
    let plan_peak = before.peak_since();
    assert!(plan_peak < 64 * 1024);
    let input = &plan.inputs()[0];
    assert!(std::ptr::eq(input.checkpoint.unwrap(), &checkpoints[0]));
    let mut pages = input.batches();
    assert_eq!(pages.len(), 95);
    let reading = Counts::begin_peak();
    let first = pages.next().unwrap();
    assert_eq!(first.slots(), &[r(60, 120)]);
    assert_eq!(first.scope().connection.as_str().len(), LONG_ID);
    drop(first);
    assert_eq!(pages.len(), 94);
    let last = pages.next_back().unwrap();
    assert_eq!(last.slots(), &[r(95 * 60, 96 * 60)]);
    drop(last);
    let peak = reading.peak_since();
    let used = reading.since();
    assert!(peak < LONG_ID + 4096);
    assert!(used.alloc_bytes + used.realloc_bytes < 2 * LONG_ID + 8192);
    assert_eq!(used.retained_delta, 0);
    previous.push(f.coverage(&[], &[], true));
    println!("95 pages: plan peak={plan_peak}, first+last={used:?}, page peak={peak}");
}

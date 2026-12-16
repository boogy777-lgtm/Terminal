use super::*;
use crate::journal_fixture::{close, profile};
use terminal_application::{journal::Journal, snapshot::Delivery, Ema};
use terminal_graph::{
    EmaFactory, Factory, Kernel, KernelFault, KernelIo, ModuleManifest, NodeContract, Param,
    Parameter, PreparedKernel, Registry, StepContext, Value,
};
use terminal_storage::memory::MemoryJournal;

struct PanickingEma;

impl Factory for PanickingEma {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            build: "runtime-test.panicking-ema.v1",
            ..EmaFactory.manifest()
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        let mut contract = EmaFactory.describe(parameters)?;
        contract.storage_bytes = PreparedKernel::inline_storage_bytes::<FaultKernel>();
        Ok(contract)
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        let period = parameters
            .iter()
            .find_map(|parameter| match (parameter.name, parameter.value) {
                ("period", Param::Int(period)) => usize::try_from(period).ok(),
                _ => None,
            })
            .ok_or("period")?;
        PreparedKernel::new(FaultKernel, Ema::new(period))
    }
}

struct FaultKernel;

impl Kernel for FaultKernel {
    type State = Ema;
    type Change = Ema;

    fn process(
        &self,
        state: &Ema,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<Ema, KernelFault> {
        assert!(
            context.mode != Mode::Live || context.sequence != 25,
            "private fault payload"
        );
        let mut next = *state;
        let value = match io.input(0)? {
            Value::I64(close) => next.update(close).map_or(Value::Missing, Value::F64),
            Value::Missing => Value::Missing,
            _ => return Err(KernelFault::InputIndex(0)),
        };
        io.output(0, value)?;
        Ok(next)
    }

    fn commit(&self, state: &mut Ema, change: Ema) {
        *state = change;
    }

    fn retained_heap_bytes(&self, _: &Ema) -> Option<usize> {
        Some(0)
    }
}

#[test]
fn live_kernel_unwind_isolates_owner_until_recovery() {
    let journal = MemoryJournal::default();
    let clean_journal = MemoryJournal::default();
    let mut profile = profile();
    profile.periods = vec![21];
    let mut profile_b = profile.clone();
    profile_b.binding.instance = "two".into();
    let mut a = Runtime::open(journal.clone(), profile.clone()).unwrap();
    let mut b = Runtime::open(journal.clone(), profile_b.clone()).unwrap();
    let mut clean = Runtime::open(clean_journal, profile.clone()).unwrap();
    assert_ne!(a.key.stream, b.key.stream);
    assert_ne!(a.key.namespace, b.key.namespace);
    let initial: Vec<_> = (0..24).map(close).collect();
    for runtime in [&mut a, &mut b, &mut clean] {
        assert_eq!(runtime.ingest(&initial).unwrap(), initial.len());
    }

    let mut registry = Registry::new();
    registry.register(PanickingEma).unwrap();
    let mut plan = CandlePlan::for_frame_in(
        &registry,
        &profile.periods,
        plan_budget(profile.budget),
        Interval::Day,
        profile.revision,
    )
    .unwrap();
    for (index, row) in initial.iter().enumerate() {
        plan.step(index as u64 + 1, row.bar.close, Mode::Replay)
            .unwrap();
    }
    a.state.plan = plan;

    let reader = a.reader();
    let before = reader.snapshot().unwrap();
    let prior_alerts = a.pending_alerts(100).unwrap();
    let checkpoint_a = journal.checkpoint(&a.key, None).unwrap().unwrap();
    let checkpoint_b = journal.checkpoint(&b.key, None).unwrap().unwrap();
    assert_eq!(checkpoint_a.applied_cursor, before.seq);
    assert_eq!(journal.cursor(&a.key.stream).unwrap(), before.seq);
    assert_eq!(journal.cursor(&b.key.stream).unwrap(), before.seq);
    let before_b = b.snapshot().unwrap();
    let mut subscriber = a.subscribe().unwrap();
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(_)));
    let mut subscriber_b = b.subscribe().unwrap();
    assert!(matches!(subscriber_b.poll().unwrap(), Delivery::Resync(_)));

    let mut next = close(24);
    let ema = before.ema[0].1.unwrap();
    let price = if (initial[23].bar.close as f64) < ema {
        1_000_000_000
    } else {
        1
    };
    next.bar.open = price;
    next.bar.high = price;
    next.bar.low = price;
    next.bar.close = price;
    let detected_at = 1_800_000_000_000;
    let error = a.ingest_observed(&next, detected_at).unwrap_err();
    assert!(
        matches!(error, Error::Computation(ref message) if message == "graph computation panicked")
    );
    assert_eq!(a.bar_count(), 24);
    assert_eq!(a.revision(), profile.revision);
    assert_eq!(reader.snapshot().unwrap().as_ref(), before.as_ref());
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert!(matches!(
        a.ingest_observed(&next, detected_at),
        Err(Error::Closed)
    ));
    assert!(matches!(a.pending_alerts(100), Err(Error::Closed)));
    assert!(matches!(
        a.evaluation(&initial[0].bar.date),
        Err(Error::Closed)
    ));
    assert_eq!(
        journal.pending_outbox(&a.key.namespace, 100).unwrap(),
        prior_alerts
    );
    assert_eq!(
        journal.checkpoint(&a.key, None).unwrap(),
        Some(checkpoint_a)
    );
    // The failed input was durably appended, but was not projected.
    assert_eq!(journal.cursor(&a.key.stream).unwrap(), before.seq + 1);
    assert_eq!(journal.cursor(&b.key.stream).unwrap(), before.seq);
    assert_eq!(
        journal.checkpoint(&b.key, None).unwrap(),
        Some(checkpoint_b)
    );
    assert_eq!(b.snapshot().unwrap().as_ref(), before_b.as_ref());
    assert!(matches!(subscriber_b.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(a.historical(before.seq).unwrap().unwrap(), *before);

    assert_eq!(b.ingest_observed(&next, detected_at).unwrap(), 1);
    assert_eq!(b.bar_count(), 25);
    assert_eq!(b.snapshot().unwrap().seq, before_b.seq + 1);
    assert!(matches!(subscriber_b.poll().unwrap(), Delivery::Next(_)));
    assert_eq!(journal.cursor(&a.key.stream).unwrap(), before.seq + 1);
    assert_eq!(journal.cursor(&b.key.stream).unwrap(), before_b.seq + 1);
    assert_eq!(
        journal
            .checkpoint(&a.key, None)
            .unwrap()
            .unwrap()
            .applied_cursor,
        before.seq
    );
    assert_eq!(
        journal
            .checkpoint(&b.key, None)
            .unwrap()
            .unwrap()
            .applied_cursor,
        before_b.seq + 1
    );
    assert_eq!(
        journal.pending_outbox(&a.key.namespace, 100).unwrap(),
        prior_alerts
    );
    assert_eq!(clean.ingest_observed(&next, detected_at).unwrap(), 1);
    let expected = clean.snapshot().unwrap();
    let expected_alerts = clean.pending_alerts(100).unwrap();
    assert_eq!(expected_alerts.len(), 1);
    let b_alerts = b.pending_alerts(100).unwrap();
    assert_eq!(b_alerts.len(), 1);
    assert_ne!(b_alerts[0].id, expected_alerts[0].id);
    assert_eq!(b_alerts[0].payload, expected_alerts[0].payload);
    let mut expected_b = expected.as_ref().clone();
    expected_b.binding = profile_b.binding.clone();
    drop(b);
    let mut restored_b = Runtime::open(journal.clone(), profile_b).unwrap();
    assert_eq!(restored_b.snapshot().unwrap().as_ref(), &expected_b);
    assert_eq!(restored_b.pending_alerts(100).unwrap(), b_alerts);
    assert_eq!(restored_b.ingest_observed(&next, detected_at).unwrap(), 0);
    assert_eq!(restored_b.pending_alerts(100).unwrap(), b_alerts);
    drop(a);
    let mut recovered = Runtime::open(journal.clone(), profile).unwrap();
    assert_eq!(recovered.snapshot().unwrap().as_ref(), expected.as_ref());
    assert_eq!(recovered.pending_alerts(100).unwrap(), expected_alerts);
    assert_eq!(recovered.ingest_observed(&next, detected_at).unwrap(), 0);
    assert_eq!(recovered.pending_alerts(100).unwrap(), expected_alerts);
    assert_eq!(
        journal.cursor(&recovered.key.stream).unwrap(),
        before.seq + 1
    );
    assert!(prior_alerts.is_empty());
}

#[test]
fn bound_plan_identity_survives_every_rebuild_and_restore() {
    use terminal_domain::identity::{
        Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned,
    };
    let journal = MemoryJournal::default();
    let mut profile = profile();
    let mut series = SeriesId::stock("MOEX", "TQBR", "test", "provider").unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: Label::new("MOEX").unwrap(),
        version: 1,
    });
    profile.binding.series = series.key();
    let mut runtime =
        Runtime::open_bound(journal.clone(), profile.clone(), series.clone()).unwrap();
    let check = |runtime: &Runtime<MemoryJournal>| {
        let expected = State::compile(
            &profile.binding,
            Some(&series),
            &runtime.state.periods,
            runtime.state.revision,
            plan_budget(profile.budget),
        )
        .unwrap();
        let legacy = State::compile(
            &profile.binding,
            None,
            &runtime.state.periods,
            runtime.state.revision,
            plan_budget(profile.budget),
        )
        .unwrap();
        assert!(runtime.state.plan.state_compatible(&expected));
        assert!(!runtime.state.plan.state_compatible(&legacy));
    };
    check(&runtime);
    let first = close(0);
    let last = close(2);
    runtime.ingest(&[first.clone(), last]).unwrap();
    let mut inserted = close(1);
    inserted.available_at = 4;
    runtime.ingest(&[inserted]).unwrap();
    check(&runtime);
    let mut correction = first;
    correction.revision = 2;
    correction.available_at = 5;
    correction.bar.high += 1;
    correction.bar.close += 1;
    runtime.ingest(&[correction]).unwrap();
    check(&runtime);
    runtime.configure(1, vec![3], 6).unwrap();
    check(&runtime);
    let (historical, _) = replay(&journal, &profile, Some(&series), &runtime.key, 2, None).unwrap();
    let expected = State::compile(
        &profile.binding,
        Some(&series),
        &historical.periods,
        historical.revision,
        plan_budget(profile.budget),
    )
    .unwrap();
    assert!(historical.plan.state_compatible(&expected));
    drop(runtime);
    let runtime = Runtime::open_bound(journal, profile, series).unwrap();
    let expected = State::compile(
        &runtime.profile.binding,
        runtime.state.series.as_ref(),
        &runtime.state.periods,
        runtime.state.revision,
        plan_budget(runtime.profile.budget),
    )
    .unwrap();
    assert!(runtime.state.plan.state_compatible(&expected));
}

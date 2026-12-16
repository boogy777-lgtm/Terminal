use crate::{
    graph::{add, reserve, size_overflow},
    *,
};
use std::{mem::size_of, num::NonZeroU64};
use terminal_application::Ema;
use terminal_domain::identity::{Channel, Resolution, SeriesId};

const CLOSE_TYPE: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::FixedPrice {
        currency: *b"RUB",
        scale: 4,
    },
    timeframe: Timeframe::Bars {
        interval: Interval::Day,
        confirmed: true,
    },
};
const COUNT_TYPE: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};
const GAP: Port = Port {
    name: "gap_before",
    ty: PortType {
        scalar: Scalar::Bool,
        unit: Unit::None,
        timeframe: Timeframe::Event,
    },
};

/// Streaming FerroChart EMA. `close_type` selects confirmed fixed-price bars
/// or signed event counts. Counts require the `gap_before` input.
pub struct EmaFactory;

impl EmaFactory {
    /// The standard confirmed daily fixed-price input used by the candle profile.
    pub const DEFAULT_CLOSE: PortType = CLOSE_TYPE;

    pub const MODULE: ModuleRef<'static> = ModuleRef {
        id: "indicator.ema",
        version: 1,
    };
}

fn settings(parameters: &[Parameter<'_>]) -> Result<(usize, PortType), String> {
    let mut period = None;
    let mut ty = None;
    for parameter in parameters {
        match (parameter.name, parameter.value) {
            ("period", Param::Int(n)) if period.is_none() => {
                let n = i32::try_from(n).map_err(|_| "period must be in 1..=i32::MAX")?;
                period = usize::try_from(n).ok().filter(|n| *n != 0);
                if period.is_none() {
                    return Err("period must be in 1..=i32::MAX".into());
                }
            }
            ("close_type", Param::Port(port))
                if ty.is_none()
                    && port.valid()
                    && port.scalar == Scalar::I64
                    && matches!(
                        (port.unit, port.timeframe),
                        (Unit::Count, Timeframe::Event)
                            | (
                                Unit::FixedPrice { .. },
                                Timeframe::Bars {
                                    confirmed: true,
                                    ..
                                }
                            )
                    ) =>
            {
                ty = Some(port);
            }
            _ => return Err(format!("invalid EMA parameter {}", parameter.name)),
        }
    }
    Ok((
        period.ok_or("period is required")?,
        ty.unwrap_or(CLOSE_TYPE),
    ))
}

impl Factory for EmaFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: Self::MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 2,
            build: "ferrochart-indicators.0.8.0.ema.v2",
            capabilities: &[],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        let (period, close) = settings(parameters)?;
        let mut inputs = vec![Port {
            name: "close",
            ty: close,
        }];
        let storage_bytes = if close == COUNT_TYPE {
            inputs.push(GAP);
            PreparedKernel::inline_storage_bytes::<EmaKernel<Counts>>()
        } else {
            PreparedKernel::inline_storage_bytes::<EmaKernel<Price>>()
        };
        Ok(NodeContract {
            inputs,
            outputs: vec![Port {
                name: "ema",
                ty: PortType {
                    scalar: Scalar::F64,
                    ..close
                },
            }],
            timing: Timing::Instant,
            warmup_events: period,
            storage_bytes,
            scratch_words: 0,
            max_events: 0,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        let (period, source) = settings(parameters)?;
        let initial = Ema::new(period);
        if source == COUNT_TYPE {
            PreparedKernel::new(EmaKernel(Counts(initial)), initial)
        } else {
            PreparedKernel::new(EmaKernel(Price), initial)
        }
    }
}

trait EmaInput: Send + 'static {
    fn advance(&self, state: &mut Ema, io: &mut KernelIo<'_>) -> Result<Option<f64>, KernelFault>;
}

struct Price;

impl EmaInput for Price {
    fn advance(&self, state: &mut Ema, io: &mut KernelIo<'_>) -> Result<Option<f64>, KernelFault> {
        match io.input(0)? {
            Value::I64(close) => Ok(state.update(close)),
            Value::Missing => Ok(None),
            _ => Err(KernelFault::InputIndex(0)),
        }
    }
}

struct Counts(Ema);

impl EmaInput for Counts {
    fn advance(&self, state: &mut Ema, io: &mut KernelIo<'_>) -> Result<Option<f64>, KernelFault> {
        match (io.input(0)?, io.input(1)?) {
            (Value::I64(count), Value::Bool(gap)) if count.unsigned_abs() <= 1 << 53 => {
                if gap {
                    *state = self.0;
                }
                Ok(state.update_scalar(count as f64))
            }
            (Value::Missing | Value::I64(_), Value::Missing | Value::Bool(_)) => {
                // Exact source counts remain in the journal even when this
                // projection cannot represent one. Restart from the next input.
                *state = self.0;
                Ok(None)
            }
            _ => Err(KernelFault::InputIndex(0)),
        }
    }
}

struct EmaKernel<I>(I);

impl<I: EmaInput> Kernel for EmaKernel<I> {
    type State = Ema;
    type Change = Ema;

    fn process(
        &self,
        state: &Ema,
        _: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<Ema, KernelFault> {
        let mut next = *state;
        let value = self.0.advance(&mut next, io)?;
        io.output(0, value.map_or(Value::Missing, Value::F64))?;
        Ok(next)
    }

    fn commit(&self, state: &mut Ema, change: Ema) {
        *state = change;
    }

    fn retained_heap_bytes(&self, _: &Ema) -> Option<usize> {
        Some(0)
    }
}

/// Compiled, sequential close-to-EMA graph with values in supplied period order.
pub struct CandlePlan {
    plan: Plan,
    close_handle: Option<SeriesHandle>,
    values: Vec<Option<f64>>,
    allocated_bytes: usize,
}

impl CandlePlan {
    /// Check the bound daily input contract without allocating or opening state.
    pub fn accepts_daily_series(series: &SeriesId) -> bool {
        series.is_explicit()
            && series.shape.channel == Channel::Candles
            && matches!(&series.shape.resolution, Resolution::Calendar(day)
                if day.id.as_str() == "day" && day.version == 1)
            && crate::series::price_unit_matches(series, CLOSE_TYPE)
    }

    pub fn compile(periods: &[i32], budget_bytes: usize) -> Result<Self, CompileError> {
        Self::for_frame(periods, budget_bytes, Interval::Day, 1)
    }

    pub fn for_frame(
        periods: &[i32],
        budget_bytes: usize,
        interval: Interval,
        generation: u64,
    ) -> Result<Self, CompileError> {
        let mut registry = Registry::new();
        registry.register(EmaFactory)?;
        Self::for_frame_in(&registry, periods, budget_bytes, interval, generation)
    }

    /// Compile with a trusted registry providing the EMA interface.
    pub fn for_frame_in(
        registry: &Registry,
        periods: &[i32],
        budget_bytes: usize,
        interval: Interval,
        generation: u64,
    ) -> Result<Self, CompileError> {
        Self::build(registry, periods, budget_bytes, interval, generation, None)
    }

    /// Compile confirmed daily candles against their actual series identity.
    /// The caller must validate the series against its instrument catalog.
    pub fn for_daily_series(
        periods: &[i32],
        budget_bytes: usize,
        generation: u64,
        owner: BoundIdentity<'_>,
        series: &SeriesId,
    ) -> Result<Self, CompileError> {
        if !Self::accepts_daily_series(series) {
            return Err(CompileError::new(
                "series",
                CompileErrorKind::InvalidDefinition(
                    "expected explicit calendar day v1 candles in RUB",
                ),
            ));
        }
        let mut registry = Registry::new();
        registry.register(EmaFactory)?;
        Self::build(
            &registry,
            periods,
            budget_bytes,
            Interval::Day,
            generation,
            Some((owner, series)),
        )
    }

    fn build(
        registry: &Registry,
        periods: &[i32],
        budget_bytes: usize,
        interval: Interval,
        generation: u64,
        binding: Option<(BoundIdentity<'_>, &SeriesId)>,
    ) -> Result<Self, CompileError> {
        let close_type = PortType {
            timeframe: Timeframe::Bars {
                interval,
                confirmed: true,
            },
            ..CLOSE_TYPE
        };
        for (index, &period) in periods.iter().enumerate() {
            if period <= 0 {
                return Err(CompileError::new(
                    format!("periods[{index}]"),
                    CompileErrorKind::InvalidParameter("period must be positive".into()),
                ));
            }
        }
        let values_bytes = periods
            .len()
            .checked_mul(size_of::<Option<f64>>())
            .ok_or_else(size_overflow)?;
        let min_kernel_bytes = periods
            .len()
            .checked_mul(PreparedKernel::inline_storage_bytes::<EmaKernel<Price>>())
            .ok_or_else(size_overflow)?;
        let mut admission = Admission::new(budget_bytes);
        admission.check(add(values_bytes, min_kernel_bytes)?)?;
        let mut values = reserve(periods.len())?;
        values.resize(periods.len(), None);
        admission.retained_snapshot_bytes = values
            .capacity()
            .checked_mul(size_of::<Option<f64>>())
            .ok_or_else(size_overflow)?;

        const BINDING: &[Binding<'static>] = &[Binding {
            port: "close",
            source: Source::Input("close"),
        }];
        let names: Vec<_> = (0..periods.len())
            .map(|index| format!("ema-{index}"))
            .collect();
        let params: Vec<_> = periods
            .iter()
            .map(|&period| {
                [
                    Parameter {
                        name: "period",
                        value: Param::Int(period.into()),
                    },
                    Parameter {
                        name: "close_type",
                        value: Param::Port(close_type),
                    },
                ]
            })
            .collect();
        let factory = registry
            .resolve(EmaFactory::MODULE)
            .map_err(|kind| CompileError::new("ema", kind))?;
        for parameters in &params {
            let contract = factory.describe(parameters).map_err(|error| {
                CompileError::new("ema", CompileErrorKind::InvalidParameter(error))
            })?;
            if contract.inputs
                != [Port {
                    name: "close",
                    ty: close_type,
                }]
                || contract.outputs
                    != [Port {
                        name: "ema",
                        ty: PortType {
                            scalar: Scalar::F64,
                            ..close_type
                        },
                    }]
                || contract.timing != Timing::Instant
            {
                return Err(CompileError::new(
                    "ema",
                    CompileErrorKind::InvalidDefinition("EMA interface"),
                ));
            }
        }
        let nodes: Vec<_> = names
            .iter()
            .zip(&params)
            .map(|(name, parameters)| NodeSpec {
                id: name,
                module: EmaFactory::MODULE,
                parameters,
                bindings: BINDING,
                trigger: None,
            })
            .collect();
        let outputs: Vec<_> = names
            .iter()
            .map(|id| Source::Node { id, port: "ema" })
            .collect();
        let spec = GraphSpec {
            generation,
            triggers: &[TriggerSpec {
                id: "bar",
                kind: TriggerKind::BarClose,
            }],
            inputs: &[InputSpec {
                id: "close",
                trigger: "bar",
                ty: close_type,
            }],
            nodes: &nodes,
            outputs: &outputs,
            capabilities: &[],
        };
        let (plan, close_handle) = if let Some((owner, series)) = binding {
            let (plan, handles) = compile_bound(
                registry,
                &spec,
                admission,
                owner,
                &[SeriesBinding {
                    input: "close",
                    series,
                    ty: close_type,
                    calendar_interval: Some(Interval::Day),
                    time_policy: "daily.closed.v1",
                }],
            )?;
            (plan, Some(handles[0]))
        } else {
            (compile(registry, &spec, admission)?, None)
        };
        let allocated_bytes = add(plan.allocated_bytes(), admission.retained_snapshot_bytes)?;
        Ok(Self {
            plan,
            close_handle,
            values,
            allocated_bytes,
        })
    }

    /// Accepts any positive initial sequence; thereafter IDs must strictly
    /// increase. Gaps are allowed; the owner is responsible for data coverage.
    pub fn push(&mut self, sequence: u64, close: i64) -> Result<&[Option<f64>], StepError> {
        self.step(sequence, close, Mode::Live)
    }

    pub fn step(
        &mut self,
        sequence: u64,
        close: i64,
        mode: Mode,
    ) -> Result<&[Option<f64>], StepError> {
        self.evaluate(sequence, None, 0, close, mode)?;
        Ok(self.values())
    }

    /// Evaluate a journal record. The owner must enforce record uniqueness.
    /// `order` is monotonic even when journal causes decrease during replay.
    pub fn step_record(
        &mut self,
        order: u64,
        cause: u64,
        revision: u32,
        close: i64,
        mode: Mode,
    ) -> Result<EvaluationId, StepError> {
        let cause = NonZeroU64::new(cause).ok_or(StepError::InvalidCause)?;
        self.evaluate(order, Some(cause), revision, close, mode)
    }

    fn evaluate(
        &mut self,
        sequence: u64,
        journal_record: Option<NonZeroU64>,
        revision: u32,
        close: i64,
        mode: Mode,
    ) -> Result<EvaluationId, StepError> {
        let context = StepContext {
            trigger: TriggerId(0),
            sequence,
            journal_record,
            time: 0,
            revision: u64::from(revision),
            generation: self.plan.generation(),
            mode,
        };
        let snapshot = match self.close_handle {
            Some(handle) => {
                let inputs = [SeriesValue {
                    handle,
                    value: Value::I64(close),
                }];
                self.plan.step_bound(context, &inputs, 0)?
            }
            None => self
                .plan
                .step_positional(context, &[Value::I64(close)], 0)?,
        };
        let evaluation_id = snapshot
            .evaluation_id()
            .expect("successful step has context");
        for (index, (value, output)) in self.values.iter_mut().zip(snapshot.values).enumerate() {
            *value = match output {
                Value::F64(v) => Some(*v),
                Value::Missing => None,
                _ => {
                    return Err(StepError::Kernel {
                        node: NodeId(index),
                        fault: KernelFault::OutputType(0),
                    })
                }
            };
        }
        Ok(evaluation_id)
    }

    pub fn state_compatible(&self, other: &Self) -> bool {
        self.plan.state_compatible(&other.plan)
    }

    pub fn values(&self) -> &[Option<f64>] {
        &self.values
    }

    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_domain::identity::{Adjustment, Label, PriceUnit, QuantityUnit, Versioned};

    struct WrongInterface(bool);

    impl Factory for WrongInterface {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest {
                build: "test.wrong-interface",
                ..EmaFactory.manifest()
            }
        }

        fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
            let mut contract = EmaFactory.describe(parameters)?;
            if self.0 {
                contract.inputs[0].ty.scalar = Scalar::F64;
            } else {
                contract.outputs[0].ty.scalar = Scalar::I64;
            }
            Ok(contract)
        }
    }

    #[test]
    fn injected_registry_rejects_wrong_ema_input_and_output_types() {
        for wrong_input in [true, false] {
            let mut registry = Registry::new();
            registry.register(WrongInterface(wrong_input)).unwrap();
            let result = CandlePlan::for_frame_in(&registry, &[21], 1_000_000, Interval::Day, 1);
            assert!(matches!(
                result,
                Err(CompileError {
                    kind: CompileErrorKind::InvalidDefinition("EMA interface"),
                    ..
                })
            ));
        }
    }

    struct ContextFactory;
    struct ContextKernel;

    impl Factory for ContextFactory {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest {
                build: "test.context",
                ..EmaFactory.manifest()
            }
        }

        fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
            let mut contract = EmaFactory.describe(parameters)?;
            contract.storage_bytes = PreparedKernel::inline_storage_bytes::<ContextKernel>();
            Ok(contract)
        }

        fn prepare(&self, _: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
            PreparedKernel::new_checkpointable(ContextKernel, ())
        }
    }

    impl Kernel for ContextKernel {
        type State = ();
        type Change = ();

        fn process(
            &self,
            _: &(),
            context: &StepContext,
            io: &mut KernelIo<'_>,
        ) -> Result<(), KernelFault> {
            if io.input(0)? == Value::I64(-1) {
                return Err(KernelFault::Rejected {
                    code: 1,
                    detail: -1,
                });
            }
            let id = context.evaluation_id();
            io.output(
                0,
                Value::F64((id.sequence * 1_000 + context.revision) as f64),
            )
        }
        fn commit(&self, _: &mut (), _: ()) {}
        fn retained_heap_bytes(&self, _: &()) -> Option<usize> {
            Some(0)
        }
    }

    impl CheckpointKernel for ContextKernel {
        fn checkpoint_size(&self, _: &()) -> usize {
            0
        }
        fn write_checkpoint(&self, _: &(), _: &mut [u8]) -> Result<(), CheckpointFault> {
            Ok(())
        }
        fn validate_checkpoint(&self, _: &(), _: &[u8]) -> Result<(), CheckpointFault> {
            Ok(())
        }
        fn restore_checkpoint(&self, _: &mut (), _: &[u8]) {}
    }

    #[test]
    fn record_context_reaches_every_kernel_and_survives_checkpoint() {
        let mut registry = Registry::new();
        registry.register(ContextFactory).unwrap();
        let mut series = SeriesId::stock("v", "b", "s", "p").unwrap();
        series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
        series.shape.quantity_unit = QuantityUnit::Shares;
        series.shape.adjustment = Adjustment::Raw;
        series.shape.calendar = Some(Versioned {
            id: Label::new("calendar").unwrap(),
            version: 1,
        });
        let owner = BoundIdentity {
            namespace: "ns",
            instance: "instance",
        };
        let make = || {
            CandlePlan::build(
                &registry,
                &[1, 2],
                1_000_000,
                Interval::Day,
                5,
                Some((owner, &series)),
            )
            .unwrap()
        };
        let mut plan = make();
        let id = plan.step_record(3, 42, 7, 100, Mode::Live).unwrap();
        assert_eq!(plan.values(), &[Some(42_007.0), Some(42_007.0)]);
        let context = plan.plan.snapshot().context.unwrap();
        assert_eq!(context.evaluation_id(), id);
        assert_eq!(context.sequence, 3);
        assert_eq!(context.revision, 7);
        let checkpoint = plan.plan.checkpoint(1_000_000).unwrap();
        assert!(matches!(
            plan.step_record(4, 20, 8, -1, Mode::Replay),
            Err(StepError::Kernel { .. })
        ));
        assert_eq!(plan.plan.snapshot().context, Some(context));
        assert_eq!(plan.values(), &[Some(42_007.0), Some(42_007.0)]);
        assert_eq!(
            plan.step_record(4, 20, 8, 100, Mode::Replay)
                .unwrap()
                .sequence,
            20
        );
        let mut restored = make();
        restored.plan.restore(&checkpoint).unwrap();
        assert_eq!(restored.plan.snapshot().context, Some(context));
        assert_eq!(restored.plan.snapshot().evaluation_id(), Some(id));
        assert!(matches!(
            restored.step_record(3, 30, 0, 100, Mode::Replay),
            Err(StepError::InvalidSequence { .. })
        ));
        assert_eq!(
            restored
                .step_record(4, 20, 8, 100, Mode::Replay)
                .unwrap()
                .sequence,
            20
        );
        assert_eq!(restored.plan.snapshot(), plan.plan.snapshot());

        let mut positional =
            CandlePlan::for_frame_in(&registry, &[1], 1_000_000, Interval::Day, 5).unwrap();
        let forged = StepContext {
            sequence: 10,
            journal_record: NonZeroU64::new(42),
            ..context
        };
        assert_eq!(
            positional
                .plan
                .step(forged, &[Value::I64(100)], 0)
                .unwrap_err(),
            StepError::ExplicitCauseNotAllowed
        );
        let handle = plan.close_handle.unwrap();
        assert_eq!(
            plan.plan
                .step_series(
                    forged,
                    &[SeriesValue {
                        handle,
                        value: Value::I64(100)
                    }],
                    0
                )
                .unwrap_err(),
            StepError::ExplicitCauseNotAllowed
        );
    }
}

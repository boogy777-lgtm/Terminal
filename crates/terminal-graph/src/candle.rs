use crate::{
    graph::{add, reserve, size_overflow},
    *,
};
use std::mem::size_of;
use terminal_application::Ema;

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

/// Numerical adapter using the existing application EMA, registered like
/// any external crate's factory. Optional `close_type` changes unit/timeframe
/// for a different confirmed fixed-price series.
pub struct EmaFactory;

impl EmaFactory {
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
                    && matches!(port.unit, Unit::FixedPrice { .. })
                    && matches!(
                        port.timeframe,
                        Timeframe::Bars {
                            confirmed: true,
                            ..
                        }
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
            state_version: 1,
            build: "terminal-application.ema.v1",
            capabilities: &[],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        let (period, close) = settings(parameters)?;
        Ok(NodeContract {
            inputs: vec![Port {
                name: "close",
                ty: close,
            }],
            outputs: vec![Port {
                name: "ema",
                ty: PortType {
                    scalar: Scalar::F64,
                    ..close
                },
            }],
            timing: Timing::Instant,
            warmup_events: period,
            storage_bytes: PreparedKernel::inline_storage_bytes::<EmaKernel>(),
            scratch_words: 0,
            max_events: 0,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        let (period, _) = settings(parameters)?;
        PreparedKernel::new(EmaKernel, Ema::new(period))
    }
}

struct EmaKernel;

impl Kernel for EmaKernel {
    type State = Ema;
    type Change = Ema;

    fn process(
        &self,
        state: &Ema,
        _: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<Ema, KernelFault> {
        let mut next = *state;
        let output = match io.input(0)? {
            Value::I64(close) => next.update(close).map_or(Value::Missing, Value::F64),
            Value::Missing => Value::Missing,
            _ => return Err(KernelFault::InputIndex(0)),
        };
        io.output(0, output)?;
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
    values: Vec<Option<f64>>,
    allocated_bytes: usize,
}

impl CandlePlan {
    pub fn compile(periods: &[i32], budget_bytes: usize) -> Result<Self, CompileError> {
        Self::for_frame(periods, budget_bytes, Interval::Day, 1)
    }

    pub fn for_frame(
        periods: &[i32],
        budget_bytes: usize,
        interval: Interval,
        generation: u64,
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
            .checked_mul(PreparedKernel::inline_storage_bytes::<EmaKernel>())
            .ok_or_else(size_overflow)?;
        let mut admission = Admission::new(budget_bytes);
        admission.check(add(values_bytes, min_kernel_bytes)?)?;
        let mut values = reserve(periods.len())?;
        values.resize(periods.len(), None);
        admission.retained_snapshot_bytes = values
            .capacity()
            .checked_mul(size_of::<Option<f64>>())
            .ok_or_else(size_overflow)?;

        let mut registry = Registry::new();
        registry.register(EmaFactory)?;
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
        let plan = compile(&registry, &spec, admission)?;
        let allocated_bytes = add(plan.allocated_bytes(), admission.retained_snapshot_bytes)?;
        Ok(Self {
            plan,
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
        let snapshot = self.plan.step(
            StepContext {
                trigger: TriggerId(0),
                sequence,
                time: 0,
                revision: 0,
                generation: self.plan.generation(),
                mode,
            },
            &[Value::I64(close)],
            0,
        )?;
        for (value, output) in self.values.iter_mut().zip(snapshot.values) {
            *value = match output {
                Value::F64(v) => Some(*v),
                Value::Missing => None,
                _ => unreachable!("checked EMA output schema"),
            };
        }
        Ok(self.values())
    }

    pub fn values(&self) -> &[Option<f64>] {
        &self.values
    }

    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }
}

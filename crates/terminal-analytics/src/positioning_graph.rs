//! Graph adapter for independent, point-in-time positioning snapshots.
//!
//! A plan has no cohort-specific state and may be reused across cohorts. Its
//! sequence is a graph event sequence, not a provider timestamp or revision.
//! The caller selects as-known pairs; the kernel checks continuity and duration
//! against the versioned window policy before publishing a change in stock.

use crate::positioning::{metrics, Measurement, MissingReason, METRICS_VERSION};
use terminal_domain::positioning::Position;
use terminal_graph::*;

const COUNT: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};
// Graph has no contracts-per-person unit. Unit::None represents the raw ratios,
// not percentages; average positions are contracts per directional person.
const RATIO: PortType = PortType {
    scalar: Scalar::F64,
    unit: Unit::None,
    timeframe: Timeframe::Event,
};
const FLAG: PortType = PortType {
    scalar: Scalar::Bool,
    ..RATIO
};
const INPUTS: [Port; 8] = [
    Port {
        name: "net",
        ty: COUNT,
    },
    Port {
        name: "long",
        ty: COUNT,
    },
    Port {
        name: "signed_short",
        ty: COUNT,
    },
    Port {
        name: "long_persons",
        ty: COUNT,
    },
    Port {
        name: "short_persons",
        ty: COUNT,
    },
    Port {
        name: "previous_net",
        ty: COUNT,
    },
    Port {
        name: "previous_time",
        ty: PortType {
            unit: Unit::None,
            ..COUNT
        },
    },
    Port {
        name: "interrupted",
        ty: FLAG,
    },
];
const OUTPUTS: [Port; 7] = [
    Port {
        name: "net",
        ty: COUNT,
    },
    Port {
        name: "imbalance",
        ty: RATIO,
    },
    Port {
        name: "long_share",
        ty: RATIO,
    },
    Port {
        name: "average_long",
        ty: RATIO,
    },
    Port {
        name: "average_short",
        ty: RATIO,
    },
    Port {
        name: "delta_net",
        ty: COUNT,
    },
    Port {
        name: "gap_before",
        ty: FLAG,
    },
];

fn interval(parameters: &[Parameter<'_>]) -> Result<i64, String> {
    match parameters {
        [Parameter {
            name: "max_interval_seconds",
            value: Param::Int(n),
        }] if *n > 0 => Ok(*n),
        _ => Err("expected a positive max_interval_seconds".into()),
    }
}

/// Factory for one stateless positioning snapshot calculation.
pub struct PositionFactory;

impl PositionFactory {
    pub const MODULE: ModuleRef<'static> = ModuleRef {
        id: "positioning.metrics",
        version: METRICS_VERSION,
    };
}

impl Factory for PositionFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: Self::MODULE,
            api_version: MODULE_API_VERSION,
            state_version: METRICS_VERSION,
            build: "terminal-analytics.positioning",
            capabilities: &[],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        interval(parameters)?;
        Ok(NodeContract {
            inputs: INPUTS.to_vec(),
            outputs: OUTPUTS.to_vec(),
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<PositionKernel>(),
            scratch_words: 0,
            max_events: 0,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new(
            PositionKernel {
                max_interval: interval(parameters)?,
            },
            (),
        )
    }
}

struct PositionKernel {
    max_interval: i64,
}

fn output_ratio(value: Measurement) -> Value {
    match value {
        Ok(ratio) => Value::F64(ratio.numerator as f64 / ratio.denominator as f64),
        Err(MissingReason::ZeroDenominator) => Value::Missing,
    }
}

impl Kernel for PositionKernel {
    type State = ();
    type Change = ();

    fn process(
        &self,
        _: &(),
        step: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<(), KernelFault> {
        let mut values = [0; 5];
        for (index, value) in values.iter_mut().enumerate() {
            *value = match io.input(index)? {
                Value::I64(value) => value,
                _ => return Err(KernelFault::InputIndex(index)),
            };
        }
        let position = Position::new(values[0], values[1], values[2], values[3], values[4])
            .map_err(|_| KernelFault::Rejected { code: 1, detail: 0 })?;
        let result = metrics(&position);
        let (delta, gap) = match (io.input(5)?, io.input(6)?, io.input(7)?) {
            (Value::Missing, Value::Missing, Value::Bool(interrupted)) => {
                (Value::Missing, interrupted)
            }
            (Value::I64(old), Value::I64(at), Value::Bool(interrupted)) if at < step.time => {
                if interrupted || step.time.abs_diff(at) > self.max_interval as u64 {
                    (Value::Missing, true)
                } else {
                    let change = result
                        .net
                        .checked_sub(old)
                        .ok_or(KernelFault::Rejected { code: 3, detail: 0 })?;
                    (Value::I64(change), false)
                }
            }
            _ => return Err(KernelFault::Rejected { code: 2, detail: 0 }),
        };
        for (index, value) in [
            Value::I64(result.net),
            output_ratio(result.imbalance),
            output_ratio(result.long_share),
            output_ratio(result.average_long),
            output_ratio(result.average_short),
            delta,
            Value::Bool(gap),
        ]
        .into_iter()
        .enumerate()
        {
            io.output(index, value)?;
        }
        Ok(())
    }

    fn commit(&self, _: &mut (), _: ()) {}

    fn retained_heap_bytes(&self, _: &()) -> Option<usize> {
        Some(0)
    }
}

/// Owned graph output. Ratios are unscaled; averages are contracts/person.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub net: i64,
    pub imbalance: Option<f64>,
    pub long_share: Option<f64>,
    pub average_long: Option<f64>,
    pub average_short: Option<f64>,
    pub delta: Option<i64>,
    pub gap_before: bool,
}

/// A comparison is local to one cohort. A known coverage break also applies
/// to the first complete pair when the start of the requested day is missing.
#[derive(Clone, Copy, Debug, Default)]
pub struct Comparison {
    pub at: i64,
    pub previous: Option<(i64, i64)>, // (UTC seconds, net contracts)
    pub interrupted: bool,
}

/// A compiled graph reusable for sequential snapshots from any cohort.
pub struct PositionPlan {
    plan: Plan,
}

impl PositionPlan {
    pub fn compile(budget_bytes: usize) -> Result<Self, CompileError> {
        Self::with_interval(budget_bytes, crate::positioning::MAX_INTERVAL_SECONDS)
    }

    pub fn with_interval(
        budget_bytes: usize,
        max_interval_seconds: i64,
    ) -> Result<Self, CompileError> {
        let mut registry = Registry::new();
        registry.register(PositionFactory)?;
        let inputs = INPUTS.map(|port| InputSpec {
            id: port.name,
            trigger: "position",
            ty: port.ty,
        });
        let bindings = INPUTS.map(|port| Binding {
            port: port.name,
            source: Source::Input(port.name),
        });
        let outputs = OUTPUTS.map(|port| Source::Node {
            id: "metrics",
            port: port.name,
        });
        let parameters = [Parameter {
            name: "max_interval_seconds",
            value: Param::Int(max_interval_seconds),
        }];
        let spec = GraphSpec {
            generation: u64::from(METRICS_VERSION),
            triggers: &[TriggerSpec {
                id: "position",
                kind: TriggerKind::Research,
            }],
            inputs: &inputs,
            nodes: &[NodeSpec {
                id: "metrics",
                module: PositionFactory::MODULE,
                parameters: &parameters,
                bindings: &bindings,
                trigger: Some("position"),
            }],
            outputs: &outputs,
            capabilities: &[],
        };
        Ok(Self {
            plan: compile(&registry, &spec, Admission::new(budget_bytes))?,
        })
    }

    /// Sequence must be positive and strictly increasing; gaps are allowed.
    /// The caller must enforce point-in-time availability before calling.
    pub fn push(&mut self, sequence: u64, position: &Position) -> Result<Reading, StepError> {
        self.review(sequence, position, Comparison::default())
    }

    pub fn review(
        &mut self,
        sequence: u64,
        position: &Position,
        window: Comparison,
    ) -> Result<Reading, StepError> {
        let (time, net) = window
            .previous
            .map_or((Value::Missing, Value::Missing), |(at, net)| {
                (Value::I64(at), Value::I64(net))
            });
        let snapshot = self.plan.step(
            StepContext {
                trigger: TriggerId(0),
                sequence,
                journal_record: None,
                time: window.at,
                revision: 0,
                generation: self.plan.generation(),
                mode: Mode::Replay,
            },
            &[
                Value::I64(position.net()),
                Value::I64(position.long()),
                Value::I64(position.signed_short()),
                Value::I64(position.long_persons()),
                Value::I64(position.short_persons()),
                net,
                time,
                Value::Bool(window.interrupted),
            ],
            0,
        )?;
        let [Value::I64(net), imbalance, long_share, average_long, average_short, delta, Value::Bool(gap)] =
            snapshot.values
        else {
            unreachable!("checked positioning output schema")
        };
        fn ratio(value: &Value) -> Option<f64> {
            match value {
                Value::F64(value) => Some(*value),
                Value::Missing => None,
                _ => unreachable!("checked positioning output schema"),
            }
        }
        Ok(Reading {
            net: *net,
            imbalance: ratio(imbalance),
            long_share: ratio(long_share),
            average_long: ratio(average_long),
            average_short: ratio(average_short),
            delta: match delta {
                Value::I64(value) => Some(*value),
                Value::Missing => None,
                _ => unreachable!("checked positioning delta schema"),
            },
            gap_before: *gap,
        })
    }

    pub fn allocated_bytes(&self) -> usize {
        self.plan.allocated_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn expected(position: &Position) -> Reading {
        fn convert(value: Measurement) -> Option<f64> {
            match value {
                Ok(ratio) => Some(ratio.numerator as f64 / ratio.denominator as f64),
                Err(MissingReason::ZeroDenominator) => None,
            }
        }
        let result = metrics(position);
        Reading {
            net: result.net,
            imbalance: convert(result.imbalance),
            long_share: convert(result.long_share),
            average_long: convert(result.average_long),
            average_short: convert(result.average_short),
            delta: None,
            gap_before: false,
        }
    }

    #[test]
    fn compiled_metrics_match_exact_source_for_extremes_and_zeroes() {
        let positions = [
            Position::new(0, 0, 0, 0, 0).unwrap(),
            Position::new(i64::MIN, 0, i64::MIN, 0, 1).unwrap(),
            Position::new(-1, i64::MAX, i64::MIN, i64::MAX, 0).unwrap(),
            Position::new(i64::MAX, i64::MAX, 0, 1, i64::MAX).unwrap(),
            Position::new(3, 10, -7, 0, 3).unwrap(),
            Position::new(-3, 7, -10, 2, 0).unwrap(),
            Position::new(0, 5, -5, 2, 2).unwrap(),
        ];
        let mut plan = PositionPlan::compile(1_000_000).unwrap();
        for (index, position) in positions.iter().enumerate() {
            assert_eq!(
                plan.push(index as u64 + 1, position).unwrap(),
                expected(position)
            );
        }
    }

    #[test]
    fn budgets_are_admitted_by_graph() {
        assert!(matches!(
            PositionPlan::compile(0).err().unwrap().kind,
            CompileErrorKind::Budget { .. }
        ));
        let bytes = PositionPlan::compile(1_000_000).unwrap().allocated_bytes();
        assert!(bytes > 0);
        assert!(PositionPlan::compile(bytes).is_ok());
        assert!(PositionPlan::compile(bytes - 1).is_err());
    }

    #[test]
    fn events_are_sequential_stateless_and_do_not_look_ahead() {
        let a = Position::new(3, 10, -7, 2, 3).unwrap();
        let b = Position::new(-9, 1, -10, 1, 2).unwrap();
        let mut plan = PositionPlan::compile(1_000_000).unwrap();
        assert!(matches!(
            plan.push(0, &a),
            Err(StepError::InvalidSequence { .. })
        ));
        let before = plan.push(1, &a).unwrap();
        assert!(matches!(
            plan.push(1, &b),
            Err(StepError::InvalidSequence { .. })
        ));
        assert_eq!(plan.push(3, &b).unwrap(), expected(&b));
        assert_eq!(plan.push(4, &a).unwrap(), before);
        let mut fresh = PositionPlan::compile(1_000_000).unwrap();
        assert_eq!(fresh.push(1, &a).unwrap(), before);
    }

    #[test]
    fn factory_contract_is_versioned_typed_and_stateless() {
        let factory = PositionFactory;
        assert_eq!(factory.manifest().module.version, METRICS_VERSION);
        assert_eq!(factory.manifest().state_version, METRICS_VERSION);
        let contract = factory
            .describe(&[Parameter {
                name: "max_interval_seconds",
                value: Param::Int(300),
            }])
            .unwrap();
        assert!(contract.inputs[..6].iter().all(|port| port.ty == COUNT));
        assert_eq!(contract.outputs[0].ty, COUNT);
        assert!(contract.outputs[1..5].iter().all(|port| port.ty == RATIO));
        assert_eq!(contract.timing, Timing::Instant);
        assert_eq!(contract.warmup_events, 0);
        assert!(factory
            .describe(&[Parameter {
                name: "unexpected",
                value: Param::Int(1)
            }])
            .is_err());
    }

    #[test]
    fn time_window_checks_actual_duration_and_never_crosses_a_break() {
        assert!(PositionPlan::with_interval(65_536, 0).is_err());
        let mut plan = PositionPlan::with_interval(65_536, 300).unwrap();
        let now = Position::new(1, 5, -4, 1, 1).unwrap();
        let window = Comparison {
            at: 400,
            previous: Some((100, 4)),
            interrupted: false,
        };
        assert_eq!(plan.review(1, &now, window).unwrap().delta, Some(-3));
        for (i, sample) in [
            Comparison { at: 401, ..window },
            Comparison {
                interrupted: true,
                ..window
            },
        ]
        .into_iter()
        .enumerate()
        {
            let result = plan.review(i as u64 + 2, &now, sample).unwrap();
            assert!(result.gap_before);
            assert_eq!(result.delta, None);
        }
        for at in [99, 100] {
            assert!(plan.review(4, &now, Comparison { at, ..window }).is_err());
        }
        assert_eq!(plan.review(4, &now, window).unwrap().delta, Some(-3));
    }

    #[test]
    fn invalid_raw_graph_position_is_rejected_without_advancing() {
        let mut plan = PositionPlan::compile(1_000_000).unwrap();
        let context = StepContext {
            trigger: TriggerId(0),
            sequence: 1,
            journal_record: None,
            time: 0,
            revision: 0,
            generation: plan.plan.generation(),
            mode: Mode::Live,
        };
        let invalid = [
            Value::I64(0),
            Value::I64(5),
            Value::I64(-4),
            Value::I64(1),
            Value::I64(1),
            Value::Missing,
            Value::Missing,
            Value::Bool(false),
        ];
        assert!(matches!(
            plan.plan.step(context, &invalid, 0),
            Err(StepError::Kernel {
                fault: KernelFault::Rejected { .. },
                ..
            })
        ));
        let valid = Position::new(1, 5, -4, 1, 1).unwrap();
        assert_eq!(plan.push(1, &valid).unwrap(), expected(&valid));
    }
}

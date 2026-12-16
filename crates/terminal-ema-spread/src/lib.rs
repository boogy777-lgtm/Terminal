#![forbid(unsafe_code)]
//! Portable EMA spread graph block and period-keyed latest value.

use terminal_analytics::spread;
use terminal_domain::multiscale::validate_periods;
use terminal_graph::{
    Factory, Interval, Kernel, KernelFault, KernelIo, ModuleManifest, ModuleRef, NodeContract,
    Parameter, Port, PortType, PreparedKernel, Scalar, StepContext, Timeframe, Timing, Unit, Value,
    MODULE_API_VERSION,
};

pub const PERIODS: [i32; 2] = [21, 50];

/// Select the 21/50 width by period, independently of the order or extra periods.
/// Period keys must satisfy the domain limits, and the two slices must align.
pub fn latest(periods: &[i32], ema: &[Option<f64>]) -> Option<f64> {
    if periods.len() != ema.len() {
        return None;
    }
    validate_periods(periods).ok()?;
    spread(PERIODS.map(|key| {
        periods
            .iter()
            .position(|&period| period == key)
            .and_then(|index| ema[index])
    }))
}

const EMA_TYPE: PortType = PortType {
    scalar: Scalar::F64,
    unit: Unit::FixedPrice {
        currency: *b"RUB",
        scale: 4,
    },
    timeframe: Timeframe::Bars {
        interval: Interval::Day,
        confirmed: true,
    },
};

pub struct SpreadFactory;

impl SpreadFactory {
    pub const MODULE: ModuleRef<'static> = ModuleRef {
        id: "indicator.ema_spread",
        version: 1,
    };
}

fn no_parameters(parameters: &[Parameter<'_>]) -> Result<(), String> {
    if parameters.is_empty() {
        Ok(())
    } else {
        Err("EMA spread takes no parameters".into())
    }
}

impl Factory for SpreadFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: Self::MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "terminal-ema-spread.v1",
            capabilities: &[],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        no_parameters(parameters)?;
        Ok(NodeContract {
            inputs: vec![
                Port {
                    name: "fast",
                    ty: EMA_TYPE,
                },
                Port {
                    name: "slow",
                    ty: EMA_TYPE,
                },
            ],
            outputs: vec![Port {
                name: "spread",
                ty: EMA_TYPE,
            }],
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<SpreadKernel>(),
            scratch_words: 0,
            max_events: 0,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        no_parameters(parameters)?;
        PreparedKernel::new(SpreadKernel, ())
    }
}

struct SpreadKernel;

impl Kernel for SpreadKernel {
    type State = ();
    type Change = ();

    fn process(&self, _: &(), _: &StepContext, io: &mut KernelIo<'_>) -> Result<(), KernelFault> {
        let mut values = [None; 2];
        for (index, value) in values.iter_mut().enumerate() {
            *value = match io.input(index)? {
                Value::F64(number) => Some(number),
                Value::Missing => None,
                _ => return Err(KernelFault::InputIndex(index)),
            };
        }
        io.output(0, spread(values).map_or(Value::Missing, Value::F64))
    }

    fn commit(&self, _: &mut (), _: ()) {}

    fn retained_heap_bytes(&self, _: &()) -> Option<usize> {
        Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_domain::multiscale::{MAX_PERIOD, MAX_PERIODS};
    use terminal_graph::{EmaFactory, Param};

    #[test]
    fn selects_by_period_in_any_order_with_extra_periods() {
        assert_eq!(latest(&[21, 50], &[Some(10.0), Some(13.0)]), Some(3.0));
        assert_eq!(latest(&[50, 21], &[Some(13.0), Some(10.0)]), Some(3.0));
        assert_eq!(
            latest(&[9, 50, 100, 21], &[None, Some(13.0), None, Some(10.0)]),
            Some(3.0)
        );
        assert_eq!(latest(&[21, 50], &[Some(8.0), Some(8.0)]), Some(0.0));
    }

    #[test]
    fn rejects_invalid_keys_alignment_and_unready_or_nonfinite_values() {
        assert_eq!(latest(&[], &[]), None);
        assert_eq!(latest(&[21], &[Some(1.0)]), None);
        assert_eq!(latest(&[21, 50], &[Some(1.0)]), None);
        assert_eq!(latest(&[21], &[Some(1.0), Some(2.0)]), None);
        assert_eq!(latest(&[21, 50], &[None, Some(2.0)]), None);
        assert_eq!(latest(&[50, 21], &[None, Some(2.0)]), None);
        assert_eq!(latest(&[21, 21, 50], &[Some(1.0); 3]), None);
        assert_eq!(latest(&[9, 21, 9, 50], &[Some(1.0); 4]), None);
        assert_eq!(latest(&[0, 21, 50], &[Some(1.0); 3]), None);
        assert_eq!(latest(&[-1, 21, 50], &[Some(1.0); 3]), None);
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(latest(&[21, 50], &[Some(value), Some(1.0)]), None);
            assert_eq!(latest(&[50, 21], &[Some(value), Some(1.0)]), None);
        }
        assert_eq!(latest(&[21, 50], &[Some(-f64::MAX), Some(f64::MAX)]), None);
        assert_eq!(latest(&[50, 21], &[Some(-f64::MAX), Some(f64::MAX)]), None);
    }

    #[test]
    fn respects_domain_period_and_count_limits() {
        assert_eq!(
            latest(&[21, 50, MAX_PERIOD], &[Some(2.0), Some(2.0), None]),
            Some(0.0)
        );
        assert_eq!(
            latest(&[21, 50, MAX_PERIOD + 1], &[Some(2.0), Some(2.0), None]),
            None
        );
        let periods = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 21, 50, 51];
        let values = [Some(1.0); 17];
        assert_eq!(MAX_PERIODS, 16);
        assert_eq!(
            latest(&periods[..MAX_PERIODS], &values[..MAX_PERIODS]),
            Some(0.0)
        );
        assert_eq!(latest(&periods, &values), None);
    }

    #[test]
    fn contract_matches_default_ema_output_and_rejects_parameters() {
        let ema = EmaFactory
            .describe(&[Parameter {
                name: "period",
                value: Param::Int(21),
            }])
            .unwrap();
        let factory = SpreadFactory;
        let contract = factory.describe(&[]).unwrap();
        assert_eq!(factory.manifest().module, SpreadFactory::MODULE);
        assert_eq!(contract.inputs.len(), 2);
        assert_eq!(contract.inputs[0].name, "fast");
        assert_eq!(contract.inputs[1].name, "slow");
        assert!(contract
            .inputs
            .iter()
            .all(|port| port.ty == ema.outputs[0].ty));
        assert_eq!(contract.outputs.len(), 1);
        assert_eq!(contract.outputs[0].name, "spread");
        assert_eq!(contract.outputs[0].ty, ema.outputs[0].ty);
        assert_eq!(contract.timing, Timing::Instant);
        assert_eq!(contract.warmup_events, 0);
        assert_eq!(contract.scratch_words, 0);
        assert_eq!(contract.max_events, 0);
        let parameters = [Parameter {
            name: "period",
            value: Param::Int(21),
        }];
        assert!(factory.describe(&parameters).is_err());
        assert!(factory.prepare(&parameters).is_err());
        assert!(factory.prepare(&[]).is_ok());
    }
}

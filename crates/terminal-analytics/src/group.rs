//! Portable graph factories for anchored levels and experimental estimates.

use crate::structure::fibonacci_price_endpoints;
use terminal_graph::*;

const CLOSE: PortType = EmaFactory::DEFAULT_CLOSE;
const PRICE: PortType = PortType {
    scalar: Scalar::F64,
    ..CLOSE
};

/// A level anchored to two exact graph input sequences.
pub struct AnchorFactory;

impl AnchorFactory {
    pub const MODULE: ModuleRef<'static> = ModuleRef {
        id: "indicator.anchored_fibonacci",
        version: 1,
    };
}

fn sequence(text: &str) -> Option<u64> {
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n != 0)
}

fn anchor_settings(parameters: &[Parameter<'_>]) -> Result<AnchorKernel, String> {
    let (mut from, mut to, mut ratio) = (None, None, None);
    for parameter in parameters {
        match (parameter.name, parameter.value) {
            ("from", Param::Text(text)) if from.is_none() => {
                from = Some(sequence(text).ok_or("invalid from sequence")?);
            }
            ("to", Param::Text(text)) if to.is_none() => {
                to = Some(sequence(text).ok_or("invalid to sequence")?);
            }
            ("ratio", Param::Value(Value::F64(value)))
                if ratio.is_none() && value.is_finite() && (0.0..=10.0).contains(&value) =>
            {
                ratio = Some(value);
            }
            _ => return Err(format!("invalid anchor parameter {}", parameter.name)),
        }
    }
    let from = from.ok_or("from is required")?;
    let to = to.ok_or("to is required")?;
    if from >= to {
        return Err("from must precede to".into());
    }
    Ok(AnchorKernel {
        from,
        to,
        ratio: ratio.ok_or("ratio is required")?,
    })
}

impl Factory for AnchorFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: Self::MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "terminal-analytics.anchored-fibonacci.v1",
            capabilities: &[],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        anchor_settings(parameters)?;
        Ok(NodeContract {
            inputs: vec![Port {
                name: "close",
                ty: CLOSE,
            }],
            outputs: vec![Port {
                name: "level",
                ty: PRICE,
            }],
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<AnchorKernel>(),
            scratch_words: 0,
            max_events: 0,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new(anchor_settings(parameters)?, AnchorState::default())
    }
}

struct AnchorKernel {
    from: u64,
    to: u64,
    ratio: f64,
}

#[derive(Clone, Copy, Default)]
struct AnchorState {
    from: Option<i64>,
    to: Option<i64>,
}

impl Kernel for AnchorKernel {
    type State = AnchorState;
    type Change = AnchorState;

    fn process(
        &self,
        state: &AnchorState,
        step: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<AnchorState, KernelFault> {
        let close = match io.input(0)? {
            Value::I64(close) => Some(close),
            Value::Missing => None,
            _ => return Err(KernelFault::InputIndex(0)),
        };
        let mut next = *state;
        if step.sequence == self.from {
            next.from = close;
        } else if step.sequence == self.to {
            next.to = close;
        }
        let level = if step.sequence >= self.to {
            next.from
                .zip(next.to)
                .map(|(from, to)| Value::F64(fibonacci_price_endpoints(from, to, self.ratio)))
        } else {
            None
        };
        io.output(0, level.unwrap_or(Value::Missing))?;
        Ok(next)
    }

    fn commit(&self, state: &mut AnchorState, change: AnchorState) {
        *state = change;
    }

    fn retained_heap_bytes(&self, _: &AnchorState) -> Option<usize> {
        Some(0)
    }
}

/// Fixed experimental numerical estimate, not a calibrated or AI model.
/// The caller validates the artifact identity referenced by the plan.
pub struct LinearFactory;

impl LinearFactory {
    pub const MODULE: ModuleRef<'static> = ModuleRef {
        id: "model.linear_price",
        version: 1,
    };
}

fn linear_settings(parameters: &[Parameter<'_>]) -> Result<LinearKernel, String> {
    let (mut left, mut right, mut bias, mut artifact) = (None, None, None, None);
    for parameter in parameters {
        match (parameter.name, parameter.value) {
            ("weights_left", Param::Value(Value::F64(value)))
                if left.is_none() && value.is_finite() =>
            {
                left = Some(value)
            }
            ("weights_right", Param::Value(Value::F64(value)))
                if right.is_none() && value.is_finite() =>
            {
                right = Some(value)
            }
            ("bias", Param::Value(Value::F64(value))) if bias.is_none() && value.is_finite() => {
                bias = Some(value)
            }
            ("artifact", Param::Text(value)) if artifact.is_none() && !value.is_empty() => {
                artifact = Some(value);
            }
            _ => return Err(format!("invalid linear parameter {}", parameter.name)),
        }
    }
    artifact.ok_or("artifact is required")?;
    Ok(LinearKernel {
        left: left.ok_or("weights_left is required")?,
        right: right.ok_or("weights_right is required")?,
        bias: bias.ok_or("bias is required")?,
    })
}

impl Factory for LinearFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: Self::MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "terminal-analytics.linear-price.v1",
            capabilities: &["model.linear"],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        linear_settings(parameters)?;
        Ok(NodeContract {
            inputs: vec![
                Port {
                    name: "left",
                    ty: PRICE,
                },
                Port {
                    name: "right",
                    ty: PRICE,
                },
            ],
            outputs: vec![Port {
                name: "estimate",
                ty: PRICE,
            }],
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<LinearKernel>(),
            scratch_words: 0,
            max_events: 0,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new(linear_settings(parameters)?, ())
    }
}

struct LinearKernel {
    left: f64,
    right: f64,
    bias: f64,
}

impl Kernel for LinearKernel {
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
        let output = match (values[0], values[1]) {
            (Some(left), Some(right)) => {
                let result = left * self.left + right * self.right + self.bias;
                if !result.is_finite() {
                    return Err(KernelFault::Rejected { code: 1, detail: 0 });
                }
                Value::F64(result)
            }
            _ => Value::Missing,
        };
        io.output(0, output)
    }

    fn commit(&self, _: &mut (), _: ()) {}

    fn retained_heap_bytes(&self, _: &()) -> Option<usize> {
        Some(0)
    }
}

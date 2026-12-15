use crate::*;

// The fingerprint is diagnostic, not a trust mechanism. The full canonical
// bytes are retained separately for exact in-process checkpoint compatibility.
// Length-prefixed text, tagged values and little-endian integers make both
// independent of std hashers and target pointer width.
struct Fingerprint {
    hash: u64,
    length: Option<usize>,
    identity: Option<Vec<u8>>,
}

impl Fingerprint {
    fn bytes(&mut self, bytes: &[u8]) {
        self.length = self.length.and_then(|n| n.checked_add(bytes.len()));
        if let Some(identity) = &mut self.identity {
            identity.extend_from_slice(bytes);
        }
        for &byte in bytes {
            self.hash = (self.hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }

    fn int(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    fn text(&mut self, value: &str) {
        self.int(value.len() as u64);
        self.bytes(value.as_bytes());
    }

    fn port(&mut self, ty: PortType) {
        self.int(match ty.scalar {
            Scalar::I64 => 0,
            Scalar::F64 => 1,
            Scalar::Bool => 2,
        });
        match ty.unit {
            Unit::None => self.int(0),
            Unit::Count => self.int(1),
            Unit::Percent => self.int(2),
            Unit::FixedPrice { currency, scale } => {
                self.int(3);
                self.bytes(&currency);
                self.bytes(&[scale]);
            }
        }
        match ty.timeframe {
            Timeframe::Event => self.int(0),
            Timeframe::Bars {
                interval,
                confirmed,
            } => {
                self.int(if confirmed { 1 } else { 2 });
                match interval {
                    Interval::Minutes(n) => {
                        self.int(0);
                        self.int(u64::from(n));
                    }
                    Interval::Day => self.int(1),
                    Interval::Week => self.int(2),
                    Interval::Month => self.int(3),
                }
            }
        }
    }

    fn value(&mut self, value: Value) {
        match value {
            Value::Missing => self.int(0),
            Value::I64(n) => {
                self.int(1);
                self.int(n as u64);
            }
            Value::F64(n) => {
                self.int(2);
                self.int(n.to_bits());
            }
            Value::Bool(value) => self.int(if value { 3 } else { 4 }),
        }
    }

    fn source(&mut self, source: Source<'_>) {
        match source {
            Source::Input(id) => {
                self.int(0);
                self.text(id);
            }
            Source::Node { id, port } => {
                self.int(1);
                self.text(id);
                self.text(port);
            }
        }
    }
}

pub(crate) fn fingerprint<'a>(
    spec: &GraphSpec<'_>,
    definitions: impl Iterator<Item = (&'a ModuleManifest, &'a NodeContract)>,
    identity: Option<Vec<u8>>,
) -> (u64, Option<usize>, Option<Vec<u8>>) {
    let mut hash = Fingerprint {
        hash: 0xcbf29ce484222325,
        length: Some(0),
        identity,
    };
    hash.text("terminal-graph/v2");
    hash.int(spec.triggers.len() as u64);
    for trigger in spec.triggers {
        hash.text(trigger.id);
        hash.int(match trigger.kind {
            TriggerKind::BarClose => 0,
            TriggerKind::Quote => 1,
            TriggerKind::News => 2,
            TriggerKind::Calendar => 3,
            TriggerKind::Timer => 4,
            TriggerKind::Research => 5,
        });
    }
    hash.int(spec.inputs.len() as u64);
    for input in spec.inputs {
        hash.text(input.id);
        hash.text(input.trigger);
        hash.port(input.ty);
    }
    hash.int(spec.nodes.len() as u64);
    for (node, (manifest, contract)) in spec.nodes.iter().zip(definitions) {
        let NodeContract {
            inputs,
            outputs,
            timing,
            warmup_events,
            storage_bytes,
            scratch_words,
            max_events,
        } = contract;
        hash.text(node.id);
        hash.text(manifest.module.id);
        hash.int(manifest.module.version.into());
        hash.int(manifest.api_version.into());
        hash.int(manifest.state_version.into());
        hash.text(manifest.build);
        hash.int(manifest.capabilities.len() as u64);
        for capability in manifest.capabilities {
            hash.text(capability);
        }
        hash.text(node.trigger.unwrap_or_default());
        match *timing {
            Timing::Instant => hash.int(0),
            Timing::Delay { initial } => {
                hash.int(1);
                hash.value(initial);
            }
        }
        hash.int(*warmup_events as u64);
        hash.int(*storage_bytes as u64);
        hash.int(*scratch_words as u64);
        hash.int(*max_events as u64);
        for ports in [inputs, outputs] {
            hash.int(ports.len() as u64);
            for port in ports {
                hash.text(port.name);
                hash.port(port.ty);
            }
        }
        hash.int(node.parameters.len() as u64);
        for parameter in node.parameters {
            hash.text(parameter.name);
            match parameter.value {
                Param::Int(i) => {
                    hash.int(0);
                    hash.int(i as u64);
                }
                Param::Port(ty) => {
                    hash.int(1);
                    hash.port(ty);
                }
                Param::Text(text) => {
                    hash.int(2);
                    hash.text(text);
                }
                Param::Value(value) => {
                    hash.int(3);
                    hash.value(value);
                }
            }
        }
        hash.int(node.bindings.len() as u64);
        for binding in node.bindings {
            hash.text(binding.port);
            hash.source(binding.source);
        }
    }
    hash.int(spec.outputs.len() as u64);
    for &source in spec.outputs {
        hash.source(source);
    }
    (hash.hash, hash.length, hash.identity)
}

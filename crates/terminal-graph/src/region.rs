//! Reusable subgraphs connected through declared ports at compile time.

use crate::{
    compile, compile_bound, Admission, Binding, BoundIdentity, CompileError, CompileErrorKind,
    GraphSpec, InputSpec, NodeSpec, Parameter, Plan, Registry, SeriesBinding, SeriesHandle, Source,
    TriggerSpec,
};
use std::{fmt::Write, mem::size_of};

/// A local node's `Source::Input` names a declared region input; a
/// `Source::Node` names another node in this definition, never another instance.
#[derive(Debug)]
pub struct Region<'a> {
    pub inputs: &'a [&'a str],
    pub nodes: &'a [NodeSpec<'a>],
    pub outputs: &'a [Export<'a>],
}

/// An exported name for a local node output. Node output validity is checked
/// by the graph compiler, including exports not otherwise used by the graph.
#[derive(Clone, Copy, Debug)]
pub struct Export<'a> {
    pub name: &'a str,
    pub node: &'a str,
    pub port: &'a str,
}

/// External references cannot name private nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSource<'a> {
    Input(&'a str),
    Output { instance: &'a str, port: &'a str },
}

#[derive(Clone, Copy, Debug)]
pub struct RegionBinding<'a> {
    pub input: &'a str,
    pub source: RegionSource<'a>,
}

/// Replaces the complete parameter list of one local node in this instance.
#[derive(Clone, Copy, Debug)]
pub struct NodeParameters<'a> {
    pub node: &'a str,
    pub parameters: &'a [Parameter<'a>],
}

#[derive(Debug)]
pub struct Instance<'a> {
    pub id: &'a str,
    pub region: &'a Region<'a>,
    pub bindings: &'a [RegionBinding<'a>],
    pub parameters: &'a [NodeParameters<'a>],
}

#[derive(Debug)]
pub struct RegionGraph<'a> {
    pub generation: u64,
    pub triggers: &'a [TriggerSpec<'a>],
    pub inputs: &'a [InputSpec<'a>],
    pub instances: &'a [Instance<'a>],
    /// Additional snapshot values, followed by every declared region export
    /// in instance/definition order. Repeated sources remain repeated.
    pub outputs: &'a [RegionSource<'a>],
    pub capabilities: &'a [&'a str],
}

fn error(path: &str, kind: CompileErrorKind) -> CompileError {
    CompileError {
        path: path.into(),
        kind,
    }
}

fn unique<'a>(
    names: impl IntoIterator<Item = &'a str> + Clone,
    path: &str,
) -> Result<(), CompileError> {
    for (index, name) in names.clone().into_iter().enumerate() {
        if name.is_empty() {
            return Err(error(path, CompileErrorKind::InvalidDefinition("empty id")));
        }
        if names
            .clone()
            .into_iter()
            .take(index)
            .any(|other| other == name)
        {
            return Err(error(path, CompileErrorKind::DuplicateId));
        }
    }
    Ok(())
}

fn local_node(region: &Region<'_>, name: &str) -> Result<usize, CompileError> {
    region
        .nodes
        .iter()
        .position(|node| node.id == name)
        .ok_or_else(|| error("region.node", CompileErrorKind::UnknownBinding))
}

// UTF-8 byte length, colon, instance bytes, then the remaining node bytes.
// The length prefix makes the pair unambiguous even when either ID has colons.
fn name_len(instance: &str, node: &str) -> Result<usize, CompileError> {
    let digits = instance.len().checked_ilog10().unwrap_or(0) as usize + 1;
    digits
        .checked_add(1)
        .and_then(|n| n.checked_add(instance.len()))
        .and_then(|n| n.checked_add(node.len()))
        .ok_or_else(|| error("region.expansion", CompileErrorKind::SizeOverflow))
}

/// Cold expansion followed by the ordinary compiler. `expansion_limit_bytes`
/// bounds requested temporary expansion-buffer bytes, independently of
/// `admission`'s retained-plan budget. Allocator overhead, allocator rounding,
/// compiler temporaries and caller-owned definitions are excluded.
/// On failure no existing plan is touched.
pub fn compile_regions(
    registry: &Registry,
    graph: &RegionGraph<'_>,
    admission: Admission,
    expansion_limit_bytes: usize,
) -> Result<Plan, CompileError> {
    with_expanded(graph, admission, expansion_limit_bytes, |spec| {
        compile(registry, spec, admission)
    })
}

/// Compile the same expanded graph with resolved series and an owner identity.
/// Handles correspond to `bindings` order, as in [`compile_bound`].
/// Expansion and admission budgets have the same meaning as in [`compile_regions`].
pub fn compile_bound_regions(
    registry: &Registry,
    graph: &RegionGraph<'_>,
    admission: Admission,
    expansion_limit_bytes: usize,
    owner: BoundIdentity<'_>,
    bindings: &[SeriesBinding<'_>],
) -> Result<(Plan, Vec<SeriesHandle>), CompileError> {
    with_expanded(graph, admission, expansion_limit_bytes, |spec| {
        compile_bound(registry, spec, admission, owner, bindings)
    })
}

fn with_expanded<T>(
    graph: &RegionGraph<'_>,
    admission: Admission,
    expansion_limit_bytes: usize,
    compile: impl FnOnce(&GraphSpec<'_>) -> Result<T, CompileError>,
) -> Result<T, CompileError> {
    admission.remaining()?;
    let overflow = || error("region.expansion", CompileErrorKind::SizeOverflow);
    let mut nodes = 0usize;
    let mut bindings = 0usize;
    let mut exports = 0usize;
    let mut name_bytes = 0usize;
    for instance in graph.instances {
        nodes = nodes
            .checked_add(instance.region.nodes.len())
            .ok_or_else(overflow)?;
        exports = exports
            .checked_add(instance.region.outputs.len())
            .ok_or_else(overflow)?;
        for node in instance.region.nodes {
            name_bytes = name_bytes
                .checked_add(name_len(instance.id, node.id)?)
                .ok_or_else(overflow)?;
            bindings = bindings
                .checked_add(node.bindings.len())
                .ok_or_else(overflow)?;
        }
    }
    // Account for generated IDs, their owning strings, node specs, per-node
    // binding vectors, bindings, and graph/export sources before expansion.
    let required = nodes
        .checked_mul(
            size_of::<String>() + size_of::<NodeSpec<'_>>() + size_of::<Vec<Binding<'_>>>(),
        )
        .and_then(|n| n.checked_add(name_bytes))
        .and_then(|n| {
            graph
                .instances
                .len()
                .checked_mul(size_of::<Vec<String>>())
                .and_then(|x| n.checked_add(x))
        })
        .and_then(|n| {
            bindings
                .checked_mul(size_of::<Binding<'_>>())
                .and_then(|b| n.checked_add(b))
        })
        .and_then(|n| {
            exports
                .checked_add(graph.outputs.len())
                .and_then(|x| x.checked_mul(size_of::<Source<'_>>()))
                .and_then(|x| n.checked_add(x))
        })
        .ok_or_else(overflow)?;
    if required > expansion_limit_bytes {
        return Err(error(
            "region.expansion",
            CompileErrorKind::Budget {
                required,
                limit: expansion_limit_bytes,
            },
        ));
    }

    unique(
        graph.instances.iter().map(|instance| instance.id),
        "regions",
    )?;
    for instance in graph.instances {
        let region = instance.region;
        unique(region.inputs.iter().copied(), "region.inputs")?;
        unique(region.nodes.iter().map(|node| node.id), "region.nodes")?;
        unique(
            region.outputs.iter().map(|output| output.name),
            "region.outputs",
        )?;
        unique(
            instance.bindings.iter().map(|binding| binding.input),
            "region.bindings",
        )?;
        unique(
            instance.parameters.iter().map(|params| params.node),
            "region.parameters",
        )?;
        if instance.bindings.len() != region.inputs.len()
            || instance
                .bindings
                .iter()
                .any(|binding| !region.inputs.contains(&binding.input))
        {
            return Err(error("region.bindings", CompileErrorKind::UnknownBinding));
        }
        for params in instance.parameters {
            local_node(region, params.node)?;
        }
        for export in region.outputs {
            local_node(region, export.node)?;
        }
    }

    // Identity follows the IDs, not their positions in the configuration.
    let names: Vec<Vec<String>> = graph
        .instances
        .iter()
        .map(|instance| {
            instance
                .region
                .nodes
                .iter()
                .map(|node| {
                    let mut name = String::new();
                    name.try_reserve_exact(name_len(instance.id, node.id)?)
                        .map_err(|_| error("region.expansion", CompileErrorKind::Allocation))?;
                    write!(
                        &mut name,
                        "{}:{}{}",
                        instance.id.len(),
                        instance.id,
                        node.id
                    )
                    .expect("writing to a String cannot fail");
                    Ok(name)
                })
                .collect::<Result<Vec<_>, CompileError>>()
        })
        .collect::<Result<_, _>>()?;
    let resolve = |source: RegionSource<'_>| -> Result<Source<'_>, CompileError> {
        match source {
            RegionSource::Input(id) => {
                let input = graph
                    .inputs
                    .iter()
                    .find(|input| input.id == id)
                    .ok_or_else(|| error("region.source", CompileErrorKind::UnknownBinding))?;
                Ok(Source::Input(input.id))
            }
            RegionSource::Output { instance, port } => {
                let i = graph
                    .instances
                    .iter()
                    .position(|item| item.id == instance)
                    .ok_or_else(|| error("region.source", CompileErrorKind::UnknownBinding))?;
                let region = graph.instances[i].region;
                let export = region
                    .outputs
                    .iter()
                    .find(|output| output.name == port)
                    .ok_or_else(|| error("region.source", CompileErrorKind::UnknownBinding))?;
                Ok(Source::Node {
                    id: &names[i][local_node(region, export.node)?],
                    port: export.port,
                })
            }
        }
    };
    // Validate even an input that the local nodes happen not to consume.
    for instance in graph.instances {
        for binding in instance.bindings {
            resolve(binding.source)?;
        }
    }
    let mut node_bindings = Vec::with_capacity(nodes);
    for (i, instance) in graph.instances.iter().enumerate() {
        for node in instance.region.nodes {
            let mut mapped = Vec::with_capacity(node.bindings.len());
            for binding in node.bindings {
                let source = match binding.source {
                    Source::Input(input) => {
                        let source = instance
                            .bindings
                            .iter()
                            .find(|binding| binding.input == input)
                            .ok_or_else(|| {
                                error("region.local_input", CompileErrorKind::UnknownBinding)
                            })?
                            .source;
                        resolve(source)?
                    }
                    Source::Node { id, port } => Source::Node {
                        id: &names[i][local_node(instance.region, id)?],
                        port,
                    },
                };
                mapped.push(Binding {
                    port: binding.port,
                    source,
                });
            }
            node_bindings.push(mapped);
        }
    }
    let mut specs = Vec::with_capacity(nodes);
    let mut index = 0;
    for (i, instance) in graph.instances.iter().enumerate() {
        for (n, node) in instance.region.nodes.iter().enumerate() {
            let parameters = instance
                .parameters
                .iter()
                .find(|params| params.node == node.id)
                .map_or(node.parameters, |params| params.parameters);
            specs.push(NodeSpec {
                id: &names[i][n],
                module: node.module,
                parameters,
                bindings: &node_bindings[index],
                trigger: node.trigger,
            });
            index += 1;
        }
    }
    let mut outputs = Vec::with_capacity(exports + graph.outputs.len());
    for source in graph.outputs.iter().copied() {
        outputs.push(resolve(source)?);
    }
    // Ask the compiler to validate every declared export, even unused ones.
    // Exports are also available in snapshots.
    for instance in graph.instances {
        for export in instance.region.outputs {
            outputs.push(resolve(RegionSource::Output {
                instance: instance.id,
                port: export.name,
            })?);
        }
    }
    let spec = GraphSpec {
        generation: graph.generation,
        triggers: graph.triggers,
        inputs: graph.inputs,
        nodes: &specs,
        outputs: &outputs,
        capabilities: graph.capabilities,
    };
    compile(&spec)
}

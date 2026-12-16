#![forbid(unsafe_code)]
//! Portable compiler and single-owner executor for decoded graph definitions.
//! Parsing, scheduling across graphs, and durable storage are caller concerns.

mod candle;
mod fingerprint;
mod graph;
mod kernel;
pub mod region;
mod series;
mod types;

pub use candle::{CandlePlan, EmaFactory};
pub use graph::{compile, Checkpoint, OutputDependencies, Plan, Snapshot, StepWork};
pub use kernel::{
    CheckpointKernel, DelayFactory, Factory, Kernel, KernelIo, PreparedKernel, Registry,
};
pub use series::{compile_bound, BoundIdentity, SeriesBinding, SeriesHandle, SeriesValue};
pub use types::*;

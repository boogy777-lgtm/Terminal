#![forbid(unsafe_code)]
//! Portable compiler and single-owner executor for decoded graph definitions.
//! Parsing, scheduling across graphs, and durable storage are caller concerns.

mod candle;
mod fingerprint;
mod graph;
mod kernel;
mod types;

pub use candle::{CandlePlan, EmaFactory};
pub use graph::{compile, Plan, Snapshot};
pub use kernel::{DelayFactory, Factory, Kernel, KernelIo, PreparedKernel, Registry};
pub use types::*;

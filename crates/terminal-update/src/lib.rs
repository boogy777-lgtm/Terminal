#![forbid(unsafe_code)]
//! Signed update selection, verified staging and installation policy, with no network or OS I/O.

mod install;
mod manifest;
mod policy;
mod staging;
pub mod weights;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

pub use install::*;
pub use manifest::*;
pub use policy::*;
pub use semver::Version;
pub use staging::*;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("update cancelled")]
    Cancelled,
    #[error("invalid pinned verification key")]
    InvalidTrustKey,
    #[error("manifest has no valid signature from the pinned key")]
    InvalidSignature,
    #[error("invalid signed manifest: {0}")]
    InvalidManifest(&'static str),
    #[error("invalid signed manifest JSON: {0}")]
    ManifestJson(#[source] serde_json::Error),
    #[error("release lacks a unique updater contract or its asset metadata disagrees")]
    MissingContract,
    #[error("release does not meet {0}")]
    Ineligible(&'static str),
    #[error("application API {current} is outside the release's supported range {min}..={max}")]
    IncompatibleApi { current: u32, min: u32, max: u32 },
    #[error("eligible releases disagree on unique, increasing version/build identity")]
    ConflictingReleases,
    #[error("artifact does not match signed length")]
    WrongLength,
    #[error("artifact does not match signed SHA-256")]
    WrongHash,
    #[error("update I/O: {0}")]
    Io(#[from] io::Error),
    #[error("update transport: {0}")]
    Transport(String),
    #[error("update catalog rate limited (retry after: {retry_after_seconds:?} seconds)")]
    RateLimited { retry_after_seconds: Option<u64> },
    #[error("unexpected update URL or redirect")]
    UnexpectedLocation,
    #[error("platform update: {0}")]
    Platform(String),
}

pub trait Cancellation {
    fn is_cancelled(&self) -> bool;
}

impl Cancellation for AtomicBool {
    fn is_cancelled(&self) -> bool {
        self.load(Ordering::Acquire)
    }
}

impl Cancellation for () {
    fn is_cancelled(&self) -> bool {
        false
    }
}

pub fn check_cancelled(cancel: &dyn Cancellation) -> Result<(), UpdateError> {
    if cancel.is_cancelled() {
        Err(UpdateError::Cancelled)
    } else {
        Ok(())
    }
}

//! Single-writer archive worker and Yandex Disk transport. No credentials in the archive.

pub mod auth;
mod codec;
mod coordinator;
pub mod disk;
mod wire;

pub use codec::{seal, SealedSegment};
pub use coordinator::{ArchiveWorker, LocalHistory, Published, SyncStatus};

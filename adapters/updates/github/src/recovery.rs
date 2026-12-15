//! A single-writer, file-backed recovery profile. This is not an OS installer.
//!
//! The caller must put this profile in an existing app-private directory separate
//! from installation files, and route *all* profile writes through this handle.
//! The OS installer must independently preserve and verify its executable before
//! using the corresponding boundary. No executable or vault secret is stored here.
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::num::NonZeroU64;
use std::path::Path;

use serde::{Deserialize, Serialize};
use terminal_update::{OwnerBoundary, OwnerPair, StateVersions, UpdateError};

const MAX_FRAME: usize = 16 * 1024 * 1024;

/// Opaque JSON values are deliberately retained through migrations; credentials
/// are references only, never actual credentials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileData {
    pub settings: serde_json::Value,
    pub watchlists: serde_json::Value,
    pub templates: serde_json::Value,
    pub checkpoints: serde_json::Value,
    pub credential_references: serde_json::Value,
    pub events: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfilePhase {
    Live,
    Updating,
    Recovery,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    build_sequence: NonZeroU64,
    state: StateVersions,
    data: ProfileData,
}

impl Image {
    fn boundary(&self) -> OwnerBoundary {
        OwnerBoundary {
            pair: OwnerPair {
                build_sequence: self.build_sequence,
                state: self.state,
            },
            accepted_events: self.data.events.len() as u64,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    image: Image,
    backup: Option<Image>,
    phase: ProfilePhase,
}

/// Exclusive lock is held for the life of the handle, including recovery.
pub struct FileRecoveryProfile {
    journal: File,
    _lock: File,
    record: Record,
    poisoned: bool,
}

fn invalid(message: &'static str) -> UpdateError {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

impl FileRecoveryProfile {
    /// Create a new profile only. Existing profiles are never reset.
    pub fn create(root: &Path, pair: OwnerPair, data: ProfileData) -> Result<Self, UpdateError> {
        let lock = Self::lock(root)?;
        let journal = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(root.join("profile.journal"))?;
        let record = Record {
            image: Image {
                build_sequence: pair.build_sequence,
                state: pair.state,
                data,
            },
            backup: None,
            phase: ProfilePhase::Live,
        };
        let mut profile = Self {
            journal,
            _lock: lock,
            record: record.clone(),
            poisoned: false,
        };
        profile.commit(record)?;
        Ok(profile)
    }

    /// Open an existing profile. A torn final frame is discarded; malformed
    /// committed frames fail closed and never cause a fresh profile to be made.
    pub fn open(root: &Path) -> Result<Self, UpdateError> {
        let lock = Self::lock(root)?;
        let mut journal = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("profile.journal"))?;
        let mut bytes = Vec::new();
        journal.read_to_end(&mut bytes)?;
        let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
        let mut record = None;
        for line in bytes[..end.saturating_sub(1)].split(|b| *b == b'\n') {
            if line.is_empty() {
                return Err(invalid("empty profile frame"));
            }
            if line.len() > MAX_FRAME {
                return Err(invalid("profile frame too large"));
            }
            record =
                Some(serde_json::from_slice(line).map_err(|_| invalid("corrupt profile frame"))?);
        }
        let record = record.ok_or_else(|| invalid("profile has no committed frame"))?;
        if end != bytes.len() {
            journal.set_len(end as u64)?;
            journal.sync_all()?;
        }
        journal.seek(SeekFrom::End(0))?;
        Ok(Self {
            journal,
            _lock: lock,
            record,
            poisoned: false,
        })
    }

    fn lock(root: &Path) -> Result<File, UpdateError> {
        if !root.is_dir() {
            return Err(invalid("profile root must be an existing directory"));
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("profile.lock"))?;
        fs4::FileExt::try_lock(&lock).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(lock)
    }

    fn commit(&mut self, next: Record) -> Result<(), UpdateError> {
        if self.poisoned {
            return Err(invalid("reopen profile after an I/O failure"));
        }
        let mut frame = serde_json::to_vec(&next).map_err(|_| invalid("profile serialization"))?;
        if frame.len() > MAX_FRAME {
            return Err(invalid("profile frame too large"));
        }
        frame.push(b'\n');
        // On any I/O failure this handle is unusable: callers must reopen and
        // replay the journal rather than appending after an ambiguous write.
        let result = (|| -> io::Result<()> {
            let start = self.journal.seek(SeekFrom::End(0))?;
            self.journal.write_all(&frame)?;
            self.journal.sync_all()?;
            self.journal.seek(SeekFrom::Start(start))?;
            let mut verified = vec![0; frame.len()];
            self.journal.read_exact(&mut verified)?;
            if verified != frame {
                return Err(io::Error::other("profile frame verification failed"));
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.poisoned = true;
            return Err(error.into());
        }
        self.record = next;
        Ok(())
    }

    pub fn boundary(&self) -> OwnerBoundary {
        self.record.image.boundary()
    }
    pub fn data(&self) -> &ProfileData {
        &self.record.image.data
    }
    pub fn phase(&self) -> ProfilePhase {
        self.record.phase
    }

    /// Commit an event before acknowledging it; updates/recovery prohibit LIVE.
    pub fn append_event(&mut self, event: serde_json::Value) -> Result<(), UpdateError> {
        if self.record.phase != ProfilePhase::Live {
            return Err(invalid("LIVE input is blocked"));
        }
        let mut next = self.record.clone();
        next.image.data.events.push(event);
        self.commit(next)
    }

    /// Persist the complete pre-migration image before changing any state.
    pub fn prepare(&mut self, expected: OwnerPair) -> Result<OwnerBoundary, UpdateError> {
        if self.record.phase != ProfilePhase::Live || self.boundary().pair != expected {
            return Err(invalid("profile is not at the expected live boundary"));
        }
        let mut next = self.record.clone();
        next.backup = Some(next.image.clone());
        next.phase = ProfilePhase::Updating;
        let boundary = next.image.boundary();
        self.commit(next)?;
        Ok(boundary)
    }

    /// The migration runs on a private copy and may not alter committed events.
    /// An error or process interruption leaves the durable backup untouched.
    pub fn migrate(
        &mut self,
        target: OwnerPair,
        migration: impl FnOnce(&mut ProfileData) -> Result<(), UpdateError>,
    ) -> Result<(), UpdateError> {
        if self.record.phase != ProfilePhase::Updating || self.record.backup.is_none() {
            return Err(invalid("profile is not prepared"));
        }
        let mut next = self.record.clone();
        migration(&mut next.image.data)?;
        if next.image.data.events != self.record.image.data.events {
            return Err(invalid("migration altered committed events"));
        }
        next.image.build_sequence = target.build_sequence;
        next.image.state = target.state;
        next.phase = ProfilePhase::Recovery;
        self.commit(next)
    }

    /// Restore the profile image only while LIVE is blocked and no accepted
    /// event differs from the backup. The OS executable must be restored and
    /// verified separately before `finish_recovery` can be called.
    pub fn rollback(&mut self) -> Result<OwnerBoundary, UpdateError> {
        if self.record.phase == ProfilePhase::Live {
            return Err(invalid("cannot roll back a live profile"));
        }
        let backup = self
            .record
            .backup
            .as_ref()
            .ok_or_else(|| invalid("missing recovery image"))?;
        if self.record.image.data.events != backup.data.events {
            return Err(invalid("rollback would lose accepted events"));
        }
        let mut next = self.record.clone();
        next.image = backup.clone();
        next.phase = ProfilePhase::Recovery;
        let boundary = next.image.boundary();
        self.commit(next)?;
        Ok(boundary)
    }

    /// Call only after the actual executable and state have been verified and
    /// ordinary REC has completed. A mismatch keeps LIVE blocked.
    pub fn finish_recovery(&mut self, verified: OwnerBoundary) -> Result<(), UpdateError> {
        if self.record.phase != ProfilePhase::Recovery || self.boundary() != verified {
            return Err(invalid("unverified recovery boundary"));
        }
        let mut next = self.record.clone();
        next.phase = ProfilePhase::Live;
        next.backup = None;
        self.commit(next)
    }
}

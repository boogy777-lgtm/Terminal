//! Atomic single-file model store. This is not a multi-file package or model selection policy.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use terminal_update::weights::{self, Limits, Object, Transport};
use terminal_update::Cancellation;

use super::{fixed_file, object, PrivateStage};

const POINTER: &str = ".weights.current";
const PENDING: &str = ".weights.current.pending";
const POINTER_LIMIT: u64 = 2048;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Transfer(weights::Error),
    Cancelled,
    /// Invalid pointer, missing active slot, non-regular owned path, or malformed identity.
    Conflict,
    /// The caller's total payload-byte budget, or available storage, is insufficient.
    Quota,
    /// The current record or actual bytes do not match independently trusted metadata.
    Mismatch,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "model storage I/O: {e}"),
            Self::Transfer(e) => write!(f, "model transfer: {e}"),
            Self::Cancelled => f.write_str("model operation cancelled"),
            Self::Conflict => f.write_str("model store conflict"),
            Self::Quota => f.write_str("model storage quota exceeded"),
            Self::Mismatch => f.write_str("model does not match trusted metadata"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<weights::Error> for Error {
    fn from(value: weights::Error) -> Self {
        Self::Transfer(value)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Slot {
    A,
    B,
}
impl Slot {
    fn name(self) -> &'static str {
        match self {
            Self::A => ".weights.a.gguf",
            Self::B => ".weights.b.gguf",
        }
    }
    fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    slot: Slot,
    id: NonZeroU64,
    size: u64,
    sha256: [u8; 32],
}
impl Pointer {
    fn object(&self) -> Object {
        object(self.id, self.size, self.sha256)
    }
}

fn id(expected: &Object) -> Result<NonZeroU64, Error> {
    expected
        .identity
        .parse::<NonZeroU64>()
        .ok()
        .filter(|id| id.to_string() == expected.identity)
        .ok_or(Error::Conflict)
}

fn check(cancel: &dyn Cancellation) -> Result<(), Error> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn regular_file(path: &Path) -> Result<File, Error> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(Error::Conflict);
    }
    Ok(File::open(path)?)
}

/// Caller must dedicate the directory and all `.weights.*` names to this store and protect it
/// from non-cooperating writers. Every store user, including inference, must retain this lock.
pub struct Store {
    root: PathBuf,
    stage: PrivateStage,
}

/// The pointer was atomically replaced. `directory_synced` is false where directory sync is
/// unsupported or failed after commit; the active version may then not survive power loss.
pub struct Commit {
    pub directory_synced: bool,
}

/// This read-only handle borrows the store lock. A native path consumer must keep this handle
/// alive until it has closed/unmapped the file; do not retain its path beyond that lifetime.
pub struct Installed<'a> {
    file: File,
    path: PathBuf,
    _lock: PhantomData<&'a mut Store>,
}

impl Installed<'_> {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn file(&self) -> &File {
        &self.file
    }
}
impl Read for Installed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}
impl Seek for Installed<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

impl Store {
    pub fn open(app_private_root: &Path) -> io::Result<Self> {
        let root = app_private_root.canonicalize()?;
        let stage = PrivateStage::open(&root)?;
        Ok(Self { root, stage })
    }

    fn pointer(&self) -> Result<Option<Pointer>, Error> {
        let path = self.root.join(POINTER);
        let mut file = match regular_file(&path) {
            Ok(file) => file,
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        (&mut file)
            .take(POINTER_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > POINTER_LIMIT {
            return Err(Error::Conflict);
        }
        let pointer: Pointer = serde_json::from_slice(&bytes).map_err(|_| Error::Conflict)?;
        Ok(Some(pointer))
    }

    /// Reopens only the current slot, verifying both trusted identity and the complete bytes.
    /// A pointer alone, a local digest, or a matching length is never sufficient.
    pub fn open_verified<'a>(
        &'a mut self,
        expected: &Object,
        cancel: &dyn Cancellation,
    ) -> Result<Installed<'a>, Error> {
        check(cancel)?;
        id(expected)?;
        let pointer = self.pointer()?.ok_or(Error::Mismatch)?;
        if pointer.object() != *expected {
            return Err(Error::Mismatch);
        }
        let path = self.root.join(pointer.slot.name());
        let mut file = regular_file(&path)?;
        if !weights::verify_contents(&mut file, expected, cancel)? {
            return Err(Error::Mismatch);
        }
        check(cancel)?;
        file.seek(SeekFrom::Start(0))?;
        Ok(Installed {
            file,
            path,
            _lock: PhantomData,
        })
    }

    /// Maximum `payload_quota` accounts for the current slot, incoming stage, and new slot.
    /// Fixed-size metadata and filesystem overhead are excluded. Capacity checks are
    /// conservative and do not reserve space against other applications.
    pub fn install<T: Transport>(
        &mut self,
        expected: &Object,
        transport: &mut T,
        transfer_limits: Limits,
        payload_quota: u64,
        cancel: &dyn Cancellation,
    ) -> Result<Commit, Error> {
        check(cancel)?;
        let id = id(expected)?;
        let current = self.pointer()?;
        let current_size = if let Some(pointer) = &current {
            let file = match regular_file(&self.root.join(pointer.slot.name())) {
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                    return Err(Error::Conflict)
                }
                result => result?,
            };
            if file.metadata()?.len() != pointer.size {
                return Err(Error::Conflict);
            }
            pointer.size
        } else {
            0
        };
        let target = current.as_ref().map_or(Slot::A, |p| p.slot.other());
        let stage_size = self.stage.seek(SeekFrom::End(0))?;
        let max_needed = current_size
            .checked_add(stage_size.max(expected.size))
            .and_then(|n| n.checked_add(expected.size))
            .ok_or(Error::Quota)?;
        if max_needed > payload_quota || expected.size > transfer_limits.max_file_bytes {
            return Err(Error::Quota);
        }

        // Only fixed, store-owned inactive slots are truncated. The pointer never names these.
        // With no pointer, both slots can only be leftovers from an interrupted first install.
        let mut output = fixed_file(&self.root, target.name())?;
        output.set_len(0)?;
        if current.is_none() {
            let orphan = fixed_file(&self.root, target.other().name())?;
            orphan.set_len(0)?;
        }
        let additional = expected.size.checked_mul(2).ok_or(Error::Quota)?;
        if fs4::available_space(&self.root)? < additional {
            return Err(Error::Quota);
        }
        check(cancel)?;
        let mut verified = weights::transfer(
            expected,
            &mut self.stage,
            transport,
            transfer_limits,
            cancel,
        )?;
        let mut buffer = [0; 32 * 1024];
        let mut copied = 0u64;
        loop {
            check(cancel)?;
            let n = verified.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            copied = copied.checked_add(n as u64).ok_or(Error::Quota)?;
            if copied > expected.size {
                return Err(Error::Mismatch);
            }
            output.write_all(&buffer[..n])?;
        }
        if copied != expected.size {
            return Err(Error::Mismatch);
        }
        output.sync_all()?;
        if !weights::verify_contents(&mut output, expected, cancel)? {
            return Err(Error::Mismatch);
        }
        check(cancel)?;
        drop(output);
        // Persist the target slot's directory entry before publishing its pointer.
        sync_directory_before_commit(&self.root)?;
        let pointer = Pointer {
            slot: target,
            id,
            size: expected.size,
            sha256: expected.sha256,
        };
        let data = serde_json::to_vec(&pointer).map_err(io::Error::other)?;
        if data.len() as u64 > POINTER_LIMIT {
            return Err(Error::Conflict);
        }
        let mut pending = fixed_file(&self.root, PENDING)?;
        pending.set_len(0)?;
        pending.seek(SeekFrom::Start(0))?;
        pending.write_all(&data)?;
        pending.sync_all()?;
        drop(pending);
        check(cancel)?;
        let path = tempfile::TempPath::try_from_path(self.root.join(PENDING))?;
        path.persist(self.root.join(POINTER))
            .map_err(|e| Error::Io(e.error))?;
        // This is the linearization point: do not report an ordinary failure after it.
        let directory_synced = sync_directory_after_commit(&self.root);
        Ok(Commit { directory_synced })
    }
}

#[cfg(unix)]
fn sync_directory_before_commit(root: &Path) -> io::Result<()> {
    File::open(root)?.sync_all()
}
#[cfg(not(unix))]
fn sync_directory_before_commit(_: &Path) -> io::Result<()> {
    Ok(())
}
#[cfg(unix)]
fn sync_directory_after_commit(root: &Path) -> bool {
    sync_directory_before_commit(root).is_ok()
}
#[cfg(not(unix))]
fn sync_directory_after_commit(_: &Path) -> bool {
    false
}

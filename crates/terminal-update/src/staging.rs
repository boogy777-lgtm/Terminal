use std::io::{Read, Write};
use std::num::NonZeroU64;

use sha2::{Digest, Sha256};

use crate::{check_cancelled, ArtifactDownloader, Cancellation, EligibleUpdate, UpdateError};

pub trait StagingStore {
    type Transaction: StagingTransaction;

    /// Reserve a temporary destination isolated from both installed and published files.
    fn begin(&self, size: NonZeroU64) -> Result<Self::Transaction, UpdateError>;
}

pub trait StagingTransaction: Write {
    type Artifact;

    /// Atomically publish verified bytes, or fail without publishing anything. Dropping an
    /// unfinished transaction must not publish it. The published handle controls the artifact's
    /// lifetime; the adapter must protect the file from replacement until handoff.
    fn commit(
        self,
        verified: VerifiedPayload,
        cancel: &dyn Cancellation,
    ) -> Result<Self::Artifact, UpdateError>;
}

/// One-time publication authorization issued only after checking the signed length and digest.
pub struct VerifiedPayload {
    _private: (),
}

#[derive(Debug)]
pub struct StagedUpdate<A> {
    pub(crate) update: EligibleUpdate,
    pub(crate) artifact: A,
}

impl<A> StagedUpdate<A> {
    pub fn update(&self) -> &EligibleUpdate {
        &self.update
    }
}

pub fn stage<S: StagingStore>(
    update: EligibleUpdate,
    downloader: &impl ArtifactDownloader,
    store: &S,
    cancel: &dyn Cancellation,
) -> Result<StagedUpdate<<S::Transaction as StagingTransaction>::Artifact>, UpdateError> {
    check_cancelled(cancel)?;
    let spec = update.artifact();
    let mut remaining = spec.size.get();
    let mut transaction = store.begin(spec.size)?;
    let mut body = downloader.open(spec.id, cancel)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 32 * 1024];
    while remaining > 0 {
        check_cancelled(cancel)?;
        let limit = remaining.min(buffer.len() as u64) as usize;
        let count = body.read(&mut buffer[..limit])?;
        if count == 0 {
            return Err(UpdateError::WrongLength);
        }
        check_cancelled(cancel)?;
        digest.update(&buffer[..count]);
        transaction.write_all(&buffer[..count])?;
        remaining -= count as u64;
    }
    check_cancelled(cancel)?;
    if body.read(&mut buffer[..1])? != 0 {
        return Err(UpdateError::WrongLength);
    }
    if hex::encode(digest.finalize()) != spec.sha256 {
        return Err(UpdateError::WrongHash);
    }
    check_cancelled(cancel)?;
    let artifact = transaction.commit(VerifiedPayload { _private: () }, cancel)?;
    Ok(StagedUpdate { update, artifact })
}

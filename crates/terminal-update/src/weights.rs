//! Bounded single-file transfer. Package activation and all I/O adapters belong to the caller.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::num::NonZeroU32;

use sha2::{Digest, Sha256};

use crate::Cancellation;

/// Trusted, immutable file identity and verification data, not response-supplied metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Object {
    pub identity: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Partial {
    pub object: Object,
    /// Only a strong HTTP entity tag can authorize a resumed request.
    pub etag: Option<String>,
}

/// A private, exclusively owned staging file and its durable metadata.
///
/// `reset` must truncate the bytes and durably associate the supplied metadata before
/// returning; after a crash, absent/inconsistent metadata must be reported as `None`.
/// The adapter must prevent external mutation/replacement throughout transfer and while a
/// `VerifiedFile` exists. Position and length must reflect the actual persisted file.
pub trait Staging: Read + Write + Seek {
    fn metadata(&mut self) -> io::Result<Option<Partial>>;
    fn reset(&mut self, metadata: &Partial) -> io::Result<()>;
}

#[derive(Debug)]
pub struct RangeRequest<'a> {
    pub offset: u64,
    pub if_range: &'a str,
}

#[derive(Debug)]
pub struct Request<'a> {
    pub object: &'a Object,
    pub range: Option<RangeRequest<'a>>,
}

/// The adapter parses HTTP headers strictly and preserves the exact entity tag.
/// A malformed, unsupported, or non-200/206 response is `Other`. The body must be
/// the complete framed object representation, without transparent content decoding.
#[derive(Debug)]
pub enum ResponseKind {
    Full {
        etag: Option<String>,
    },
    Partial {
        etag: Option<String>,
        start: u64,
        end: u64,
        total: u64,
    },
    Other,
}

pub struct Response<R> {
    pub kind: ResponseKind,
    pub body: R,
}

/// The adapter must request exactly `object.identity`, enforce its own trusted origin and
/// redirect policy, and implement `range` as `Range: bytes=offset-` plus `If-Range`.
/// Blocking opens and reads need adapter-provided timeouts: cancellation is cooperative.
pub trait Transport {
    type Body: Read;
    fn open(
        &mut self,
        request: Request<'_>,
        cancel: &dyn Cancellation,
    ) -> io::Result<Response<Self::Body>>;
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub attempts: NonZeroU32,
    /// Maximum staged file size, not a reservation across concurrent files.
    pub max_file_bytes: u64,
    /// Maximum response body bytes read across all attempts, including the EOF probe.
    pub max_transfer_bytes: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("transfer cancelled")]
    Cancelled,
    #[error("file exceeds staging quota")]
    FileQuota,
    #[error("transfer byte quota exhausted")]
    TransferQuota,
    #[error("transfer attempts exhausted")]
    Attempts,
    #[error("staging I/O: {0}")]
    Staging(#[source] io::Error),
}

/// A verified reader borrows the exclusively held staging object and exposes no write access.
/// This certifies only one file, not package readiness or activation.
pub struct VerifiedFile<'a, S> {
    staging: &'a mut S,
}

impl<S: Read> Read for VerifiedFile<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.staging.read(buf)
    }
}

fn cancelled(cancel: &dyn Cancellation) -> Result<(), Error> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn strong_etag(tag: &str) -> bool {
    let b = tag.as_bytes();
    b.len() >= 2
        && b.len() <= 1024
        && b[0] == b'"'
        && b[b.len() - 1] == b'"'
        && b[1..b.len() - 1]
            .iter()
            .all(|&c| c == 0x21 || (0x23..=0x7e).contains(&c) || c >= 0x80)
}

fn reset<S: Staging>(staging: &mut S, object: &Object, etag: Option<String>) -> Result<(), Error> {
    staging
        .reset(&Partial {
            object: object.clone(),
            etag,
        })
        .map_err(Error::Staging)
}

/// Re-read an entire seekable file against independently trusted size and digest.
/// A successful check leaves the reader at EOF and does not verify its identity.
pub fn verify_contents<R: Read + Seek>(
    staging: &mut R,
    object: &Object,
    cancel: &dyn Cancellation,
) -> Result<bool, Error> {
    staging.seek(SeekFrom::Start(0)).map_err(Error::Staging)?;
    let mut hash = Sha256::new();
    let mut remaining = object.size;
    let mut buf = [0; 32 * 1024];
    while remaining > 0 {
        cancelled(cancel)?;
        let limit = remaining.min(buf.len() as u64) as usize;
        let n = staging.read(&mut buf[..limit]).map_err(Error::Staging)?;
        if n == 0 {
            return Ok(false);
        }
        hash.update(&buf[..n]);
        remaining -= n as u64;
    }
    cancelled(cancel)?;
    let n = staging.read(&mut buf[..1]).map_err(Error::Staging)?;
    Ok(n == 0 && hash.finalize()[..] == object.sha256)
}

/// Retries transient transport failures and invalid/short responses within both budgets.
/// Resumable bytes survive failures only when the adapter persists their metadata and bytes.
pub fn transfer<'a, S: Staging, T: Transport>(
    object: &Object,
    staging: &'a mut S,
    transport: &mut T,
    limits: Limits,
    cancel: &dyn Cancellation,
) -> Result<VerifiedFile<'a, S>, Error> {
    cancelled(cancel)?;
    if object.size > limits.max_file_bytes {
        return Err(Error::FileQuota);
    }
    let mut transferred = 0u64;
    for _ in 0..limits.attempts.get() {
        cancelled(cancel)?;
        let metadata = staging.metadata().map_err(Error::Staging)?;
        let mut len = staging.seek(SeekFrom::End(0)).map_err(Error::Staging)?;
        if metadata.as_ref().is_none_or(|m| m.object != *object) || len > object.size {
            reset(staging, object, None)?;
            len = 0;
        }
        // A crash or cancellation can leave all expected bytes without a confirmed EOF.
        // Never promote a previously complete-looking file merely from its length and hash.
        if len == object.size {
            reset(staging, object, None)?;
            len = 0;
        }
        let etag = metadata
            .as_ref()
            .filter(|m| m.object == *object)
            .and_then(|m| m.etag.as_deref())
            .filter(|tag| strong_etag(tag));
        if len > 0 && etag.is_none() {
            reset(staging, object, None)?;
            len = 0;
        }
        let range = (len > 0).then(|| RangeRequest {
            offset: len,
            if_range: etag.expect("a nonempty partial has a strong validator"),
        });
        let response = match transport.open(Request { object, range }, cancel) {
            Ok(response) => response,
            Err(_) => {
                cancelled(cancel)?;
                continue;
            }
        };
        cancelled(cancel)?;
        match response.kind {
            ResponseKind::Full { etag } => {
                reset(staging, object, etag.filter(|tag| strong_etag(tag)))?;
                len = 0;
            }
            ResponseKind::Partial {
                etag: response_etag,
                start,
                end,
                total,
            } if len > 0
                && response_etag.as_deref() == etag
                && start == len
                && end == object.size - 1
                && total == object.size => {}
            _ => {
                reset(staging, object, None)?;
                continue;
            }
        }
        staging.seek(SeekFrom::Start(len)).map_err(Error::Staging)?;
        let mut body = response.body;
        let mut remaining = object.size - len;
        let mut buf = [0; 32 * 1024];
        let mut complete = true;
        while remaining > 0 {
            cancelled(cancel)?;
            let budget = limits.max_transfer_bytes - transferred;
            if budget == 0 {
                return Err(Error::TransferQuota);
            }
            let limit = remaining.min(budget).min(buf.len() as u64) as usize;
            let n = match body.read(&mut buf[..limit]) {
                Ok(0) | Err(_) => {
                    cancelled(cancel)?;
                    complete = false;
                    break;
                }
                Ok(n) => n,
            };
            transferred += n as u64;
            cancelled(cancel)?;
            staging.write_all(&buf[..n]).map_err(Error::Staging)?;
            remaining -= n as u64;
        }
        if !complete {
            continue;
        }
        cancelled(cancel)?;
        if transferred == limits.max_transfer_bytes {
            return Err(Error::TransferQuota);
        }
        match body.read(&mut buf[..1]) {
            Ok(0) => {}
            Ok(_) => {
                transferred += 1;
                reset(staging, object, None)?;
                continue;
            }
            Err(_) => {
                // An unconfirmed EOF cannot authorize the complete staged bytes.
                reset(staging, object, None)?;
                continue;
            }
        }
        if verify_contents(staging, object, cancel)? {
            cancelled(cancel)?;
            staging.seek(SeekFrom::Start(0)).map_err(Error::Staging)?;
            return Ok(VerifiedFile { staging });
        }
        reset(staging, object, None)?;
    }
    Err(Error::Attempts)
}

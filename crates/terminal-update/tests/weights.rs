use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use terminal_update::weights::{
    transfer, Error, Limits, Object, Partial, Request, Response, ResponseKind, Staging, Transport,
};
use terminal_update::Cancellation;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Disk {
    file: File,
    dir: PathBuf,
}

impl Disk {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "terminal-weights-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self::open(dir)
    }

    fn open(dir: PathBuf) -> Self {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("file.part"))
            .unwrap();
        Self { file, dir }
    }

    fn reopen(self) -> Self {
        let dir = self.dir.clone();
        drop(self);
        Self::open(dir)
    }

    fn cleanup(self) {
        let dir = self.dir.clone();
        drop(self);
        fs::remove_dir_all(dir).unwrap();
    }
}

impl Read for Disk {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}
impl Write for Disk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl Seek for Disk {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}
impl Staging for Disk {
    fn metadata(&mut self) -> io::Result<Option<Partial>> {
        let value = match fs::read_to_string(self.dir.join("meta")) {
            Ok(value) => value,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let parts: Vec<_> = value.split('|').collect();
        if parts.len() != 4 {
            return Ok(None);
        }
        let Ok(size) = parts[1].parse() else {
            return Ok(None);
        };
        let mut sha256 = [0; 32];
        if hex::decode_to_slice(parts[2], &mut sha256).is_err() {
            return Ok(None);
        }
        Ok(Some(Partial {
            object: Object {
                identity: parts[0].into(),
                size,
                sha256,
            },
            etag: (!parts[3].is_empty()).then(|| parts[3].into()),
        }))
    }
    fn reset(&mut self, metadata: &Partial) -> io::Result<()> {
        // Fixture metadata is intentionally simple; production adapters need atomic recovery.
        fs::remove_file(self.dir.join("meta")).or_else(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        })?;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        fs::write(
            self.dir.join("meta"),
            format!(
                "{}|{}|{}|{}",
                metadata.object.identity,
                metadata.object.size,
                hex::encode(metadata.object.sha256),
                metadata.etag.as_deref().unwrap_or("")
            ),
        )
    }
}

#[derive(Default)]
struct Mock {
    responses: VecDeque<(ResponseKind, Vec<u8>)>,
    requests: Vec<(Option<u64>, Option<String>)>,
}

impl Transport for Mock {
    type Body = Cursor<Vec<u8>>;
    fn open(
        &mut self,
        request: Request<'_>,
        _: &dyn Cancellation,
    ) -> io::Result<Response<Self::Body>> {
        self.requests.push((
            request.range.as_ref().map(|r| r.offset),
            request.range.map(|r| r.if_range.to_owned()),
        ));
        let (kind, body) = self
            .responses
            .pop_front()
            .ok_or_else(|| io::Error::other("no response"))?;
        Ok(Response {
            kind,
            body: Cursor::new(body),
        })
    }
}

fn object() -> Object {
    Object {
        identity: "model-revision-file".into(),
        size: 6,
        sha256: Sha256::digest(b"abcdef").into(),
    }
}
fn full(tag: Option<&str>, body: &[u8]) -> (ResponseKind, Vec<u8>) {
    (
        ResponseKind::Full {
            etag: tag.map(str::to_owned),
        },
        body.into(),
    )
}
fn partial(tag: &str, start: u64, end: u64, total: u64, body: &[u8]) -> (ResponseKind, Vec<u8>) {
    (
        ResponseKind::Partial {
            etag: Some(tag.into()),
            start,
            end,
            total,
        },
        body.into(),
    )
}
fn limits(attempts: u32, bytes: u64) -> Limits {
    Limits {
        attempts: NonZeroU32::new(attempts).unwrap(),
        max_file_bytes: 6,
        max_transfer_bytes: bytes,
    }
}
fn run(disk: &mut Disk, mock: &mut Mock, limit: Limits) -> Result<Vec<u8>, Error> {
    let mut verified = transfer(&object(), disk, mock, limit, &())?;
    let mut bytes = vec![];
    verified.read_to_end(&mut bytes).unwrap();
    Ok(bytes)
}

#[test]
fn disk_partial_reopens_then_resumes_with_if_range_and_rehashes_prefix() {
    let mut disk = Disk::new();
    let mut first = Mock::default();
    first.responses.push_back(full(Some("\"v1\""), b"abc"));
    assert!(matches!(
        run(&mut disk, &mut first, limits(1, 20)),
        Err(Error::Attempts)
    ));
    let mut disk = disk.reopen();
    let mut second = Mock::default();
    second
        .responses
        .push_back(partial("\"v1\"", 3, 5, 6, b"def"));
    assert_eq!(
        run(&mut disk, &mut second, limits(1, 20)).unwrap(),
        b"abcdef"
    );
    assert_eq!(second.requests, [(Some(3), Some("\"v1\"".into()))]);
    disk.cleanup();
}

#[test]
fn invalid_range_metadata_restarts_without_appending() {
    for bad in [
        partial("\"other\"", 3, 5, 6, b"def"),
        partial("\"v1\"", 2, 5, 6, b"def"),
        partial("\"v1\"", 3, 4, 6, b"def"),
        partial("\"v1\"", 3, 5, 7, b"def"),
        partial("W/\"v1\"", 3, 5, 6, b"def"),
        (ResponseKind::Other, vec![]),
    ] {
        let mut disk = Disk::new();
        disk.reset(&Partial {
            object: object(),
            etag: Some("\"v1\"".into()),
        })
        .unwrap();
        disk.write_all(b"abc").unwrap();
        let mut mock = Mock::default();
        mock.responses.push_back(bad);
        mock.responses.push_back(full(Some("\"v2\""), b"abcdef"));
        assert_eq!(run(&mut disk, &mut mock, limits(2, 20)).unwrap(), b"abcdef");
        assert_eq!(mock.requests[0].0, Some(3));
        assert_eq!(mock.requests[1].0, None);
        disk.cleanup();
    }
}

#[test]
fn range_200_restarts_and_weak_or_missing_validator_never_resumes() {
    for validator in [Some("\"v1\""), Some("W/\"v1\""), None] {
        let mut disk = Disk::new();
        disk.reset(&Partial {
            object: object(),
            etag: validator.map(str::to_owned),
        })
        .unwrap();
        disk.write_all(b"abc").unwrap();
        let mut mock = Mock::default();
        mock.responses.push_back(full(None, b"abcdef"));
        assert_eq!(run(&mut disk, &mut mock, limits(1, 20)).unwrap(), b"abcdef");
        assert_eq!(
            mock.requests[0].0,
            if validator == Some("\"v1\"") {
                Some(3)
            } else {
                None
            }
        );
        disk.cleanup();
    }
}

#[test]
fn corrupt_prefix_extra_or_short_stream_cannot_verify() {
    for (prefix, response) in [
        (b"xxx".as_slice(), partial("\"v1\"", 3, 5, 6, b"def")),
        (b"abc".as_slice(), partial("\"v1\"", 3, 5, 6, b"defX")),
        (b"abc".as_slice(), partial("\"v1\"", 3, 5, 6, b"de")),
    ] {
        let mut disk = Disk::new();
        disk.reset(&Partial {
            object: object(),
            etag: Some("\"v1\"".into()),
        })
        .unwrap();
        disk.write_all(prefix).unwrap();
        let mut mock = Mock::default();
        mock.responses.push_back(response);
        assert!(matches!(
            run(&mut disk, &mut mock, limits(1, 20)),
            Err(Error::Attempts)
        ));
        disk.cleanup();
    }
}

#[test]
fn complete_looking_partial_is_never_promoted_without_new_eof() {
    let mut disk = Disk::new();
    disk.reset(&Partial {
        object: object(),
        etag: Some("\"v1\"".into()),
    })
    .unwrap();
    disk.write_all(b"abcdef").unwrap();
    let mut mock = Mock::default();
    assert!(matches!(
        run(&mut disk, &mut mock, limits(1, 20)),
        Err(Error::Attempts)
    ));
    assert_eq!(mock.requests[0].0, None);
    disk.cleanup();
}

#[test]
fn quotas_cancellation_and_wrong_identity_fail_closed() {
    let mut disk = Disk::new();
    let mut mock = Mock::default();
    assert!(matches!(
        transfer(
            &object(),
            &mut disk,
            &mut mock,
            Limits {
                max_file_bytes: 5,
                ..limits(1, 20)
            },
            &()
        ),
        Err(Error::FileQuota)
    ));
    assert!(matches!(
        transfer(
            &object(),
            &mut disk,
            &mut mock,
            limits(1, 20),
            &AtomicBool::new(true)
        ),
        Err(Error::Cancelled)
    ));
    mock.responses.push_back(full(Some("\"v1\""), b"abcdef"));
    assert!(matches!(
        run(&mut disk, &mut mock, limits(1, 6)),
        Err(Error::TransferQuota)
    ));
    let mut stale = object();
    stale.identity = "other".into();
    disk.reset(&Partial {
        object: stale,
        etag: Some("\"v1\"".into()),
    })
    .unwrap();
    disk.write_all(b"abc").unwrap();
    mock.responses.push_back(full(None, b"abcdef"));
    assert_eq!(run(&mut disk, &mut mock, limits(1, 20)).unwrap(), b"abcdef");
    assert_eq!(mock.requests.last().unwrap().0, None);
    disk.cleanup();
}

#[test]
fn retries_are_bounded_and_wrong_hash_or_extra_full_stream_never_verify() {
    for data in [b"abcdeg".as_slice(), b"abcdefX".as_slice()] {
        let mut disk = Disk::new();
        let mut mock = Mock::default();
        mock.responses.push_back(full(Some("\"v1\""), data));
        mock.responses.push_back(full(Some("\"v2\""), data));
        mock.responses.push_back(full(None, b"abcdef"));
        assert!(matches!(
            run(&mut disk, &mut mock, limits(2, 30)),
            Err(Error::Attempts)
        ));
        assert_eq!(mock.requests.len(), 2);
        assert_eq!(mock.requests[1].0, None);
        disk.cleanup();
    }
}

struct CancellingBody(Arc<AtomicBool>);
impl Read for CancellingBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        buf[0] = b'a';
        self.0.store(true, Ordering::Release);
        Ok(1)
    }
}
struct CancellingTransport(Arc<AtomicBool>);
impl Transport for CancellingTransport {
    type Body = CancellingBody;

    fn open(&mut self, _: Request<'_>, _: &dyn Cancellation) -> io::Result<Response<Self::Body>> {
        Ok(Response {
            kind: ResponseKind::Full {
                etag: Some("\"v1\"".into()),
            },
            body: CancellingBody(self.0.clone()),
        })
    }
}

#[test]
fn cancellation_during_read_does_not_write_or_verify_received_bytes() {
    let mut disk = Disk::new();
    let flag = Arc::new(AtomicBool::new(false));
    let mut transport = CancellingTransport(flag.clone());
    assert!(matches!(
        transfer(&object(), &mut disk, &mut transport, limits(1, 20), &*flag),
        Err(Error::Cancelled)
    ));
    assert_eq!(disk.seek(SeekFrom::End(0)).unwrap(), 0);
    disk.cleanup();
}

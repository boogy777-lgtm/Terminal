//! One private resumable weights slot and the fixed-repository GitHub asset transport.

pub mod package;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::num::NonZeroU64;
use std::path::Path;

use serde::{Deserialize, Serialize};
use terminal_update::weights::{
    Object, Partial, Request, Response, ResponseKind, Staging, Transport,
};
use terminal_update::Cancellation;
use ureq::http::{HeaderMap, StatusCode};
use ureq::Body;

use crate::{asset_redirect, GithubDownloader, REPO_API};

const META_LIMIT: u64 = 4096;

/// Metadata must originate from a trusted application version or verified manifest.
pub fn object(id: NonZeroU64, size: u64, sha256: [u8; 32]) -> Object {
    Object {
        identity: id.to_string(),
        size,
        sha256,
    }
}

/// The caller supplies an existing, exclusive-to-this-application private directory. All
/// participants must use this lock and must not rename, unlink or replace its fixed files.
/// The directory must be protected from untrusted writes, including symlink manipulation.
/// Neither the path nor the staged bytes are an activation or publication mechanism.
pub struct PrivateStage {
    // Dropping this handle releases the OS lock, including after process termination.
    _lock: File,
    data: File,
    metadata: File,
}

fn fixed_file(root: &Path, name: &str) -> io::Result<File> {
    let path = root.join(name);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if !meta.file_type().is_file() {
            return Err(io::Error::other("staging entry is not a regular file"));
        }
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

impl PrivateStage {
    pub fn open(app_private_root: &Path) -> io::Result<Self> {
        let root = app_private_root.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, "staging root"));
        }
        let lock = fixed_file(&root, ".weights.lock")?;
        fs4::FileExt::try_lock(&lock).map_err(|e| io::Error::other(e.to_string()))?;
        let data = fixed_file(&root, ".weights.part")?;
        let metadata = fixed_file(&root, ".weights.meta")?;
        // Make newly created directory entries durable where directory sync is supported.
        #[cfg(unix)]
        File::open(&root)?.sync_all()?;
        Ok(Self {
            _lock: lock,
            data,
            metadata,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    id: NonZeroU64,
    size: u64,
    sha256: [u8; 32],
    etag: Option<String>,
}

impl Read for PrivateStage {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.data.read(buf)
    }
}
impl Write for PrivateStage {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.data.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.data.flush()
    }
}
impl Seek for PrivateStage {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.data.seek(pos)
    }
}

impl Staging for PrivateStage {
    fn metadata(&mut self) -> io::Result<Option<Partial>> {
        self.metadata.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        (&mut self.metadata)
            .take(META_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > META_LIMIT {
            return Ok(None);
        }
        let Ok(stored) = serde_json::from_slice::<Stored>(&bytes) else {
            return Ok(None);
        };
        if stored.etag.as_ref().is_some_and(|tag| tag.len() > 1024) {
            return Ok(None);
        }
        Ok(Some(Partial {
            object: object(stored.id, stored.size, stored.sha256),
            etag: stored.etag,
        }))
    }

    fn reset(&mut self, partial: &Partial) -> io::Result<()> {
        let id = partial
            .object
            .identity
            .parse::<NonZeroU64>()
            .ok()
            .filter(|id| id.to_string() == partial.object.identity)
            .ok_or_else(|| io::Error::other("invalid asset identity"))?;
        if partial.etag.as_ref().is_some_and(|tag| tag.len() > 1024) {
            return Err(io::Error::other("validator too long"));
        }
        let bytes = serde_json::to_vec(&Stored {
            id,
            size: partial.object.size,
            sha256: partial.object.sha256,
            etag: partial.etag.clone(),
        })?;
        if bytes.len() as u64 > META_LIMIT {
            return Err(io::Error::other("staging metadata too large"));
        }
        // Invalidate and sync before touching data: an interruption can leave old metadata
        // with old bytes OR invalid metadata, never old metadata with truncated/new bytes.
        self.metadata.set_len(0)?;
        self.metadata.sync_all()?;
        self.data.set_len(0)?;
        self.data.seek(SeekFrom::Start(0))?;
        self.data.sync_all()?;
        self.metadata.seek(SeekFrom::Start(0))?;
        self.metadata.write_all(&bytes)?;
        self.metadata.sync_all()
    }
}

/// Downloader is locked to the existing repository and to this pre-trusted positive asset ID.
pub struct GithubWeights {
    downloader: GithubDownloader,
    id: NonZeroU64,
}

impl GithubWeights {
    pub fn new(id: NonZeroU64, downloader: GithubDownloader) -> Self {
        Self { downloader, id }
    }

    fn get(
        &self,
        url: &str,
        api: bool,
        range: Option<&terminal_update::weights::RangeRequest<'_>>,
        cancel: &dyn Cancellation,
    ) -> io::Result<ureq::http::Response<Body>> {
        if cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let mut request = self
            .downloader
            .0
            .get(url)
            .header("User-Agent", "Terminal-Release-Updater")
            .header("Accept", "application/octet-stream")
            .header("Accept-Encoding", "identity");
        if api {
            request = request.header("X-GitHub-Api-Version", "2022-11-28");
        }
        if let Some(range) = range {
            request = request
                .header("Range", format!("bytes={}-", range.offset))
                .header("If-Range", range.if_range);
        }
        // Never leak presigned redirect URLs or headers through error strings.
        let response = request
            .call()
            .map_err(|_| io::Error::other("GitHub request failed"))?;
        if cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        Ok(response)
    }
}

/// At most one field value; commas inside an ETag are not header separators.
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|v| v.to_str().map_err(|_| ()))
        .transpose()?;
    if values.next().is_some() {
        return Err(());
    }
    Ok(value)
}

fn etag(value: &str) -> bool {
    let raw = value.strip_prefix("W/").unwrap_or(value).as_bytes();
    raw.len() >= 2
        && raw.len() <= 1024
        && raw[0] == b'"'
        && raw[raw.len() - 1] == b'"'
        && raw[1..raw.len() - 1]
            .iter()
            .all(|&b| b == 0x21 || (0x23..=0x7e).contains(&b) || b >= 0x80)
}

fn decimal(value: &str) -> Option<u64> {
    (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (interval, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = interval.split_once('-')?;
    let (start, end, total) = (decimal(start)?, decimal(end)?, decimal(total)?);
    (start <= end && end < total).then_some((start, end, total))
}

fn classify(status: StatusCode, headers: &HeaderMap) -> ResponseKind {
    let parsed = || -> Result<ResponseKind, ()> {
        if single(headers, "content-encoding")?.is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
        {
            return Err(());
        }
        let length = single(headers, "content-length")?;
        if length.is_some_and(|v| decimal(v).is_none()) {
            return Err(());
        }
        let framing = single(headers, "transfer-encoding")?;
        if framing.is_some_and(|v| !v.eq_ignore_ascii_case("chunked"))
            || (framing.is_some() && length.is_some())
        {
            return Err(());
        }
        let etag = single(headers, "etag")?;
        if etag.is_some_and(|v| !etag_valid(v)) {
            return Err(());
        }
        let range = single(headers, "content-range")?;
        match status {
            StatusCode::OK if range.is_none() => Ok(ResponseKind::Full {
                etag: etag.map(str::to_owned),
            }),
            StatusCode::PARTIAL_CONTENT => {
                let (start, end, total) = range.and_then(content_range).ok_or(())?;
                Ok(ResponseKind::Partial {
                    etag: etag.map(str::to_owned),
                    start,
                    end,
                    total,
                })
            }
            _ => Err(()),
        }
    };
    parsed().unwrap_or(ResponseKind::Other)
}

fn etag_valid(value: &str) -> bool {
    etag(value) && value.len() <= 1024
}

impl Transport for GithubWeights {
    type Body = Box<dyn Read>;

    fn open(
        &mut self,
        request: Request<'_>,
        cancel: &dyn Cancellation,
    ) -> io::Result<Response<Self::Body>> {
        if request.object.identity != self.id.to_string() {
            return Err(io::Error::other("asset identity mismatch"));
        }
        let first = self.get(
            &format!("{REPO_API}/releases/assets/{}", self.id),
            true,
            request.range.as_ref(),
            cancel,
        )?;
        let response = if first.status() == StatusCode::FOUND {
            let url = asset_redirect(first.headers())
                .map_err(|_| io::Error::other("invalid GitHub asset redirect"))?;
            drop(first);
            self.get(url.as_str(), false, request.range.as_ref(), cancel)?
        } else {
            first
        };
        let kind = classify(response.status(), response.headers());
        Ok(Response {
            kind,
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;
    use terminal_update::weights::RangeRequest;

    // Test-only loopback injection exercises real ureq framing and request headers; no
    // production API accepts an alternate URL or an alternate agent configuration.
    fn fixture(raw: &'static [u8], range: bool) -> (ResponseKind, String, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
                assert!(request.len() < 16384);
            }
            stream.write_all(raw).unwrap();
            String::from_utf8(request).unwrap()
        });
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(3)))
            .build()
            .new_agent();
        let github = GithubWeights::new(NonZeroU64::new(42).unwrap(), GithubDownloader(agent));
        let range = range.then_some(RangeRequest {
            offset: 3,
            if_range: "\"v1\"",
        });
        let response = github
            .get(
                &format!("http://{address}/fixture"),
                true,
                range.as_ref(),
                &(),
            )
            .unwrap();
        let kind = classify(response.status(), response.headers());
        let mut body = Vec::new();
        response
            .into_body()
            .into_reader()
            .read_to_end(&mut body)
            .unwrap();
        (kind, server.join().unwrap(), body)
    }

    #[test]
    fn raw_206_and_200_forward_exact_range_and_identity_encoding() {
        let (kind, request, body) = fixture(
            b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nETag: \"v1\"\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef",
            true,
        );
        assert!(
            matches!(kind, ResponseKind::Partial { ref etag, start: 3, end: 5, total: 6 } if etag.as_deref() == Some("\"v1\""))
        );
        assert_eq!(body, b"def");
        let request = request.to_ascii_lowercase();
        assert!(request.contains("\r\nrange: bytes=3-\r\n"));
        assert!(request.contains("\r\nif-range: \"v1\"\r\n"));
        assert!(request.contains("\r\naccept-encoding: identity\r\n"));
        assert!(request.contains("\r\nx-github-api-version: 2022-11-28\r\n"));

        let (kind, _, body) = fixture(
            b"HTTP/1.1 200 OK\r\nETag: \"v2\"\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef",
            true,
        );
        assert!(
            matches!(kind, ResponseKind::Full { ref etag } if etag.as_deref() == Some("\"v2\""))
        );
        assert_eq!(body, b"abcdef");
    }

    #[test]
    fn raw_changed_etag_is_preserved_and_conflicting_headers_fail_closed() {
        let (kind, _, _) = fixture(
            b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nETag: \"changed\"\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef",
            true,
        );
        assert!(
            matches!(kind, ResponseKind::Partial { ref etag, .. } if etag.as_deref() == Some("\"changed\""))
        );
        for raw in [
            &b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Range: bytes 3-5/6\r\nETag: \"v1\"\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef"[..],
            &b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nETag: \"v1\"\r\nETag: \"v1\"\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef"[..],
            &b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nETag: \"v1\", \"v2\"\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef"[..],
            &b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/*\r\nETag: \"v1\"\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Encoding: identity\r\nContent-Encoding: identity\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Range: bytes 0-2/3\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc"[..],
        ] {
            let (kind, _, _) = fixture(raw, false);
            assert!(matches!(kind, ResponseKind::Other));
        }
    }

    #[test]
    fn noncanonical_identity_and_disallowed_redirect_never_open_asset() {
        let mut transport =
            GithubWeights::new(NonZeroU64::new(42).unwrap(), GithubDownloader::new());
        let mut trusted = object(NonZeroU64::new(42).unwrap(), 1, [0; 32]);
        trusted.identity = "042".into();
        assert!(transport
            .open(
                Request {
                    object: &trusted,
                    range: None
                },
                &()
            )
            .is_err());
        let mut headers = HeaderMap::new();
        headers.insert("location", "https://example.com/weights".parse().unwrap());
        assert!(asset_redirect(&headers).is_err());
    }
}

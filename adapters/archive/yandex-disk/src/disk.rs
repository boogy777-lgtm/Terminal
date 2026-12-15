use crate::auth::Credential;
use crate::wire;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use terminal_application::archive::{
    ArchiveId, ArchiveStore, Budget, Component, Error, ObjectKey, Put, Result, BUFFER_BYTES,
    MAX_DOCUMENT_BYTES, MAX_SEGMENT_BYTES,
};
use ureq::http::{header, Response};
use ureq::{Agent, Body, RequestExt, SendBody};
use url::Url;

const API: &str = "https://cloud-api.yandex.net/v1/disk";
const INFO: &str = "https://login.yandex.ru/info?format=json";
pub(crate) const REQUEST_TIME: Duration = Duration::from_secs(25);
const MAX_LIST: u32 = 32;

pub(crate) fn agent() -> Agent {
    Agent::config_builder()
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .https_only(true)
        .proxy(None)
        .timeout_global(Some(REQUEST_TIME))
        .build()
        .into()
}

pub(crate) fn require_safe_logging() -> Result<()> {
    // The pinned HTTP library's raw wire TRACE can print signed links or OAuth data.
    // Do not change the process-global logger from a library.
    if log::max_level() >= log::LevelFilter::Trace {
        Err(Error::InvalidProtocol)
    } else {
        Ok(())
    }
}

fn checked_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Route {
    Api,
    Identity,
    Upload,
    Download,
    Storage,
}

impl Route {
    fn oauth(self) -> bool {
        matches!(self, Self::Api | Self::Identity | Self::Download)
    }

    fn accepts(self, method: &str, url: &Url) -> bool {
        if !checked_https(url) {
            return false;
        }
        let host = url.host_str().unwrap_or_default();
        let path = url.path();
        match self {
            Self::Api => {
                host == "cloud-api.yandex.net"
                    && matches!(method, "GET" | "PUT")
                    && matches!(
                        path,
                        "/v1/disk/resources"
                            | "/v1/disk/resources/upload"
                            | "/v1/disk/resources/download"
                    )
            }
            Self::Identity => method == "GET" && host == "login.yandex.ru" && path == "/info",
            Self::Upload => {
                method == "PUT"
                    && path.starts_with("/upload-target/")
                    && host.strip_suffix(".dst.yandex.net").is_some_and(|label| {
                        label.strip_prefix("uploader").is_some_and(|location| {
                            location.is_empty()
                                || (location.len() <= 16
                                    && location
                                        .bytes()
                                        .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
                        })
                    })
            }
            Self::Download => {
                method == "GET" && host == "downloader.dst.yandex.ru" && path.starts_with("/disk/")
            }
            Self::Storage => {
                method == "GET"
                    && host
                        .strip_suffix(".storage.yandex.net")
                        .is_some_and(|label| {
                            !label.is_empty()
                                && label
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
            }
        }
    }
}

struct Limiter {
    tokens: f64,
    updated: Instant,
    blocked_until: Option<Instant>,
}

impl Limiter {
    fn new() -> Self {
        Self {
            tokens: 2.,
            updated: Instant::now(),
            blocked_until: None,
        }
    }

    fn retry_after(&mut self, value: &str) {
        let seconds = value.parse::<u64>().ok().map(Duration::from_secs);
        let delta = seconds.or_else(|| {
            httpdate::parse_http_date(value)
                .ok()
                .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
        });
        // An unrepresentable delay must not result in immediately making more requests.
        if let Some(delta) = delta {
            let now = Instant::now();
            let until = now
                .checked_add(delta)
                .unwrap_or(now + Duration::from_secs(31_536_000));
            self.blocked_until = Some(
                self.blocked_until
                    .map_or(until, |previous| previous.max(until)),
            );
        }
    }
}

// Account identity is established by the provider, never by a user-supplied path.
// Weak entries do not keep an account or its rate limit alive after its last session.
fn account_limiter(account: &Component) -> Arc<Mutex<Limiter>> {
    static ACCOUNTS: OnceLock<Mutex<HashMap<String, Weak<Mutex<Limiter>>>>> = OnceLock::new();
    let mut accounts = ACCOUNTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    accounts.retain(|_, value| value.strong_count() != 0);
    if let Some(limiter) = accounts.get(account.as_str()).and_then(Weak::upgrade) {
        return limiter;
    }
    let limiter = Arc::new(Mutex::new(Limiter::new()));
    accounts.insert(account.as_str().to_owned(), Arc::downgrade(&limiter));
    limiter
}

fn take_limit(limit: &Mutex<Limiter>, budget: Budget<'_>) -> Result<()> {
    loop {
        budget.check()?;
        let now = Instant::now();
        let mut limiter = limit.lock().unwrap_or_else(|e| e.into_inner());
        limiter.tokens = (limiter.tokens + (now - limiter.updated).as_secs_f64() * 2.).min(2.);
        limiter.updated = now;
        let blocked = limiter
            .blocked_until
            .map_or(Duration::ZERO, |time| time.saturating_duration_since(now));
        if blocked.is_zero() && limiter.tokens >= 1. {
            limiter.tokens -= 1.;
            return Ok(());
        }
        let wait = blocked.max(Duration::from_secs_f64((1. - limiter.tokens).max(0.) / 2.));
        drop(limiter);
        if wait >= budget.deadline.saturating_duration_since(now) {
            return Err(if blocked.is_zero() {
                Error::Deadline
            } else {
                Error::RateLimited
            });
        }
        thread::sleep(wait.min(Duration::from_millis(50)));
    }
}

#[cfg(test)]
type TestTransport = Arc<
    dyn Fn(&ureq::http::Request<()>, Option<&mut dyn Read>) -> Result<Response<Body>> + Send + Sync,
>;

struct Session {
    credential: Credential,
    agent: Agent,
    limit: Arc<Mutex<Limiter>>,
    auth_failed: bool,
    #[cfg(test)]
    transport: Option<TestTransport>,
}

impl Session {
    fn new(credential: Credential) -> Self {
        Self {
            credential,
            agent: agent(),
            limit: Arc::new(Mutex::new(Limiter::new())),
            auth_failed: false,
            #[cfg(test)]
            transport: None,
        }
    }

    fn request(
        &mut self,
        route: Route,
        method: &str,
        url: &Url,
        input: Option<(u64, &mut dyn Read)>,
        budget: Budget<'_>,
    ) -> Result<Response<Body>> {
        require_safe_logging()?;
        if !route.accepts(method, url) {
            return Err(Error::InvalidProtocol);
        }
        if self.auth_failed || self.credential.is_expired(SystemTime::now()) {
            return Err(Error::AuthRequired);
        }
        take_limit(&self.limit, budget)?;
        let timeout = REQUEST_TIME.min(budget.deadline.saturating_duration_since(Instant::now()));
        let mut request = ureq::http::Request::builder()
            .uri(url.as_str())
            .method(method)
            .header(header::ACCEPT_ENCODING, "identity");
        if route.oauth() {
            request = request.header(
                header::AUTHORIZATION,
                format!("OAuth {}", self.credential.access_secret()),
            );
        }
        let response = match input {
            Some((size, source)) => {
                let mut source = UploadReader {
                    source: source.take(size),
                    budget,
                };
                let request = request
                    .header(header::CONTENT_LENGTH, size)
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .body(())
                    .map_err(|_| Error::InvalidProtocol)?;
                #[cfg(test)]
                let response = if let Some(transport) = &self.transport {
                    transport(&request, Some(&mut source))
                } else {
                    self.send_upload(request, &mut source, timeout)
                };
                #[cfg(not(test))]
                let response = self.send_upload(request, &mut source, timeout);
                budget.check()?;
                let response = response?;
                if matches!(response.status().as_u16(), 201 | 202) && source.source.limit() != 0 {
                    return Err(Error::LocalIo);
                }
                response
            }
            None => {
                let request = request.body(()).map_err(|_| Error::InvalidProtocol)?;
                #[cfg(test)]
                let response = if let Some(transport) = &self.transport {
                    transport(&request, None)
                } else {
                    self.send_empty(request, timeout)
                };
                #[cfg(not(test))]
                let response = self.send_empty(request, timeout);
                budget.check()?;
                response?
            }
        };
        budget.check()?;
        if response.status().as_u16() == 401 && matches!(route, Route::Api | Route::Identity) {
            self.auth_failed = true;
        }
        if let Some(value) = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
        {
            self.limit
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retry_after(value);
        } else if response.status().as_u16() == 429 {
            self.limit
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retry_after("1");
        }
        Ok(response)
    }

    fn send_upload(
        &self,
        request: ureq::http::Request<()>,
        source: &mut dyn Read,
        timeout: Duration,
    ) -> Result<Response<Body>> {
        let (parts, ()) = request.into_parts();
        ureq::http::Request::from_parts(parts, SendBody::from_reader(source))
            .with_agent(&self.agent)
            .configure()
            .timeout_global(Some(timeout))
            .run()
            .map_err(|_| Error::Transient)
    }

    fn send_empty(
        &self,
        request: ureq::http::Request<()>,
        timeout: Duration,
    ) -> Result<Response<Body>> {
        request
            .with_agent(&self.agent)
            .configure()
            .timeout_global(Some(timeout))
            .run()
            .map_err(|_| Error::Transient)
    }

    fn resource(
        &mut self,
        method: &str,
        operation: &str,
        path: &str,
        extras: &[(&str, &str)],
        budget: Budget<'_>,
    ) -> Result<Response<Body>> {
        let mut url = fixed_url(&format!("{API}/resources{operation}"))?;
        url.query_pairs_mut()
            .append_pair("path", path)
            .extend_pairs(extras.iter().copied());
        self.request(Route::Api, method, &url, None, budget)
    }

    fn who(&mut self, budget: Budget<'_>) -> Result<Component> {
        #[derive(Deserialize)]
        struct Identity {
            id: String,
            psuid: String,
            client_id: String,
        }
        let identity: Identity = json(
            self.request(Route::Identity, "GET", &fixed_url(INFO)?, None, budget)?,
            budget,
        )?;
        if identity.client_id != self.credential.client_id()
            || identity.id.is_empty()
            || identity.psuid.is_empty()
            || [
                identity.client_id.len(),
                identity.id.len(),
                identity.psuid.len(),
            ]
            .into_iter()
            .any(|n| n > 256)
        {
            return Err(Error::WrongAccount);
        }
        // psuid is client-bound. Include id and client_id without exposing provider IDs on disk.
        let binding = serde_json::to_vec(&(identity.client_id, identity.id, identity.psuid))
            .map_err(|_| Error::InvalidProtocol)?;
        Component::new(wire::hex(wire::hash(&binding)))
    }
}

struct UploadReader<'a, 'b> {
    source: io::Take<&'a mut dyn Read>,
    budget: Budget<'b>,
}

impl Read for UploadReader<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.budget.check().map_err(io::Error::other)?;
        self.source.read(buffer)
    }
}

#[derive(Deserialize)]
struct Link {
    href: String,
    method: String,
    templated: bool,
}

impl Link {
    fn check(&self, route: Route, method: &str) -> Result<Url> {
        if self.templated || self.method != method {
            return Err(Error::InvalidProtocol);
        }
        let url = fixed_url(&self.href)?;
        if !route.accepts(method, &url) {
            return Err(Error::InvalidProtocol);
        }
        Ok(url)
    }
}

#[derive(Deserialize)]
struct Resource {
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
}

pub struct YandexDisk {
    session: Session,
    id: ArchiveId,
    directories: [bool; 3],
}

/// An authenticated, app-folder-checked session that cannot transfer archive objects until bound.
pub struct AccountProbe {
    session: Session,
    account: Component,
}

impl AccountProbe {
    pub fn account(&self) -> &Component {
        &self.account
    }

    /// For secure platform-vault storage only, after the host confirms account selection.
    pub fn credential(&self) -> &Credential {
        &self.session.credential
    }

    pub fn bind(self, expected: ArchiveId) -> Result<YandexDisk> {
        if self.account != expected.account {
            return Err(Error::WrongAccount);
        }
        Ok(YandexDisk {
            session: self.session,
            id: expected,
            directories: [false; 3],
        })
    }
}

impl YandexDisk {
    /// Ask ID and check app-folder access; this is not consent to select that account.
    /// The UI sees only the derived namespace and deliberately binds the same session.
    pub fn probe_account(credential: Credential, budget: Budget<'_>) -> Result<AccountProbe> {
        let mut session = Session::new(credential);
        let account = session.who(budget)?;
        session.limit = account_limiter(&account);
        Self::check_app_folder(&mut session, budget)?;
        Ok(AccountProbe { session, account })
    }

    pub fn connect(
        expected: ArchiveId,
        credential: Credential,
        budget: Budget<'_>,
    ) -> Result<Self> {
        Self::probe_account(credential, budget)?.bind(expected)
    }

    fn check_app_folder(session: &mut Session, budget: Budget<'_>) -> Result<()> {
        let root: Resource = json(
            session.resource("GET", "", "app:/", &[("fields", "type")], budget)?,
            budget,
        )?;
        if root.kind != "dir" {
            return Err(Error::InvalidProtocol);
        }
        Ok(())
    }

    fn base(&self) -> String {
        format!(
            "app:/history/v1/{}/{}",
            self.id.account.as_str(),
            self.id.dataset.as_str()
        )
    }

    fn object(&self, key: ObjectKey) -> Result<(usize, &'static str, String)> {
        let (index, folder, name) = match key {
            ObjectKey::Segment(hash) => (0, "segments", format!("{}.sqlite", wire::hex(hash))),
            ObjectKey::Index(hash) => (1, "index", format!("{}.json", wire::hex(hash))),
            ObjectKey::Manifest { generation: 0, .. } => return Err(Error::InvalidMetadata),
            ObjectKey::Manifest { generation, hash } => {
                (2, "manifests", wire::manifest_name(generation, hash))
            }
        };
        Ok((index, folder, format!("{}/{folder}/{name}", self.base())))
    }

    fn ensure_directory(&mut self, index: usize, folder: &str, budget: Budget<'_>) -> Result<()> {
        if self.directories[index] {
            return Ok(());
        }
        let account = format!("app:/history/v1/{}", self.id.account.as_str());
        let base = self.base();
        let full = format!("{base}/{folder}");
        for path in ["app:/history", "app:/history/v1", &account, &base, &full] {
            let response = self.session.resource("PUT", "", path, &[], budget)?;
            match response.status().as_u16() {
                201 => {}
                409 => {
                    let existing: Resource = json(
                        self.session
                            .resource("GET", "", path, &[("fields", "type")], budget)?,
                        budget,
                    )?;
                    if existing.kind != "dir" {
                        return Err(Error::Integrity);
                    }
                }
                status => return Err(http_error(status, false)),
            }
        }
        self.directories[index] = true;
        Ok(())
    }
}

impl ArchiveStore for YandexDisk {
    fn identity(&self) -> &ArchiveId {
        &self.id
    }

    fn put(
        &mut self,
        key: ObjectKey,
        size: u64,
        input: &mut dyn Read,
        budget: Budget<'_>,
    ) -> Result<Put> {
        let max = if matches!(key, ObjectKey::Segment(_)) {
            MAX_SEGMENT_BYTES
        } else {
            MAX_DOCUMENT_BYTES
        };
        if size == 0 || size > max {
            return Err(Error::Limit);
        }
        let (index, folder, path) = self.object(key)?;
        self.ensure_directory(index, folder, budget)?;
        let response =
            self.session
                .resource("GET", "/upload", &path, &[("overwrite", "false")], budget)?;
        if response.status().as_u16() == 409 {
            return Ok(Put::AlreadyExists);
        }
        let link: Link = json(response, budget)?;
        let url = link.check(Route::Upload, "PUT")?;
        let response =
            self.session
                .request(Route::Upload, "PUT", &url, Some((size, input)), budget)?;
        match response.status().as_u16() {
            201 => Ok(Put::Created),
            // Only later verified object visibility can confirm this outcome. The documentation
            // shows an opaque operation_id, not a returned trusted polling URL.
            202 => Ok(Put::Pending),
            409 => Ok(Put::AlreadyExists),
            status => Err(http_error(status, true)),
        }
    }

    fn get(
        &mut self,
        key: ObjectKey,
        limit: u64,
        output: &mut dyn Write,
        budget: Budget<'_>,
    ) -> Result<u64> {
        let max = if matches!(key, ObjectKey::Segment(_)) {
            MAX_SEGMENT_BYTES
        } else {
            MAX_DOCUMENT_BYTES
        };
        if limit == 0 || limit > max {
            return Err(Error::Limit);
        }
        let (_, _, path) = self.object(key)?;
        let link: Link = json(
            self.session
                .resource("GET", "/download", &path, &[], budget)?,
            budget,
        )?;
        let url = link.check(Route::Download, "GET")?;
        let mut response = self
            .session
            .request(Route::Download, "GET", &url, None, budget)?;
        if response.status().as_u16() == 302 {
            let href = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or(Error::InvalidProtocol)?;
            let destination = fixed_url(href)?;
            // One documented redirect; never transfer the OAuth header to storage.
            response = self
                .session
                .request(Route::Storage, "GET", &destination, None, budget)?;
        }
        read_body(response, output, limit, true, budget)
    }

    fn size(&mut self, key: ObjectKey, budget: Budget<'_>) -> Result<u64> {
        let (_, _, path) = self.object(key)?;
        let resource: Resource = json(
            self.session
                .resource("GET", "", &path, &[("fields", "type,size")], budget)?,
            budget,
        )?;
        if resource.kind != "file" {
            return Err(Error::Integrity);
        }
        resource.size.ok_or(Error::InvalidProtocol)
    }

    fn manifests(&mut self, offset: u32, limit: u32, budget: Budget<'_>) -> Result<Vec<ObjectKey>> {
        #[derive(Deserialize)]
        struct Item {
            name: String,
            #[serde(rename = "type")]
            kind: String,
        }
        #[derive(Deserialize)]
        struct Embedded {
            items: Vec<Item>,
        }
        #[derive(Deserialize)]
        struct Directory {
            #[serde(rename = "_embedded")]
            embedded: Embedded,
        }
        if !(1..=MAX_LIST).contains(&limit) {
            return Err(Error::Limit);
        }
        let path = format!("{}/manifests", self.base());
        let response = self.session.resource(
            "GET",
            "",
            &path,
            &[
                ("sort", "-name"),
                ("offset", &offset.to_string()),
                ("limit", &limit.to_string()),
                ("fields", "_embedded.items.name,_embedded.items.type"),
            ],
            budget,
        )?;
        if response.status().as_u16() == 404 {
            return Ok(Vec::new());
        }
        let directory: Directory = json(response, budget)?;
        if directory.embedded.items.len() > limit as usize {
            return Err(Error::Limit);
        }
        directory
            .embedded
            .items
            .into_iter()
            .map(|item| {
                if item.kind != "file" {
                    return Err(Error::Integrity);
                }
                wire::manifest_key(&item.name)
            })
            .collect()
    }
}

pub(crate) fn fixed_url(value: &str) -> Result<Url> {
    if value.len() > 8192 || value.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
        return Err(Error::InvalidProtocol);
    }
    Url::parse(value).map_err(|_| Error::InvalidProtocol)
}

fn http_error(status: u16, transfer: bool) -> Error {
    match (status, transfer) {
        (401, false) => Error::AuthRequired,
        (403, false) => Error::Forbidden,
        (401 | 403 | 404 | 410, true) => Error::HrefExpired,
        (404, false) => Error::Missing,
        (413, _) => Error::Limit,
        (423, _) => Error::Locked,
        (429, _) => Error::RateLimited,
        (507, _) => Error::Quota,
        (500..=599, _) => Error::Transient,
        _ => Error::InvalidProtocol,
    }
}

fn json<T: DeserializeOwned>(response: Response<Body>, budget: Budget<'_>) -> Result<T> {
    let mut bytes = Vec::new();
    read_body(response, &mut bytes, MAX_DOCUMENT_BYTES, false, budget)?;
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidProtocol)
}

fn read_body(
    mut response: Response<Body>,
    output: &mut dyn Write,
    limit: u64,
    transfer: bool,
    budget: Budget<'_>,
) -> Result<u64> {
    if response.status().as_u16() != 200 {
        return Err(http_error(response.status().as_u16(), transfer));
    }
    if response
        .headers()
        .get(header::CONTENT_ENCODING)
        .is_some_and(|v| v != "identity")
    {
        return Err(Error::InvalidProtocol);
    }
    if response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|size| size > limit)
    {
        return Err(Error::Limit);
    }
    let mut reader = response.body_mut().as_reader();
    let mut buffer = vec![0; BUFFER_BYTES];
    let mut size = 0;
    loop {
        budget.check()?;
        let n = reader.read(&mut buffer).map_err(|_| Error::Transient)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > limit {
            return Err(Error::Limit);
        }
        output.write_all(&buffer[..n]).map_err(|_| Error::LocalIo)?;
    }
    budget.check()?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Barrier;
    use terminal_application::archive::Digest;

    fn credential(token: &str) -> Credential {
        Credential::from_platform_disk_oauth(
            Component::new("client").unwrap(),
            token.to_owned(),
            Some("fixture-refresh".to_owned()),
            None,
            None,
        )
        .unwrap()
    }

    fn response(status: u16, body: &str, location: Option<&str>) -> Response<Body> {
        let mut builder = Response::builder().status(status);
        if let Some(location) = location {
            builder = builder.header(header::LOCATION, location);
        }
        builder
            .body(Body::builder().data(body.as_bytes().to_vec()))
            .unwrap()
    }

    fn disk(account: &str, transport: TestTransport) -> YandexDisk {
        let account = Component::new(account).unwrap();
        let mut session = Session::new(credential("fixture-access"));
        session.limit = account_limiter(&account);
        session.transport = Some(transport);
        YandexDisk {
            session,
            id: ArchiveId {
                account,
                dataset: Component::new("dataset").unwrap(),
            },
            directories: [true; 3],
        }
    }

    #[test]
    fn actual_upload_and_redirect_routes_never_leak_authorization() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let transport: TestTransport = Arc::new(move |request, input| {
            let uri = request.uri().to_string();
            let auth = request
                .headers()
                .get(header::AUTHORIZATION)
                .map(|value| value.to_str().unwrap().to_owned());
            seen.lock().unwrap().push((uri.clone(), auth.clone()));
            if uri.contains("/resources/upload?") {
                assert_eq!(auth.as_deref(), Some("OAuth fixture-access"));
                Ok(response(
                    200,
                    r#"{"href":"https://uploader1d.dst.yandex.net/upload-target/signed","method":"PUT","templated":false}"#,
                    None,
                ))
            } else if uri.contains("uploader1d") {
                assert!(auth.is_none());
                let mut bytes = Vec::new();
                input.unwrap().read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes, b"archive");
                Ok(response(201, "", None))
            } else if uri.contains("/resources/download?") {
                assert_eq!(auth.as_deref(), Some("OAuth fixture-access"));
                Ok(response(
                    200,
                    r#"{"href":"https://downloader.dst.yandex.ru/disk/signed","method":"GET","templated":false}"#,
                    None,
                ))
            } else if uri.contains("downloader.dst") {
                assert_eq!(auth.as_deref(), Some("OAuth fixture-access"));
                Ok(response(
                    302,
                    "",
                    Some("https://bucket.storage.yandex.net/object"),
                ))
            } else if uri.contains("bucket.storage") {
                assert!(auth.is_none());
                Ok(response(200, "archive", None))
            } else {
                panic!("unexpected route")
            }
        });
        let mut first_disk = disk("test-route-account", transport);
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(8),
            cancelled: &cancelled,
        };
        let key = ObjectKey::Index(Digest([1; 32]));
        assert_eq!(
            first_disk.put(key, 7, &mut &b"archive"[..], budget),
            Ok(Put::Created)
        );
        let mut out = Vec::new();
        assert_eq!(first_disk.get(key, 100, &mut out, budget), Ok(7));
        assert_eq!(out, b"archive");
        assert_eq!(calls.lock().unwrap().len(), 5);

        let transport: TestTransport = Arc::new(|request, _| {
            if request.uri().path().ends_with("/download") {
                Ok(response(
                    200,
                    r#"{"href":"https://downloader.dst.yandex.ru/disk/signed","method":"GET","templated":false}"#,
                    None,
                ))
            } else {
                Ok(response(302, "", Some("https://evil.invalid/steal")))
            }
        });
        let mut disk = disk("test-redirect-account", transport);
        assert_eq!(
            disk.get(key, 100, &mut Vec::new(), budget),
            Err(Error::InvalidProtocol)
        );
    }

    #[test]
    fn concurrent_unauthorized_sessions_fail_closed_without_refresh_storm() {
        let calls = Arc::new(AtomicUsize::new(0));
        let transport: TestTransport = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(response(401, "", None))
            })
        };
        let barrier = Arc::new(Barrier::new(3));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let transport = Arc::clone(&transport);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let mut disk = disk("test-auth-account", transport);
                    let cancelled = AtomicBool::new(false);
                    let budget = Budget {
                        deadline: Instant::now() + Duration::from_secs(3),
                        cancelled: &cancelled,
                    };
                    barrier.wait();
                    let key = ObjectKey::Index(Digest([2; 32]));
                    assert_eq!(disk.size(key, budget), Err(Error::AuthRequired));
                    assert_eq!(disk.size(key, budget), Err(Error::AuthRequired));
                })
            })
            .collect();
        barrier.wait();
        for handle in threads {
            handle.join().unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let good: TestTransport =
            Arc::new(|_, _| Ok(response(200, r#"{"type":"file","size":9}"#, None)));
        let mut other = disk("test-other-account", good);
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: &cancelled,
        };
        assert_eq!(other.size(ObjectKey::Index(Digest([2; 32])), budget), Ok(9));
        assert_ne!(other.id.account.as_str(), "test-auth-account");
    }

    #[test]
    fn parallel_account_limiter_shares_burst_and_retry_after() {
        let account = Component::new("test-limiter-account").unwrap();
        let shared = account_limiter(&account);
        assert!(Arc::ptr_eq(&shared, &account_limiter(&account)));
        assert!(!Arc::ptr_eq(
            &shared,
            &account_limiter(&Component::new("test-limiter-other").unwrap())
        ));
        let barrier = Arc::new(Barrier::new(4));
        let threads: Vec<_> = (0..3)
            .map(|_| {
                let limit = Arc::clone(&shared);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let cancelled = AtomicBool::new(false);
                    let budget = Budget {
                        deadline: Instant::now() + Duration::from_millis(200),
                        cancelled: &cancelled,
                    };
                    barrier.wait();
                    take_limit(&limit, budget)
                })
            })
            .collect();
        barrier.wait();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|v| v.is_ok()).count(), 2);
        shared.lock().unwrap().retry_after("30");
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_millis(100),
            cancelled: &cancelled,
        };
        assert_eq!(
            take_limit(&account_limiter(&account), budget),
            Err(Error::RateLimited)
        );
    }

    #[test]
    fn response_failures_are_typed_and_retry_after_reaches_peer_session() {
        let transport: TestTransport = Arc::new(|_, _| {
            Ok(Response::builder()
                .status(429)
                .header(header::RETRY_AFTER, "30")
                .body(Body::builder().data(""))
                .unwrap())
        });
        let mut first = disk("test-http-rate-account", Arc::clone(&transport));
        let mut peer = disk("test-http-rate-account", transport);
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: &cancelled,
        };
        let key = ObjectKey::Index(Digest([3; 32]));
        assert_eq!(first.size(key, budget), Err(Error::RateLimited));
        assert_eq!(peer.size(key, budget), Err(Error::RateLimited));

        for (status, error) in [
            (423, Error::Locked),
            (507, Error::Quota),
            (403, Error::HrefExpired),
        ] {
            let transport: TestTransport = Arc::new(move |request, _| {
                if request.uri().path().ends_with("/download") {
                    Ok(response(
                        200,
                        r#"{"href":"https://downloader.dst.yandex.ru/disk/signed","method":"GET","templated":false}"#,
                        None,
                    ))
                } else {
                    Ok(response(status, "", None))
                }
            });
            let mut disk = disk(&format!("test-failure-{status}"), transport);
            assert_eq!(disk.get(key, 100, &mut Vec::new(), budget), Err(error));
        }
        cancelled.store(true, Ordering::SeqCst);
        assert_eq!(first.size(key, budget), Err(Error::Cancelled));
    }

    #[test]
    fn expired_upload_href_reacquires_link_and_repeats_body_without_range() {
        let links = Arc::new(AtomicUsize::new(0));
        let uploads = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(AtomicUsize::new(0));
        let transport: TestTransport = {
            let links = Arc::clone(&links);
            let uploads = Arc::clone(&uploads);
            let received = Arc::clone(&received);
            Arc::new(move |request, input| {
                assert!(!request.headers().contains_key(header::RANGE));
                if request.uri().path().ends_with("/upload") {
                    let link = links.fetch_add(1, Ordering::SeqCst);
                    Ok(response(
                        200,
                        &format!(
                            r#"{{"href":"https://uploader1d.dst.yandex.net/upload-target/{link}","method":"PUT","templated":false}}"#
                        ),
                        None,
                    ))
                } else {
                    assert!(!request.headers().contains_key(header::AUTHORIZATION));
                    let attempt = uploads.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(request.uri().path(), format!("/upload-target/{attempt}"));
                    let source = input.unwrap();
                    let mut buffer = [0; 8192];
                    let mut count = 0;
                    loop {
                        let n = source.read(&mut buffer).unwrap();
                        if n == 0 {
                            break;
                        }
                        assert!(buffer[..n].iter().all(|byte| *byte == 42));
                        count += n;
                        if attempt == 0 {
                            break;
                        }
                    }
                    received.store(count, Ordering::SeqCst);
                    Ok(response(if attempt == 0 { 403 } else { 201 }, "", None))
                }
            })
        };
        let mut disk = disk("test-repeat-upload", transport);
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &cancelled,
        };
        let key = ObjectKey::Segment(Digest([5; 32]));
        let size = 200_000;
        assert_eq!(
            disk.put(key, size, &mut io::repeat(42), budget),
            Err(Error::HrefExpired)
        );
        assert_eq!(received.load(Ordering::SeqCst), 8192);
        assert_eq!(
            disk.put(key, size, &mut io::repeat(42), budget),
            Ok(Put::Created)
        );
        assert_eq!(received.load(Ordering::SeqCst), size as usize);
        assert_eq!(links.load(Ordering::SeqCst), 2);
        assert_eq!(uploads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn interrupted_download_reacquires_href_and_reads_bounded_body_from_start() {
        struct Interrupted(bool);
        impl Read for Interrupted {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                if self.0 {
                    return Err(io::Error::other("interrupted fixture"));
                }
                self.0 = true;
                let len = output.len().min(8192);
                output[..len].fill(42);
                Ok(len)
            }
        }
        #[derive(Default)]
        struct CountOutput {
            bytes: usize,
            max_chunk: usize,
        }
        impl Write for CountOutput {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                assert!(data.iter().all(|byte| *byte == 42));
                self.bytes += data.len();
                self.max_chunk = self.max_chunk.max(data.len());
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let links = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let transport: TestTransport = {
            let links = Arc::clone(&links);
            let reads = Arc::clone(&reads);
            Arc::new(move |request, _| {
                assert!(!request.headers().contains_key(header::RANGE));
                if request.uri().path().ends_with("/download") {
                    let link = links.fetch_add(1, Ordering::SeqCst);
                    Ok(response(
                        200,
                        &format!(
                            r#"{{"href":"https://downloader.dst.yandex.ru/disk/{link}","method":"GET","templated":false}}"#
                        ),
                        None,
                    ))
                } else {
                    let attempt = reads.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(request.uri().path(), format!("/disk/{attempt}"));
                    let body = if attempt == 0 {
                        Body::builder().reader(Interrupted(false))
                    } else {
                        Body::builder().reader(io::repeat(42).take(200_000))
                    };
                    Ok(Response::builder().status(200).body(body).unwrap())
                }
            })
        };
        let mut disk = disk("test-repeat-download", transport);
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &cancelled,
        };
        let key = ObjectKey::Segment(Digest([6; 32]));
        let mut partial = CountOutput::default();
        assert_eq!(
            disk.get(key, 200_000, &mut partial, budget),
            Err(Error::Transient)
        );
        assert_eq!(partial.bytes, 8192);
        let mut complete = CountOutput::default();
        assert_eq!(disk.get(key, 200_000, &mut complete, budget), Ok(200_000));
        assert_eq!(complete.bytes, 200_000);
        assert!(complete.max_chunk <= BUFFER_BYTES);
        assert_eq!(links.load(Ordering::SeqCst), 2);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn signed_transfer_urls_use_documented_families_methods_and_auth_policy() {
        let upload =
            fixed_url("https://uploader1d.dst.yandex.net:443/upload-target/signature").unwrap();
        assert!(Route::Upload.accepts("PUT", &upload));
        assert!(!Route::Upload.accepts("GET", &upload));
        assert!(!Route::Upload.oauth());
        let download =
            fixed_url("https://downloader.dst.yandex.ru/disk/object?signature=x").unwrap();
        assert!(Route::Download.accepts("GET", &download));
        assert!(Route::Download.oauth());
        let storage = fixed_url("https://bucket.storage.yandex.net/file").unwrap();
        assert!(Route::Storage.accepts("GET", &storage));
        assert!(!Route::Storage.oauth());
        for value in [
            "http://downloader.dst.yandex.ru/disk/object",
            "https://downloader.dst.yandex.ru:444/disk/object",
            "https://downloader.dst.yandex.ru.evil.invalid/disk/object",
            "https://user@downloader.dst.yandex.ru/disk/object",
            "https://downloader.dst.yandex.ru/disk/object#fragment",
            "https://other.dst.yandex.ru/disk/object",
        ] {
            assert!(!Route::Download.accepts("GET", &fixed_url(value).unwrap()));
        }
        assert!(!Route::Storage.accepts("GET", &download));
        assert!(!Route::Storage.accepts(
            "GET",
            &fixed_url("https://bucket.storage.yandex.net.evil.invalid/file").unwrap()
        ));
        assert!(!Route::Api.accepts("GET", &download));
        assert_eq!(agent().config().max_redirects(), 0);
    }

    #[test]
    fn limiter_applies_shared_burst_and_retry_after_to_transfer_and_api_budget() {
        let cancelled = AtomicBool::new(false);
        let budget = Budget {
            deadline: Instant::now() + Duration::from_millis(100),
            cancelled: &cancelled,
        };
        let limiter = Mutex::new(Limiter::new());
        take_limit(&limiter, budget).unwrap();
        take_limit(&limiter, budget).unwrap();
        assert_eq!(take_limit(&limiter, budget), Err(Error::Deadline));
        limiter.lock().unwrap().retry_after("30");
        assert_eq!(take_limit(&limiter, budget), Err(Error::RateLimited));
        assert_eq!(http_error(401, false), Error::AuthRequired);
        assert_eq!(http_error(403, true), Error::HrefExpired);
        assert_eq!(http_error(423, false), Error::Locked);
        assert_eq!(http_error(429, true), Error::RateLimited);
        assert_eq!(http_error(507, false), Error::Quota);
    }
}

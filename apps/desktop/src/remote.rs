//! Independent, single-scope loopback clients. Never constructs a local runtime.
use httparse::{EMPTY_HEADER, Response, Status};
use serde::Deserialize;
use std::{
    env, fmt,
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    str,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use terminal_application::{
    navigation::{Id, View, WORKSPACE},
    snapshot::Snapshot,
};
use terminal_protocol::MAX_RESPONSE;

const HEADER_LIMIT: usize = 8192;
const MAX_DELIVERY: usize = 4096;

/// No server-controlled text, endpoint or credentials in diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Endpoint,
    Token,
    UiConfig,
    Offline,
    Unauthorized,
    Unavailable,
    Http,
    Limit,
    Protocol,
    Cancelled,
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Endpoint => "TERMINAL_ENDPOINT: нужен http://127.0.0.1:<порт>",
            Self::Token => "TERMINAL_READ_TOKEN: нужны 32–128 печатных ASCII-символов без пробелов",
            Self::UiConfig => "Проверьте TERMINAL_UI_RUNTIME, TERMINAL_UI_CLIENT и отдельный TERMINAL_UI_CLIENT_TOKEN",
            Self::Offline => "Нет связи с демоном или истёк срок запроса",
            Self::Unauthorized => "Нет доступа к чтению",
            Self::Unavailable => "Снимок пока не опубликован",
            Self::Http => "Неподдерживаемый ответ HTTP",
            Self::Limit => "Ответ превышает лимит",
            Self::Protocol => "Снимок не прошёл проверку протокола",
            Self::Cancelled => "Чтение остановлено",
        })
    }
}
impl std::error::Error for Failure {}

#[derive(PartialEq, Eq)]
enum Flight {
    Idle,
    Active,
    Cancelled,
}

struct Transport {
    address: SocketAddr,
    token: String,
    flight: Mutex<Flight>,
    wake: Condvar,
}

enum Request<'a> {
    Snapshot,
    Wait(&'a str),
}

fn valid_token(token: &str) -> bool {
    (32..=128).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
}

pub struct Reader(Transport);

impl Reader {
    pub fn from_env() -> Result<Self, Failure> {
        Self::new(
            &env::var("TERMINAL_ENDPOINT").map_err(|_| Failure::Endpoint)?,
            env::var("TERMINAL_READ_TOKEN").map_err(|_| Failure::Token)?,
        )
    }

    pub fn new(endpoint: &str, token: String) -> Result<Self, Failure> {
        let port = endpoint
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| {
                s.parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0 && p.to_string() == s)
            })
            .ok_or(Failure::Endpoint)?;
        if !valid_token(&token) {
            return Err(Failure::Token);
        }
        Ok(Self(Transport::new(
            (Ipv4Addr::LOCALHOST, port).into(),
            token,
        )))
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn fetch(&self) -> Result<Publication, Failure> {
        self.0.exchange(Request::Snapshot, Publication::decode)
    }
}

/// Dropping the owner interrupts even a worker already blocked in `wait`.
pub struct UiClient(Arc<UiWaiter>);

pub struct UiWaiter {
    transport: Transport,
    runtime: Id,
    client: Id,
    body: String,
}

impl UiClient {
    pub fn from_env(reader: &Reader) -> Result<Option<Self>, Failure> {
        let [Some(runtime), Some(client), Some(token)] = [
            "TERMINAL_UI_RUNTIME",
            "TERMINAL_UI_CLIENT",
            "TERMINAL_UI_CLIENT_TOKEN",
        ]
        .map(env::var_os) else {
            return Ok(None);
        };
        Self::new(
            reader,
            runtime.into_string().map_err(|_| Failure::UiConfig)?,
            client.into_string().map_err(|_| Failure::UiConfig)?,
            token.into_string().map_err(|_| Failure::UiConfig)?,
        )
        .map(Some)
    }

    pub fn new(
        reader: &Reader,
        runtime: String,
        client: String,
        token: String,
    ) -> Result<Self, Failure> {
        if !valid_token(&token) || token == reader.0.token {
            return Err(Failure::UiConfig);
        }
        let runtime = Id::new(runtime).ok_or(Failure::UiConfig)?;
        let client = Id::new(client).ok_or(Failure::UiConfig)?;
        let body = serde_json::json!({
            "runtime": runtime.as_str(), "workspace": WORKSPACE, "client": client.as_str()
        })
        .to_string();
        Ok(Self(Arc::new(UiWaiter {
            transport: Transport::new(reader.0.address, token),
            runtime,
            client,
            body,
        })))
    }

    pub fn waiter(&self) -> Arc<UiWaiter> {
        self.0.clone()
    }
}

impl Drop for UiClient {
    fn drop(&mut self) {
        self.0.transport.cancel();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Idle,
    Busy,
    Open { view: View, request_id: Id },
}

pub const VIEWS: [View; 3] = [View::Summary, View::Indicators, View::Source];

pub fn view_name(view: View) -> &'static str {
    match view {
        View::Summary => "summary",
        View::Indicators => "indicators",
        View::Source => "source",
    }
}

impl UiWaiter {
    pub fn wait(&self) -> Result<Delivery, Failure> {
        self.transport
            .exchange(Request::Wait(&self.body), |bytes| self.decode(bytes))
    }

    fn decode(&self, bytes: &[u8]) -> Result<Delivery, Failure> {
        // Empty struct variants (not units) reject additional fields too.
        #[derive(Deserialize)]
        #[serde(tag = "status", rename_all = "UPPERCASE", deny_unknown_fields)]
        enum Reply {
            Idle {},
            Busy {},
            Open {
                runtime: String,
                workspace: String,
                client: String,
                view: String,
                request_id: String,
            },
        }
        match serde_json::from_slice(bytes).map_err(|_| Failure::Protocol)? {
            Reply::Idle {} => Ok(Delivery::Idle),
            Reply::Busy {} => Ok(Delivery::Busy),
            Reply::Open {
                runtime,
                workspace,
                client,
                view,
                request_id,
            } if runtime == self.runtime.as_str()
                && workspace == WORKSPACE
                && client == self.client.as_str()
                && !request_id.contains(&self.transport.token) =>
            {
                Ok(Delivery::Open {
                    view: VIEWS
                        .into_iter()
                        .find(|&v| view_name(v) == view)
                        .ok_or(Failure::Protocol)?,
                    request_id: Id::new(request_id).ok_or(Failure::Protocol)?,
                })
            }
            _ => Err(Failure::Protocol),
        }
    }
}

impl Transport {
    fn new(address: SocketAddr, token: String) -> Self {
        Self {
            address,
            token,
            flight: Mutex::new(Flight::Idle),
            wake: Condvar::new(),
        }
    }

    fn cancel(&self) {
        *self.flight.lock().unwrap() = Flight::Cancelled;
        self.wake.notify_one();
    }

    /// Run on a worker. Numeric IPv4 only: no DNS, proxies, redirects or ambient credentials.
    fn exchange<T>(
        &self,
        request: Request<'_>,
        decode: impl FnOnce(&[u8]) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        {
            let mut flight = self.flight.lock().unwrap();
            if *flight != Flight::Idle {
                return Err(Failure::Cancelled);
            }
            *flight = Flight::Active;
        }
        let (route, tail, seconds, limit) = match request {
            Request::Snapshot => ("GET /v1/snapshot", "\r\n".into(), 2, MAX_RESPONSE),
            Request::Wait(body) => (
                "POST /v1/ui/wait",
                format!(
                    "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                ),
                3,
                MAX_DELIVERY,
            ),
        };
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let request = format!(
            "{route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: close\r\n{tail}",
            self.address, self.token
        );
        let result = self.request(request.as_bytes(), deadline, limit, decode);
        let mut flight = self.flight.lock().unwrap();
        if *flight == Flight::Cancelled {
            Err(Failure::Cancelled)
        } else {
            *flight = Flight::Idle;
            result
        }
    }

    fn request<T>(
        &self,
        request: &[u8],
        deadline: Instant,
        limit: usize,
        decode: impl FnOnce(&[u8]) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut socket = TcpStream::connect_timeout(&self.address, Duration::from_millis(500))
            .map_err(|_| Failure::Offline)?;
        if *self.flight.lock().unwrap() == Flight::Cancelled {
            return Err(Failure::Cancelled);
        }
        socket
            .set_write_timeout(Some(Duration::from_millis(500)))
            .map_err(|_| Failure::Offline)?;
        socket.write_all(request).map_err(|_| Failure::Offline)?;
        // Winsock shutdown does not reliably interrupt an outstanding recv.
        // Wait on a cancellable condition instead of blocking inside recv.
        socket.set_nonblocking(true).map_err(|_| Failure::Offline)?;
        let mut bytes = Vec::with_capacity(4096);
        let mut buf = [0; 4096];
        let mut frame = None;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Failure::Offline)?;
            let n = match socket.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    let (flight, _) = self
                        .wake
                        .wait_timeout_while(
                            self.flight.lock().unwrap(),
                            remaining.min(Duration::from_millis(20)),
                            |state| *state == Flight::Active,
                        )
                        .unwrap();
                    if *flight == Flight::Cancelled {
                        return Err(Failure::Cancelled);
                    }
                    continue;
                }
                Err(_) => return Err(Failure::Offline),
            };
            if n == 0 || Instant::now() >= deadline {
                return Err(Failure::Offline);
            }
            let search = bytes.len().saturating_sub(3);
            if bytes.len() + n > HEADER_LIMIT + limit {
                return Err(Failure::Limit);
            }
            bytes.extend_from_slice(&buf[..n]);
            if frame.is_none()
                && let Some(i) = bytes[search..].windows(4).position(|s| s == b"\r\n\r\n")
            {
                let start = i + search + 4;
                if start > HEADER_LIMIT {
                    return Err(Failure::Limit);
                }
                frame = Some((start, content_length(&bytes[..start], limit)?));
            } else if frame.is_none() && bytes.len() >= HEADER_LIMIT {
                return Err(Failure::Limit);
            }
            if let Some((start, length)) = frame {
                if bytes.len() > start + length {
                    return Err(Failure::Http);
                }
                if bytes.len() == start + length {
                    return decode(&bytes[start..]);
                }
            }
        }
    }
}

/// The daemon sends a single Hyper `Full` response with an exact Content-Length.
/// Reject alternate framing, encodings and all non-200 responses.
fn content_length(headers: &[u8], limit: usize) -> Result<usize, Failure> {
    let text = str::from_utf8(headers).map_err(|_| Failure::Http)?;
    if !text.starts_with("HTTP/1.") || text.split("\r\n").any(|line| line.contains(['\r', '\n'])) {
        return Err(Failure::Http);
    }
    // Even the shortest valid header occupies four bytes including CRLF.
    let mut fields = [EMPTY_HEADER; HEADER_LIMIT / 4];
    let mut response = Response::new(&mut fields);
    if response.parse(headers).map_err(|_| Failure::Http)? != Status::Complete(headers.len()) {
        return Err(Failure::Http);
    }
    match response.code {
        Some(200) => {}
        Some(401 | 403) => return Err(Failure::Unauthorized),
        Some(503) => return Err(Failure::Unavailable),
        _ => return Err(Failure::Http),
    }
    let mut length = None;
    let mut json = false;
    for field in response.headers {
        let value = str::from_utf8(field.value)
            .map_err(|_| Failure::Http)?
            .trim();
        if field.name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Failure::Http);
            }
            let n = value.parse::<usize>().map_err(|_| Failure::Http)?;
            if n > limit {
                return Err(Failure::Limit);
            }
            length = Some(n);
        } else if field.name.eq_ignore_ascii_case("content-type") {
            let media = value.split(';').next().unwrap().trim();
            if json || !media.eq_ignore_ascii_case("application/json") {
                return Err(Failure::Http);
            }
            json = true;
        } else if field.name.eq_ignore_ascii_case("transfer-encoding")
            || field.name.eq_ignore_ascii_case("content-encoding")
        {
            return Err(Failure::Http);
        }
    }
    length.filter(|_| json).ok_or(Failure::Http)
}

pub struct Publication {
    pub id: String,
    pub snapshot: Snapshot,
    pub received: Instant,
}

impl Publication {
    pub fn decode(bytes: &[u8]) -> Result<Self, Failure> {
        // The protocol checks the supplied ID against the typed binding and cursor.
        // Keep the exact wire string, without duplicating its construction in Desktop.
        #[derive(Deserialize)]
        struct Identity {
            snapshot_id: String,
        }
        let snapshot = terminal_protocol::decode(bytes).map_err(|_| Failure::Protocol)?;
        let id = serde_json::from_slice::<Identity>(bytes)
            .map_err(|_| Failure::Protocol)?
            .snapshot_id;
        Ok(Self {
            id,
            snapshot,
            received: Instant::now(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resync {
    Reconnected,
    Binding,
    Revision,
    Sequence,
}

#[derive(Default)]
pub struct Monitor {
    pub last: Option<Publication>,
    pub error: Option<Failure>,
    pub resync: Option<Resync>,
}

impl Monitor {
    /// Every successful response is a full replacement, never a partial diff.
    pub fn accept(&mut self, response: Result<Publication, Failure>) {
        let next = match response {
            Err(error) => {
                self.error = Some(error);
                return;
            }
            Ok(next) => next,
        };
        if let Some(previous) = &self.last {
            let (a, b) = (&previous.snapshot, &next.snapshot);
            if previous.id == next.id && a != b {
                self.error = Some(Failure::Protocol);
                return;
            }
            self.resync = if a.binding != b.binding {
                Some(Resync::Binding)
            } else if a.config_revision != b.config_revision {
                Some(Resync::Revision)
            } else if a.seq != b.seq && a.seq.checked_add(1) != Some(b.seq) {
                Some(Resync::Sequence)
            } else if self.error.is_some() {
                Some(Resync::Reconnected)
            } else {
                self.resync
            };
        }
        self.error = None;
        self.last = Some(next);
    }
}

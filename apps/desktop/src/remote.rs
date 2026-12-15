//! Single-scope, full-snapshot loopback reader. Never constructs a local runtime.
use serde::Deserialize;
use std::{
    env, fmt,
    io::{Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    sync::Mutex,
    time::{Duration, Instant},
};
use terminal_application::snapshot::Snapshot;
use terminal_protocol::MAX_RESPONSE;

const HEADER_LIMIT: usize = 8192;
const DEADLINE: Duration = Duration::from_secs(2);

/// No server-controlled text, endpoint or credentials in diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Endpoint,
    Token,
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

#[derive(Default)]
struct Flight {
    cancelled: bool,
    socket: Option<TcpStream>,
}

pub struct Reader {
    address: SocketAddr,
    token: String,
    flight: Mutex<Flight>,
}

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
        if !(32..=128).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Failure::Token);
        }
        Ok(Self {
            address: (Ipv4Addr::LOCALHOST, port).into(),
            token,
            flight: Mutex::default(),
        })
    }

    pub fn cancel(&self) {
        let mut flight = self.flight.lock().unwrap();
        flight.cancelled = true;
        if let Some(socket) = flight.socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// Run on a worker. Numeric IPv4 only: no DNS, proxies, redirects or ambient credentials.
    pub fn fetch(&self) -> Result<Publication, Failure> {
        if self.flight.lock().unwrap().cancelled {
            return Err(Failure::Cancelled);
        }
        let deadline = Instant::now() + DEADLINE;
        let mut socket = TcpStream::connect_timeout(&self.address, Duration::from_millis(500))
            .map_err(|_| Failure::Offline)?;
        {
            let mut flight = self.flight.lock().unwrap();
            if flight.cancelled || flight.socket.is_some() {
                return Err(Failure::Cancelled);
            }
            flight.socket = Some(socket.try_clone().map_err(|_| Failure::Offline)?);
        }
        let result = self.request(&mut socket, deadline);
        let mut flight = self.flight.lock().unwrap();
        flight.socket.take();
        if flight.cancelled {
            Err(Failure::Cancelled)
        } else {
            result
        }
    }

    fn request(&self, socket: &mut TcpStream, deadline: Instant) -> Result<Publication, Failure> {
        let request = format!(
            "GET /v1/snapshot HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
            self.address, self.token
        );
        socket
            .set_write_timeout(Some(Duration::from_millis(500)))
            .map_err(|_| Failure::Offline)?;
        socket
            .write_all(request.as_bytes())
            .map_err(|_| Failure::Offline)?;
        let mut bytes = Vec::with_capacity(4096);
        let mut buf = [0; 4096];
        let mut frame = None;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Failure::Offline)?;
            socket
                .set_read_timeout(Some(remaining))
                .map_err(|_| Failure::Offline)?;
            let n = socket.read(&mut buf).map_err(|_| Failure::Offline)?;
            if n == 0 {
                return Err(Failure::Offline);
            }
            let search = bytes.len().saturating_sub(3);
            if bytes.len() + n > HEADER_LIMIT + MAX_RESPONSE {
                return Err(Failure::Limit);
            }
            bytes.extend_from_slice(&buf[..n]);
            if frame.is_none() {
                if let Some(i) = bytes[search..].windows(4).position(|s| s == b"\r\n\r\n") {
                    let start = i + search + 4;
                    if start > HEADER_LIMIT {
                        return Err(Failure::Limit);
                    }
                    frame = Some((start, content_length(&bytes[..start - 4])?));
                } else if bytes.len() >= HEADER_LIMIT {
                    return Err(Failure::Limit);
                }
            }
            if let Some((start, length)) = frame {
                if bytes.len() > start + length {
                    return Err(Failure::Http);
                }
                if bytes.len() == start + length {
                    return Publication::decode(&bytes[start..]);
                }
            }
        }
    }
}

/// The daemon sends a single Hyper `Full` response with an exact Content-Length.
/// Reject alternate framing, encodings and all non-200 responses.
fn content_length(headers: &[u8]) -> Result<usize, Failure> {
    let mut lines = std::str::from_utf8(headers)
        .map_err(|_| Failure::Http)?
        .split("\r\n");
    let mut status = lines.next().ok_or(Failure::Http)?.split(' ');
    if !matches!(status.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(Failure::Http);
    }
    match status.next() {
        Some("200") => {}
        Some("401" | "403") => return Err(Failure::Unauthorized),
        Some("503") => return Err(Failure::Unavailable),
        _ => return Err(Failure::Http),
    }
    let mut length = None;
    let mut json = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Failure::Http)?;
        if name.is_empty() || name.bytes().any(|b| !b.is_ascii_graphic()) {
            return Err(Failure::Http);
        }
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => {
                if length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Failure::Http);
                }
                let n = value.parse::<usize>().map_err(|_| Failure::Http)?;
                if n > MAX_RESPONSE {
                    return Err(Failure::Limit);
                }
                length = Some(n);
            }
            "content-type" => {
                if json
                    || !value
                        .split(';')
                        .next()
                        .unwrap()
                        .trim()
                        .eq_ignore_ascii_case("application/json")
                {
                    return Err(Failure::Http);
                }
                json = true;
            }
            "transfer-encoding" | "content-encoding" => return Err(Failure::Http),
            _ => {}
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

//! Read-only, single-scope loopback adapter. Closing a connection never stops the engine.
mod navigation;
use http_body_util::{BodyExt, Full};
use hyper::{
    body::Bytes, header, server::conn::http1, service::service_fn, Method, Request, Response,
    StatusCode,
};
use hyper_util::rt::TokioIo;
pub use navigation::UiRoute;
use std::{convert::Infallible, io, net::Ipv4Addr, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use terminal_application::{
    journal::OutboxMessage,
    snapshot::{AnalysisQueries, Snapshot},
};
use tokio::{
    net::TcpListener,
    sync::{watch, Semaphore},
    time::timeout,
};

const MAX_CONNECTIONS: usize = 16;
const DEADLINE: Duration = Duration::from_secs(5);

/// A bounded, validated alert publication, or a marker for an invalid page.
pub struct AlertPage {
    encoded: Option<(Box<str>, Bytes)>,
}

impl AlertPage {
    pub fn new(snapshot: &Snapshot, pending: &[OutboxMessage]) -> Self {
        let encoded = terminal_protocol::alerts::encode(snapshot, pending)
            .ok()
            .map(|bytes| {
                (
                    snapshot.id().into_boxed_str(),
                    Bytes::from(bytes.into_boxed_slice()),
                )
            });
        Self { encoded }
    }
}

pub struct ReadApi {
    token: Vec<u8>,
    reader: Box<dyn AnalysisQueries + Send + Sync>,
    alerts: Option<watch::Receiver<AlertPage>>,
    ui: Option<UiRoute>,
}

impl ReadApi {
    pub fn new(
        token: String,
        reader: impl AnalysisQueries + Send + Sync + 'static,
    ) -> io::Result<Self> {
        if !(32..=128).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "TERMINAL_READ_TOKEN must contain 32..128 printable, non-space ASCII bytes",
            ));
        }
        Ok(Self {
            token: token.into_bytes(),
            reader: Box::new(reader),
            alerts: None,
            ui: None,
        })
    }

    /// Only the owner touches the journal. HTTP readers see a bounded, replaceable page.
    pub fn with_alerts(mut self, alerts: watch::Receiver<AlertPage>) -> Self {
        self.alerts = Some(alerts);
        self
    }

    pub fn with_ui(mut self, ui: UiRoute) -> Self {
        self.ui = Some(ui);
        self
    }

    async fn dispatch(&self, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
        let Some(ui) = &self.ui else {
            return self.response(&request);
        };
        if !request.uri().path().starts_with("/v1/ui/") {
            return self.response(&request);
        }
        let error = |status| {
            Response::builder()
                .status(status)
                .header(header::CACHE_CONTROL, "no-store")
                .body(Full::new(Bytes::new()))
                .expect("static response")
        };
        let mut headers = request.headers().get_all(header::AUTHORIZATION).iter();
        let token = headers
            .next()
            .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "));
        let credential = token.and_then(|t| ui.authenticate(t));
        if headers.next().is_some() || credential.is_none() {
            return error(StatusCode::UNAUTHORIZED);
        }
        let path = request.uri().path();
        if request.method() != Method::POST
            || request.uri().query().is_some()
            || !matches!(path, "/v1/ui/wait" | "/v1/ui/open")
        {
            return error(StatusCode::NOT_FOUND);
        }
        if !matches!(
            (path, credential.as_ref()),
            ("/v1/ui/wait", Some(navigation::Credential::Client(_)))
                | ("/v1/ui/open", Some(navigation::Credential::Sender))
        ) {
            return error(StatusCode::UNAUTHORIZED);
        }
        if request
            .headers()
            .get_all(header::CONTENT_TYPE)
            .iter()
            .count()
            != 1
            || request
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                != Some("application/json")
        {
            return error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let mut encodings = request.headers().get_all(header::CONTENT_ENCODING).iter();
        if encodings.next().is_some_and(|value| {
            !value
                .to_str()
                .is_ok_and(|value| value.trim().eq_ignore_ascii_case("identity"))
        }) || encodings.next().is_some()
        {
            return error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let is_wait = path == "/v1/ui/wait";
        let mut body = request.into_body();
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                return error(StatusCode::BAD_REQUEST);
            };
            if let Some(data) = frame.data_ref() {
                if data.len() > terminal_protocol::navigation::MAX_REQUEST - bytes.len() {
                    return error(StatusCode::PAYLOAD_TOO_LARGE);
                }
                bytes.extend_from_slice(data);
            } else {
                return error(StatusCode::BAD_REQUEST);
            }
        }
        let output = if is_wait {
            let Some(wait) = terminal_protocol::navigation::wait(&bytes) else {
                return error(StatusCode::BAD_REQUEST);
            };
            let Some(navigation::Credential::Client(client)) = credential else {
                unreachable!()
            };
            match ui.wait(wait, &client).await {
                Some(result) => result,
                None => return error(StatusCode::UNAUTHORIZED),
            }
        } else {
            let Some(command) = terminal_protocol::navigation::open(&bytes) else {
                return error(StatusCode::BAD_REQUEST);
            };
            ui.open(command)
        };
        Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Full::new(Bytes::from(output)))
            .expect("static response")
    }

    fn response<B>(&self, request: &Request<B>) -> Response<Full<Bytes>> {
        let error = |code: StatusCode| {
            Response::builder()
                .status(code)
                .header(header::CACHE_CONTROL, "no-store")
                .body(Full::new(Bytes::new()))
                .expect("static response")
        };
        let mut credentials = request.headers().get_all(header::AUTHORIZATION).iter();
        let token = credentials
            .next()
            .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "));
        if credentials.next().is_some() || !token.is_some_and(|t| bool::from(self.token.ct_eq(t))) {
            return error(StatusCode::UNAUTHORIZED);
        }
        if request.method() != Method::GET || request.uri().query().is_some() {
            return error(StatusCode::NOT_FOUND);
        }
        let alerts = match (request.uri().path(), &self.alerts) {
            ("/v1/snapshot", _) => None,
            ("/v1/alerts", Some(page)) => Some(page),
            _ => return error(StatusCode::NOT_FOUND),
        };
        let Some(s) = self.reader.snapshot() else {
            return error(StatusCode::SERVICE_UNAVAILABLE);
        };
        let mut response = Response::builder();
        let body = match alerts {
            Some(page) => {
                let page = page.borrow();
                match &page.encoded {
                    Some((id, bytes)) if **id == s.id() => bytes.clone(),
                    _ => return error(StatusCode::INTERNAL_SERVER_ERROR),
                }
            }
            None => {
                if self.alerts.is_some() {
                    response = response.header(header::LINK, "</v1/alerts>; rel=\"alerts\"");
                }
                let Ok(bytes) = terminal_protocol::encode(&s) else {
                    return error(StatusCode::INTERNAL_SERVER_ERROR);
                };
                Bytes::from(bytes)
            }
        };
        response
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Full::new(body))
            .expect("static response")
    }

    pub async fn serve(self, port: u16) -> io::Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        eprintln!("Terminal read endpoint: http://{}", listener.local_addr()?);
        self.serve_on(listener).await
    }

    async fn serve_on(self, listener: TcpListener) -> io::Result<()> {
        let api = Arc::new(self);
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let permit = slots
                .clone()
                .acquire_owned()
                .await
                .expect("server owns semaphore");
            let (socket, _) = listener.accept().await?;
            let reader = api.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let service = service_fn(move |request| {
                    let reader = reader.clone();
                    async move { Ok::<_, Infallible>(reader.dispatch(request).await) }
                });
                let connection = http1::Builder::new()
                    .keep_alive(false)
                    .max_buf_size(16384)
                    .serve_connection(TokioIo::new(socket), service);
                // Disconnected, malformed and idle peers only lose this connection.
                let _ = timeout(DEADLINE, connection).await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        sync::mpsc,
        thread,
    };
    use terminal_application::snapshot::{Binding, Quality};

    fn snapshot(seq: u64) -> Snapshot {
        Snapshot {
            binding: Binding {
                namespace: "demo".into(),
                instance: "main".into(),
                instrument: "SBER".into(),
                series: "MOEX:TQBR:raw".into(),
                timeframe: "d1".into(),
            },
            seq,
            config_revision: 1,
            as_of: "2024-02-29".into(),
            available_at: 0,
            quality: Quality::Historical,
            close: 1_000_000,
            ema: vec![(21, None)],
            atr: None,
            rsi: None,
        }
    }

    fn message(cursor: u64) -> OutboxMessage {
        OutboxMessage {
            id: format!("alert:{cursor}"),
            payload: format!(
                r#"{{"version":1,"cursor":"{cursor}","instrument":"SBER","date":"2024-02-29","kind":"EMA21_UP","detected_at":"0"}}"#
            )
            .into_bytes(),
        }
    }

    struct NoSnapshot;
    impl AnalysisQueries for NoSnapshot {
        fn snapshot(&self) -> Option<Arc<Snapshot>> {
            None
        }
    }

    #[test]
    fn authenticate_before_dispatch_and_reject_api_drift() {
        assert!(ReadApi::new(String::new(), NoSnapshot).is_err());
        let token = "x".repeat(32);
        let api = ReadApi::new(token.clone(), NoSnapshot).unwrap();
        let check = |path: &str, headers: usize| {
            let mut builder = Request::get(path);
            for _ in 0..headers {
                builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            api.response(&builder.body(()).unwrap()).status()
        };
        assert_eq!(check("/v1/snapshot", 0), 401);
        assert_eq!(check("/v1/snapshot", 2), 401);
        assert_eq!(check("/v2/snapshot", 1), 404);
        assert_eq!(check("/v1/snapshot?instance=someone", 1), 404);
        assert_eq!(check("/v1/snapshot", 1), 503);
        assert_eq!(check("/v1/alerts", 0), 401);
        assert_eq!(check("/v1/alerts", 1), 404);
        let (_tx, rx) = watch::channel(AlertPage::new(&snapshot(1), &[]));
        let api = api.with_alerts(rx);
        for (request, expected) in [
            (Request::get("/v1/alerts"), 503),
            (Request::post("/v1/alerts"), 404),
            (Request::get("/v1/alerts?namespace=other"), 404),
        ] {
            let request = request
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(())
                .unwrap();
            assert_eq!(api.response(&request).status(), expected);
        }
    }

    #[test]
    fn alert_page_retains_only_tight_encoded_bytes() {
        let s = snapshot(1);
        let mut pending = Vec::with_capacity(4096);
        let mut item = message(1);
        item.id.reserve(16_384);
        item.payload.reserve(65_536);
        pending.push(item);
        let page = AlertPage::new(&s, &pending);
        drop(pending);
        let (id, bytes) = page.encoded.unwrap();
        assert_eq!(&*id, s.id());
        assert!(bytes.len() <= terminal_protocol::MAX_RESPONSE);
        let bytes = bytes.try_into_mut().expect("only this page owns the bytes");
        assert_eq!(bytes.capacity(), bytes.len());
        assert_eq!(
            terminal_protocol::alerts::decode(&bytes, &s)
                .unwrap()
                .alerts
                .len(),
            1
        );
    }

    #[test]
    fn alert_pages_fail_closed_and_replace_for_current_snapshot() {
        struct Reader(Arc<std::sync::RwLock<Arc<Snapshot>>>);
        impl AnalysisQueries for Reader {
            fn snapshot(&self) -> Option<Arc<Snapshot>> {
                Some(self.0.read().unwrap().clone())
            }
        }

        let s = snapshot(20);
        let current = Arc::new(std::sync::RwLock::new(Arc::new(s.clone())));
        let (tx, rx) = watch::channel(AlertPage::new(&s, &[]));
        let api = ReadApi::new("x".repeat(32), Reader(current.clone()))
            .unwrap()
            .with_alerts(rx);
        let request = Request::get("/v1/alerts")
            .header(header::AUTHORIZATION, format!("Bearer {}", "x".repeat(32)))
            .body(())
            .unwrap();
        let response = || api.response(&request);
        assert_eq!(response().status(), 200);

        let mut oversized = message(1);
        oversized
            .payload
            .resize(terminal_protocol::MAX_RESPONSE + 1, b' ');
        let invalid = OutboxMessage {
            id: "invalid".into(),
            payload: b"not json".to_vec(),
        };
        let mut old = message(1);
        old.payload = String::from_utf8(old.payload)
            .unwrap()
            .replace(r#""version":1"#, r#""version":2"#)
            .into_bytes();
        for bad in [oversized, invalid, old] {
            let page = AlertPage::new(&s, &[bad]);
            assert!(page.encoded.is_none());
            tx.send_replace(page);
            assert_eq!(response().status(), 500);
        }
        let too_many: Vec<_> = (1..=terminal_protocol::alerts::LIMIT as u64 + 2)
            .map(message)
            .collect();
        tx.send_replace(AlertPage::new(&s, &too_many));
        assert_eq!(response().status(), 500);

        let mut bad_tail: Vec<_> = (1..=terminal_protocol::alerts::LIMIT as u64 + 1)
            .map(message)
            .collect();
        bad_tail.last_mut().unwrap().payload = b"invalid lookahead".to_vec();
        tx.send_replace(AlertPage::new(&s, &bad_tail));
        assert_eq!(response().status(), 500);

        tx.send_replace(AlertPage::new(&s, &[message(1)]));
        assert_eq!(response().status(), 200);
        for different in [
            {
                let mut other = s.clone();
                other.binding.series.push('2');
                other
            },
            {
                let mut other = s.clone();
                other.config_revision += 1;
                other
            },
        ] {
            *current.write().unwrap() = Arc::new(different);
            assert_eq!(response().status(), 500);
        }
        let next = snapshot(21);
        *current.write().unwrap() = Arc::new(next.clone());
        assert_eq!(response().status(), 500);
        let pending: Vec<_> = (1..=terminal_protocol::alerts::LIMIT as u64 + 1)
            .map(message)
            .collect();
        tx.send_replace(AlertPage::new(&next, &pending));
        let result = response();
        assert_eq!(result.status(), 200);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let body =
            runtime.block_on(async { result.into_body().collect().await.unwrap().to_bytes() });
        let decoded = terminal_protocol::alerts::decode(&body, &next).unwrap();
        assert!(decoded.more);
        assert_eq!(decoded.alerts.len(), terminal_protocol::alerts::LIMIT);
        assert!(terminal_protocol::alerts::decode(&body, &s).is_err());
    }

    #[test]
    fn http_connections_reuse_owner_runtime_and_thread() {
        struct Probe(mpsc::Sender<(tokio::runtime::Id, thread::ThreadId)>);

        impl AnalysisQueries for Probe {
            fn snapshot(&self) -> Option<Arc<Snapshot>> {
                self.0
                    .send((
                        tokio::runtime::Handle::current().id(),
                        thread::current().id(),
                    ))
                    .expect("test receives observations");
                None
            }
        }

        fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
            let socket = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
            socket.set_read_timeout(Some(Duration::from_secs(2)))?;
            socket.set_write_timeout(Some(Duration::from_secs(2)))?;
            Ok(socket)
        }

        fn request(addr: SocketAddr, authorization: &str, expected: &str) -> io::Result<()> {
            let mut socket = connect(addr)?;
            write!(
                socket,
                "GET /v1/snapshot HTTP/1.1\r\nHost: localhost\r\n{authorization}Connection: close\r\n\r\n"
            )?;
            let mut response = Vec::new();
            socket.take(16_384).read_to_end(&mut response)?;
            if !response.starts_with(expected.as_bytes()) {
                return Err(io::Error::other(format!(
                    "unexpected HTTP response: {}",
                    String::from_utf8_lossy(&response)
                )));
            }
            Ok(())
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let owner = (
                tokio::runtime::Handle::current().id(),
                thread::current().id(),
            );
            let (observations, received) = mpsc::channel();
            let token = "x".repeat(32);
            let api = ReadApi::new(token.clone(), Probe(observations)).unwrap();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(api.serve_on(listener));
            let (done, completion) = tokio::sync::oneshot::channel();
            let client = thread::spawn(move || {
                let result = (|| {
                    let authorization = format!("Authorization: Bearer {token}\r\n");
                    for _ in 0..4 {
                        request(addr, &authorization, "HTTP/1.1 503 ")?;
                    }
                    let mut dropped = connect(addr)?;
                    dropped.write_all(b"GET /v1/snapshot HTTP/1.1\r\n")?;
                    drop(dropped);
                    request(addr, "", "HTTP/1.1 401 ")?;
                    for _ in 0..4 {
                        request(addr, &authorization, "HTTP/1.1 503 ")?;
                    }
                    Ok::<_, io::Error>(())
                })();
                let _ = done.send(result);
            });
            timeout(Duration::from_secs(20), completion)
                .await
                .expect("client deadline")
                .expect("client thread completed")
                .expect("HTTP exchange");
            client.join().expect("client thread");
            server.abort();
            let observations: Vec<_> = received.try_iter().collect();
            assert_eq!(observations.len(), 8);
            assert!(observations.iter().all(|observation| *observation == owner));
        });
    }
}

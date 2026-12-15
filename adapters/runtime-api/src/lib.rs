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
use terminal_application::{journal::OutboxMessage, snapshot::AnalysisQueries};
use tokio::{
    net::TcpListener,
    sync::{watch, Semaphore},
    time::timeout,
};

const MAX_CONNECTIONS: usize = 16;
const DEADLINE: Duration = Duration::from_secs(5);

pub struct ReadApi {
    token: Vec<u8>,
    reader: Box<dyn AnalysisQueries + Send + Sync>,
    alerts: Option<watch::Receiver<Vec<OutboxMessage>>>,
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
    pub fn with_alerts(mut self, alerts: watch::Receiver<Vec<OutboxMessage>>) -> Self {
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
        let encoded = match alerts {
            Some(page) => terminal_protocol::alerts::encode(&s, &page.borrow()),
            None => {
                if self.alerts.is_some() {
                    response = response.header(header::LINK, "</v1/alerts>; rel=\"alerts\"");
                }
                terminal_protocol::encode(&s)
            }
        };
        let Ok(body) = encoded else {
            return error(StatusCode::INTERNAL_SERVER_ERROR);
        };
        response
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Full::new(Bytes::from(body)))
            .expect("static response")
    }

    pub async fn serve(self, port: u16) -> io::Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        eprintln!("Terminal read endpoint: http://{}", listener.local_addr()?);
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
    use terminal_application::snapshot::Snapshot;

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
        let (_tx, rx) = watch::channel(Vec::new());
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
}

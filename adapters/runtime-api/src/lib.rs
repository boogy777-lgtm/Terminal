//! Read-only, single-scope loopback adapter. Closing a connection never stops the engine.
use http_body_util::Full;
use hyper::{
    body::Bytes, header, server::conn::http1, service::service_fn, Method, Request, Response,
    StatusCode,
};
use hyper_util::rt::TokioIo;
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
        })
    }

    /// Only the owner touches the journal. HTTP readers see a bounded, replaceable page.
    pub fn with_alerts(mut self, alerts: watch::Receiver<Vec<OutboxMessage>>) -> Self {
        self.alerts = Some(alerts);
        self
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
                    std::future::ready(Ok::<_, Infallible>(reader.response(&request)))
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

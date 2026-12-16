use crate::malformed;
use chrono::{Datelike, NaiveDate};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use terminal_data::provider::{ProviderError, ReadResponse};
use terminal_domain::positioning::Family;
use ureq::{
    http::{header, Uri},
    tls::{Certificate, RootCerts, TlsConfig, TlsProvider},
    Agent,
};

const ROOT: &[u8] = include_bytes!("../../../../app/src/main/res/raw/russian_trusted_root_ca.pem");
pub(super) const HOST: &str = "iss.moex.com";
const FUTOI_PATH: &str = "/iss/analyticalproducts/futoi/securities/";
const MAX_PAGE_BYTES: u64 = 1_048_576;
const REQUEST_TIME: Duration = Duration::from_secs(10);
const FETCH_TIME: Duration = Duration::from_secs(35);

/// Public, credential-free access to MOEX ISS.
///
/// One agent and deadline are shared by all requests in a bounded load.
/// Create a new instance for each independent load.
pub struct PublicIss {
    agent: Agent,
    deadline: Instant,
}

impl PublicIss {
    pub fn new() -> Result<Self, ureq::Error> {
        let cert = Certificate::from_pem(ROOT)?;
        let config = Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .max_redirects_will_error(true)
            .proxy(None)
            .http_status_as_error(false)
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::Rustls)
                    .root_certs(RootCerts::new_with_certs(&[cert]))
                    .disable_verification(false)
                    .build(),
            )
            .build();
        Ok(Self {
            agent: config.into(),
            deadline: Instant::now() + FETCH_TIME,
        })
    }

    /// Fetch either an inclusive date range or the latest observation.
    /// The caller is responsible for interpreting HTTP status and response body.
    pub fn futoi(
        &self,
        family: &Family,
        range: Option<(NaiveDate, NaiveDate)>,
    ) -> Result<ReadResponse, ProviderError> {
        let uri = futoi_uri(family.as_str(), range)?;
        self.get_uri(uri)
    }
}

fn futoi_uri(ticker: &str, range: Option<(NaiveDate, NaiveDate)>) -> Result<Uri, ProviderError> {
    let bytes = ticker.as_bytes();
    if !(1..=32).contains(&bytes.len())
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(ProviderError::InvalidRequest("invalid FUTOI family".into()));
    }
    let query = match range {
        Some((from, till)) => {
            if from > till
                || !(1..=9999).contains(&from.year())
                || !(1..=9999).contains(&till.year())
            {
                return Err(ProviderError::InvalidRequest(
                    "invalid inclusive FUTOI date range".into(),
                ));
            }
            format!("from={from}&till={till}")
        }
        None => "latest=1".to_owned(),
    };
    Uri::builder()
        .scheme("https")
        .authority(HOST)
        .path_and_query(format!("{FUTOI_PATH}{ticker}.json?{query}"))
        .build()
        .map_err(|_| ProviderError::InvalidRequest("invalid FUTOI URL".into()))
}

fn exchange_error(error: ureq::Error) -> ProviderError {
    match error {
        ureq::Error::Timeout(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            ProviderError::Unavailable
        }
        ureq::Error::Io(ref io)
            if matches!(
                io.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::NotConnected
            ) =>
        {
            ProviderError::Unavailable
        }
        _ => malformed(&format!("HTTPS exchange with {HOST}: {error}")),
    }
}

fn retry_after(value: &str, now: SystemTime) -> Option<u64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        // An oversized cooldown must not turn into a short default retry.
        return Some(value.parse().unwrap_or(u64::MAX));
    }
    let remaining = httpdate::parse_http_date(value)
        .ok()?
        .duration_since(now)
        .unwrap_or_default();
    Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0))
}

impl PublicIss {
    pub(super) fn get_uri(&self, uri: Uri) -> Result<ReadResponse, ProviderError> {
        let timeout = self
            .deadline
            .saturating_duration_since(Instant::now())
            .min(REQUEST_TIME);
        if timeout.is_zero() {
            return Err(malformed("ISS request deadline exceeded"));
        }
        let mut response = self
            .agent
            .get(uri)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .map_err(exchange_error)?;
        let status = response.status().as_u16();
        let retry_after_seconds = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| retry_after(v, SystemTime::now()));
        let body = if status == 200 {
            response
                .body_mut()
                .with_config()
                .limit(MAX_PAGE_BYTES)
                .read_to_string()
                .map_err(exchange_error)?
        } else {
            String::new()
        };
        let received_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .ok_or_else(|| malformed("system clock cannot provide a valid UTC time"))?;
        Ok(ReadResponse {
            status,
            retry_after_seconds,
            received_at,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_deadlines_round_up_and_only_transport_failures_are_retryable() {
        let now = UNIX_EPOCH + Duration::from_millis(250);
        assert_eq!(retry_after(" 15 ", now), Some(15));
        assert_eq!(retry_after("Thu, 01 Jan 1970 00:00:02 GMT", now), Some(2));
        assert_eq!(retry_after("Thu, 01 Jan 1970 00:00:00 GMT", now), Some(0));
        assert_eq!(retry_after("18446744073709551616", now), Some(u64::MAX));
        assert_eq!(retry_after("-1", now), None);
        assert_eq!(
            exchange_error(ureq::Error::Io(std::io::ErrorKind::ConnectionReset.into())),
            ProviderError::Unavailable
        );
        assert!(matches!(
            exchange_error(ureq::Error::BodyExceedsLimit(MAX_PAGE_BYTES)),
            ProviderError::InvalidResponse(_)
        ));
    }

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn futoi_only_builds_exact_case_sensitive_paths_and_queries() {
        let latest = futoi_uri("Si", None).unwrap();
        assert_eq!(
            latest.to_string(),
            "https://iss.moex.com/iss/analyticalproducts/futoi/securities/Si.json?latest=1"
        );
        let day = date(2026, 12, 14);
        assert_eq!(
            futoi_uri("Si", Some((day, day))).unwrap().to_string(),
            "https://iss.moex.com/iss/analyticalproducts/futoi/securities/Si.json?from=2026-12-14&till=2026-12-14"
        );
        assert!(futoi_uri("Si", Some((day, date(2026, 12, 13)))).is_err());
        assert!(futoi_uri("Si", Some((date(0, 1, 1), day))).is_err());
        assert!(futoi_uri("Si", Some((day, date(10000, 1, 1)))).is_err());
        for invalid in [
            "",
            ".",
            "..",
            "../Si",
            "Si/foo",
            "Si%2F",
            "Si?latest=1",
            "Si#fragment",
            "Si@host",
            "Si&start=1",
            "Si ",
            "Си",
            "123456789012345678901234567890123",
        ] {
            assert!(futoi_uri(invalid, None).is_err(), "{invalid}");
        }
        let client = PublicIss::new().unwrap();
        assert!(matches!(
            client.futoi(&Family::new("Si?latest=1").unwrap(), None),
            Err(ProviderError::InvalidRequest(_))
        ));
    }

    #[test]
    fn shared_transport_is_pinned_and_bounded() {
        let mut client = PublicIss::new().unwrap();
        let config = client.agent.config();
        assert!(config.https_only());
        assert_eq!(config.max_redirects(), 0);
        assert!(config.proxy().is_none());
        let tls = config.tls_config();
        assert_eq!(tls.provider(), TlsProvider::Rustls);
        assert!(!tls.disable_verification());
        match tls.root_certs() {
            RootCerts::Specific(roots) => {
                assert_eq!(roots.len(), 1);
                assert_eq!(roots[0].der(), Certificate::from_pem(ROOT).unwrap().der());
            }
            _ => panic!("must use only the bundled exchange root"),
        }
        assert_eq!(MAX_PAGE_BYTES, 1_048_576);
        assert_eq!(REQUEST_TIME, Duration::from_secs(10));
        assert_eq!(FETCH_TIME, Duration::from_secs(35));
        client.deadline = Instant::now();
        assert!(matches!(
            client.get_uri(futoi_uri("Si", None).unwrap()),
            Err(ProviderError::InvalidResponse(_))
        ));
        assert!(matches!(
            client.futoi(&Family::new("Si").unwrap(), None),
            Err(ProviderError::InvalidResponse(_))
        ));
    }
}

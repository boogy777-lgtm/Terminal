use super::*;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use terminal_update::*;
use ureq::http::Request;
use ureq::middleware::MiddlewareNext;
use ureq::SendBody;

struct Exchange {
    uri: String,
    etag: Option<&'static str>,
    response: Response<Body>,
}

fn mocked(exchanges: Vec<Exchange>) -> (GithubCatalog, Arc<Mutex<VecDeque<Exchange>>>) {
    let script = Arc::new(Mutex::new(VecDeque::from(exchanges)));
    let handler = script.clone();
    let agent = Agent::config_builder()
        .https_only(true)
        .proxy(None)
        .http_status_as_error(false)
        .max_redirects(0)
        .middleware(
            move |req: Request<SendBody>,
                  _: MiddlewareNext<'_>|
                  -> Result<Response<Body>, ureq::Error> {
                let expected = handler
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected request");
                assert_eq!(req.uri().to_string(), expected.uri);
                assert_eq!(
                    req.headers()
                        .get("if-none-match")
                        .map(|v| v.to_str().unwrap()),
                    expected.etag
                );
                assert!(!req.headers().contains_key("authorization"));
                assert_eq!(req.headers()["accept-encoding"], "identity");
                Ok(expected.response)
            },
        )
        .build()
        .new_agent();
    (
        GithubCatalog {
            downloader: GithubDownloader(agent),
            pages: Vec::new(),
        },
        script,
    )
}

fn url(page: usize) -> String {
    format!("{REPO_API}/releases?per_page={PAGE_SIZE}&page={page}")
}
fn asset(id: u64) -> String {
    format!("{REPO_API}/releases/assets/{id}")
}
fn exchange(uri: String, etag: Option<&'static str>, response: Response<Body>) -> Exchange {
    Exchange {
        uri,
        etag,
        response,
    }
}
fn response(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Response<Body> {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::builder().data(body)).unwrap()
}
fn catalog_page(tag: &str, next: bool, etag: &'static str) -> Response<Body> {
    let body = json!([{"tag_name":tag,"draft":false,"prerelease":false,"assets":[]}]).to_string();
    let mut builder = Response::builder().status(200).header("etag", etag);
    if next {
        builder = builder.header("link", "<https://untrusted.invalid>; rel=\"next\"");
    }
    builder.body(Body::builder().data(body)).unwrap()
}

#[test]
fn actual_catalog_and_downloader_distinguish_rate_limits_and_forbidden() {
    for (status, headers, expected) in [
        (403, vec![("x-ratelimit-remaining", "0")], Some(None)),
        (403, vec![("retry-after", "31")], Some(Some(31))),
        (429, vec![("retry-after", "9")], Some(Some(9))),
        (429, vec![("retry-after", "invalid")], Some(None)),
        (403, vec![], None),
    ] {
        for catalog_request in [true, false] {
            let uri = if catalog_request { url(1) } else { asset(3) };
            let (mut catalog, script) = mocked(vec![exchange(
                uri,
                None,
                response(status, &headers, b"denied".to_vec()),
            )]);
            let error = if catalog_request {
                catalog.releases(&()).err().unwrap()
            } else {
                catalog
                    .downloader()
                    .open(NonZeroU64::new(3).unwrap(), &())
                    .err()
                    .unwrap()
            };
            match expected {
                Some(retry) => assert!(
                    matches!(error, UpdateError::RateLimited { retry_after_seconds } if retry_after_seconds == retry)
                ),
                None => assert!(
                    matches!(error, UpdateError::Transport(message) if message == "GitHub HTTP 403")
                ),
            }
            assert!(script.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn actual_catalog_identifies_headerless_secondary_throttling_without_leaking_error_body() {
    for (body, limited) in [
        (
            r#"{"message":"You have exceeded a secondary rate limit."}"#,
            true,
        ),
        (
            r#"{"message":"API rate limit exceeded for this address"}"#,
            true,
        ),
        (
            r#"{"message":"Resource not accessible; secret fixture"}"#,
            false,
        ),
    ] {
        let (mut catalog, script) = mocked(vec![exchange(url(1), None, response(403, &[], body))]);
        let error = catalog.releases(&()).unwrap_err();
        if limited {
            assert!(matches!(
                error,
                UpdateError::RateLimited {
                    retry_after_seconds: None
                }
            ));
        } else {
            assert!(
                matches!(error, UpdateError::Transport(message) if message == "GitHub HTTP 403")
            );
        }
        assert!(script.lock().unwrap().is_empty());
    }
}

#[test]
fn retry_after_accepts_delta_and_http_date_without_retrying_early() {
    let now = UNIX_EPOCH + Duration::from_millis(500);
    assert_eq!(retry_after_seconds("12", now), Some(12));
    assert_eq!(
        retry_after_seconds("Thu, 01 Jan 1970 00:00:10 GMT", now),
        Some(10)
    );
    assert_eq!(
        retry_after_seconds("Tue, 29 Feb 2000 00:00:00 GMT", UNIX_EPOCH),
        Some(951_782_400)
    );
    assert_eq!(
        retry_after_seconds("Thu, 01 Jan 1970 00:00:00 GMT", now),
        Some(0)
    );
    assert_eq!(
        retry_after_seconds("Tue, 29 Feb 2100 00:00:00 GMT", now),
        None
    );
    assert_eq!(retry_after_seconds("+5", now), None);
    let (mut catalog, script) = mocked(vec![exchange(
        url(1),
        None,
        response(
            429,
            &[("retry-after", "Thu, 31 Dec 2099 23:59:59 GMT")],
            Vec::new(),
        ),
    )]);
    assert!(matches!(
        catalog.releases(&()),
        Err(UpdateError::RateLimited { retry_after_seconds: Some(n) }) if n > 1_000_000
    ));
    assert!(script.lock().unwrap().is_empty());
}

#[test]
fn retry_after_rejects_invalid_or_obsolete_dates_and_overflow() {
    for value in [
        "Fri, 01 Jan 1970 00:00:10 GMT",
        "Tue, 29 Feb 2100 00:00:00 GMT",
        "Mon, 31 Apr 2000 00:00:00 GMT",
        "Thu, 01 Jan 1970 24:00:00 GMT",
        "Thu, 01 Jan 1970 00:00:60 GMT",
        "Wed, 31 Dec 1969 23:59:59 GMT",
        "Thursday, 01-Jan-70 00:00:10 GMT",
        "Thu Jan  1 00:00:10 1970",
        "Thu, 1 Jan 1970 00:00:10 GMT",
        "Thu, 01 Jan 1970 00:00:10 UTC",
        "Thu, 01 Jan 1970 00:00:10 GMTx",
        "Thu, 01 Jän 1970 00:00:10 GMT",
        "18446744073709551616",
        "-1",
        "1.5",
        "",
    ] {
        assert_eq!(retry_after_seconds(value, UNIX_EPOCH), None, "{value:?}");
    }
    assert_eq!(
        retry_after_seconds("18446744073709551615", UNIX_EPOCH),
        Some(u64::MAX)
    );
    assert_eq!(
        retry_after_seconds("Fri, 31 Dec 9999 23:59:59 GMT", UNIX_EPOCH),
        Some(253_402_300_799)
    );

    // Exercise every day near the library's upper year bound, including
    // invalid dates that could otherwise roll over into year 10000.
    for month in [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ] {
        for day in 0..=99 {
            let value = format!("Fri, {day:02} {month} 9999 23:59:59 GMT");
            let _ = retry_after_seconds(&value, UNIX_EPOCH);
        }
    }
}

#[test]
fn actual_catalog_revalidates_pages_and_detects_a_new_page_after_cached_last_page() {
    let (mut catalog, script) = mocked(vec![
        exchange(url(1), None, catalog_page("v3.0.0", true, "\"first\"")),
        exchange(url(2), None, catalog_page("v2.0.0", false, "\"second\"")),
        exchange(url(1), Some("\"first\""), response(304, &[], Vec::new())),
        // Same body and ETag, but Link changed: a conditional 304 would hide it.
        exchange(url(2), None, catalog_page("v2.0.0", true, "\"second\"")),
        exchange(url(3), None, catalog_page("v1.0.0", false, "\"third\"")),
        exchange(url(1), Some("\"first\""), response(304, &[], Vec::new())),
        exchange(url(2), Some("\"second\""), response(304, &[], Vec::new())),
        exchange(url(3), None, catalog_page("v1.0.0", false, "\"third\"")),
    ]);
    assert_eq!(catalog.releases(&()).unwrap().len(), 2);
    let releases = catalog.releases(&()).unwrap();
    assert_eq!(
        releases.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
        ["v3.0.0", "v2.0.0", "v1.0.0"]
    );
    assert_eq!(catalog.releases(&()).unwrap().len(), 3);
    assert!(script.lock().unwrap().is_empty());
}

#[test]
fn actual_catalog_replaces_stale_page_after_conditional_200() {
    let (mut catalog, script) = mocked(vec![
        exchange(url(1), None, catalog_page("v3.0.0", true, "\"old\"")),
        exchange(url(2), None, catalog_page("v1.0.0", false, "\"last\"")),
        exchange(
            url(1),
            Some("\"old\""),
            catalog_page("v4.0.0", true, "\"new\""),
        ),
        exchange(url(2), None, catalog_page("v2.0.0", false, "\"last-new\"")),
        exchange(url(1), Some("\"new\""), response(304, &[], Vec::new())),
        exchange(url(2), None, catalog_page("v2.0.0", false, "\"last-new\"")),
    ]);
    assert_eq!(catalog.releases(&()).unwrap()[0].tag, "v3.0.0");
    for _ in 0..2 {
        let releases = catalog.releases(&()).unwrap();
        assert_eq!(
            releases.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
            ["v4.0.0", "v2.0.0"]
        );
    }
    assert!(script.lock().unwrap().is_empty());
}

struct Interrupted(bool);
impl Read for Interrupted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.0 {
            self.0 = false;
            buf[..2].copy_from_slice(b"[{");
            Ok(2)
        } else {
            Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "fixture fault",
            ))
        }
    }
}
fn interrupted_body() -> Response<Body> {
    Response::builder()
        .status(200)
        .body(Body::builder().reader(Interrupted(true)))
        .unwrap()
}

#[test]
fn actual_catalog_and_downloader_fail_closed_on_midstream_network_fault() {
    let (mut catalog, script) = mocked(vec![
        exchange(url(1), None, catalog_page("v3.0.0", true, "\"first\"")),
        exchange(url(2), None, interrupted_body()),
        exchange(url(1), Some("\"first\""), response(304, &[], Vec::new())),
        exchange(url(2), None, catalog_page("v2.0.0", false, "\"second\"")),
        exchange(asset(3), None, interrupted_body()),
    ]);
    assert!(matches!(catalog.releases(&()), Err(UpdateError::Io(_))));
    assert_eq!(catalog.releases(&()).unwrap().len(), 2);
    let mut reader = catalog
        .downloader()
        .open(NonZeroU64::new(3).unwrap(), &())
        .unwrap();
    let mut bytes = Vec::new();
    assert!(reader.read_to_end(&mut bytes).is_err());
    assert_eq!(bytes, b"[{");
    assert!(script.lock().unwrap().is_empty());
}

fn nz(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}
fn fixture() -> (Manifest, Installed) {
    let range = VersionRange { min: 1, max: 1 };
    let state = StateVersions {
        storage: 1,
        checkpoint: 1,
    };
    (
        Manifest {
            schema_version: 1,
            product_id: "terminal".into(),
            version: Version::parse("2.0.0").unwrap(),
            build_sequence: nz(2),
            source_commit: "a1".repeat(20),
            channel: Channel::Stable,
            build_kind: BuildKind::Production,
            compatibility: Compatibility {
                api: range,
                ffi: range,
                storage: range,
                checkpoint: range,
            },
            release_notes: String::new(),
            artifacts: vec![Artifact {
                id: nz(3),
                name: "Terminal.zip".into(),
                size: nz(3),
                sha256: "ab".repeat(32),
                os: Os::Windows,
                abi: Abi::X86_64,
                role: Role::Owner,
                min_os: [10, 0, 0],
                android: None,
                migration: None,
            }],
        },
        Installed {
            version: Version::parse("1.0.0").unwrap(),
            build_sequence: nz(1),
            os: Os::Windows,
            abi: Abi::X86_64,
            os_version: [10, 0, 0],
            api: 1,
            ffi: 1,
            deployment: Deployment::Owner { state },
            android: None,
        },
    )
}

#[test]
fn actual_catalog_and_downloader_enforce_draft_compatibility_revocation_and_downgrade() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let verifier = PinnedEd25519Key::new(key.verifying_key().as_bytes()).unwrap();
    for case in ["draft", "revoked", "downgrade", "incompatible", "valid"] {
        let (manifest, mut installed) = fixture();
        let document = serde_json::to_vec(&manifest).unwrap();
        let signature = key.sign(&document).to_bytes();
        let release = json!([{
            "tag_name":"v2.0.0", "draft":case == "draft", "prerelease":false,
            "assets":[
                {"id":1,"name":MANIFEST_NAME,"size":document.len()},
                {"id":2,"name":SIGNATURE_NAME,"size":signature.len()},
                {"id":3,"name":"Terminal.zip","size":3}
            ]
        }]);
        let mut policy = UpdatePolicy::default();
        if case == "revoked" {
            policy.revoked_versions.push(manifest.version.clone());
        }
        if case == "downgrade" {
            installed.version = Version::parse("2.0.0").unwrap();
        }
        if case == "incompatible" {
            installed.abi = Abi::Aarch64;
        }
        let mut steps = vec![exchange(
            url(1),
            None,
            response(200, &[], release.to_string()),
        )];
        if matches!(case, "incompatible" | "valid") {
            steps.push(exchange(asset(1), None, response(200, &[], document)));
            steps.push(exchange(
                asset(2),
                None,
                response(200, &[], signature.to_vec()),
            ));
        }
        let (mut catalog, script) = mocked(steps);
        let downloader = catalog.downloader();
        let discovery = policy
            .discover(&mut catalog, &downloader, &verifier, &installed, &())
            .unwrap();
        assert_eq!(discovery.update.is_some(), case == "valid", "{case}");
        assert_eq!(
            discovery.rejected.len(),
            usize::from(case != "valid"),
            "{case}"
        );
        if case != "valid" {
            assert!(
                matches!(discovery.rejected[0].error, UpdateError::Ineligible(_)),
                "{case}"
            );
        }
        assert!(script.lock().unwrap().is_empty(), "{case}");
    }
}

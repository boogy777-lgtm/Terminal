#![forbid(unsafe_code)]

mod filesystem;
#[cfg(test)]
mod github_tests;
mod recovery;
pub mod weights;

use std::collections::HashSet;
use std::io::Read;
use std::num::NonZeroU64;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use terminal_update::{
    check_cancelled, ArtifactDownloader, Cancellation, CatalogAsset, CatalogRelease, UpdateCatalog,
    UpdateError,
};
use ureq::http::{HeaderMap, HeaderValue, Response, StatusCode};
use ureq::{Agent, Body};
use url::Url;

pub use filesystem::{FilesystemStage, VerifiedFile};
pub use recovery::{FileRecoveryProfile, ProfileData, ProfilePhase};

const REPO_API: &str = "https://api.github.com/repos/boogy777-lgtm/Terminal";
const PAGE_SIZE: usize = 20;
const MAX_PAGES: usize = 8;
const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ASSETS_PER_RELEASE: usize = 100;

#[derive(Clone)]
pub struct GithubDownloader(Agent);

impl GithubDownloader {
    pub fn new() -> Self {
        Self(
            Agent::config_builder()
                .https_only(true)
                .proxy(None)
                .http_status_as_error(false)
                .max_redirects(0)
                .max_response_header_size(32 * 1024)
                .timeout_connect(Some(Duration::from_secs(8)))
                .timeout_per_read(Some(Duration::from_secs(10)))
                .timeout_global(Some(Duration::from_secs(240)))
                .build()
                .new_agent(),
        )
    }

    fn get(
        &self,
        url: &str,
        accept: &'static str,
        etag: Option<&HeaderValue>,
        github_api: bool,
        cancel: &dyn Cancellation,
    ) -> Result<Response<Body>, UpdateError> {
        check_cancelled(cancel)?;
        let mut req = self
            .0
            .get(url)
            .header("User-Agent", "Terminal-Release-Updater")
            .header("Accept", accept)
            .header("Accept-Encoding", "identity");
        if github_api {
            req = req.header("X-GitHub-Api-Version", "2022-11-28");
        }
        if let Some(etag) = etag {
            req = req.header("If-None-Match", etag);
        }
        // Do not display the presigned redirect URI/query even when transport fails.
        let response = req.call().map_err(|error| {
            let reason = match error {
                ureq::Error::Timeout(_) => "GitHub request timed out",
                _ => "GitHub request failed",
            };
            UpdateError::Transport(reason.into())
        })?;
        check_cancelled(cancel)?;
        let retry_after = response.headers().get("retry-after");
        let primary_limit = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v == "0");
        if response.status() == StatusCode::TOO_MANY_REQUESTS
            || (response.status() == StatusCode::FORBIDDEN
                && (primary_limit || retry_after.is_some()))
        {
            return Err(UpdateError::RateLimited {
                retry_after_seconds: retry_after
                    .and_then(|v| v.to_str().ok())
                    .and_then(|value| retry_after_seconds(value, SystemTime::now())),
            });
        }
        if github_api && response.status() == StatusCode::FORBIDDEN {
            // Secondary throttling may have neither Retry-After nor a zero
            // primary quota. Read a bounded error document without exposing it.
            let mut bytes = Vec::new();
            response
                .into_body()
                .into_reader()
                .take(8193)
                .read_to_end(&mut bytes)?;
            check_cancelled(cancel)?;
            if bytes.len() <= 8192
                && serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|value| value.get("message")?.as_str().map(str::to_ascii_lowercase))
                    .is_some_and(|message| {
                        message.contains("secondary rate limit")
                            || message.contains("api rate limit exceeded")
                    })
            {
                return Err(UpdateError::RateLimited {
                    retry_after_seconds: None,
                });
            }
            return Err(UpdateError::Transport("GitHub HTTP 403".into()));
        }
        Ok(response)
    }
}

// GitHub normally sends delta-seconds. Also accept the current HTTP-date
// format, rounding up so a fractional second never causes an early retry.
fn retry_after_seconds(value: &str, now: SystemTime) -> Option<u64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse().ok();
    }
    let b = value.as_bytes();
    if b.len() != 29
        || ![b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat", b"Sun"]
            .iter()
            .any(|weekday| *weekday == &b[..3])
        || &b[3..5] != b", "
        || b[7] != b' '
        || b[11] != b' '
        || b[16] != b' '
        || b[19] != b':'
        || b[22] != b':'
        || &b[25..] != b" GMT"
    {
        return None;
    }
    let number = |bytes: &[u8]| -> Option<u64> {
        if bytes.iter().all(u8::is_ascii_digit) {
            std::str::from_utf8(bytes).ok()?.parse().ok()
        } else {
            None
        }
    };
    let day = number(&b[5..7])?;
    let month = [
        b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov",
        b"Dec",
    ]
    .iter()
    .position(|m| *m == &b[8..11])?;
    let year = number(&b[12..16])?;
    let hour = number(&b[17..19])?;
    let minute = number(&b[20..22])?;
    let second = number(&b[23..25])?;
    let leap = |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let mut months = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if leap(year) {
        months[1] = 29;
    }
    if year < 1970 || day == 0 || day > months[month] || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = (1970..year)
        .map(|y| if leap(y) { 366 } else { 365 })
        .sum::<u64>()
        + months[..month].iter().sum::<u64>()
        + day
        - 1;
    let deadline = UNIX_EPOCH.checked_add(Duration::from_secs(
        days * 86_400 + hour * 3_600 + minute * 60 + second,
    ))?;
    match deadline.duration_since(now) {
        Ok(remaining) => remaining
            .as_secs()
            .checked_add(u64::from(remaining.subsec_nanos() != 0)),
        Err(_) => Some(0),
    }
}

impl Default for GithubDownloader {
    fn default() -> Self {
        Self::new()
    }
}

fn asset_redirect(headers: &HeaderMap) -> Result<Url, UpdateError> {
    let mut locations = headers.get_all("location").iter();
    let raw = locations
        .next()
        .ok_or(UpdateError::UnexpectedLocation)?
        .to_str()
        .map_err(|_| UpdateError::UnexpectedLocation)?;
    if locations.next().is_some() || raw.bytes().any(|b| b.is_ascii_whitespace() || b == b'\\') {
        return Err(UpdateError::UnexpectedLocation);
    }
    let url = Url::parse(raw).map_err(|_| UpdateError::UnexpectedLocation)?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() == "/"
    {
        return Err(UpdateError::UnexpectedLocation);
    }
    Ok(url)
}

fn require_ok(response: &Response<Body>) -> Result<(), UpdateError> {
    if response.status().is_redirection() {
        return Err(UpdateError::UnexpectedLocation);
    }
    if response.status() != StatusCode::OK {
        return Err(UpdateError::Transport(format!(
            "GitHub HTTP {}",
            response.status().as_u16()
        )));
    }
    if response
        .headers()
        .get_all("content-encoding")
        .iter()
        .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(UpdateError::Transport(
            "unexpected GitHub content encoding".into(),
        ));
    }
    Ok(())
}

impl ArtifactDownloader for GithubDownloader {
    fn open(
        &self,
        asset_id: NonZeroU64,
        cancel: &dyn Cancellation,
    ) -> Result<Box<dyn Read>, UpdateError> {
        const ACCEPT: &str = "application/octet-stream";
        let url = format!("{REPO_API}/releases/assets/{asset_id}");
        let first = self.get(&url, ACCEPT, None, true, cancel)?;
        let response = if first.status() == StatusCode::FOUND {
            let redirect = asset_redirect(first.headers())?;
            drop(first);
            self.get(redirect.as_str(), ACCEPT, None, false, cancel)?
        } else {
            first
        };
        require_ok(&response)?;
        Ok(Box::new(response.into_body().into_reader()))
    }
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    id: NonZeroU64,
    name: String,
    size: u64,
}

struct CachedPage {
    etag: Option<HeaderValue>,
    releases: Vec<CatalogRelease>,
    has_next: bool,
}

impl CachedPage {
    fn from_response(
        response: Response<Body>,
        cancel: &dyn Cancellation,
    ) -> Result<Self, UpdateError> {
        require_ok(&response)?;
        let etag = response.headers().get("etag").cloned();
        let has_next = response.headers().get_all("link").iter().any(|v| {
            v.to_str().is_ok_and(|link| {
                link.split(',').any(|entry| {
                    entry
                        .split(';')
                        .skip(1)
                        .any(|param| param.trim() == "rel=\"next\"")
                })
            })
        });
        let mut reader = response.into_body().into_reader().take(MAX_PAGE_BYTES + 1);
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            check_cancelled(cancel)?;
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..n]);
        }
        if bytes.len() as u64 > MAX_PAGE_BYTES {
            return Err(UpdateError::Transport(
                "GitHub catalog page too large".into(),
            ));
        }
        let raw: Vec<RawRelease> = serde_json::from_slice(&bytes)
            .map_err(|_| UpdateError::Transport("invalid GitHub catalog page".into()))?;
        if raw.len() > PAGE_SIZE
            || raw.iter().any(|release| {
                release.tag_name.len() > 256
                    || release.assets.len() > MAX_ASSETS_PER_RELEASE
                    || release.assets.iter().any(|asset| asset.name.len() > 256)
            })
        {
            return Err(UpdateError::Transport(
                "GitHub catalog page exceeds record limits".into(),
            ));
        }
        let releases = raw
            .into_iter()
            .map(|release| CatalogRelease {
                tag: release.tag_name,
                draft: release.draft,
                prerelease: release.prerelease,
                assets: release
                    .assets
                    .into_iter()
                    .map(|asset| CatalogAsset {
                        id: asset.id,
                        name: asset.name,
                        size: asset.size,
                    })
                    .collect(),
            })
            .collect();
        Ok(Self {
            etag,
            releases,
            has_next,
        })
    }
}

#[derive(Default)]
pub struct GithubCatalog {
    downloader: GithubDownloader,
    pages: Vec<CachedPage>,
}

impl GithubCatalog {
    pub fn downloader(&self) -> GithubDownloader {
        self.downloader.clone()
    }
}

impl UpdateCatalog for GithubCatalog {
    fn releases(&mut self, cancel: &dyn Cancellation) -> Result<Vec<CatalogRelease>, UpdateError> {
        let downloader = &self.downloader;
        read_pages(&mut self.pages, cancel, |url, etag| {
            downloader.get(url, "application/vnd.github+json", etag, true, cancel)
        })
    }
}

fn read_pages(
    pages: &mut Vec<CachedPage>,
    cancel: &dyn Cancellation,
    mut fetch: impl FnMut(&str, Option<&HeaderValue>) -> Result<Response<Body>, UpdateError>,
) -> Result<Vec<CatalogRelease>, UpdateError> {
    let mut releases = Vec::new();
    for index in 0..MAX_PAGES {
        check_cancelled(cancel)?;
        let url = format!(
            "{REPO_API}/releases?per_page={PAGE_SIZE}&page={}",
            index + 1
        );
        // A 304 need not repeat Link metadata. A formerly last page can acquire
        // a next page without changing its body, so re-fetch the terminal page
        // unconditionally rather than treating an old absence of Link as current.
        let etag = pages
            .get(index)
            .filter(|page| page.has_next)
            .and_then(|page| page.etag.as_ref());
        let response = fetch(&url, etag)?;
        if response.status() == StatusCode::NOT_MODIFIED {
            if etag.is_none() {
                return Err(UpdateError::Transport("unsolicited GitHub 304".into()));
            }
        } else {
            let page = CachedPage::from_response(response, cancel)?;
            if index == pages.len() {
                pages.push(page);
            } else {
                pages[index] = page;
            }
        }
        let page = &pages[index];
        releases.extend_from_slice(&page.releases);
        if !page.has_next {
            pages.truncate(index + 1);
            let mut tags = HashSet::new();
            if releases.iter().any(|release| !tags.insert(&release.tag)) {
                return Err(UpdateError::Transport(
                    "GitHub catalog changed during pagination".into(),
                ));
            }
            return Ok(releases);
        }
    }
    Err(UpdateError::Transport(
        "GitHub catalog exceeds page limit".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_approved_asset_redirects_are_accepted() {
        let mut headers = HeaderMap::new();
        for allowed in [
            "https://release-assets.githubusercontent.com/package?fixture=1",
            "https://objects.githubusercontent.com/package?fixture=1",
        ] {
            headers.insert("location", allowed.parse().unwrap());
            assert!(asset_redirect(&headers).is_ok());
        }
        for denied in [
            "https://api.github.com/repos/other/project/releases/assets/10",
            "https://release-assets.githubusercontent.com.example.org/package",
            "https://release-assets.githubusercontent.com@evil.example/package",
            "https://user@release-assets.githubusercontent.com/package",
            "https://release-assets.githubusercontent.com:8443/package",
            "http://release-assets.githubusercontent.com/package",
            "https://release-assets.githubusercontent.com/package#fragment",
            "/package",
        ] {
            headers.insert("location", denied.parse().unwrap());
            assert!(
                matches!(
                    asset_redirect(&headers),
                    Err(UpdateError::UnexpectedLocation)
                ),
                "{denied}"
            );
        }
        headers.append(
            "location",
            HeaderValue::from_static("https://release-assets.githubusercontent.com/second"),
        );
        assert!(asset_redirect(&headers).is_err());
    }

    fn page(tag: &str, next: bool) -> Response<Body> {
        let body =
            format!(r#"[{{"tag_name":"{tag}","draft":false,"prerelease":false,"assets":[]}}]"#);
        let mut response = Response::builder().header("etag", format!("\"{tag}\""));
        if next {
            // Only the relation is used. Even a hostile Link destination cannot set request URLs.
            response = response.header("link", "<https://unrelated.invalid/?p=2>; rel=\"next\"");
        }
        response
            .body(Body::builder().data(body.into_bytes()))
            .unwrap()
    }

    #[test]
    fn pagination_uses_fixed_repository_and_revalidates_each_cached_page() {
        let mut cache = Vec::new();
        let mut requests = Vec::new();
        let releases = read_pages(&mut cache, &(), |url, etag| {
            assert!(etag.is_none());
            requests.push(url.to_owned());
            Ok(if requests.len() == 1 {
                page("v2.0.0", true)
            } else {
                page("v1.0.0", false)
            })
        })
        .unwrap();
        assert_eq!(
            requests,
            [
                format!("{REPO_API}/releases?per_page={PAGE_SIZE}&page=1"),
                format!("{REPO_API}/releases?per_page={PAGE_SIZE}&page=2"),
            ]
        );
        assert_eq!(
            releases.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
            ["v2.0.0", "v1.0.0"]
        );
        let mut tags = Vec::new();
        let cached = read_pages(&mut cache, &(), |_, etag| {
            tags.push(etag.map(|value| value.to_str().unwrap().to_owned()));
            Ok(if etag.is_some() {
                Response::builder()
                    .status(304)
                    .body(Body::builder().data(Vec::new()))
                    .unwrap()
            } else {
                page("v1.0.0", false)
            })
        })
        .unwrap();
        assert_eq!(tags, [Some("\"v2.0.0\"".into()), None]);
        assert_eq!(
            cached.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
            ["v2.0.0", "v1.0.0"]
        );
    }

    #[test]
    fn truncated_or_unvalidated_catalog_is_not_used() {
        let mut cache = Vec::new();
        let mut count = 0;
        let result = read_pages(&mut cache, &(), |_, _| {
            count += 1;
            Ok(page(&format!("v{count}.0.0"), true))
        });
        assert_eq!(count, MAX_PAGES);
        assert!(matches!(result, Err(UpdateError::Transport(_))));
        let redirect = read_pages(&mut Vec::new(), &(), |_, _| {
            Ok(Response::builder()
                .status(302)
                .body(Body::builder().data(Vec::new()))
                .unwrap())
        });
        assert!(matches!(redirect, Err(UpdateError::UnexpectedLocation)));
        let not_modified = read_pages(&mut Vec::new(), &(), |_, _| {
            Ok(Response::builder()
                .status(304)
                .body(Body::builder().data(Vec::new()))
                .unwrap())
        });
        assert!(matches!(not_modified, Err(UpdateError::Transport(_))));
    }
}

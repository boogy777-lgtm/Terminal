//! Platform-neutral OAuth attempt/vault boundary. Browser, listener, SDK and vault belong
//! to the platform host; process death drops an incomplete attempt and never restores it.

use crate::disk::{agent, fixed_url, require_safe_logging, REQUEST_TIME};
use oauth2::basic::{BasicClient, BasicTokenType};
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, CsrfToken, EndpointNotSet, EndpointSet,
    HttpRequest, HttpResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope,
    TokenResponse, TokenUrl,
};
use std::io::Read;
use std::time::{Duration, Instant, SystemTime};
use terminal_application::archive::{Budget, Component, Error, Result};
use ureq::RequestExt;
use url::Url;
use zeroize::Zeroizing;

pub const DISK_SCOPE: &str = "cloud_api:disk.app_folder";
const AUTHORIZE: &str = "https://oauth.yandex.ru/authorize";
const TOKEN: &str = "https://oauth.yandex.ru/token";
const LOGIN_TTL: Duration = Duration::from_secs(180);
const MAX_TOKEN_RESPONSE: u64 = 16_384;

/// This object intentionally has no Debug, Display, serialization or cloning.
pub struct Credential {
    client_id: Component,
    access: Zeroizing<String>,
    refresh: Option<Zeroizing<String>>,
    expires: Option<SystemTime>,
    reported_scope: Option<()>,
}

impl Credential {
    /// Boundary for an OAuth token returned by the registered SDK or decrypted by a vault.
    /// An ID token (JWT) is not accepted. `None` scope keeps provider omission explicit.
    /// Disk still verifies app-folder access and account before issuing archive requests.
    pub fn from_platform_disk_oauth(
        client_id: Component,
        access: String,
        refresh: Option<String>,
        expires: Option<SystemTime>,
        reported_scope: Option<&str>,
    ) -> Result<Self> {
        let access = Zeroizing::new(access);
        let refresh = refresh.map(Zeroizing::new);
        let valid = |token: &str| {
            !token.is_empty()
                && token.len() <= 4096
                && token.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'-' | b':' | b'=' | b'+' | b'/')
                })
        };
        if !valid(&access)
            || refresh.as_ref().is_some_and(|value| !valid(value))
            || reported_scope.is_some_and(|scope| scope != DISK_SCOPE)
        {
            return Err(Error::AuthRequired);
        }
        Ok(Self {
            client_id,
            access,
            refresh,
            expires,
            reported_scope: reported_scope.map(|_| ()),
        })
    }

    pub fn client_id(&self) -> &str {
        self.client_id.as_str()
    }
    pub fn expires_at(&self) -> Option<SystemTime> {
        self.expires
    }
    pub fn reported_scope(&self) -> Option<&'static str> {
        self.reported_scope.map(|()| DISK_SCOPE)
    }
    pub fn is_expired(&self, now: SystemTime) -> bool {
        self.expires.is_some_and(|date| now >= date)
    }

    /// For an authenticated request or protected platform-vault serialization only.
    pub fn access_secret(&self) -> &str {
        self.access.as_str()
    }
    /// Preserve endpoint capability information; this component does not perform refresh.
    pub fn refresh_secret(&self) -> Option<&str> {
        self.refresh.as_ref().map(|value| value.as_str())
    }
}

/// Implement with the Desktop vault / Android Keystore-protected bytes, never plaintext.
/// Missing/locked/lost keys map to AuthRequired. Replace and remove must be atomic.
pub trait CredentialVault {
    fn load(&self, reference: &Component) -> Result<Credential>;
    fn replace(&self, reference: &Component, credential: &Credential) -> Result<()>;
    fn remove(&self, reference: &Component) -> Result<()>;
}

type Client = BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

struct Attempt {
    state: CsrfToken,
    verifier: PkceCodeVerifier,
    expires: Instant,
}

/// Platform owner keeps one instance across view recreation and starts one registered browser flow.
/// It closes the listener/channel when this state is cancelled, expired or consumed.
pub struct LoginFlow {
    client: Client,
    registered: Url,
    registered_raw: String,
    client_id: Component,
    active: Option<Attempt>,
}

impl LoginFlow {
    pub fn new(client_id: Component, registered_redirect: &str) -> Result<Self> {
        let registered = fixed_url(registered_redirect)?;
        let loopback = matches!(registered.host_str(), Some("127.0.0.1" | "[::1]"));
        let admissible = match registered.scheme() {
            "http" => loopback && registered.port().is_some_and(|port| port != 0),
            "https" => {
                registered.host_str().is_some() && registered.port_or_known_default() == Some(443)
            }
            // The host chooses only its own registered private platform scheme.
            scheme => {
                scheme.contains('.')
                    && registered.host_str().is_some()
                    && registered.port().is_none()
            }
        };
        if !admissible
            || registered.query().is_some()
            || registered.fragment().is_some()
            || !registered.username().is_empty()
            || registered.password().is_some()
        {
            return Err(Error::InvalidMetadata);
        }
        let client = BasicClient::new(ClientId::new(client_id.as_str().to_owned()))
            .set_auth_type(AuthType::RequestBody)
            .set_auth_uri(AuthUrl::new(AUTHORIZE.to_owned()).map_err(|_| Error::InvalidProtocol)?)
            .set_token_uri(TokenUrl::new(TOKEN.to_owned()).map_err(|_| Error::InvalidProtocol)?)
            .set_redirect_uri(
                RedirectUrl::new(registered_redirect.to_owned())
                    .map_err(|_| Error::InvalidMetadata)?,
            );
        Ok(Self {
            client,
            registered,
            registered_raw: registered_redirect.to_owned(),
            client_id,
            active: None,
        })
    }

    /// Treat the returned URL as sensitive; hand it directly to the system browser.
    pub fn begin(&mut self, now: Instant) -> Result<Url> {
        if self
            .active
            .as_ref()
            .is_some_and(|attempt| now < attempt.expires)
        {
            return Err(Error::Busy);
        }
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state) = self
            .client
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new(DISK_SCOPE.to_owned()))
            .set_pkce_challenge(challenge)
            .url();
        self.active = Some(Attempt {
            verifier,
            state,
            expires: now + LOGIN_TTL,
        });
        Ok(url)
    }

    pub fn cancel(&mut self) {
        self.active = None;
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|attempt| now >= attempt.expires)
        {
            self.cancel();
            return true;
        }
        false
    }

    fn take_callback(
        &mut self,
        raw: &str,
        now: Instant,
    ) -> Result<(AuthorizationCode, PkceCodeVerifier, Instant)> {
        if self.expire(now) {
            return Err(Error::Deadline);
        }
        let attempt = self.active.as_ref().ok_or(Error::AuthRequired)?;
        let url = fixed_url(raw)?;
        if raw.split_once('?').map(|(destination, _)| destination)
            != Some(self.registered_raw.as_str())
            || url.scheme() != self.registered.scheme()
            || url.host_str() != self.registered.host_str()
            || url.port_or_known_default() != self.registered.port_or_known_default()
            || url.path() != self.registered.path()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(Error::InvalidProtocol);
        }
        let mut state = None;
        let mut code = None;
        let mut error = None;
        for (key, value) in url.query_pairs() {
            let item = match key.as_ref() {
                "state" => &mut state,
                "code" => &mut code,
                "error" => &mut error,
                "error_description" => continue,
                _ => return Err(Error::InvalidProtocol),
            };
            if value.is_empty() || value.len() > 4096 || item.replace(value.into_owned()).is_some()
            {
                return Err(Error::InvalidProtocol);
            }
        }
        let state = CsrfToken::new(state.ok_or(Error::InvalidProtocol)?);
        if state != attempt.state || code.is_some() == error.is_some() {
            return Err(Error::InvalidProtocol);
        }
        let attempt = self.active.take().ok_or(Error::AuthRequired)?;
        let code = code.ok_or(Error::Cancelled)?;
        Ok((
            AuthorizationCode::new(code),
            attempt.verifier,
            attempt.expires,
        ))
    }

    pub fn complete(&mut self, callback: &str, mut budget: Budget<'_>) -> Result<Credential> {
        self.complete_with(callback, &mut budget, |request, budget| {
            token_exchange(request, budget)
        })
    }

    fn complete_with(
        &mut self,
        callback: &str,
        budget: &mut Budget<'_>,
        exchange: impl Fn(HttpRequest, Budget<'_>) -> Result<HttpResponse>,
    ) -> Result<Credential> {
        if let Err(error) = budget.check() {
            self.cancel();
            return Err(error);
        }
        let (code, verifier, expires) = self.take_callback(callback, Instant::now())?;
        budget.deadline = expires.min(budget.deadline);
        let tokens = self
            .client
            .exchange_code(code)
            .set_pkce_verifier(verifier)
            .request(&|request| exchange(request, *budget))
            .map_err(|_| budget.check().err().unwrap_or(Error::AuthRequired))?;
        budget.check()?;
        if tokens.token_type() != &BasicTokenType::Bearer {
            return Err(Error::AuthRequired);
        }
        let reported = match tokens.scopes().map(Vec::as_slice) {
            None => None,
            Some([scope]) if scope.as_str() == DISK_SCOPE => Some(DISK_SCOPE),
            _ => return Err(Error::AuthRequired),
        };
        let expires = tokens
            .expires_in()
            .map(|expiry| {
                SystemTime::now()
                    .checked_add(expiry)
                    .ok_or(Error::InvalidProtocol)
            })
            .transpose()?;
        Credential::from_platform_disk_oauth(
            self.client_id.clone(),
            tokens.access_token().secret().clone(),
            tokens.refresh_token().map(|token| token.secret().clone()),
            expires,
            reported,
        )
    }
}

fn token_exchange(request: HttpRequest, budget: Budget<'_>) -> Result<HttpResponse> {
    require_safe_logging()?;
    budget.check()?;
    if request.uri() != TOKEN
        || request.method().as_str() != "POST"
        || request.headers().contains_key("authorization")
    {
        return Err(Error::InvalidProtocol);
    }
    let response = request
        .with_agent(agent())
        .configure()
        .timeout_global(Some(
            REQUEST_TIME.min(budget.deadline.saturating_duration_since(Instant::now())),
        ))
        .run();
    budget.check()?;
    let (parts, mut body) = response.map_err(|_| Error::Transient)?.into_parts();
    if parts.status.is_redirection() {
        return Err(Error::InvalidProtocol);
    }
    let mut bytes = Vec::new();
    body.as_reader()
        .take(MAX_TOKEN_RESPONSE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Transient)?;
    budget.check()?;
    if bytes.len() as u64 > MAX_TOKEN_RESPONSE {
        return Err(Error::Limit);
    }
    Ok(HttpResponse::from_parts(parts, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;

    const CALLBACK: &str = "http://127.0.0.1:53421/oauth/callback";

    fn flow() -> LoginFlow {
        LoginFlow::new(Component::new("registered-client").unwrap(), CALLBACK).unwrap()
    }

    fn state(url: &Url) -> String {
        url.query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned()
    }

    #[test]
    fn invalid_redirect_and_duplicate_state_do_not_consume_valid_attempt() {
        let mut flow = flow();
        let now = Instant::now();
        let url = flow.begin(now).unwrap();
        let params: BTreeMap<_, _> = url.query_pairs().collect();
        assert_eq!(params["scope"], DISK_SCOPE);
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(flow.begin(now), Err(Error::Busy));
        let state = state(&url);
        for callback in [
            format!("http://127.0.0.1:53422/oauth/callback?state={state}&code=x"),
            format!("http://127.0.0.1:53421/oauth/other/../callback?state={state}&code=x"),
            format!("{CALLBACK}?state=forged&code=x"),
            format!("{CALLBACK}?state={state}&state={state}&code=x"),
            format!("{CALLBACK}?state={state}&error=denied&code=x"),
            format!("{CALLBACK}?state=forged&error=denied"),
        ] {
            assert!(matches!(
                flow.take_callback(&callback, now),
                Err(Error::InvalidProtocol)
            ));
        }
        let callback = format!("{CALLBACK}?state={state}&code=valid");
        assert!(flow.take_callback(&callback, now).is_ok());
        assert!(matches!(
            flow.take_callback(&callback, now),
            Err(Error::AuthRequired)
        ));
    }

    #[test]
    fn cancellation_expiry_and_process_death_drop_verifier_and_state() {
        let mut dead = flow();
        let now = Instant::now();
        let url = dead.begin(now).unwrap();
        let old_state = state(&url);
        let callback = format!("{CALLBACK}?state={old_state}&code=x");
        assert!(matches!(
            dead.take_callback(&callback, now + LOGIN_TTL),
            Err(Error::Deadline)
        ));
        drop(dead);
        let mut restarted = flow();
        assert!(matches!(
            restarted.take_callback(&callback, now),
            Err(Error::AuthRequired)
        ));
        let current = state(&restarted.begin(now).unwrap());
        assert_ne!(current, old_state);
        let denied = format!("{CALLBACK}?state={current}&error=access_denied");
        assert!(matches!(
            restarted.take_callback(&denied, now),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            restarted.take_callback(&denied, now),
            Err(Error::AuthRequired)
        ));
        let current = state(&restarted.begin(now).unwrap());
        restarted.cancel();
        assert!(matches!(
            restarted.take_callback(&format!("{CALLBACK}?state={current}&code=x"), now),
            Err(Error::AuthRequired)
        ));
    }

    #[test]
    fn code_exchange_uses_registered_client_pkce_no_secret_and_keeps_scope_omission() {
        let mut flow = flow();
        let cancelled = AtomicBool::new(false);
        let now = Instant::now();
        let mut budget = Budget {
            deadline: now + LOGIN_TTL,
            cancelled: &cancelled,
        };
        let state = state(&flow.begin(now).unwrap());
        let callback = format!("{CALLBACK}?state={state}&code=only-once");
        let credential = flow
            .complete_with(&callback, &mut budget, |request, _| {
                assert_eq!(request.uri().to_string(), TOKEN);
                assert!(!request.headers().contains_key("authorization"));
                let body: BTreeMap<_, _> = url::form_urlencoded::parse(request.body()).collect();
                assert_eq!(body["client_id"], "registered-client");
                assert_eq!(body["code"], "only-once");
                assert!(body["code_verifier"].len() >= 43);
                assert!(!body.contains_key("client_secret"));
                Ok(ureq::http::Response::builder()
                    .status(200)
                    .header("content-type", "application/json")
                    .body(br#"{"access_token":"y0__fixture","token_type":"bearer"}"#.to_vec())
                    .unwrap())
            })
            .unwrap();
        assert_eq!(credential.client_id(), "registered-client");
        assert_eq!(credential.reported_scope(), None);
        assert_eq!(credential.expires_at(), None);
        assert!(matches!(
            flow.complete_with(&callback, &mut budget, |_, _| unreachable!()),
            Err(Error::AuthRequired)
        ));
        assert!(matches!(
            Credential::from_platform_disk_oauth(
                Component::new("client").unwrap(),
                "a.b.c".to_owned(),
                None,
                None,
                Some(DISK_SCOPE)
            ),
            Err(Error::AuthRequired)
        ));
        assert!(matches!(
            Credential::from_platform_disk_oauth(
                Component::new("client").unwrap(),
                "fixture".to_owned(),
                None,
                None,
                Some("cloud_api:disk.read")
            ),
            Err(Error::AuthRequired)
        ));
    }
}

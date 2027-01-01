//! Scripted refresh seam for tests: an `OAuthStore` whose token-endpoint
//! POST is replaced by a canned result, so a caller's tests can drive every
//! `refresh_if_due` outcome without a real identity provider. The whole
//! module is compiled only under `cfg(any(test, feature = "test-utils"))`;
//! the feature is enabled through dev-dependencies alone, so a production
//! build carries no override.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::RwLock;

use crate::oauth::file_io;
use crate::oauth::providers::{AuthParams, OAuthFlow};
use crate::oauth::types::{AccountInfo, SecretToken, TokenRecord, unix_now};
use crate::oauth::{OAuthError, OAuthResult};

use super::{Inner, OAuthStore, TokenCache};

/// What the scripted token endpoint answers on the next refresh POST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptedRefresh {
    /// The refresh succeeds and mints a record with this access token and
    /// an expiry one hour from now.
    Mint(String),
    /// As [`Self::Mint`], with this account id recorded the way a Codex
    /// refresh records the token's account claim, and no session id.
    MintWithAccount(String, String),
    /// The refresh succeeds and mints this access token, this refresh token
    /// and this lifetime in seconds; without one the stored expiry is the
    /// time of issue, as the provider flows store it.
    MintPair {
        /// The new access token.
        access: String,
        /// The refresh token that replaces the spent one.
        refresh: String,
        /// The lifetime the endpoint names, if any.
        expires_in: Option<u64>,
    },
    /// The identity provider refuses the refresh token itself.
    RefreshExpired,
    /// The token endpoint answers without an access token.
    NoToken,
    /// The POST fails at the transport layer (connection reset, DNS).
    Transient,
    /// The token endpoint answers with this HTTP status, formatted the way
    /// the provider flows report it (`"{status} {url}"`).
    TokenEndpoint(u16),
}

impl ScriptedRefresh {
    /// The `refresh_token` result this script stands for.
    pub(crate) fn to_result(&self) -> OAuthResult<TokenRecord> {
        match self {
            Self::Mint(access) => Ok(token_record(access, unix_now() + 3600)),
            Self::MintWithAccount(access, account) => {
                let mut record = token_record(access, unix_now() + 3600);
                record.account.account_id = Some(account.clone());
                Ok(record)
            }
            Self::MintPair {
                access,
                refresh,
                expires_in,
            } => {
                let mut record = token_record(access, unix_now() + expires_in.unwrap_or(0));
                record.refresh_token = SecretToken::new(refresh);
                record.obtained_at_unix = unix_now();
                Ok(record)
            }
            Self::RefreshExpired => Err(OAuthError::RefreshExpired("scripted".into())),
            Self::NoToken => Err(OAuthError::TokenEndpoint(
                "token response missing access_token".into(),
            )),
            Self::Transient => Err(OAuthError::Network("scripted upstream outage".into())),
            Self::TokenEndpoint(status) => Err(OAuthError::TokenEndpoint(format!(
                "{status} https://idp.example/token"
            ))),
        }
    }
}

/// A synthetic token record with `access` as its access token.
pub(in crate::oauth) fn token_record(access: &str, expires_at_unix: u64) -> TokenRecord {
    TokenRecord {
        access_token: SecretToken::new(access),
        refresh_token: SecretToken::new("rtok-xyz"),
        token_type: "Bearer".into(),
        expires_at_unix,
        scopes: vec!["user:inference".into()],
        account: AccountInfo::default(),
        obtained_at_unix: 0,
        session_id: None,
        cloud_project_id: None,
    }
}

/// A token endpoint in process, for a test whose answer depends on the
/// refresh token spent or takes time to arrive.
#[async_trait]
pub trait TokenEndpoint: std::fmt::Debug + Send + Sync {
    /// Answer one refresh POST that spends `refresh_token`.
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh;
}

/// Token-endpoint stand-in that answers every refresh POST from a mutable
/// script and counts the POSTs it received. Shared by every provider on
/// the store it is installed in.
#[derive(Debug)]
pub struct ScriptedRefreshFlow {
    script: Mutex<ScriptedRefresh>,
    /// Answers one POST in the place of the script or endpoint.
    next: Mutex<Option<ScriptedRefresh>>,
    endpoint: Option<Arc<dyn TokenEndpoint>>,
    posts: AtomicU32,
}

impl ScriptedRefreshFlow {
    /// A flow that answers with `script` until [`Self::set_script`]
    /// changes it.
    pub const fn new(script: ScriptedRefresh) -> Self {
        Self {
            script: Mutex::new(script),
            next: Mutex::new(None),
            endpoint: None,
            posts: AtomicU32::new(0),
        }
    }

    /// A flow that has `endpoint` answer every refresh POST. The script is
    /// not used.
    pub fn answered_by(endpoint: Arc<dyn TokenEndpoint>) -> Self {
        Self {
            endpoint: Some(endpoint),
            ..Self::new(ScriptedRefresh::Transient)
        }
    }

    /// Replace the answer for every later refresh POST.
    pub fn set_script(&self, script: ScriptedRefresh) {
        *self.script.lock().expect("script mutex poisoned") = script;
    }

    /// Answer the next refresh POST, and only that one, with `script`.
    pub fn answer_next_with(&self, script: ScriptedRefresh) {
        *self.next.lock().expect("next mutex poisoned") = Some(script);
    }

    /// Refresh POSTs received so far.
    pub fn post_count(&self) -> u32 {
        self.posts.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl OAuthFlow for ScriptedRefreshFlow {
    fn provider_id(&self) -> &'static str {
        "scripted"
    }
    fn display_name(&self) -> &'static str {
        "Scripted refresh"
    }
    fn auth_url(&self, _params: &AuthParams<'_>) -> url::Url {
        unimplemented!("the scripted flow only answers refresh POSTs")
    }
    fn manual_redirect_url(&self) -> &'static str {
        "https://example.invalid/callback"
    }
    async fn exchange_code(
        &self,
        _http: &reqwest::Client,
        _code: &str,
        _verifier: &str,
        _state: &str,
        _redirect_uri: &str,
    ) -> OAuthResult<TokenRecord> {
        unimplemented!("the scripted flow only answers refresh POSTs")
    }
    async fn refresh_token(
        &self,
        _http: &reqwest::Client,
        spent: &TokenRecord,
    ) -> OAuthResult<TokenRecord> {
        self.posts.fetch_add(1, Ordering::SeqCst);
        let next = self.next.lock().expect("next mutex poisoned").take();
        if let Some(script) = next {
            return script.to_result();
        }
        if let Some(endpoint) = &self.endpoint {
            return endpoint
                .answer(spent.refresh_token.expose())
                .await
                .to_result();
        }
        let script = self.script.lock().expect("script mutex poisoned").clone();
        script.to_result()
    }
}

impl OAuthStore {
    /// Open the store at `path` like [`OAuthStore::open`], but answer every
    /// refresh POST from `flow` instead of the provider's token endpoint.
    #[doc(hidden)]
    pub async fn open_with_scripted_refresh_for_tests(
        path: impl Into<PathBuf>,
        flow: Arc<ScriptedRefreshFlow>,
    ) -> OAuthResult<Self> {
        let path: PathBuf = path.into();
        file_io::remove_leftover_temp_files(&path).await;
        let cf = file_io::load(&path).await?;
        let http = Self::build_http_client()?;
        let flow: Arc<dyn OAuthFlow> = flow;
        Ok(Self {
            inner: Arc::new(Inner {
                path,
                file: Arc::new(RwLock::new(TokenCache::new(cf))),
                load_error: std::sync::RwLock::new(None),
                last_read_error: std::sync::RwLock::default(),
                http,
                refresh_locks: std::sync::Mutex::new(BTreeMap::new()),
                reload_gen: AtomicU64::new(0),
                refresh_cooldowns: std::sync::Mutex::new(BTreeMap::new()),
                adopted_seats: std::sync::Mutex::default(),
                unsaved: super::unsaved::UnsavedLogins::default(),
                under_way: super::under_way::UnderWay::default(),
                refresh_flow: Some(flow),
                now_override: AtomicU64::new(0),
                lock_wait_override_ms: AtomicU64::new(0),
                requires_request_record: AtomicBool::new(false),
                #[cfg(test)]
                reload_read_gate: None,
            }),
        })
    }

    /// [`OAuthStore::open_or_degraded`] with every refresh POST answered from
    /// `flow`.
    #[doc(hidden)]
    pub async fn open_or_degraded_with_scripted_refresh_for_tests(
        path: impl Into<PathBuf>,
        flow: Arc<ScriptedRefreshFlow>,
    ) -> OAuthResult<Self> {
        let store = Self::open_or_degraded(path).await?;
        let mut inner = Arc::into_inner(store.inner).expect("nothing else holds a new store");
        inner.refresh_flow = Some(flow);
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// Pin the refresh-cooldown clock to `now` unix seconds (`0` restores
    /// the wall clock). Governs the cooldown window only: whether a token
    /// is due or expired is always judged against the wall clock.
    #[doc(hidden)]
    pub fn set_cooldown_clock_for_tests(&self, now: u64) {
        self.inner.now_override.store(now, Ordering::SeqCst);
    }

    /// Let `seconds` of the life of `seat`'s token pass in memory. The caller
    /// changes the file alike. Nothing the store remembers changes, unlike with
    /// a reload, which can end every pause.
    #[doc(hidden)]
    pub async fn age_login_for_tests(&self, seat: &str, seconds: u64) {
        let mut cache = self.inner.file.write().await;
        cache.age_for_tests(seat, seconds);
        self.inner.unsaved.age_for_tests(seat, seconds);
    }

    /// Have every later update of the credentials file wait `wait` at most for
    /// its lock.
    #[doc(hidden)]
    pub fn set_lock_wait_for_tests(&self, wait: std::time::Duration) {
        let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        self.inner
            .lock_wait_override_ms
            .store(wait_ms, Ordering::SeqCst);
    }

    pub(super) fn lock_wait_for_tests(&self) -> Option<std::time::Duration> {
        match self.inner.lock_wait_override_ms.load(Ordering::SeqCst) {
            0 => None,
            wait_ms => Some(std::time::Duration::from_millis(wait_ms)),
        }
    }

    /// Make every later token read or rejection through
    /// [`crate::SecretStore`] panic outside a client request's
    /// [`crate::oauth::token_scope`]. For tests whose every token is a
    /// request's: a path that lost the record fails there instead of
    /// falling back to the rule for callers with no request.
    #[doc(hidden)]
    pub fn require_request_record_for_tests(&self) {
        self.inner
            .requires_request_record
            .store(true, Ordering::SeqCst);
    }

    pub(super) fn assert_request_record(&self) {
        assert!(
            !self.inner.requires_request_record.load(Ordering::SeqCst)
                || crate::oauth::token_scope::is_entered(),
            "a stored login's token was used on a request path that carries no token record"
        );
    }

    /// The pinned cooldown clock, or `None` when the wall clock applies.
    pub(super) fn pinned_now(&self) -> Option<u64> {
        match self.inner.now_override.load(Ordering::SeqCst) {
            0 => None,
            pinned => Some(pinned),
        }
    }
}

#[cfg(test)]
#[path = "scripted_tests.rs"]
mod scripted_tests;

//! Configured sign-in establishes identity; review JSON never establishes authorship.
use crate::storage::{digest, id, now, AppError, Store, User};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use turso::params;

#[derive(Clone)]
pub struct AllowlistConfig {
    pub path: std::path::PathBuf,
    pub session_seconds: i64,
    pub secure_cookie: bool,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    SysAdmin,
    #[default]
    User,
    #[serde(rename = "Read Only User")]
    ReadOnly,
}
impl Role {
    fn is_user(&self) -> bool {
        *self == Self::User
    }
    pub fn permits(self, method: &http::Method, path: &str) -> bool {
        if path.starts_with("/api/admin/") || path.starts_with("/api/static-data") { return self == Self::SysAdmin; }
        if self != Self::ReadOnly { return true; }
        if matches!(*method, http::Method::GET | http::Method::HEAD) { return true; }
        if *method != http::Method::POST { return false; }
        if path == "/api/dashboard/preferences" { return true; }
        for prefix in ["/api/analyses/", "/api/jobs/"] {
            if let Some((id, action)) = path.strip_prefix(prefix).and_then(|p| p.split_once('/')) {
                return !id.is_empty() && matches!(action, "view" | "presence" | "incidents/export" | "cluster-view/export" | "pivot" | "pivot/export" | "session/save");
            }
        }
        false
    }
}

/// An entry of the user list (APP_EMAIL_ALLOWLIST), as stored in its JSON file.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AllowedUser {
    pub email: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Role::is_user")]
    pub role: Role,
}
/// The user list file's size limit.
pub const ALLOWLIST_LIMIT: usize = 1024 * 1024;
/// Checks a user list file and returns its entries in file order, emails trimmed and in
/// lower case, names trimmed. Errors name the entry, for people editing the file.
pub fn parse_allowlist(bytes: &[u8]) -> Result<Vec<AllowedUser>> {
    ensure!(bytes.len() <= ALLOWLIST_LIMIT, "Email allowlist exceeds 1 MiB");
    let entries: Vec<AllowedUser> = serde_json::from_slice(bytes)
        .map_err(|e| anyhow::anyhow!("Invalid email allowlist JSON: {e}"))?;
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let number = index + 1;
            let email = entry.email.trim().to_lowercase();
            let name = entry.name.trim().to_owned();
            ensure!(
                crate::workflow::valid_email(&email),
                "Entry {number}: “{email}” is not a valid email address"
            );
            ensure!(
                !name.is_empty() && name.len() <= 200 && !name.chars().any(char::is_control),
                "Entry {number} ({email}): the name must be 1–200 characters, without line breaks"
            );
            ensure!(
                seen.insert(email.clone()),
                "Entry {number}: {email} is listed more than once (capitalization is ignored)"
            );
            Ok(AllowedUser { email, name, role: entry.role })
        })
        .collect()
}
impl AllowlistConfig {
    async fn users(&self) -> Result<HashMap<String, AllowedUser>> {
        use tokio::io::AsyncReadExt;
        let file = tokio::fs::File::open(&self.path)
            .await
            .context("Cannot read email allowlist")?;
        let mut bytes = Vec::new();
        file.take(ALLOWLIST_LIMIT as u64 + 1).read_to_end(&mut bytes).await?;
        Ok(parse_allowlist(&bytes)?
            .into_iter()
            .map(|user| (user.email.clone(), user))
            .collect())
    }
}

#[derive(Clone)]
pub struct EntraConfig {
    pub tenant: String,
    pub client: String,
    pub secret: String,
    pub redirect: String,
    pub allow_guests: bool,
    pub session_seconds: i64,
}
impl EntraConfig {
    pub fn from_env() -> Result<Option<Self>> {
        let Some(tenant) = std::env::var("ENTRA_TENANT_ID").ok() else {
            return Ok(None);
        };
        uuid::Uuid::parse_str(&tenant)?;
        let get = |k| std::env::var(k).with_context(|| format!("Missing {k}"));
        let redirect = get("ENTRA_REDIRECT_URL")?;
        let url = url::Url::parse(&redirect)?;
        let callback = format!("{}/auth/callback", crate::config::base_path());
        ensure!(
            url.scheme() == "https" && url.path() == callback,
            "ENTRA_REDIRECT_URL must be HTTPS with the {callback} path"
        );
        let session_seconds = get("APP_SESSION_SECONDS")?.parse::<i64>()?;
        ensure!(
            (300..=86400).contains(&session_seconds),
            "APP_SESSION_SECONDS must be 300–86400"
        );
        Ok(Some(Self {
            tenant,
            client: get("ENTRA_CLIENT_ID")?,
            secret: get("ENTRA_CLIENT_SECRET")?,
            redirect,
            allow_guests: get("ENTRA_ALLOW_GUESTS")?.parse()?,
            session_seconds,
        }))
    }
}
/// APP_AUTH_MODE=proxy-jwt: a reverse proxy signs users in and passes a signed JWT in the
/// Authorization header of every request; the app verifies it against the issuer's keys.
#[derive(Clone)]
pub struct ProxyJwtConfig {
    pub issuer: String,
    pub audience: String,
    pub jwks_url: String,
    /// APP_EMAIL_ALLOWLIST: the user list, which gives roles.
    pub user_list: Option<std::path::PathBuf>,
    /// APP_JWT_LISTED_ONLY: only people on the user list may use the application.
    pub listed_only: bool,
}
impl ProxyJwtConfig {
    pub fn from_env() -> Result<Self> {
        let get = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .with_context(|| format!("{k} is required when APP_AUTH_MODE is proxy-jwt"))
        };
        let jwks_url = get("APP_JWT_JWKS_URL")?;
        ensure!(
            url::Url::parse(&jwks_url).is_ok_and(|u| {
                u.scheme() == "https"
                    || u.scheme() == "http"
                        && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            }),
            "APP_JWT_JWKS_URL must be an https:// URL (http:// only on this machine)"
        );
        let listed_only = match std::env::var("APP_JWT_LISTED_ONLY").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
            "" | "false" => false,
            "true" => true,
            _ => anyhow::bail!("APP_JWT_LISTED_ONLY must be true or false"),
        };
        let user_list = std::env::var_os("APP_EMAIL_ALLOWLIST")
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from);
        ensure!(
            !listed_only || user_list.is_some(),
            "APP_JWT_LISTED_ONLY=true needs APP_EMAIL_ALLOWLIST, the list of people who may use the application"
        );
        Ok(Self {
            issuer: get("APP_JWT_ISSUER")?,
            audience: get("APP_JWT_AUDIENCE")?,
            jwks_url,
            user_list,
            listed_only,
        })
    }
}
/// Public keys from a JWKS URL; refreshed hourly, or sooner when a token names an unknown key.
struct SigningKeys {
    url: String,
    fetched: i64,
    keys: JwkSet,
}
#[derive(Deserialize)]
struct ProxyClaims {
    #[serde(default)]
    email: String,
    #[serde(default)]
    given_name: String,
    #[serde(default)]
    family_name: String,
    exp: i64,
}
struct Pending {
    verifier: String,
    nonce: String,
    expires: i64,
}
pub struct Auth {
    pub config: Option<EntraConfig>,
    pub allowlist: Option<AllowlistConfig>,
    store: Arc<Store>,
    client: reqwest::Client,
    pending: Mutex<HashMap<String, Pending>>,
    keys: tokio::sync::RwLock<Option<SigningKeys>>,
    pub proxy: Option<ProxyJwtConfig>,
    /// Verified proxy tokens (by digest) and the session they stand for, until the given time.
    proxy_sessions: Mutex<HashMap<String, (i64, Session)>>,
    /// Serializes creating a proxy user's CSRF token, so that each user has exactly one.
    proxy_csrf: tokio::sync::Mutex<()>,
}
#[derive(Clone, Serialize)]
pub struct Session {
    pub role: Role,
    pub user: User,
    pub csrf: String,
    pub expires: i64,
    /// Signed in by the reverse proxy (proxy-jwt): the app has no sign-in or sign-out of its own.
    #[serde(rename = "signedInByProxy")]
    pub by_proxy: bool,
}
#[derive(Clone, Deserialize)]
struct Claims {
    tid: String,
    oid: String,
    nonce: String,
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    preferred_username: String,
    #[serde(default)]
    acct: Option<i64>,
}
#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
}
impl Auth {
    pub async fn from_env(store: Arc<Store>) -> Result<Self> {
        match std::env::var("APP_AUTH_MODE")
            .unwrap_or_else(|_| "entra".into())
            .as_str()
        {
            "entra" => Self::new(store, EntraConfig::from_env()?),
            "allowlist" => {
                Self::with_allowlist(
                    store,
                    AllowlistConfig {
                        path: std::env::var("APP_EMAIL_ALLOWLIST")
                            .context("APP_EMAIL_ALLOWLIST is required for allowlist sign-in")?
                            .into(),
                        session_seconds: crate::config::number(
                            "APP_SESSION_SECONDS",
                            28800,
                            300,
                            86400,
                        )? as i64,
                        secure_cookie: std::env::var("APP_COOKIE_SECURE")
                            .unwrap_or_else(|_| "true".into())
                            .parse()
                            .context("APP_COOKIE_SECURE must be true or false")?,
                    },
                )
                .await
            }
            "proxy-jwt" => {
                let auth = Self::with_proxy(store, ProxyJwtConfig::from_env()?, ca_bundle()?)?;
                // Like allowlist sign-in, a missing or invalid list stops startup.
                if let Some(path) = auth.proxy.as_ref().and_then(|p| p.user_list.clone()) {
                    AllowlistConfig { path, session_seconds: 28800, secure_cookie: true }.users().await?;
                }
                Ok(auth)
            }
            _ => anyhow::bail!("APP_AUTH_MODE must be entra, allowlist or proxy-jwt"),
        }
    }
    pub async fn with_allowlist(store: Arc<Store>, config: AllowlistConfig) -> Result<Self> {
        ensure!(
            (300..=86400).contains(&config.session_seconds),
            "Invalid session lifetime"
        );
        config.users().await?;
        let mut auth = Self::new(store, None)?;
        auth.allowlist = Some(config);
        Ok(auth)
    }
    /// `ca` adds trusted root certificates (PEM) for the JWKS URL, e.g. an internal company CA.
    pub fn with_proxy(store: Arc<Store>, config: ProxyJwtConfig, ca: Option<Vec<u8>>) -> Result<Self> {
        let mut auth = Self::new(store, None)?;
        if let Some(pem) = ca {
            let mut client = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none());
            for certificate in reqwest::Certificate::from_pem_bundle(&pem)
                .context("APP_JWT_CA_FILE must contain PEM certificates")?
            {
                client = client.add_root_certificate(certificate);
            }
            auth.client = client.build()?;
        }
        auth.proxy = Some(config);
        Ok(auth)
    }
    pub fn session_cookie(&self, token: &str, lifetime: i64) -> String {
        let secure = if self.allowlist.as_ref().is_none_or(|c| c.secure_cookie) {
            "; Secure"
        } else {
            ""
        };
        format!("app_session={token}; Path={}; HttpOnly{secure}; SameSite=Lax; Max-Age={lifetime}", cookie_path())
    }
    pub async fn email_login(&self, email: &str) -> Result<String> {
        let config = self.allowlist.as_ref().ok_or(AppError::Forbidden)?;
        let email = email.trim().to_lowercase();
        let users = config.users().await?;
        let name = users.get(&email).ok_or(AppError::Forbidden)?;
        let user = self
            .store
            .user(&format!("allowlist:{email}"), &name.name, &email)
            .await?;
        let token = self.issue(&user, config.session_seconds).await?;
        Ok(self.session_cookie(&token, config.session_seconds))
    }
    pub fn new(store: Arc<Store>, config: Option<EntraConfig>) -> Result<Self> {
        Ok(Self {
            config,
            allowlist: None,
            store,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            pending: Mutex::new(HashMap::new()),
            keys: tokio::sync::RwLock::new(None),
            proxy: None,
            proxy_sessions: Mutex::new(HashMap::new()),
            proxy_csrf: tokio::sync::Mutex::new(()),
        })
    }
    pub fn login(&self) -> Result<(String, String)> {
        let cfg = self
            .config
            .as_ref()
            .context("Entra sign-in is not configured. Contact the application operator.")?;
        let state = id();
        let verifier = format!("{}{}", id().replace('-', ""), id().replace('-', ""));
        let nonce = id();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|_, p| p.expires > now());
        ensure!(
            pending.len() < 1000,
            "Too many pending sign-ins. Retry shortly."
        );
        pending.insert(
            state.clone(),
            Pending {
                verifier,
                nonce: nonce.clone(),
                expires: now() + 600,
            },
        );
        let mut url = url::Url::parse(&format!(
            "https://login.microsoftonline.com/{}/oauth2/v2.0/authorize",
            cfg.tenant
        ))?;
        url.query_pairs_mut().extend_pairs([
            ("client_id", cfg.client.as_str()),
            ("response_type", "code"),
            ("redirect_uri", cfg.redirect.as_str()),
            ("scope", "openid profile email"),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ]);
        Ok((
            url.into(),
            format!("login_state={state}; Path={}/auth; HttpOnly; Secure; SameSite=Lax; Max-Age=600", crate::config::base_path()),
        ))
    }
    pub async fn callback(&self, state: &str, code: &str, cookie_state: &str) -> Result<String> {
        ensure!(
            !state.is_empty() && state == cookie_state,
            "Invalid login state"
        );
        let pending = self
            .pending
            .lock()
            .unwrap()
            .remove(state)
            .context("Login expired or already used")?;
        ensure!(pending.expires > now(), "Login expired");
        let cfg = self.config.as_ref().context("Entra not configured")?;
        let token: TokenResponse = self
            .client
            .post(format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                cfg.tenant
            ))
            .form(&[
                ("client_id", cfg.client.as_str()),
                ("client_secret", cfg.secret.as_str()),
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", cfg.redirect.as_str()),
                ("code_verifier", pending.verifier.as_str()),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let header = decode_header(&token.id_token)?;
        ensure!(
            header.alg == Algorithm::RS256,
            "Unsupported identity signature"
        );
        let kid = header.kid.context("Identity key missing")?;
        let key = self
            .signing_key(
                &format!(
                    "https://login.microsoftonline.com/{}/discovery/v2.0/keys",
                    cfg.tenant
                ),
                &kid,
            )
            .await?
            .context("Unknown identity key")?;
        let (claims, email) = validate_identity(&token.id_token, &key, cfg, &pending.nonce)?;
        let user = self
            .store
            .user(
                &format!("entra:{}:{}", claims.tid, claims.oid),
                &claims.name,
                &email,
            )
            .await?;
        let token = self.issue(&user, cfg.session_seconds).await?;
        Ok(format!(
            "app_session={token}; Path={}; HttpOnly; Secure; SameSite=Lax; Max-Age={}",
            cookie_path(),
            cfg.session_seconds
        ))
    }
    pub async fn issue(&self, user: &User, lifetime: i64) -> Result<String> {
        let token = format!("{}{}", id(), id());
        let _m = self.store.maintenance.read().await;
        let _p = self.store.writers.acquire().await?;
        let c = self.store.connect().await?;
        c.execute(
            "INSERT INTO sessions VALUES(?,?,?,?)",
            params![
                digest(token.as_bytes()),
                user.id.clone(),
                id(),
                now() + lifetime
            ],
        )
        .await?;
        Ok(token)
    }
    /// The key named `kid` from the JWKS at `url`. The keys are fetched at most hourly, or
    /// when a token names an unknown key (rotation), then at most once a minute.
    async fn signing_key(&self, url: &str, kid: &str) -> Result<Option<DecodingKey>> {
        for refresh in [false, true] {
            let fetch = match self.keys.read().await.as_ref() {
                Some(keys) if keys.url == url => {
                    if let Some(key) = keys.keys.find(kid).filter(|_| keys.fetched > now() - 3600) {
                        return Ok(Some(DecodingKey::from_jwk(key)?));
                    }
                    keys.fetched <= now() - 3600 || (refresh && keys.fetched <= now() - 60)
                }
                _ => true,
            };
            if fetch {
                let keys: JwkSet = self
                    .client
                    .get(url)
                    .send()
                    .await
                    .and_then(|r| r.error_for_status())
                    .with_context(|| format!("Cannot load the signing keys from {url}"))?
                    .json()
                    .await
                    .with_context(|| format!("Invalid signing keys from {url}"))?;
                *self.keys.write().await = Some(SigningKeys {
                    url: url.to_owned(),
                    fetched: now(),
                    keys,
                });
            }
        }
        Ok(self
            .keys
            .read()
            .await
            .as_ref()
            .filter(|keys| keys.url == url)
            .and_then(|keys| keys.keys.find(kid))
            .map(DecodingKey::from_jwk)
            .transpose()?)
    }
    /// The signed-in user of a request: from the proxy's token in proxy-jwt mode, else from
    /// the app_session cookie.
    pub async fn session(&self, headers: &http::HeaderMap) -> Result<Session> {
        let mut session = if self.proxy.is_some() {
            self.proxy_session(headers).await?
        } else {
            let cookies = headers
                .get(http::header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            return self.cookie_session(cookies).await;
        };
        session.role = match self.proxy_listing(&session.user.email).await? {
            Some(role) => role,
            None => return Err(not_listed(&session.user.email)),
        };
        Ok(session)
    }
    /// A proxy user's role from the user list. None when they are not on it although
    /// APP_JWT_LISTED_ONLY requires it; the default role when there is no list.
    async fn proxy_listing(&self, email: &str) -> Result<Option<Role>> {
        let cfg = self.proxy.as_ref().context("Proxy sign-in is not configured")?;
        let Some(path) = cfg.user_list.clone() else {
            return Ok(Some(Role::default()));
        };
        let config = AllowlistConfig { path, session_seconds: 28800, secure_cookie: true };
        let role = config.users().await?.get(&email.to_lowercase()).map(|u| u.role);
        Ok(if cfg.listed_only { role } else { Some(role.unwrap_or_default()) })
    }
    async fn proxy_session(&self, headers: &http::HeaderMap) -> Result<Session> {
        let cfg = self.proxy.as_ref().context("Proxy sign-in is not configured")?;
        let token = headers
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim())
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                tracing::debug!("Not signed in: the request has no Authorization bearer token");
                AppError::Unauthorized
            })?;
        let digest = digest(token.as_bytes());
        if let Some((_, session)) = self
            .proxy_sessions
            .lock()
            .unwrap()
            .get(&digest)
            .filter(|(until, _)| *until > now())
        {
            return Ok(session.clone());
        }
        let rejected = |reason: String| {
            tracing::debug!(reason, "Not signed in: the Authorization token was rejected");
            anyhow::Error::from(AppError::Unauthorized)
        };
        let header = decode_header(token).map_err(|e| rejected(e.to_string()))?;
        if header.alg != Algorithm::RS256 {
            return Err(rejected(format!("algorithm {:?} instead of RS256", header.alg)));
        }
        let kid = header.kid.ok_or_else(|| rejected("no kid in the token header".into()))?;
        let key = self
            .signing_key(&cfg.jwks_url, &kid)
            .await
            .inspect_err(|error| tracing::warn!(%error, "Proxy sign-in keys unavailable"))?
            .ok_or_else(|| rejected(format!("key {kid} is not in the JWKS")))?;
        let claims = validate_proxy_token(token, &key, cfg).map_err(|e| rejected(e.to_string()))?;
        let email = claims.email.trim().to_lowercase();
        let name = [claims.given_name.trim(), claims.family_name.trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let name = if name.is_empty() { email.clone() } else { name };
        // People who may not use the application are not registered as users either.
        if self.proxy_listing(&email).await?.is_none() {
            return Err(not_listed(&email));
        }
        let user = self.store.user(&format!("jwt:{email}"), &name, &email).await?;
        let c = self.store.connect().await?;
        let active = c
            .query("SELECT active FROM users WHERE id=?", [user.id.as_str()])
            .await?
            .next()
            .await?
            .map(|row| row.get::<i64>(0))
            .transpose()?;
        if active != Some(1) {
            tracing::debug!("Not signed in: the token's user is inactive");
            return Err(AppError::Unauthorized.into());
        }
        let session = Session {
            role: Role::User,
            csrf: self.proxy_csrf(&user.id).await?,
            user,
            expires: claims.exp,
            by_proxy: true,
        };
        // Verified again after 5 minutes at the latest, so deactivations take effect.
        let mut cache = self.proxy_sessions.lock().unwrap();
        cache.retain(|_, (until, _)| *until > now());
        if cache.len() >= 10_000 {
            cache.clear();
        }
        cache.insert(digest, (claims.exp.min(now() + 300), session.clone()));
        Ok(session)
    }
    /// A proxy user's CSRF token, kept in a session row whose token is never handed out; it
    /// stays the same across token renewals and restarts.
    async fn proxy_csrf(&self, user: &str) -> Result<String> {
        const LIFETIME: i64 = 30 * 86400;
        let _one = self.proxy_csrf.lock().await;
        let c = self.store.connect().await?;
        let existing = c
            .query(
                "SELECT token,csrf,expires FROM sessions WHERE user_id=? AND expires>? ORDER BY expires DESC LIMIT 1",
                params![user, now()],
            )
            .await?
            .next()
            .await?
            .map(|row| Ok::<_, anyhow::Error>((row.get::<String>(0)?, row.get::<String>(1)?, row.get::<i64>(2)?)))
            .transpose()?;
        if let Some((_, csrf, expires)) = &existing
            && *expires > now() + LIFETIME / 2
        {
            return Ok(csrf.clone());
        }
        let _m = self.store.maintenance.read().await;
        let _p = self.store.writers.acquire().await?;
        Ok(match existing {
            Some((token, csrf, _)) => {
                c.execute(
                    "UPDATE sessions SET expires=? WHERE token=?",
                    params![now() + LIFETIME, token],
                )
                .await?;
                csrf
            }
            None => {
                let csrf = id();
                c.execute(
                    "INSERT INTO sessions VALUES(?,?,?,?)",
                    params![digest(id().as_bytes()), user, csrf.clone(), now() + LIFETIME],
                )
                .await?;
                csrf
            }
        })
    }
    /// The role in APP_EMAIL_ALLOWLIST, where configured (the default role otherwise).
    async fn role_from_file(&self, email: &str) -> Result<Role> {
        let Some(path) = std::env::var_os("APP_EMAIL_ALLOWLIST") else {
            return Ok(Role::default());
        };
        let config = AllowlistConfig { path: path.into(), session_seconds: 28800, secure_cookie: true };
        Ok(config.users().await?.get(&email.to_lowercase()).map(|u| u.role).unwrap_or_default())
    }
    pub async fn cookie_session(&self, cookies: &str) -> Result<Session> {
        let token = cookie(cookies, "app_session").ok_or_else(|| {
            tracing::debug!("Not signed in: the request has no app_session cookie");
            AppError::Unauthorized
        })?;
        let c = self.store.connect().await?;
        let row=c.query("SELECT u.id,u.name,u.email,s.csrf,s.expires,u.external_id FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.token=? AND s.expires>? AND u.active=1",params![digest(token.as_bytes()),now()]).await?.next().await?.ok_or_else(|| {
            tracing::debug!("Not signed in: the app_session cookie is unknown or expired, or its user is inactive");
            AppError::Unauthorized
        })?;
        let mut session = Session {
            role: Role::User,
            user: User {
                id: row.get(0)?,
                name: row.get(1)?,
                email: row.get(2)?,
            },
            csrf: row.get(3)?,
            expires: row.get(4)?,
            by_proxy: false,
        };
        if let Some(config) = &self.allowlist {
            ensure!(
                row.get::<String>(5)? == format!("allowlist:{}", session.user.email),
                AppError::Unauthorized
            );
            let entry = config
                .users()
                .await?
                .get(&session.user.email)
                .cloned()
                .ok_or_else(|| {
                    tracing::debug!("Not signed in: the session's user is no longer on the allowlist");
                    AppError::Unauthorized
                })?;
            session.user.name = entry.name;
            session.role = entry.role;
        } else if self.config.is_some() && !row.get::<String>(5)?.starts_with("entra:") {
            return Err(AppError::Unauthorized.into());
        }
        if self.allowlist.is_none() {
            session.role = self.role_from_file(&session.user.email).await?;
        }
        Ok(session)
    }
    pub async fn logout(&self, cookies: &str) -> Result<()> {
        let _m = self.store.maintenance.read().await;
        let _p = self.store.writers.acquire().await?;
        let c = self.store.connect().await?;
        if let Some(token) = cookie(cookies, "app_session") {
            c.execute(
                "DELETE FROM sessions WHERE token=?",
                [digest(token.as_bytes())],
            )
            .await?;
        }
        Ok(())
    }
}
pub fn cookie<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|s| {
        s.trim()
            .split_once('=')
            .filter(|(k, _)| *k == name)
            .map(|(_, v)| v)
    })
}

fn not_listed(email: &str) -> anyhow::Error {
    tracing::debug!("No access: the token's user is not on the user list (APP_JWT_LISTED_ONLY)");
    AppError::NoAccess(format!(
        "{email} has no access to this application. Ask a SysAdmin to add you to its user list."
    ))
    .into()
}

fn validate_proxy_token(token: &str, key: &DecodingKey, cfg: &ProxyJwtConfig) -> Result<ProxyClaims> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[&cfg.audience]);
    validation.set_issuer(&[&cfg.issuer]);
    validation.validate_nbf = true;
    validation.set_required_spec_claims(&["exp", "iss", "aud"]);
    let claims = decode::<ProxyClaims>(token, key, &validation)?.claims;
    ensure!(
        crate::workflow::valid_email(claims.email.trim()),
        "the token has no valid email claim"
    );
    Ok(claims)
}

/// APP_JWT_CA_FILE: extra trusted root certificates (PEM) for the JWKS URL.
fn ca_bundle() -> Result<Option<Vec<u8>>> {
    std::env::var_os("APP_JWT_CA_FILE")
        .filter(|path| !path.is_empty())
        .map(|path| {
            std::fs::read(&path)
                .with_context(|| format!("Cannot read APP_JWT_CA_FILE {}", std::path::Path::new(&path).display()))
        })
        .transpose()
}

fn validate_identity(
    token: &str,
    key: &DecodingKey,
    cfg: &EntraConfig,
    nonce: &str,
) -> Result<(Claims, String)> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[&cfg.client]);
    validation.set_issuer(&[format!(
        "https://login.microsoftonline.com/{}/v2.0",
        cfg.tenant
    )]);
    validation.validate_nbf = true;
    validation.set_required_spec_claims(&["exp", "iss", "aud", "nbf"]);
    let claims = decode::<Claims>(token, key, &validation)?.claims;
    ensure!(
        claims.tid == cfg.tenant && claims.nonce == nonce,
        "Identity tenant or nonce mismatch"
    );
    uuid::Uuid::parse_str(&claims.oid)?;
    ensure!(
        cfg.allow_guests || claims.acct == Some(0),
        "Company-member identity is required. Configure the Entra acct optional claim."
    );
    let email = if claims.email.is_empty() {
        claims.preferred_username.clone()
    } else {
        claims.email.clone()
    };
    ensure!(
        crate::workflow::valid_email(&email),
        "Entra must provide a valid email or email-form username"
    );
    ensure!(
        !claims.name.trim().is_empty(),
        "Entra must provide a display name"
    );
    Ok((claims, email))
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;

/// The session cookie covers the app's own paths only: the published prefix, or the host.
fn cookie_path() -> &'static str {
    match crate::config::base_path() {
        "" => "/",
        base => base,
    }
}

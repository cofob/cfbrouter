mod admin;
mod backend;
mod enrollment;
mod oidc;
mod password;

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::db::Db;
use anyhow::{Context, Result, anyhow, bail, ensure};
use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rand::{TryRngCore, rngs::OsRng};
use ring::aead;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const KEY_PREFIX: &str = "cfbrouter:v1";
const SESSION_TTL_SECONDS: u64 = 60 * 60;
const SESSION_TTL_SECONDS_I64: i64 = 60 * 60;
const INVITATION_TTL_SECONDS: u64 = 10 * 60;
const DEVICE_RESULT_TTL_SECONDS: u64 = 10 * 60;
const MAX_BEARER_LENGTH: usize = 256;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    pub issuer: String,
    #[serde(default)]
    pub device_authorization_endpoint: Option<String>,
    pub web: OidcClientConfig,
    pub device: OidcClientConfig,
    pub access: OidcAccessConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcClientConfig {
    pub client_id: String,
    pub auth_method: String,
    #[serde(default)]
    pub client_secret_file: Option<PathBuf>,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcAccessConfig {
    pub claim_path: Vec<String>,
    pub admin: Vec<String>,
    pub enroll: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordConfig {
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub password_hash: Option<String>,
}

impl PasswordConfig {
    fn resolve(self) -> Result<String> {
        ensure!(
            self.password.is_some() ^ self.password_hash.is_some(),
            "configure exactly one local password or password_hash"
        );
        if let Some(password_hash) = self.password_hash {
            password::validate_password_hash(&password_hash)?;
            return Ok(password_hash);
        }
        hash_password(self.password.as_deref().context("password is missing")?)
    }
}

/// Create a salted Argon2id hash for the local administrator password.
pub fn hash_password(password: &str) -> Result<String> {
    ensure!(
        password.len() >= 12,
        "administrator password must be at least 12 bytes"
    );
    ensure!(password.len() <= 1024, "administrator password is too long");
    let salt =
        SaltString::encode_b64(&random_bytes(16)?).context("could not encode password salt")?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)?
        .to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Access {
    pub app_id: String,
    pub scopes: Vec<String>,
    pub models: Vec<String>,
    pub inboxes: Vec<String>,
}

#[derive(Clone)]
pub struct Auth {
    inner: Arc<AuthInner>,
}

struct AuthInner {
    client: reqwest::Client,
    oidc: Option<OidcProvider>,
    public_url: String,
    public_origin: String,
    secure_cookies: bool,
    hmac_key: Vec<u8>,
    db: Db,
    local_password_hash: Option<String>,
    login_attempts: Mutex<VecDeque<Instant>>,
}

pub(super) struct OidcProvider {
    config: OidcConfig,
    discovery: oidc::Discovery,
    web: oidc::ClientSettings,
    device: oidc::ClientSettings,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct AdminSession {
    pub iss: String,
    pub sub: String,
    pub csrf: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct AgentRecord {
    pub id: String,
    pub owner_iss: Option<String>,
    pub owner_sub: Option<String>,
    pub credential_hmac: String,
    pub created_at: i64,
    pub revoked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct TokenRecord {
    pub id: String,
    pub token_hmac: String,
    pub access: Access,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TokenMetadata {
    pub id: String,
    pub app_id: String,
    pub scopes: Vec<String>,
    pub models: Vec<String>,
    pub inboxes: Vec<String>,
    pub created_at: i64,
}

impl Auth {
    pub(super) fn oidc(&self) -> Result<&OidcProvider> {
        self.inner
            .oidc
            .as_ref()
            .context("OIDC authentication is not configured")
    }

    pub(super) fn local_mode(&self) -> bool {
        self.inner.local_password_hash.is_some()
    }

    pub async fn new(
        config: Option<OidcConfig>,
        local: Option<PasswordConfig>,
        public_url: String,
        hmac_key: Vec<u8>,
        db: Db,
    ) -> Result<Self> {
        ensure!(
            hmac_key.len() >= 32,
            "token HMAC key must contain at least 32 bytes"
        );
        ensure!(
            config.is_some() ^ local.is_some(),
            "configure exactly one admin authentication mode"
        );
        let local_password_hash = local.map(PasswordConfig::resolve).transpose()?;

        let public = reqwest::Url::parse(&public_url).context("invalid public URL")?;
        ensure!(
            public.username().is_empty() && public.password().is_none(),
            "public URL must not include credentials"
        );
        ensure!(
            public.query().is_none() && public.fragment().is_none(),
            "public URL must not include a query or fragment"
        );
        ensure!(
            public.path().is_empty() || public.path() == "/",
            "public URL must use the origin root"
        );
        ensure!(
            is_allowed_url(&public),
            "public URL must use HTTPS (HTTP is allowed for loopback testing)"
        );
        let public_origin = public.origin().ascii_serialization();
        let public_url = public_origin.clone();

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("could not create auth HTTP client")?;
        let provider = match config {
            Some(config) => Some(Self::load_oidc(config, &client).await?),
            None => None,
        };

        Ok(Self {
            inner: Arc::new(AuthInner {
                client,
                oidc: provider,
                public_url,
                public_origin,
                secure_cookies: public.scheme() == "https",
                hmac_key,
                db,
                local_password_hash,
                login_attempts: Mutex::new(VecDeque::new()),
            }),
        })
    }

    fn validate_oidc(config: &OidcConfig) -> Result<()> {
        ensure!(
            !config.web.client_id.trim().is_empty(),
            "OIDC web client ID is empty"
        );
        ensure!(
            !config.device.client_id.trim().is_empty(),
            "OIDC device client ID is empty"
        );
        ensure!(
            !config.access.claim_path.is_empty(),
            "OIDC role claim path is empty"
        );
        ensure!(
            !config.access.admin.is_empty(),
            "OIDC admin role list is empty"
        );
        ensure!(
            !config.access.enroll.is_empty(),
            "OIDC enrollment role list is empty"
        );
        let issuer = reqwest::Url::parse(&config.issuer).context("invalid OIDC issuer URL")?;
        ensure!(
            issuer.username().is_empty() && issuer.password().is_none(),
            "OIDC issuer must not include credentials"
        );
        ensure!(
            issuer.query().is_none() && issuer.fragment().is_none(),
            "OIDC issuer must not include a query or fragment"
        );
        ensure!(
            is_allowed_url(&issuer),
            "OIDC issuer must use HTTPS (HTTP is allowed for loopback testing)"
        );
        Ok(())
    }

    async fn load_oidc(config: OidcConfig, client: &reqwest::Client) -> Result<OidcProvider> {
        Self::validate_oidc(&config)?;
        let discovery_url = format!(
            "{}/.well-known/openid-configuration",
            config.issuer.trim_end_matches('/')
        );

        let discovery: oidc::Discovery = client
            .get(&discovery_url)
            .send()
            .await
            .context("could not fetch OIDC discovery metadata")?
            .error_for_status()
            .context("OIDC discovery returned an error status")?
            .json()
            .await
            .context("could not parse OIDC discovery metadata")?;
        ensure!(
            discovery.issuer == config.issuer,
            "OIDC discovery issuer does not match configured issuer"
        );
        ensure!(
            discovery.device_authorization_endpoint.is_some()
                || config.device_authorization_endpoint.is_some(),
            "OIDC provider does not advertise a device authorization endpoint; configure oidc.device_authorization_endpoint"
        );
        for endpoint in [
            &discovery.authorization_endpoint,
            &discovery.token_endpoint,
            &discovery.jwks_uri,
        ] {
            let parsed = reqwest::Url::parse(endpoint).context("invalid OIDC endpoint URL")?;
            ensure!(
                is_allowed_url(&parsed),
                "OIDC endpoint must use HTTPS (HTTP is allowed for loopback testing)"
            );
            ensure!(
                parsed.username().is_empty() && parsed.password().is_none(),
                "OIDC endpoint URL must not include credentials"
            );
            ensure!(
                parsed.fragment().is_none(),
                "OIDC endpoint URL must not include a fragment"
            );
        }
        let device_endpoint = config
            .device_authorization_endpoint
            .as_ref()
            .or(discovery.device_authorization_endpoint.as_ref())
            .expect("checked device endpoint");
        let parsed_device_endpoint = reqwest::Url::parse(device_endpoint)
            .context("invalid OIDC device authorization endpoint URL")?;
        ensure!(
            is_allowed_url(&parsed_device_endpoint),
            "OIDC device authorization endpoint must use HTTPS (HTTP is allowed for loopback testing)"
        );
        ensure!(
            parsed_device_endpoint.username().is_empty()
                && parsed_device_endpoint.password().is_none(),
            "OIDC device authorization endpoint URL must not include credentials"
        );
        ensure!(
            parsed_device_endpoint.fragment().is_none(),
            "OIDC device authorization endpoint URL must not include a fragment"
        );

        let web = oidc::ClientSettings::load(client, &config.web)
            .await
            .context("could not load OIDC web client settings")?;
        let device = oidc::ClientSettings::load(client, &config.device)
            .await
            .context("could not load OIDC device client settings")?;
        ensure!(
            config.web.scopes.iter().any(|scope| scope == "openid"),
            "OIDC web scopes must include openid"
        );
        ensure!(
            config.device.scopes.iter().any(|scope| scope == "openid"),
            "OIDC device scopes must include openid"
        );

        Ok(OidcProvider {
            config,
            discovery,
            web,
            device,
        })
    }

    pub async fn agent(&self, bearer: &str) -> Result<String> {
        let bearer = normalize_bearer(bearer)?;
        let (agent_id, _) = parse_agent_credential(bearer)?;
        let key = agent_key(agent_id);
        let Some(raw) = self.read_record(&key).await? else {
            bail!("agent credential is invalid or revoked");
        };
        let record: AgentRecord = serde_json::from_str(&raw).context("invalid agent record")?;
        if record.revoked
            || record.id != agent_id
            || !self.verify_hmac(bearer, &record.credential_hmac)
        {
            bail!("agent credential is invalid or revoked");
        }
        Ok(record.id)
    }

    pub async fn authorize(&self, bearer: &str) -> Result<Access> {
        let bearer = normalize_bearer(bearer)?;
        let token_id = parse_app_token_id(bearer)?;
        let Some(raw) = self.read_record(&token_key(token_id)).await? else {
            bail!("application token is invalid or revoked");
        };
        let record: TokenRecord =
            serde_json::from_str(&raw).context("invalid application token record")?;
        if record.id != token_id || !self.verify_hmac(bearer, &record.token_hmac) {
            bail!("application token is invalid or revoked");
        }
        Ok(record.access)
    }

    pub async fn issue(&self, access: Access) -> Result<String> {
        validate_access(&access)?;
        for _ in 0..5 {
            let id = random_urlsafe(12)?;
            let secret = random_urlsafe(32)?;
            let token = format!("sk-cfbrouter-v1-{id}{secret}");
            let record = TokenRecord {
                id: id.clone(),
                token_hmac: self.hmac_encoded(&token)?,
                access: access.clone(),
                created_at: chrono::Utc::now().timestamp(),
            };
            let encoded = serde_json::to_string(&record)?;
            let set_result = self.insert_record(&token_key(&id), &encoded, 0).await?;
            if set_result {
                if let Err(error) = self.index_record("cfbrouter:v1:tokens", &id).await {
                    let _ = self.delete_record(&token_key(&id)).await;
                    return Err(error);
                }
                return Ok(token);
            }
        }
        bail!("could not allocate a unique token ID")
    }

    pub async fn invite(&self) -> Result<String> {
        for _ in 0..5 {
            let invitation = format!("cfbi-v1-{}", random_urlsafe(32)?);
            let digest = self.hmac_encoded(&invitation)?;
            if self
                .insert_record(&invitation_key(&digest), "1", INVITATION_TTL_SECONDS)
                .await?
            {
                return Ok(invitation);
            }
        }
        bail!("could not allocate a unique invitation")
    }

    pub(super) async fn redeem_invitation(&self, invitation: &str) -> Result<()> {
        ensure!(
            invitation.len() == "cfbi-v1-".len() + 43,
            "invitation is invalid or expired"
        );
        ensure!(
            invitation.starts_with("cfbi-v1-"),
            "invitation is invalid or expired"
        );
        let encoded_secret = &invitation["cfbi-v1-".len()..];
        ensure!(
            decode_canonical(encoded_secret, 32).is_some(),
            "invitation is invalid or expired"
        );
        let digest = self.hmac_encoded(invitation)?;
        let key = invitation_key(&digest);
        let value = self.get_del(&key).await?;
        ensure!(value.is_some(), "invitation is invalid or expired");
        Ok(())
    }

    pub(super) async fn create_agent(
        &self,
        owner: Option<(&str, &str)>,
    ) -> Result<(String, String)> {
        for _ in 0..5 {
            let id = Uuid::new_v4().to_string();
            let credential = format!("cfba-v1-{id}-{}", random_urlsafe(32)?);
            let record = AgentRecord {
                id: id.clone(),
                owner_iss: owner.map(|value| value.0.to_owned()),
                owner_sub: owner.map(|value| value.1.to_owned()),
                credential_hmac: self.hmac_encoded(&credential)?,
                created_at: chrono::Utc::now().timestamp(),
                revoked: false,
            };
            let encoded = serde_json::to_string(&record)?;
            if self.insert_record(&agent_key(&id), &encoded, 0).await? {
                if let Err(error) = self.index_record("cfbrouter:v1:agents", &id).await {
                    let _ = self.delete_record(&agent_key(&id)).await;
                    return Err(error);
                }
                return Ok((id, credential));
            }
        }
        bail!("could not allocate a unique agent ID")
    }

    pub(super) async fn list_tokens(&self) -> Result<Vec<TokenMetadata>> {
        let ids = self.token_ids().await?;
        let mut metadata = Vec::new();
        for id in ids {
            let Some(raw) = self.read_record(&token_key(&id)).await? else {
                self.unindex_record("cfbrouter:v1:tokens", &id).await?;
                continue;
            };
            let record: TokenRecord =
                serde_json::from_str(&raw).context("invalid application token record")?;
            metadata.push(TokenMetadata {
                id: record.id,
                app_id: record.access.app_id,
                scopes: record.access.scopes,
                models: record.access.models,
                inboxes: record.access.inboxes,
                created_at: record.created_at,
            });
        }
        metadata.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(metadata)
    }

    pub(super) async fn delete_token(&self, id: &str) -> Result<bool> {
        if decode_canonical(id, 12).is_none() {
            return Ok(false);
        }
        let deleted = self.remove(&token_key(id)).await?;
        self.unindex_record("cfbrouter:v1:tokens", id).await?;
        Ok(deleted)
    }

    pub(super) async fn delete_agent(&self, id: &str) -> Result<bool> {
        let Ok(parsed) = Uuid::parse_str(id) else {
            return Ok(false);
        };
        let normalized = parsed.to_string();
        let deleted = self.remove(&agent_key(&normalized)).await?;
        self.unindex_record("cfbrouter:v1:agents", &normalized)
            .await?;
        Ok(deleted)
    }

    pub(super) fn hmac_encoded(&self, value: &str) -> Result<String> {
        let mut mac = HmacSha256::new_from_slice(&self.inner.hmac_key)
            .map_err(|_| anyhow!("invalid HMAC key"))?;
        mac.update(value.as_bytes());
        Ok(URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
    }

    pub(super) fn verify_hmac(&self, value: &str, encoded_hmac: &str) -> bool {
        let Some(expected) = decode_canonical(encoded_hmac, 32) else {
            return false;
        };
        let Ok(mut mac) = HmacSha256::new_from_slice(&self.inner.hmac_key) else {
            return false;
        };
        mac.update(value.as_bytes());
        mac.verify_slice(&expected).is_ok()
    }

    pub(super) fn seal_secret(&self, plaintext: &[u8]) -> Result<String> {
        seal_secret_with_key(&self.inner.hmac_key, plaintext)
    }

    pub(super) fn open_secret(&self, encoded: &str) -> Result<Vec<u8>> {
        open_secret_with_key(&self.inner.hmac_key, encoded)
    }

    async fn start_session(&self, iss: String, sub: String) -> Result<Response> {
        let session_id = random_urlsafe(32)?;
        let csrf = random_urlsafe(32)?;
        let session = AdminSession {
            iss,
            sub,
            csrf: csrf.clone(),
            expires_at: now() + SESSION_TTL_SECONDS_I64,
        };
        let encoded = serde_json::to_string(&session)?;
        ensure!(
            self.insert_record(&session_key(&session_id), &encoded, SESSION_TTL_SECONDS)
                .await?,
            "could not allocate admin session"
        );
        let mut response = Redirect::to("/admin/").into_response();
        response.headers_mut().append(
            header::SET_COOKIE,
            cookie_header(
                "cfbrouter_session",
                &session_id,
                true,
                self.inner.secure_cookies,
                SESSION_TTL_SECONDS_I64,
            ),
        );
        response.headers_mut().append(
            header::SET_COOKIE,
            cookie_header(
                "cfbrouter_csrf",
                &csrf,
                false,
                self.inner.secure_cookies,
                SESSION_TTL_SECONDS_I64,
            ),
        );
        Ok(response_no_store(response))
    }

    pub(super) async fn admin_session(&self, headers: &HeaderMap) -> Result<Option<AdminSession>> {
        let Some(session_id) = cookie(headers, "cfbrouter_session") else {
            return Ok(None);
        };
        if decode_canonical(session_id, 32).is_none() {
            return Ok(None);
        }
        let Some(raw) = self.read_record(&session_key(session_id)).await? else {
            return Ok(None);
        };
        let Ok(session) = serde_json::from_str::<AdminSession>(&raw) else {
            self.delete_record(&session_key(session_id)).await?;
            return Ok(None);
        };
        let provider_matches = match &self.inner.local_password_hash {
            Some(hash) => {
                session.iss == "cfbrouter-local" && session.sub == local_session_subject(hash)
            }
            None => session.iss == self.oidc()?.config.issuer,
        };
        if !provider_matches {
            self.delete_record(&session_key(session_id)).await?;
            return Ok(None);
        }
        if session.expires_at <= chrono::Utc::now().timestamp() {
            self.delete_record(&session_key(session_id)).await?;
            return Ok(None);
        }
        Ok(Some(session))
    }

    pub(super) fn csrf_valid(&self, headers: &HeaderMap, session: &AdminSession) -> bool {
        let Some(origin) = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
        else {
            return false;
        };
        if origin != self.inner.public_origin {
            return false;
        }
        let Some(header_token) = headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok())
        else {
            return false;
        };
        let Some(cookie_token) = cookie(headers, "cfbrouter_csrf") else {
            return false;
        };
        constant_time_equal(header_token, cookie_token)
            && constant_time_equal(header_token, &session.csrf)
    }
}

pub(super) fn local_session_subject(password_hash: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, password_hash.as_bytes());
    format!("local:{}", URL_SAFE_NO_PAD.encode(digest.as_ref()))
}

pub fn routes(auth: Auth) -> Router {
    let admin_routes = Router::new()
        .route("/api/admin/v1/invitations", post(admin::create_invitation))
        .route(
            "/api/admin/v1/tokens",
            post(admin::create_token).get(admin::list_tokens),
        )
        .route("/api/admin/v1/tokens/{id}", delete(admin::delete_token))
        .route("/api/admin/v1/agents/{id}", delete(admin::delete_agent))
        .route_layer(middleware::from_fn_with_state(auth.clone(), admin_guard));

    let mut auth_routes = Router::new()
        .route("/auth/logout", post(oidc::logout))
        .route("/_internal/admin-session", get(oidc::admin_session_check))
        .route("/v1/agent/enrollment", post(enrollment::start))
        .route("/v1/agent/enrollment/poll", post(enrollment::poll));
    if auth.inner.local_password_hash.is_some() {
        auth_routes = auth_routes
            .route("/auth/design.css", get(crate::admin::auth_asset))
            .route("/auth/fonts/Manrope.woff2", get(crate::admin::auth_asset))
            .route(
                "/auth/login",
                get(password::login_page).post(password::login),
            );
        auth_routes = auth_routes.route(
            "/auth/device",
            get(enrollment::local_device_page).post(enrollment::local_device_approve),
        );
    } else {
        auth_routes = auth_routes
            .route("/auth/login", get(oidc::login))
            .route("/auth/callback", get(oidc::callback));
    }
    auth_routes.merge(admin_routes).with_state(auth)
}

pub async fn admin_guard(State(auth): State<Auth>, req: Request, next: Next) -> Response {
    let session = match auth.admin_session(req.headers()).await {
        Ok(Some(session)) => session,
        Ok(None)
            if req.method() == Method::GET && matches!(req.uri().path(), "/admin" | "/admin/") =>
        {
            return Redirect::to("/auth/login").into_response();
        }
        Ok(None) => return StatusCode::UNAUTHORIZED.into_response(),
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    if !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        && !auth.csrf_valid(req.headers(), &session)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

fn is_allowed_url(url: &reqwest::Url) -> bool {
    if url.scheme() == "https" {
        return true;
    }
    if url.scheme() != "http" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

fn random_urlsafe(bytes: usize) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes(bytes)?))
}

fn random_bytes(bytes: usize) -> Result<Vec<u8>> {
    let mut buffer = vec![0_u8; bytes];
    OsRng
        .try_fill_bytes(&mut buffer)
        .map_err(|_| anyhow!("operating system random generator failed"))?;
    Ok(buffer)
}

fn encryption_key(hmac_key: &[u8]) -> Result<aead::LessSafeKey> {
    let mut derivation =
        HmacSha256::new_from_slice(hmac_key).map_err(|_| anyhow!("invalid HMAC key"))?;
    derivation.update(b"cfbrouter:v1:device-enrollment-result-encryption");
    let encryption_key = derivation.finalize().into_bytes();
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &encryption_key)
        .map_err(|_| anyhow!("could not create encryption key"))?;
    Ok(aead::LessSafeKey::new(unbound))
}

fn seal_secret_with_key(hmac_key: &[u8], plaintext: &[u8]) -> Result<String> {
    ensure!(plaintext.len() <= 4096, "secret payload is too large");
    let key = encryption_key(hmac_key)?;
    let nonce_bytes = random_bytes(aead::NONCE_LEN)?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce_bytes)
        .map_err(|_| anyhow!("could not create encryption nonce"))?;
    let mut encrypted = plaintext.to_vec();
    key.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut encrypted)
        .map_err(|_| anyhow!("could not encrypt secret payload"))?;
    let mut packed = nonce_bytes;
    packed.extend_from_slice(&encrypted);
    Ok(URL_SAFE_NO_PAD.encode(packed))
}

fn open_secret_with_key(hmac_key: &[u8], encoded: &str) -> Result<Vec<u8>> {
    ensure!(encoded.len() <= 8192, "secret payload is too large");
    let mut packed = URL_SAFE_NO_PAD
        .decode(encoded)
        .context("encrypted secret payload has invalid encoding")?;
    ensure!(
        packed.len() >= aead::NONCE_LEN + aead::MAX_TAG_LEN,
        "encrypted secret payload is truncated"
    );
    let key = encryption_key(hmac_key)?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&packed[..aead::NONCE_LEN])
        .map_err(|_| anyhow!("encrypted secret payload has an invalid nonce"))?;
    let plaintext = key
        .open_in_place(nonce, aead::Aad::empty(), &mut packed[aead::NONCE_LEN..])
        .map_err(|_| anyhow!("encrypted secret payload authentication failed"))?;
    Ok(plaintext.to_vec())
}

fn decode_canonical(value: &str, expected_bytes: usize) -> Option<Vec<u8>> {
    let decoded = URL_SAFE_NO_PAD.decode(value).ok()?;
    if decoded.len() != expected_bytes || URL_SAFE_NO_PAD.encode(&decoded) != value {
        return None;
    }
    Some(decoded)
}

fn parse_app_token_id(token: &str) -> Result<&str> {
    const PREFIX: &str = "sk-cfbrouter-v1-";
    let payload = token
        .strip_prefix(PREFIX)
        .ok_or_else(|| anyhow!("invalid application token"))?;
    ensure!(payload.len() == 16 + 43, "invalid application token");
    let id = &payload[..16];
    let secret = &payload[16..];
    ensure!(
        decode_canonical(id, 12).is_some(),
        "invalid application token"
    );
    ensure!(
        decode_canonical(secret, 32).is_some(),
        "invalid application token"
    );
    Ok(id)
}

fn parse_agent_credential(token: &str) -> Result<(&str, &str)> {
    const PREFIX: &str = "cfba-v1-";
    let payload = token
        .strip_prefix(PREFIX)
        .ok_or_else(|| anyhow!("invalid agent credential"))?;
    ensure!(payload.len() == 36 + 1 + 43, "invalid agent credential");
    let agent_id = &payload[..36];
    ensure!(payload.as_bytes()[36] == b'-', "invalid agent credential");
    ensure!(
        Uuid::parse_str(agent_id).is_ok(),
        "invalid agent credential"
    );
    let secret = &payload[37..];
    ensure!(
        decode_canonical(secret, 32).is_some(),
        "invalid agent credential"
    );
    Ok((agent_id, secret))
}

fn normalize_bearer(input: &str) -> Result<&str> {
    ensure!(input.len() <= MAX_BEARER_LENGTH, "credential is invalid");
    let input = input.trim();
    let token = if let Some((scheme, value)) = input.split_once(' ') {
        ensure!(
            scheme.eq_ignore_ascii_case("Bearer"),
            "authorization scheme is invalid"
        );
        ensure!(
            !value.is_empty() && !value.contains(' '),
            "credential is invalid"
        );
        value
    } else {
        input
    };
    ensure!(!token.is_empty(), "credential is invalid");
    Ok(token)
}

fn validate_access(access: &Access) -> Result<()> {
    ensure!(!access.app_id.trim().is_empty(), "application ID is empty");
    ensure!(access.app_id.len() <= 128, "application ID is too long");
    for (name, values) in [
        ("scope", &access.scopes),
        ("model", &access.models),
        ("inbox", &access.inboxes),
    ] {
        ensure!(values.len() <= 256, "too many {name} permissions");
        ensure!(
            values
                .iter()
                .all(|value| !value.trim().is_empty() && value.len() <= 256),
            "invalid {name} permission"
        );
    }
    Ok(())
}

fn constant_time_equal(left: &str, right: &str) -> bool {
    left.len() == right.len() && bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

pub(super) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let value = headers.get(header::COOKIE)?.to_str().ok()?;
    value.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

pub(super) fn session_key(id: &str) -> String {
    format!("{KEY_PREFIX}:session:{id}")
}

pub(super) fn agent_key(id: &str) -> String {
    format!("{KEY_PREFIX}:agent:{id}")
}

pub(super) fn invitation_key(digest: &str) -> String {
    format!("{KEY_PREFIX}:invitation:{digest}")
}

pub(super) fn token_key(id: &str) -> String {
    format!("{KEY_PREFIX}:token:{id}")
}

pub(super) fn device_key(digest: &str) -> String {
    format!("{KEY_PREFIX}:device:{digest}")
}

pub(super) fn device_lock_key(digest: &str) -> String {
    format!("{KEY_PREFIX}:device-lock:{digest}")
}

pub(super) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub(super) fn response_no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) fn api_error(status: StatusCode, message: &'static str) -> Response {
    response_no_store((status, axum::Json(serde_json::json!({"error": message}))).into_response())
}

pub(super) fn cookie_header(
    name: &str,
    value: &str,
    http_only: bool,
    secure: bool,
    max_age: i64,
) -> HeaderValue {
    let mut rendered = format!("{name}={value}; Path=/; SameSite=Lax; Max-Age={max_age}");
    if http_only {
        rendered.push_str("; HttpOnly");
    }
    if secure {
        rendered.push_str("; Secure");
    }
    HeaderValue::from_str(&rendered).expect("generated cookie header is valid")
}

pub(super) fn clear_cookie_header(name: &str, http_only: bool, secure: bool) -> HeaderValue {
    cookie_header(name, "", http_only, secure, 0)
}

pub(super) fn unavailable() -> Response {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "service unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_token_parser_requires_canonical_id_and_secret() {
        let id = URL_SAFE_NO_PAD.encode([7_u8; 12]);
        let secret = URL_SAFE_NO_PAD.encode([9_u8; 32]);
        let token = format!("sk-cfbrouter-v1-{id}{secret}");
        assert_eq!(parse_app_token_id(&token).unwrap(), id);
        assert!(parse_app_token_id(&format!("{token}x")).is_err());
        assert!(parse_app_token_id(&token.to_ascii_uppercase()).is_err());
    }

    #[test]
    fn agent_credential_parser_requires_canonical_secret() {
        let id = Uuid::new_v4().to_string();
        let secret = URL_SAFE_NO_PAD.encode([5_u8; 32]);
        let credential = format!("cfba-v1-{id}-{secret}");
        let (parsed_id, parsed_secret) = parse_agent_credential(&credential).unwrap();
        assert_eq!(parsed_id, id);
        assert_eq!(parsed_secret, secret);
        assert!(parse_agent_credential(&format!("{credential}x")).is_err());
    }

    #[test]
    fn access_permissions_reject_empty_and_oversized_values() {
        let valid = Access {
            app_id: "demo".to_owned(),
            scopes: vec!["jobs:submit".to_owned()],
            models: vec!["model-a".to_owned()],
            inboxes: vec!["results".to_owned()],
        };
        assert!(validate_access(&valid).is_ok());
        let invalid = Access {
            app_id: " ".to_owned(),
            ..valid
        };
        assert!(validate_access(&invalid).is_err());
    }

    #[test]
    fn csrf_comparison_rejects_different_lengths_and_values() {
        assert!(constant_time_equal("token", "token"));
        assert!(!constant_time_equal("token", "tokens"));
        assert!(!constant_time_equal("token", "Token"));
    }

    #[test]
    fn device_enrollment_result_is_authenticated_encrypted_at_rest() {
        let key = [11_u8; 32];
        let plaintext = br#"{"agent_id":"agent","credential":"device-secret"}"#;
        let sealed = seal_secret_with_key(&key, plaintext).unwrap();
        assert_ne!(sealed.as_bytes(), plaintext);
        assert_eq!(open_secret_with_key(&key, &sealed).unwrap(), plaintext);

        let mut packed = URL_SAFE_NO_PAD.decode(sealed).unwrap();
        let last = packed.len() - 1;
        packed[last] ^= 1;
        let corrupted = URL_SAFE_NO_PAD.encode(packed);
        assert!(open_secret_with_key(&key, &corrupted).is_err());
    }
}

use anyhow::{Context, Result, anyhow, ensure};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{digest, signature};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::form_urlencoded;

use super::{
    AdminSession, Auth, OidcAccessConfig, OidcClientConfig, api_error, clear_cookie_header, cookie,
    cookie_header, now, random_urlsafe, response_no_store, session_key,
};

const OIDC_STATE_TTL_SECONDS: u64 = 5 * 60;
const OIDC_STATE_TTL_SECONDS_I64: i64 = 5 * 60;
const OIDC_STATE_COOKIE: &str = "cfbrouter_oidc_state";

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub device_authorization_endpoint: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct ClientSettings {
    pub client_id: String,
    pub auth_method: String,
    pub client_secret: Option<String>,
    pub scopes: Vec<String>,
}

impl ClientSettings {
    pub async fn load(client: &reqwest::Client, config: &OidcClientConfig) -> Result<Self> {
        ensure!(
            matches!(
                config.auth_method.as_str(),
                "client_secret_basic" | "client_secret_post" | "none"
            ),
            "OIDC auth_method must be client_secret_basic, client_secret_post, or none"
        );
        ensure!(!config.scopes.is_empty(), "OIDC client scopes are empty");
        ensure!(
            config
                .scopes
                .iter()
                .all(|scope| !scope.trim().is_empty() && !scope.contains(char::is_whitespace)),
            "OIDC client has an invalid scope"
        );
        let client_secret = match (&config.auth_method[..], &config.client_secret_file) {
            ("none", _) => None,
            (_, Some(path)) => {
                let raw = tokio::fs::read_to_string(path).await.with_context(|| {
                    format!("could not read OIDC client secret file {}", path.display())
                })?;
                let secret = raw.trim_end_matches(['\r', '\n']).to_owned();
                ensure!(!secret.is_empty(), "OIDC client secret file is empty");
                Some(secret)
            }
            (_, None) => {
                anyhow::bail!("OIDC client_secret_file is required for configured auth_method")
            }
        };
        let _ = client;
        Ok(Self {
            client_id: config.client_id.clone(),
            auth_method: config.auth_method.clone(),
            client_secret,
            scopes: config.scopes.clone(),
        })
    }
}

#[derive(Debug, Deserialize)]
struct JwtHeader {
    alg: String,
    kid: Option<String>,
    typ: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Deserialize)]
struct Jwk {
    kty: String,
    kid: Option<String>,
    #[serde(rename = "use")]
    key_use: Option<String>,
    alg: Option<String>,
    n: Option<String>,
    e: Option<String>,
    crv: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct VerifiedClaims {
    pub iss: String,
    pub sub: String,
    pub roles: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TokenResponse {
    pub id_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenEndpointFailure {
    error: Option<String>,
}

#[derive(Debug)]
pub(super) enum TokenError {
    OAuth(String),
    Failure,
}

#[derive(Serialize, Deserialize)]
struct OidcTransaction {
    nonce: String,
    code_verifier: String,
}

#[derive(Deserialize)]
pub(super) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

impl Auth {
    #[allow(clippy::too_many_lines)]
    pub(super) async fn verify_id_token(
        &self,
        raw: &str,
        client_id: &str,
        expected_nonce: Option<&str>,
    ) -> Result<VerifiedClaims> {
        ensure!(raw.len() <= 16 * 1024, "OIDC ID token is too large");
        let mut segments = raw.split('.');
        let encoded_header = segments.next().context("invalid OIDC ID token")?;
        let encoded_payload = segments.next().context("invalid OIDC ID token")?;
        let encoded_signature = segments.next().context("invalid OIDC ID token")?;
        ensure!(segments.next().is_none(), "invalid OIDC ID token");
        let header_bytes = URL_SAFE_NO_PAD
            .decode(encoded_header)
            .context("invalid OIDC ID token header")?;
        let payload_bytes = URL_SAFE_NO_PAD
            .decode(encoded_payload)
            .context("invalid OIDC ID token claims")?;
        let signature_bytes = URL_SAFE_NO_PAD
            .decode(encoded_signature)
            .context("invalid OIDC ID token signature")?;
        let header: JwtHeader =
            serde_json::from_slice(&header_bytes).context("invalid OIDC ID token header")?;
        ensure!(
            header.typ.as_deref().is_none_or(|value| value == "JWT"),
            "unsupported OIDC token type"
        );
        let kid = header
            .kid
            .as_deref()
            .context("OIDC ID token has no key ID")?;
        ensure!(
            matches!(header.alg.as_str(), "RS256" | "ES256" | "EdDSA"),
            "unsupported OIDC ID token algorithm"
        );

        let jwks: Jwks = self
            .inner
            .client
            .get(&self.inner.discovery.jwks_uri)
            .send()
            .await
            .context("could not fetch OIDC signing keys")?
            .error_for_status()
            .context("OIDC signing key endpoint returned an error status")?
            .json()
            .await
            .context("could not parse OIDC signing keys")?;
        let key = jwks
            .keys
            .iter()
            .find(|key| {
                key.kid.as_deref() == Some(kid)
                    && key.key_use.as_deref().is_none_or(|value| value == "sig")
                    && key.alg.as_deref().is_none_or(|value| value == header.alg)
            })
            .context("OIDC signing key was not found")?;
        let signing_input = format!("{encoded_header}.{encoded_payload}");
        verify_signature(key, &header.alg, signing_input.as_bytes(), &signature_bytes)?;

        let claims: Value =
            serde_json::from_slice(&payload_bytes).context("invalid OIDC ID token claims")?;
        ensure!(
            claims.get("iss").and_then(Value::as_str) == Some(self.inner.config.issuer.as_str()),
            "OIDC ID token issuer mismatch"
        );
        ensure!(
            audience_contains(&claims, client_id),
            "OIDC ID token audience mismatch"
        );
        if audience_count(&claims) > 1 || claims.get("azp").is_some() {
            ensure!(
                claims.get("azp").and_then(Value::as_str) == Some(client_id),
                "OIDC ID token authorized party mismatch"
            );
        }
        let issued_at = claims
            .get("iat")
            .and_then(Value::as_i64)
            .context("OIDC ID token has no valid issued-at time")?;
        let expires_at = claims
            .get("exp")
            .and_then(Value::as_i64)
            .context("OIDC ID token has no valid expiry")?;
        let current_time = now();
        ensure!(
            issued_at <= current_time + 60,
            "OIDC ID token was issued in the future"
        );
        ensure!(
            expires_at > current_time && expires_at > issued_at,
            "OIDC ID token has expired"
        );
        if let Some(not_before) = claims.get("nbf").and_then(Value::as_i64) {
            ensure!(
                not_before <= current_time + 60,
                "OIDC ID token is not yet valid"
            );
        }
        if let Some(expected_nonce) = expected_nonce {
            ensure!(
                claims.get("nonce").and_then(Value::as_str) == Some(expected_nonce),
                "OIDC ID token nonce mismatch"
            );
        }
        let subject = claims
            .get("sub")
            .and_then(Value::as_str)
            .context("OIDC ID token has no subject")?;
        ensure!(!subject.is_empty(), "OIDC ID token has an empty subject");
        let roles = role_claims(&claims, &self.inner.config.access)?;
        Ok(VerifiedClaims {
            iss: self.inner.config.issuer.clone(),
            sub: subject.to_owned(),
            roles,
        })
    }

    pub(super) async fn request_tokens(
        &self,
        client: &ClientSettings,
        params: &[(String, String)],
    ) -> std::result::Result<TokenResponse, TokenError> {
        let mut form = params.to_vec();
        if client.auth_method != "client_secret_basic" {
            form.push(("client_id".to_owned(), client.client_id.clone()));
        }
        let mut request = self
            .inner
            .client
            .post(&self.inner.discovery.token_endpoint)
            .form(&form);
        match client.auth_method.as_str() {
            "client_secret_basic" => {
                let secret = client.client_secret.as_deref().ok_or(TokenError::Failure)?;
                let username = form_urlencoded::byte_serialize(client.client_id.as_bytes())
                    .collect::<String>();
                let password =
                    form_urlencoded::byte_serialize(secret.as_bytes()).collect::<String>();
                let credentials = base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    format!("{username}:{password}"),
                );
                let value = format!("Basic {credentials}");
                let header = reqwest::header::HeaderValue::from_str(&value)
                    .map_err(|_| TokenError::Failure)?;
                request = request.header(reqwest::header::AUTHORIZATION, header);
            }
            "client_secret_post" | "none" => {
                if client.auth_method == "client_secret_post" {
                    let secret = client.client_secret.as_deref().ok_or(TokenError::Failure)?;
                    form.push(("client_secret".to_owned(), secret.to_owned()));
                    request = self
                        .inner
                        .client
                        .post(&self.inner.discovery.token_endpoint)
                        .form(&form);
                }
            }
            _ => return Err(TokenError::Failure),
        }
        let response = request.send().await.map_err(|_| TokenError::Failure)?;
        if !response.status().is_success() {
            let failure = response.json::<TokenEndpointFailure>().await.ok();
            return Err(TokenError::OAuth(
                failure
                    .and_then(|value| value.error)
                    .unwrap_or_else(|| "token_endpoint_error".to_owned()),
            ));
        }
        response.json().await.map_err(|_| TokenError::Failure)
    }
}

pub(super) async fn login(State(auth): State<Auth>) -> Response {
    let result = async {
        let state = random_urlsafe(32)?;
        let nonce = random_urlsafe(32)?;
        let verifier = random_urlsafe(32)?;
        let challenge =
            URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
        let transaction = OidcTransaction {
            nonce,
            code_verifier: verifier,
        };
        let value = serde_json::to_string(&transaction)?;
        let key = format!("cfbrouter:v1:oidc-state:{state}");
        ensure!(
            auth.redis_set_nx(&key, &value, OIDC_STATE_TTL_SECONDS)
                .await?,
            "could not allocate OIDC state"
        );

        let mut destination = reqwest::Url::parse(&auth.inner.discovery.authorization_endpoint)?;
        destination
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &auth.inner.web.client_id)
            .append_pair(
                "redirect_uri",
                &format!("{}/auth/callback", auth.inner.public_url),
            )
            .append_pair("scope", &auth.inner.web.scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("nonce", &transaction.nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");

        let mut response = Redirect::to(destination.as_str()).into_response();
        response.headers_mut().insert(
            header::SET_COOKIE,
            cookie_header(
                OIDC_STATE_COOKIE,
                &state,
                true,
                auth.inner.secure_cookies,
                OIDC_STATE_TTL_SECONDS_I64,
            ),
        );
        Ok::<_, anyhow::Error>(response_no_store(response))
    }
    .await;
    result.unwrap_or_else(|_| super::unavailable())
}

pub(super) async fn callback(
    State(auth): State<Auth>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let result = callback_inner(&auth, &headers, query).await;
    result.unwrap_or_else(|_| {
        let mut response = api_error(StatusCode::UNAUTHORIZED, "OIDC login failed");
        response.headers_mut().append(
            header::SET_COOKIE,
            clear_cookie_header(OIDC_STATE_COOKIE, true, auth.inner.secure_cookies),
        );
        response
    })
}

#[allow(clippy::too_many_lines)]
async fn callback_inner(
    auth: &Auth,
    headers: &HeaderMap,
    query: CallbackQuery,
) -> Result<Response> {
    if query.error.is_some() {
        anyhow::bail!("OIDC provider rejected login");
    }
    let state = query.state.as_deref().context("OIDC state is missing")?;
    let code = query
        .code
        .as_deref()
        .context("OIDC authorization code is missing")?;
    ensure!(
        state.len() == 43 && code.len() <= 4096,
        "invalid OIDC callback parameters"
    );
    let cookie_state =
        cookie(headers, OIDC_STATE_COOKIE).context("OIDC state cookie is missing")?;
    ensure!(
        super::constant_time_equal(state, cookie_state),
        "OIDC state cookie mismatch"
    );
    let state_key = format!("cfbrouter:v1:oidc-state:{state}");
    let mut connection = auth.inner.redis.clone();
    let transaction_raw: Option<String> = redis::cmd("GETDEL")
        .arg(state_key)
        .query_async(&mut connection)
        .await
        .context("could not consume OIDC state")?;
    let transaction: OidcTransaction = serde_json::from_str(
        transaction_raw
            .as_deref()
            .context("OIDC state expired or was already used")?,
    )
    .context("invalid OIDC transaction")?;

    let params = vec![
        ("grant_type".to_owned(), "authorization_code".to_owned()),
        ("code".to_owned(), code.to_owned()),
        (
            "redirect_uri".to_owned(),
            format!("{}/auth/callback", auth.inner.public_url),
        ),
        ("code_verifier".to_owned(), transaction.code_verifier),
    ];
    let token_response = auth
        .request_tokens(&auth.inner.web, &params)
        .await
        .map_err(|_| anyhow!("OIDC token exchange failed"))?;
    let id_token = token_response
        .id_token
        .context("OIDC token response has no ID token")?;
    let claims = auth
        .verify_id_token(
            &id_token,
            &auth.inner.web.client_id,
            Some(&transaction.nonce),
        )
        .await?;
    ensure!(
        claims.roles.iter().any(|role| auth
            .inner
            .config
            .access
            .admin
            .iter()
            .any(|allowed| allowed == role)),
        "OIDC user does not have the admin role"
    );

    let session_id = random_urlsafe(32)?;
    let csrf = random_urlsafe(32)?;
    let session = AdminSession {
        iss: claims.iss,
        sub: claims.sub,
        csrf: csrf.clone(),
        expires_at: now() + super::SESSION_TTL_SECONDS_I64,
    };
    let encoded = serde_json::to_string(&session)?;
    ensure!(
        auth.redis_set_nx(
            &session_key(&session_id),
            &encoded,
            super::SESSION_TTL_SECONDS
        )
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
            auth.inner.secure_cookies,
            super::SESSION_TTL_SECONDS_I64,
        ),
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        cookie_header(
            "cfbrouter_csrf",
            &csrf,
            false,
            auth.inner.secure_cookies,
            super::SESSION_TTL_SECONDS_I64,
        ),
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        clear_cookie_header(OIDC_STATE_COOKIE, true, auth.inner.secure_cookies),
    );
    Ok(response_no_store(response))
}

pub(super) async fn logout(State(auth): State<Auth>, headers: HeaderMap) -> Response {
    let result = async {
        let session_id =
            cookie(&headers, "cfbrouter_session").context("admin session is missing")?;
        let session = auth
            .admin_session(&headers)
            .await?
            .context("admin session is invalid")?;
        ensure!(
            auth.csrf_valid(&headers, &session),
            "CSRF validation failed"
        );
        auth.redis_del(&session_key(session_id)).await?;
        let mut response = StatusCode::NO_CONTENT.into_response();
        response.headers_mut().append(
            header::SET_COOKIE,
            clear_cookie_header("cfbrouter_session", true, auth.inner.secure_cookies),
        );
        response.headers_mut().append(
            header::SET_COOKIE,
            clear_cookie_header("cfbrouter_csrf", false, auth.inner.secure_cookies),
        );
        Ok::<_, anyhow::Error>(response_no_store(response))
    }
    .await;
    result.unwrap_or_else(|_| api_error(StatusCode::FORBIDDEN, "forbidden"))
}

pub(super) async fn admin_session_check(State(auth): State<Auth>, headers: HeaderMap) -> Response {
    match auth.admin_session(&headers).await {
        Ok(Some(_)) => response_no_store(StatusCode::NO_CONTENT.into_response()),
        Ok(None) => StatusCode::UNAUTHORIZED.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

fn verify_signature(
    key: &Jwk,
    alg: &str,
    signing_input: &[u8],
    signature_bytes: &[u8],
) -> Result<()> {
    match (alg, key.kty.as_str()) {
        ("RS256", "RSA") => {
            let modulus = decode_jwk(key.n.as_deref().context("RSA key has no modulus")?)?;
            let exponent = decode_jwk(key.e.as_deref().context("RSA key has no exponent")?)?;
            ensure!(
                (256..=1024).contains(&modulus.len()),
                "OIDC RSA signing key has an invalid size"
            );
            signature::RsaPublicKeyComponents {
                n: &modulus,
                e: &exponent,
            }
            .verify(
                &signature::RSA_PKCS1_2048_8192_SHA256,
                signing_input,
                signature_bytes,
            )
            .map_err(|_| anyhow!("OIDC ID token signature is invalid"))?;
        }
        ("ES256", "EC") => {
            ensure!(
                key.crv.as_deref() == Some("P-256"),
                "unsupported OIDC EC signing curve"
            );
            let x = decode_jwk(key.x.as_deref().context("EC key has no x coordinate")?)?;
            let y = decode_jwk(key.y.as_deref().context("EC key has no y coordinate")?)?;
            ensure!(
                x.len() == 32 && y.len() == 32,
                "OIDC EC signing key has an invalid size"
            );
            let mut point = Vec::with_capacity(65);
            point.push(4);
            point.extend_from_slice(&x);
            point.extend_from_slice(&y);
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
                .verify(signing_input, signature_bytes)
                .map_err(|_| anyhow!("OIDC ID token signature is invalid"))?;
        }
        ("EdDSA", "OKP") => {
            ensure!(
                key.crv.as_deref() == Some("Ed25519"),
                "unsupported OIDC OKP signing curve"
            );
            let public_key = decode_jwk(key.x.as_deref().context("EdDSA key has no public key")?)?;
            ensure!(
                public_key.len() == 32,
                "OIDC EdDSA signing key has an invalid size"
            );
            signature::UnparsedPublicKey::new(&signature::ED25519, public_key)
                .verify(signing_input, signature_bytes)
                .map_err(|_| anyhow!("OIDC ID token signature is invalid"))?;
        }
        _ => anyhow::bail!("OIDC signing key type does not match ID token algorithm"),
    }
    Ok(())
}

fn decode_jwk(value: &str) -> Result<Vec<u8>> {
    let decoded = URL_SAFE_NO_PAD
        .decode(value)
        .context("invalid OIDC JWK encoding")?;
    ensure!(
        !decoded.is_empty() && URL_SAFE_NO_PAD.encode(&decoded) == value,
        "invalid OIDC JWK encoding"
    );
    Ok(decoded)
}

fn audience_contains(claims: &Value, client_id: &str) -> bool {
    match claims.get("aud") {
        Some(Value::String(value)) => value == client_id,
        Some(Value::Array(values)) => values.iter().any(|value| value.as_str() == Some(client_id)),
        _ => false,
    }
}

fn audience_count(claims: &Value) -> usize {
    match claims.get("aud") {
        Some(Value::String(_)) => 1,
        Some(Value::Array(values)) => values.len(),
        _ => 0,
    }
}

fn role_claims(claims: &Value, config: &OidcAccessConfig) -> Result<Vec<String>> {
    let mut value = claims;
    for key in &config.claim_path {
        value = value.get(key).context("OIDC role claim is missing")?;
    }
    match value {
        Value::String(role) if !role.is_empty() => Ok(vec![role.clone()]),
        Value::Array(values) => Ok(values
            .iter()
            .filter_map(Value::as_str)
            .filter(|role| !role.is_empty())
            .map(str::to_owned)
            .collect()),
        _ => anyhow::bail!("OIDC role claim has an unsupported value"),
    }
}

#[allow(clippy::too_many_lines)]
pub(super) async fn device_authorization(
    auth: &Auth,
    nonce: &str,
) -> Result<DeviceAuthorizationResponse> {
    let endpoint = auth
        .inner
        .config
        .device_authorization_endpoint
        .as_ref()
        .or(auth.inner.discovery.device_authorization_endpoint.as_ref())
        .context("OIDC device authorization endpoint is unavailable")?;
    let mut form = vec![
        ("client_id".to_owned(), auth.inner.device.client_id.clone()),
        ("scope".to_owned(), auth.inner.device.scopes.join(" ")),
        ("nonce".to_owned(), nonce.to_owned()),
    ];
    let mut request = auth.inner.client.post(endpoint);
    match auth.inner.device.auth_method.as_str() {
        "client_secret_basic" => {
            let secret = auth
                .inner
                .device
                .client_secret
                .as_deref()
                .context("OIDC device client secret is unavailable")?;
            let username = form_urlencoded::byte_serialize(auth.inner.device.client_id.as_bytes())
                .collect::<String>();
            let password = form_urlencoded::byte_serialize(secret.as_bytes()).collect::<String>();
            let credentials = base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                format!("{username}:{password}"),
            );
            request = request.header(
                reqwest::header::AUTHORIZATION,
                format!("Basic {credentials}"),
            );
            form.remove(0);
        }
        "client_secret_post" => {
            form.push((
                "client_secret".to_owned(),
                auth.inner
                    .device
                    .client_secret
                    .clone()
                    .context("OIDC device client secret is unavailable")?,
            ));
        }
        "none" => {}
        _ => anyhow::bail!("unsupported OIDC device client authentication method"),
    }
    let response = request
        .form(&form)
        .send()
        .await
        .context("could not start OIDC device authorization")?;
    ensure!(
        response.status().is_success(),
        "OIDC device authorization was rejected"
    );
    let result: DeviceAuthorizationResponse = response
        .json()
        .await
        .context("could not parse OIDC device authorization response")?;
    ensure!(
        result.device_code.len() <= 4096,
        "OIDC device response has an oversized device code"
    );
    ensure!(
        result.user_code.len() <= 128,
        "OIDC device response has an oversized user code"
    );
    ensure!(
        result.verification_uri.len() <= 8192,
        "OIDC device response has an oversized verification URI"
    );
    ensure!(
        !result.device_code.is_empty(),
        "OIDC device response has no device code"
    );
    ensure!(
        !result.user_code.is_empty(),
        "OIDC device response has no user code"
    );
    ensure!(
        result.expires_in > 0 && result.expires_in <= 3600,
        "OIDC device response has an invalid expiry"
    );
    ensure!(
        result.interval.unwrap_or(5) <= 60,
        "OIDC device response has an invalid polling interval"
    );
    let verification_uri = reqwest::Url::parse(&result.verification_uri)
        .context("OIDC device response has an invalid verification URI")?;
    ensure!(
        super::is_allowed_url(&verification_uri),
        "OIDC verification URI must use HTTPS (HTTP is allowed for loopback testing)"
    );
    ensure!(
        verification_uri.username().is_empty() && verification_uri.password().is_none(),
        "OIDC verification URI must not include credentials"
    );
    if let Some(complete) = &result.verification_uri_complete {
        ensure!(
            complete.len() <= 8192,
            "OIDC device response has an oversized complete verification URI"
        );
        let complete_uri = reqwest::Url::parse(complete)
            .context("OIDC device response has an invalid complete verification URI")?;
        ensure!(
            super::is_allowed_url(&complete_uri),
            "OIDC complete verification URI must use HTTPS (HTTP is allowed for loopback testing)"
        );
        ensure!(
            complete_uri.username().is_empty() && complete_uri.password().is_none(),
            "OIDC complete verification URI must not include credentials"
        );
    }
    Ok(result)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct DeviceAuthorizationResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    #[serde(default)]
    pub interval: Option<u64>,
}

pub(super) fn token_params(device_code: &str) -> Vec<(String, String)> {
    vec![
        (
            "grant_type".to_owned(),
            "urn:ietf:params:oauth:grant-type:device_code".to_owned(),
        ),
        ("device_code".to_owned(), device_code.to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_claim_path_accepts_nested_string_arrays() {
        let claims = serde_json::json!({"realm_access": {"roles": ["cfbrouter-admin", "other"]}});
        let config = OidcAccessConfig {
            claim_path: vec!["realm_access".to_owned(), "roles".to_owned()],
            admin: vec!["cfbrouter-admin".to_owned()],
            enroll: vec!["cfbrouter-enroll".to_owned()],
        };
        assert_eq!(
            role_claims(&claims, &config).unwrap(),
            ["cfbrouter-admin", "other"]
        );
    }

    #[test]
    fn role_claim_path_fails_closed_when_missing_or_malformed() {
        let config = OidcAccessConfig {
            claim_path: vec!["groups".to_owned()],
            admin: vec!["cfbrouter-admin".to_owned()],
            enroll: vec!["cfbrouter-enroll".to_owned()],
        };
        assert!(role_claims(&serde_json::json!({}), &config).is_err());
        assert!(role_claims(&serde_json::json!({"groups": 123}), &config).is_err());
    }

    #[test]
    fn audience_requires_exact_client_id() {
        let valid = serde_json::json!({"aud": ["web-client", "other"], "azp": "web-client"});
        let invalid = serde_json::json!({"aud": "web-client-other"});
        assert!(audience_contains(&valid, "web-client"));
        assert!(!audience_contains(&invalid, "web-client"));
        assert_eq!(audience_count(&valid), 2);
    }
}

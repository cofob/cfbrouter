use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

use super::oidc::{self, TokenError};
use super::{Auth, api_error, device_key, device_lock_key, now, random_urlsafe, response_no_store};

const MAX_DEVICE_POLL_INTERVAL_SECONDS: u64 = 60;
const MAX_DEVICE_POLL_INTERVAL_I64: i64 = 60;
const DEVICE_LOCK_TTL_SECONDS: u64 = 30;

#[derive(Deserialize)]
pub(super) struct StartRequest {
    #[serde(default)]
    invitation: Option<String>,
}

#[derive(Serialize)]
struct EnrollmentCredential {
    agent_id: String,
    credential: String,
}

#[derive(Serialize)]
struct DeviceStart {
    poll_token: String,
    verification_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    verification_uri_complete: Option<String>,
    user_code: String,
    interval: u64,
    expires_in: u64,
}

#[derive(Deserialize)]
pub(super) struct PollRequest {
    poll_token: String,
}

#[derive(Serialize)]
struct PendingResponse {
    status: &'static str,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DeviceState {
    device_code: String,
    nonce: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    interval: i64,
    next_poll_at: i64,
    expires_at: i64,
    completed: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct EnrollmentCredentialRecord {
    agent_id: String,
    credential: String,
}

pub(super) async fn start(State(auth): State<Auth>, Json(input): Json<StartRequest>) -> Response {
    if let Some(invitation) = input.invitation {
        return match auth.redeem_invitation(&invitation).await {
            Ok(()) => match auth.create_agent(None).await {
                Ok((agent_id, credential)) => response_no_store(
                    Json(EnrollmentCredential {
                        agent_id,
                        credential,
                    })
                    .into_response(),
                ),
                Err(_) => api_error(StatusCode::SERVICE_UNAVAILABLE, "could not enroll agent"),
            },
            Err(_) => api_error(StatusCode::FORBIDDEN, "invitation is invalid or expired"),
        };
    }

    match start_device_flow(&auth).await {
        Ok(body) => response_no_store(Json(body).into_response()),
        Err(StartDeviceError::Limited) => api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many device enrollment attempts",
        ),
        Err(StartDeviceError::Failure) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not start device enrollment",
        ),
    }
}

enum StartDeviceError {
    Limited,
    Failure,
}

async fn start_device_flow(auth: &Auth) -> std::result::Result<DeviceStart, StartDeviceError> {
    let poll_token = random_urlsafe(32).map_err(|_| StartDeviceError::Failure)?;
    let digest = auth
        .hmac_encoded(&poll_token)
        .map_err(|_| StartDeviceError::Failure)?;
    match auth.reserve_device_flow(&digest).await {
        Ok(true) => {}
        Ok(false) => return Err(StartDeviceError::Limited),
        Err(_) => return Err(StartDeviceError::Failure),
    }
    let result = start_reserved_device_flow(auth, poll_token, digest.clone()).await;
    if result.is_err() {
        let _ = auth.release_device_flow(&digest).await;
    }
    result.map_err(|_| StartDeviceError::Failure)
}

async fn start_reserved_device_flow(
    auth: &Auth,
    poll_token: String,
    digest: String,
) -> Result<DeviceStart> {
    let nonce = random_urlsafe(32)?;
    let device = oidc::device_authorization(auth, &nonce).await?;
    auth.set_device_flow_expiry(&digest, device.expires_in)
        .await?;
    let interval = device
        .interval
        .unwrap_or(5)
        .clamp(1, MAX_DEVICE_POLL_INTERVAL_SECONDS);
    let interval_seconds = i64::try_from(interval).context("invalid OIDC polling interval")?;
    let expires_at =
        now() + i64::try_from(device.expires_in).context("invalid OIDC device expiry")?;
    let state = DeviceState {
        device_code: device.device_code,
        nonce,
        user_code: device.user_code.clone(),
        verification_uri: device.verification_uri.clone(),
        verification_uri_complete: device.verification_uri_complete.clone(),
        interval: interval_seconds,
        next_poll_at: now() + interval_seconds,
        expires_at,
        completed: None,
    };
    let ttl = device.expires_in;
    let encoded = serde_json::to_string(&state)?;
    ensure!(
        auth.redis_set_nx(&device_key(&digest), &encoded, ttl)
            .await?,
        "could not allocate enrollment poll token"
    );
    Ok(DeviceStart {
        poll_token,
        verification_uri: device.verification_uri,
        verification_uri_complete: device.verification_uri_complete,
        user_code: device.user_code,
        interval,
        expires_in: device.expires_in,
    })
}

pub(super) async fn poll(State(auth): State<Auth>, Json(input): Json<PollRequest>) -> Response {
    if input.poll_token.len() != 43 || decode_poll_token(&input.poll_token).is_none() {
        return api_error(StatusCode::BAD_REQUEST, "poll token is invalid or expired");
    }
    let Ok(digest) = auth.hmac_encoded(&input.poll_token) else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not poll enrollment",
        );
    };
    let key = device_key(&digest);
    let lock_key = device_lock_key(&digest);
    let Ok(Some(raw)) = auth.redis_get(&key).await else {
        return api_error(StatusCode::NOT_FOUND, "poll token is invalid or expired");
    };
    let Ok(state) = serde_json::from_str::<DeviceState>(&raw) else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not poll enrollment",
        );
    };
    if let Some(completed) = state.completed.as_deref() {
        let _ = auth.release_device_flow(&digest).await;
        return completed_response(&auth, completed);
    }
    if state.expires_at <= now() {
        let _ = auth.redis_del(&key).await;
        let _ = auth.release_device_flow(&digest).await;
        return api_error(StatusCode::GONE, "device enrollment expired");
    }
    let Ok(locked) = auth
        .redis_set_nx(&lock_key, "1", DEVICE_LOCK_TTL_SECONDS)
        .await
    else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "could not poll enrollment");
    };
    if !locked {
        return pending_response();
    }

    let response = poll_locked(&auth, &key, &lock_key, &digest, state).await;
    let _ = auth.redis_del(&lock_key).await;
    response
}

#[allow(clippy::too_many_lines)]
async fn poll_locked(
    auth: &Auth,
    key: &str,
    lock_key: &str,
    digest: &str,
    mut state: DeviceState,
) -> Response {
    if let Some(completed) = state.completed.as_deref() {
        let _ = auth.release_device_flow(digest).await;
        return completed_response(auth, completed);
    }
    let current_time = now();
    if state.expires_at <= current_time {
        let _ = auth.redis_del(key).await;
        let _ = auth.release_device_flow(digest).await;
        return api_error(StatusCode::GONE, "device enrollment expired");
    }
    if state.next_poll_at > current_time {
        return pending_response();
    }

    let params = oidc::token_params(&state.device_code);
    let token_response = match auth.request_tokens(&auth.inner.device, &params).await {
        Ok(response) => response,
        Err(TokenError::OAuth(error)) if error == "authorization_pending" => {
            return update_pending(auth, key, state, current_time, false).await;
        }
        Err(TokenError::OAuth(error)) if error == "slow_down" => {
            return update_pending(auth, key, state, current_time, true).await;
        }
        Err(TokenError::OAuth(error)) if error == "access_denied" => {
            let _ = auth.redis_del(key).await;
            let _ = auth.release_device_flow(digest).await;
            return api_error(StatusCode::FORBIDDEN, "device enrollment was denied");
        }
        Err(TokenError::OAuth(error)) if error == "expired_token" => {
            let _ = auth.redis_del(key).await;
            let _ = auth.release_device_flow(digest).await;
            return api_error(StatusCode::GONE, "device enrollment expired");
        }
        Err(TokenError::OAuth(_)) => {
            let _ = auth.redis_del(key).await;
            let _ = auth.release_device_flow(digest).await;
            return api_error(StatusCode::BAD_GATEWAY, "OIDC device authorization failed");
        }
        Err(TokenError::Failure) => {
            state.next_poll_at = current_time + state.interval;
            let _ = persist_state(auth, key, &state).await;
            return api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not poll OIDC provider",
            );
        }
    };
    let Some(id_token) = token_response.id_token else {
        let _ = auth.redis_del(key).await;
        let _ = auth.release_device_flow(digest).await;
        return api_error(
            StatusCode::BAD_GATEWAY,
            "OIDC provider returned no ID token",
        );
    };
    let Ok(claims) = auth
        .verify_id_token(&id_token, &auth.inner.device.client_id, Some(&state.nonce))
        .await
    else {
        let _ = auth.redis_del(key).await;
        let _ = auth.release_device_flow(digest).await;
        return api_error(StatusCode::BAD_GATEWAY, "OIDC device identity is invalid");
    };
    let allowed = claims.roles.iter().any(|role| {
        auth.inner
            .config
            .access
            .admin
            .iter()
            .any(|value| value == role)
            || auth
                .inner
                .config
                .access
                .enroll
                .iter()
                .any(|value| value == role)
    });
    if !allowed {
        let _ = auth.redis_del(key).await;
        let _ = auth.release_device_flow(digest).await;
        return api_error(
            StatusCode::FORBIDDEN,
            "account is not allowed to enroll agents",
        );
    }
    let Ok((agent_id, credential)) = auth.create_agent(Some((&claims.iss, &claims.sub))).await
    else {
        let _ = auth.redis_del(key).await;
        let _ = auth.release_device_flow(digest).await;
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "could not enroll agent");
    };
    state.device_code.clear();
    state.nonce.clear();
    let completed = EnrollmentCredentialRecord {
        agent_id,
        credential,
    };
    let Ok(completed_bytes) = serde_json::to_vec(&completed) else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not save enrollment result",
        );
    };
    let Ok(sealed) = auth.seal_secret(&completed_bytes) else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not save enrollment result",
        );
    };
    state.completed = Some(sealed.clone());
    let Ok(encoded) = serde_json::to_string(&state) else {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not save enrollment result",
        );
    };
    if auth
        .redis_set(key, &encoded, super::DEVICE_RESULT_TTL_SECONDS)
        .await
        .is_err()
    {
        let _ = auth.redis_del(key).await;
        let _ = auth.redis_del(lock_key).await;
        let _ = auth.release_device_flow(digest).await;
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not save enrollment result",
        );
    }
    let _ = auth.release_device_flow(digest).await;
    completed_response(auth, &sealed)
}

async fn update_pending(
    auth: &Auth,
    key: &str,
    mut state: DeviceState,
    current_time: i64,
    slow_down: bool,
) -> Response {
    if slow_down {
        state.interval = (state.interval + 5).min(MAX_DEVICE_POLL_INTERVAL_I64);
    }
    state.next_poll_at = current_time + state.interval;
    if persist_state(auth, key, &state).await.is_err() {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not update device enrollment",
        );
    }
    pending_response()
}

async fn persist_state(auth: &Auth, key: &str, state: &DeviceState) -> Result<()> {
    let ttl = u64::try_from((state.expires_at - now()).max(1))
        .context("invalid device enrollment expiry")?;
    let encoded = serde_json::to_string(state).context("could not serialize device enrollment")?;
    auth.redis_set(key, &encoded, ttl).await
}

fn pending_response() -> Response {
    response_no_store(
        (
            StatusCode::ACCEPTED,
            Json(PendingResponse { status: "pending" }),
        )
            .into_response(),
    )
}

fn completed_response(auth: &Auth, sealed: &str) -> Response {
    let Ok(plaintext) = auth.open_secret(sealed) else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not read enrollment result",
        );
    };
    let Ok(value) = serde_json::from_slice::<EnrollmentCredentialRecord>(&plaintext) else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not read enrollment result",
        );
    };
    response_no_store(
        Json(EnrollmentCredential {
            agent_id: value.agent_id,
            credential: value.credential,
        })
        .into_response(),
    )
}

fn decode_poll_token(value: &str) -> Option<Vec<u8>> {
    let decoded = URL_SAFE_NO_PAD.decode(value).ok()?;
    (decoded.len() == 32 && URL_SAFE_NO_PAD.encode(&decoded) == value).then_some(decoded)
}

use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordVerifier};
use axum::{
    Form,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;

use super::{Auth, local_session_subject, response_no_store};

const MAX_ATTEMPTS_PER_MINUTE: usize = 12;

#[derive(Deserialize)]
pub(super) struct LoginForm {
    password: String,
}

pub(super) fn validate_password_hash(value: &str) -> anyhow::Result<()> {
    let parsed = PasswordHash::new(value)?;
    anyhow::ensure!(
        parsed.algorithm.as_str() == "argon2id" && parsed.salt.is_some() && parsed.hash.is_some(),
        "local password hash must use Argon2id"
    );
    Ok(())
}

pub(super) fn verify(value: &str, password: &str) -> bool {
    if validate_password_hash(value).is_err() {
        return false;
    }
    PasswordHash::new(value).is_ok_and(|hash| {
        argon2::Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

pub(super) async fn login_page(State(auth): State<Auth>, headers: HeaderMap) -> Response {
    if auth.admin_session(&headers).await.ok().flatten().is_some() {
        return Redirect::to("/admin/").into_response();
    }
    page(
        "cfbrouter",
        r#"<form method="post" action="/auth/login">
        <label class="cf-field">Password
        <input class="cf-input" type="password" name="password" autocomplete="current-password" required autofocus></label>
        <button class="cf-button">Sign in</button>
    </form>"#,
    )
}

pub(super) fn page(title: &str, body: &str) -> Response {
    let html = format!(
        r#"<!doctype html>
<html lang="en"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title><link rel="stylesheet" href="/auth/design.css">
<style>
body {{ max-width: 30rem; margin: 10vh auto; padding: var(--cf-space-4) }}
main, form {{ display: grid; gap: var(--cf-space-4) }}
</style></head>
<body><main class="cf-card"><h1 class="cf-heading">{title}</h1>{body}</main></body></html>"#
    );
    response_no_store(axum::response::Html(html).into_response())
}

pub(super) async fn login(
    State(auth): State<Auth>,
    headers: HeaderMap,
    Form(input): Form<LoginForm>,
) -> Response {
    if !origin_matches(&auth, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if input.password.len() > 1024 || !take_attempt(&auth) {
        return response_no_store(
            (StatusCode::TOO_MANY_REQUESTS, "Too many login attempts").into_response(),
        );
    }
    let Some(hash) = auth.inner.local_password_hash.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let subject = local_session_subject(&hash);
    let password = input.password;
    let verified = tokio::task::spawn_blocking(move || verify(&hash, &password))
        .await
        .unwrap_or(false);
    if !verified {
        return response_no_store((StatusCode::UNAUTHORIZED, "Invalid password").into_response());
    }
    auth.start_session("cfbrouter-local".into(), subject)
        .await
        .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
}

pub(super) fn origin_matches(auth: &Auth, headers: &HeaderMap) -> bool {
    headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|origin| origin == auth.inner.public_origin)
}

pub(super) fn take_attempt(auth: &Auth) -> bool {
    let now = Instant::now();
    let Ok(mut attempts) = auth.inner.login_attempts.lock() else {
        return false;
    };
    while attempts
        .front()
        .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60))
    {
        attempts.pop_front();
    }
    if attempts.len() >= MAX_ATTEMPTS_PER_MINUTE {
        return false;
    }
    attempts.push_back(now);
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn password_hash_round_trip_and_reject_malformed_input() {
        use super::*;
        use argon2::PasswordHasher;
        let salt = argon2::password_hash::SaltString::encode_b64(&[7_u8; 16]).unwrap();
        let encoded = argon2::Argon2::default()
            .hash_password(b"correct horse battery staple", &salt)
            .unwrap()
            .to_string();
        assert!(verify(&encoded, "correct horse battery staple"));
        assert!(!verify(&encoded, "wrong password"));
        assert!(validate_password_hash("nope").is_err());
    }
}

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{Access, Auth, TokenMetadata, api_error, response_no_store};

#[derive(Deserialize)]
pub(super) struct NewToken {
    app_id: String,
    scopes: Vec<String>,
    models: Vec<String>,
    inboxes: Vec<String>,
}

#[derive(serde::Serialize)]
struct NewInvitation {
    invitation: String,
}

#[derive(serde::Serialize)]
struct NewTokenResponse {
    token: String,
}

pub(super) async fn create_invitation(State(auth): State<Auth>) -> Response {
    match auth.invite().await {
        Ok(invitation) => response_no_store(Json(NewInvitation { invitation }).into_response()),
        Err(_) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not create invitation",
        ),
    }
}

pub(super) async fn create_token(
    State(auth): State<Auth>,
    Json(input): Json<NewToken>,
) -> Response {
    let access = Access {
        app_id: input.app_id,
        scopes: input.scopes,
        models: input.models,
        inboxes: input.inboxes,
    };
    match auth.issue(access).await {
        Ok(token) => response_no_store(Json(NewTokenResponse { token }).into_response()),
        Err(_) => api_error(StatusCode::BAD_REQUEST, "invalid token permissions"),
    }
}

pub(super) async fn list_tokens(State(auth): State<Auth>) -> Response {
    match auth.list_tokens().await {
        Ok(tokens) => response_no_store(Json::<Vec<TokenMetadata>>(tokens).into_response()),
        Err(_) => api_error(StatusCode::SERVICE_UNAVAILABLE, "could not list tokens"),
    }
}

pub(super) async fn delete_token(State(auth): State<Auth>, Path(id): Path<String>) -> Response {
    match auth.delete_token(&id).await {
        Ok(true) => response_no_store(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "token not found"),
        Err(_) => api_error(StatusCode::SERVICE_UNAVAILABLE, "could not revoke token"),
    }
}

pub(super) async fn delete_agent(State(auth): State<Auth>, Path(id): Path<String>) -> Response {
    match auth.delete_agent(&id).await {
        Ok(true) => response_no_store(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => api_error(StatusCode::NOT_FOUND, "agent not found"),
        Err(_) => api_error(StatusCode::SERVICE_UNAVAILABLE, "could not revoke agent"),
    }
}

//! The rules file in force, reloading it, and the ping keys of hosts.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ApiError, ApiResult, checkins::base_url};
use crate::{
    auth::{Role, User},
    pingkey, policy,
    state::SharedState,
};

/// `GET /api/rules` (admin): the rules in force and how the last reload went.
pub async fn get(State(state): State<SharedState>, user: User) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    Ok(Json(policy::rules_json(&state)))
}

/// `POST /api/rules/reload` (admin): read the rules file again. An invalid file keeps
/// the previous rules and answers `422` with the error.
pub async fn reload(State(state): State<SharedState>, user: User) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    match policy::reload(&state).await {
        Ok(report) => {
            tracing::info!(by = %user.username, "rules reloaded");
            Ok(Json(
                json!({"ok": true, "report": report, "rules": policy::rules_json(&state)}),
            ))
        }
        Err(policy::ReloadError::NotConfigured) => {
            Err(ApiError::bad_request("no rules_file is configured"))
        }
        Err(policy::ReloadError::Invalid(msg)) => {
            tracing::warn!("rules reload failed, keeping the previous rules: {msg}");
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg))
        }
        Err(policy::ReloadError::Internal(e)) => Err(e.into()),
    }
}

#[derive(Deserialize, Default)]
pub struct KeyBody {
    #[serde(default)]
    rotate: bool,
}

/// `POST /api/hosts/{id}/ping-key` (admin): create the host's ping key. The key is
/// shown only in this answer. A host that has one needs `{"rotate": true}`.
pub async fn ping_key_create(
    State(state): State<SharedState>,
    user: User,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: Option<Json<KeyBody>>,
) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    let rotate = body.is_some_and(|b| b.0.rotate);
    let _guard = state.ingest_lock.lock().await;
    let current: Option<Option<String>> =
        sqlx::query_scalar("SELECT ping_key_hash FROM hosts WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.db)
            .await?;
    let Some(current) = current else {
        return Err(ApiError::not_found("host"));
    };
    if current.is_some() && !rotate {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this host already has a ping key; rotate it to get a new one",
        ));
    }
    let key = pingkey::generate_key();
    sqlx::query("UPDATE hosts SET ping_key_hash = ? WHERE id = ?")
        .bind(pingkey::key_hash(&key))
        .bind(id)
        .execute(&state.db)
        .await?;
    tracing::info!(host_id = id, by = %user.username, "ping key issued");
    Ok(Json(json!({
        "host_id": id,
        "key": key,
        "ping_url": format!("{}/ping/k/{key}/<slug>", base_url(&state, &headers).await),
    })))
}

/// `DELETE /api/hosts/{id}/ping-key` (admin)
pub async fn ping_key_revoke(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    user.require(Role::Admin)?;
    let changed = sqlx::query("UPDATE hosts SET ping_key_hash = NULL WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await?
        .rows_affected();
    if changed == 0 {
        return Err(ApiError::not_found("host"));
    }
    tracing::info!(host_id = id, by = %user.username, "ping key removed");
    Ok(StatusCode::NO_CONTENT)
}

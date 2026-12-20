//! Management of check-ins (see `checkins.rs`). The ping endpoint itself lives
//! at `/ping/{token}`, outside the API.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ApiError, ApiResult};
use crate::{
    auth::{Role, User},
    checkins::{self, CheckinFull},
    state::{SharedState, now},
};

/// A duration in seconds, or text such as `26h` or `1d`.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum Duration {
    Secs(i64),
    Text(String),
}

impl Duration {
    fn secs(&self, field: &str) -> ApiResult<i64> {
        match self {
            Self::Secs(s) => Ok(*s),
            Self::Text(t) => checkins::parse_duration(t).ok_or_else(|| {
                ApiError::bad_request(format!("{field}: use seconds or a value like 30m, 26h, 1d"))
            }),
        }
    }
}

#[derive(Deserialize)]
pub struct NewCheckin {
    host: String,
    name: String,
    period: Duration,
    /// Defaults to one hour.
    grace: Option<Duration>,
}

#[derive(Deserialize)]
pub struct CheckinPatch {
    period: Option<Duration>,
    grace: Option<Duration>,
}

const MAX_SECS: i64 = 366 * 86400;

fn check_period(period: i64) -> ApiResult<i64> {
    if !(60..=MAX_SECS).contains(&period) {
        return Err(ApiError::bad_request(
            "period must be between 60 seconds and 366 days",
        ));
    }
    Ok(period)
}

fn check_grace(grace: i64) -> ApiResult<i64> {
    if !(0..=MAX_SECS).contains(&grace) {
        return Err(ApiError::bad_request(
            "grace must be between 0 seconds and 366 days",
        ));
    }
    Ok(grace)
}

/// The address pingers use: the public URL, or, while that is still the
/// default for local use, the host and protocol of this request.
pub(super) async fn base_url(state: &SharedState, headers: &HeaderMap) -> String {
    let configured = state
        .settings
        .read()
        .await
        .public_url
        .trim_end_matches('/')
        .to_owned();
    let default = format!("http://{}", state.config.listen);
    let local = configured == default
        || configured.starts_with("http://localhost")
        || configured.starts_with("http://127.")
        || configured.starts_with("http://[::1]");
    if !local {
        return configured;
    }
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    match header("x-forwarded-host").or_else(|| header("host")) {
        Some(host) => format!(
            "{}://{host}",
            header("x-forwarded-proto").unwrap_or_else(|| "http".into())
        ),
        None => configured,
    }
}

/// Check-ins declared in the rules file are changed there only.
fn refuse_managed(c: &checkins::CheckinRow) -> ApiResult<()> {
    if c.managed != 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this check-in is declared in the rules file; change it there",
        ));
    }
    Ok(())
}

async fn load(state: &SharedState, id: i64) -> ApiResult<CheckinFull> {
    checkins::fetch_full(&state.db, id)
        .await?
        .ok_or_else(|| ApiError::not_found("check-in"))
}

pub async fn list(State(state): State<SharedState>, user: User) -> ApiResult<Json<Vec<Value>>> {
    user.require(Role::Admin)?;
    let rows: Vec<CheckinFull> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} ORDER BY host_name COLLATE NOCASE, c.name COLLATE NOCASE",
        checkins::FULL_SELECT
    )))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows.iter().map(CheckinFull::json).collect()))
}

pub async fn create(
    State(state): State<SharedState>,
    user: User,
    headers: HeaderMap,
    Json(b): Json<NewCheckin>,
) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    let hostname = b.host.trim();
    let name = b.name.trim();
    if hostname.is_empty() || hostname.len() > 255 {
        return Err(ApiError::bad_request("host must be 1-255 characters"));
    }
    if name.is_empty() || name.len() > 128 || name.contains('/') {
        return Err(ApiError::bad_request(
            "name must be 1-128 characters without /",
        ));
    }
    let period = check_period(b.period.secs("period")?)?;
    let grace = check_grace(match &b.grace {
        Some(g) => g.secs("grace")?,
        None => 3600,
    })?;

    let _guard = state.ingest_lock.lock().await;
    let host_id = checkins::ensure_host(&state.db, hostname).await?;
    let taken: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM services WHERE host_id = ? AND name = ?")
            .bind(host_id)
            .bind(name)
            .fetch_one(&state.db)
            .await?;
    let token = checkins::generate_token();
    let inserted = if taken > 0 {
        None
    } else {
        Some(
            sqlx::query(
                "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(host_id)
            .bind(name)
            .bind(checkins::token_hash(&token))
            .bind(period)
            .bind(grace)
            .bind(now())
            .execute(&state.db)
            .await,
        )
    };
    let id = match inserted {
        Some(Ok(r)) => r.last_insert_rowid(),
        other => {
            // Do not leave an empty agent-less host behind.
            cleanup_host(&state, host_id).await?;
            return match other {
                Some(Err(e)) if !matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
                    Err(e.into())
                }
                _ => Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "that host already has a check-in or service with this name",
                )),
            };
        }
    };
    let full = load(&state, id).await?;
    checkins::create_service(&state.db, &full.c).await?;
    checkins::publish_host(&state, host_id).await?;
    tracing::info!(host = %hostname, check = %name, by = %user.username, "check-in created");
    let mut v = load(&state, id).await?.json();
    v["ping_url"] = json!(format!("{}/ping/{token}", base_url(&state, &headers).await));
    v["token"] = json!(token);
    Ok(Json(v))
}

pub async fn update(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
    Json(b): Json<CheckinPatch>,
) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    let _guard = state.ingest_lock.lock().await;
    let mut c = load(&state, id).await?.c;
    refuse_managed(&c)?;
    if let Some(p) = &b.period {
        c.period = check_period(p.secs("period")?)?;
    }
    if let Some(g) = &b.grace {
        c.grace = check_grace(g.secs("grace")?)?;
    }
    sqlx::query("UPDATE checkins SET period = ?, grace = ? WHERE id = ?")
        .bind(c.period)
        .bind(c.grace)
        .bind(id)
        .execute(&state.db)
        .await?;
    checkins::refresh_service(&state.db, &c).await?;
    checkins::publish_host(&state, c.host_id).await?;
    Ok(Json(load(&state, id).await?.json()))
}

/// Delete an agent-less host that has no check-ins left.
async fn cleanup_host(state: &SharedState, host_id: i64) -> ApiResult<()> {
    let removed = sqlx::query(
        "DELETE FROM hosts WHERE id = ? AND agentless = 1
         AND NOT EXISTS (SELECT 1 FROM checkins WHERE host_id = ?)",
    )
    .bind(host_id)
    .bind(host_id)
    .execute(&state.db)
    .await?
    .rows_affected();
    if removed > 0 {
        state.publish(json!({"type": "host_removed", "id": host_id}));
    } else {
        checkins::publish_host(state, host_id).await?;
    }
    Ok(())
}

pub async fn remove(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    user.require(Role::Admin)?;
    let _guard = state.ingest_lock.lock().await;
    let c = load(&state, id).await?.c;
    refuse_managed(&c)?;
    let mut conn = state.db.acquire().await?;
    checkins::delete_checkin_rows(&mut conn, &c).await?;
    drop(conn);
    cleanup_host(&state, c.host_id).await?;
    tracing::info!(check = %c.name, by = %user.username, "check-in deleted");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn rotate(
    State(state): State<SharedState>,
    user: User,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    let _guard = state.ingest_lock.lock().await;
    let c = load(&state, id).await?.c;
    if c.managed != 0 && c.token_from_file != 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the token of this check-in comes from a file in the rules; change the file and reload",
        ));
    }
    let token = checkins::generate_token();
    sqlx::query("UPDATE checkins SET token_hash = ? WHERE id = ?")
        .bind(checkins::token_hash(&token))
        .bind(id)
        .execute(&state.db)
        .await?;
    let mut v = load(&state, id).await?.json();
    v["ping_url"] = json!(format!("{}/ping/{token}", base_url(&state, &headers).await));
    v["token"] = json!(token);
    Ok(Json(v))
}

#[derive(sqlx::FromRow)]
struct PingRow {
    id: i64,
    ts: i64,
    kind: String,
    exit_code: Option<i64>,
    body: Option<String>,
    remote: Option<String>,
}

#[derive(Deserialize)]
pub struct PingsQuery {
    limit: Option<i64>,
}

/// `GET /api/checkins/{id}/pings?limit=`: the ping log, newest first. A success or
/// failure carries `duration` (seconds) when the log holds the `start` it belongs to.
pub async fn pings(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
    Query(q): Query<PingsQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    user.require(Role::Admin)?;
    load(&state, id).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 1000);
    // One more row than asked for, so the oldest shown ping can still find its start.
    let rows: Vec<PingRow> = sqlx::query_as(
        "SELECT id, ts, kind, exit_code, body, remote FROM checkin_pings
         WHERE checkin_id = ? ORDER BY id DESC LIMIT ?",
    )
    .bind(id)
    .bind(limit + 1)
    .fetch_all(&state.db)
    .await?;
    let mut out = Vec::new();
    for (i, p) in rows.iter().take(limit as usize).enumerate() {
        let mut duration = None;
        if p.kind == "success" || p.kind == "fail" {
            // The nearest older start, unless another result lies in between.
            for older in rows.iter().skip(i + 1) {
                match older.kind.as_str() {
                    "start" => {
                        duration = Some(p.ts - older.ts);
                        break;
                    }
                    "success" | "fail" => break,
                    _ => {}
                }
            }
        }
        out.push(json!({
            "id": p.id,
            "ts": p.ts,
            "kind": p.kind,
            "exit_code": p.exit_code,
            "body": p.body,
            "remote": p.remote,
            "duration": duration,
        }));
    }
    Ok(Json(out))
}

use std::cmp::Ordering;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{ApiError, ApiResult};
use crate::{
    auth::{Role, User},
    checkins, collector,
    monit::{client, model},
    state::{SharedState, now},
    views::{self, EventRow, HostRow},
};

pub async fn list(State(state): State<SharedState>, _user: User) -> ApiResult<Json<Vec<Value>>> {
    let mut out = Vec::new();
    for (h, services) in views::all_hosts(&state.db).await? {
        out.push(views::host_summary(&state.db, &h, &services).await?);
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct ServicesQuery {
    state: Option<String>,
    q: Option<String>,
    host: Option<i64>,
}

/// Every service of every host (the Services page), worst first.
pub async fn services_list(
    State(state): State<SharedState>,
    _user: User,
    Query(q): Query<ServicesQuery>,
) -> ApiResult<Json<Value>> {
    let needle =
        q.q.as_deref()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
    let wanted = q.state.as_deref().filter(|s| !s.is_empty());
    let rank = |s: &str| match s {
        "failed" => 0,
        "pending" => 1,
        "init" => 2,
        "unmonitored" => 3,
        "ok" => 4,
        _ => 5, // stale: services of offline hosts go last
    };
    let mut counts: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    let mut rows: Vec<(i64, String, String, Value)> = Vec::new();
    for (h, services) in views::all_hosts(&state.db).await? {
        if q.host.is_some_and(|id| id != h.id) {
            continue;
        }
        let host_name = h.name().to_owned();
        let host_state = views::host_state(&h, &services);
        // An offline host's services only hold the state of its last report.
        // They are listed under their own "stale" bucket instead of counting
        // as failed, pending, unmonitored or ok.
        let stale = host_state == "offline";
        for s in &services {
            if let Some(n) = &needle
                && !s.name.to_lowercase().contains(n)
                && !host_name.to_lowercase().contains(n)
            {
                continue;
            }
            let bucket = if stale { "stale" } else { s.state.as_str() };
            *counts.entry(bucket.to_owned()).or_default() += 1;
            if wanted.is_some_and(|w| w != bucket) {
                continue;
            }
            rows.push((
                rank(bucket),
                host_name.to_lowercase(),
                s.name.to_lowercase(),
                json!({
                    "host_id": h.id,
                    "host": host_name,
                    "host_state": host_state,
                    "name": s.name,
                    "type": model::service_type_name(s.type_id),
                    "type_id": s.type_id,
                    "state": s.state,
                    "stale": stale,
                    "status_text": model::status_text(s.type_id, s.status, s.monitor, s.pending_action),
                    "state_since": s.state_since,
                    "pending_action": if s.pending_action != 0 { model::action_name(s.pending_action) } else { None },
                }),
            ));
        }
    }
    rows.sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
    Ok(Json(json!({
        "services": rows.into_iter().map(|r| r.3).collect::<Vec<_>>(),
        "counts": counts,
    })))
}

fn f(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn desc(a: Option<f64>, b: Option<f64>) -> Ordering {
    b.unwrap_or(f64::MIN)
        .partial_cmp(&a.unwrap_or(f64::MIN))
        .unwrap_or(Ordering::Equal)
}

pub async fn overview(State(state): State<SharedState>, _user: User) -> ApiResult<Json<Value>> {
    let hosts = views::all_hosts(&state.db).await?;
    let (mut online, mut offline, mut degraded) = (0, 0, 0);
    let (mut total, mut ok, mut failed, mut unmonitored, mut pending) = (0, 0, 0, 0, 0);
    let mut failing = Vec::new();
    let mut unmonitored_services = Vec::new();
    let mut procs = Vec::new();
    let mut fss = Vec::new();
    for (h, services) in &hosts {
        if h.ignored != 0 {
            continue;
        }
        match views::host_state(h, services) {
            // An offline host's services only hold the state of its last
            // report; the host itself is what needs attention, so leave its
            // stale services out of the counts and lists below.
            "offline" => {
                offline += 1;
                continue;
            }
            "degraded" => {
                online += 1;
                degraded += 1
            }
            _ => online += 1,
        }
        let c = views::counts(services);
        total += c.total;
        ok += c.ok;
        failed += c.failed;
        unmonitored += c.unmonitored;
        pending += c.pending;
        for s in services {
            let data: Value = serde_json::from_str(&s.data).unwrap_or_default();
            if s.state == "failed" {
                failing.push((
                    s.state_since,
                    json!({
                        "host_id": h.id, "host": h.name(), "service": s.name,
                        "type": model::service_type_name(s.type_id),
                        "status_text": model::status_text(s.type_id, s.status, s.monitor, s.pending_action),
                        "since": s.state_since,
                    }),
                ));
            }
            if s.state == "unmonitored" {
                unmonitored_services.push((
                    h.name().to_lowercase(),
                    s.name.to_lowercase(),
                    json!({
                        "host_id": h.id, "host": h.name(), "service": s.name,
                        "type": model::service_type_name(s.type_id),
                        "status_text": model::status_text(s.type_id, s.status, s.monitor, s.pending_action),
                        "since": s.state_since,
                    }),
                ));
            }
            match s.type_id {
                3 if data["pid"].as_i64().unwrap_or(0) > 0 => procs.push(json!({
                    "host_id": h.id, "host": h.name(), "service": s.name,
                    "cpu": data["cpu"]["percent"], "mem_kb": data["memory"]["kb_total"].as_i64().or(data["memory"]["kb"].as_i64()),
                    "mem_percent": data["memory"]["percent_total"].as_f64().or(data["memory"]["percent"].as_f64()),
                })),
                0 if data["space"]["percent"].is_number() => fss.push(json!({
                    "host_id": h.id, "host": h.name(), "service": s.name,
                    "percent": data["space"]["percent"], "used_mb": data["space"]["used_mb"],
                    "total_mb": data["space"]["total_mb"],
                })),
                _ => {}
            }
        }
    }
    failing.sort_by_key(|(since, _)| since.unwrap_or(i64::MAX));
    unmonitored_services.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    let mut top_cpu = procs.clone();
    top_cpu.sort_by(|a, b| desc(f(&a["cpu"]), f(&b["cpu"])));
    top_cpu.truncate(8);
    let mut top_mem = procs;
    top_mem.sort_by(|a, b| desc(f(&a["mem_kb"]), f(&b["mem_kb"])));
    top_mem.truncate(8);
    fss.sort_by(|a, b| desc(f(&a["percent"]), f(&b["percent"])));
    fss.truncate(8);

    let ts = now();
    let since = (ts - 86400) as f64;
    let (events_24h,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM events WHERE created_at >= ?")
        .bind(since)
        .fetch_one(&state.db)
        .await?;
    let recent: Vec<EventRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} ORDER BY e.created_at DESC LIMIT 15",
        views::EVENT_SELECT
    )))
    .fetch_all(&state.db)
    .await?;
    let start = ts - ts.rem_euclid(3600) - 23 * 3600;
    let buckets: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT CAST(created_at AS INTEGER) / 3600 * 3600 AS b,
                SUM(CASE WHEN state = 0 THEN 1 ELSE 0 END), SUM(CASE WHEN state = 1 THEN 1 ELSE 0 END)
         FROM events WHERE created_at >= ? GROUP BY b",
    )
    .bind(start as f64)
    .fetch_all(&state.db)
    .await?;
    let activity: Vec<Value> = (0..24)
        .map(|i| {
            let b = start + i * 3600;
            let (ok, failed) = buckets
                .iter()
                .find(|(t, _, _)| *t == b)
                .map(|(_, o, f)| (*o, *f))
                .unwrap_or((0, 0));
            json!({"ts": b, "ok": ok, "failed": failed})
        })
        .collect();

    Ok(Json(json!({
        "hosts": {"total": hosts.iter().filter(|(h, _)| h.ignored == 0).count(), "online": online, "offline": offline, "degraded": degraded},
        "services": {"total": total, "ok": ok, "failed": failed, "unmonitored": unmonitored, "pending": pending},
        "events_24h": events_24h,
        "failing": failing.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "unmonitored": unmonitored_services.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>(),
        "top_cpu": top_cpu,
        "top_mem": top_mem,
        "filesystems": fss,
        "recent_events": recent.iter().map(views::event_json).collect::<Vec<_>>(),
        "activity": activity,
    })))
}

async fn load_host(state: &SharedState, id: i64) -> ApiResult<HostRow> {
    views::fetch_host(&state.db, id)
        .await?
        .ok_or_else(|| ApiError::not_found("host"))
}

async fn url_template(state: &SharedState) -> String {
    state.settings.read().await.action_url_template.clone()
}

fn override_ssh_json(h: &HostRow) -> Value {
    h.override_ssh_destination
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| json!({"destination": d, "port": h.override_ssh_port}))
        .unwrap_or(Value::Null)
}

fn parse_override_ssh(value: &Value) -> ApiResult<(Option<String>, Option<i64>)> {
    match value {
        Value::Null => Ok((None, None)),
        Value::Object(obj) => {
            let dest = match obj.get("destination") {
                None | Some(Value::Null) => "",
                Some(Value::String(s)) => s.trim(),
                _ => {
                    return Err(ApiError::bad_request(
                        "override_ssh.destination must be a string",
                    ));
                }
            };
            if dest.is_empty() {
                return Ok((None, None));
            }
            if dest.starts_with('-') {
                return Err(ApiError::bad_request("invalid SSH destination"));
            }
            let port = match obj.get("port") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let p = v.as_i64().ok_or_else(|| {
                        ApiError::bad_request("override_ssh.port must be an integer")
                    })?;
                    if !(1..=65535).contains(&p) {
                        return Err(ApiError::bad_request(
                            "override_ssh.port must be between 1 and 65535",
                        ));
                    }
                    Some(p)
                }
            };
            Ok((Some(dest.to_owned()), port))
        }
        _ => Err(ApiError::bad_request(
            "override_ssh must be an object or null",
        )),
    }
}

/// How Monarch reaches each host's Monit HTTP interface, for Settings → Hosts.
pub async fn access(State(state): State<SharedState>, user: User) -> ApiResult<Json<Vec<Value>>> {
    user.require(Role::Admin)?;
    let template = url_template(&state).await;
    let hosts: Vec<HostRow> =
        sqlx::query_as("SELECT * FROM hosts ORDER BY hostname COLLATE NOCASE")
            .fetch_all(&state.db)
            .await?;
    Ok(Json(
        hosts
            .iter()
            .map(|h| {
                let url = h.monit_url(&template);
                json!({
                    "id": h.id,
                    "hostname": h.hostname,
                    "display_name": h.display_name,
                    "online": h.online != 0,
                    "source": if h.target_id.is_some() && !h.recently_pushed() { "pull" } else { "push" },
                    "target_id": h.target_id,
                    "httpd": if h.httpd_port.is_some() || h.httpd_unixsocket.is_some() {
                        json!({"address": h.httpd_address, "port": h.httpd_port, "ssl": h.httpd_ssl != 0, "unixsocket": h.httpd_unixsocket})
                    } else { Value::Null },
                    "remote_addr": h.remote_addr,
                    "monit_url": url.as_ref().map(|(u, _)| u),
                    "monit_url_source": url.map(|(_, s)| s.as_str()),
                    "override_url": h.override_url,
                    "override_username": h.override_username,
                    "has_override_password": h.override_password.as_deref().is_some_and(|p| !p.is_empty()),
                    "override_ssh": override_ssh_json(h),
                    "has_reported_credentials": h.reported_username.is_some(),
                    "tls_skip_verify": h.tls_skip_verify != 0,
                    "replacement_of": h.replacement_of,
                    "replacement_hostname": h.replacement_of.and_then(|id| {
                        hosts.iter().find(|candidate| candidate.id == id).map(|candidate| candidate.hostname.clone())
                    }),
                })
            })
            .collect(),
    ))
}

pub async fn confirm_replacement(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    let pending: Option<(i64,)> = sqlx::query_as(
        "SELECT replacement_of FROM hosts WHERE id = ? AND replacement_of IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    if pending.is_none() {
        return Err(ApiError::bad_request(
            "host is not a pending replacement candidate",
        ));
    }
    let host_id = collector::confirm_replacement(&state, id).await?;
    Ok(Json(json!({ "host_id": host_id })))
}

async fn host_detail(state: &SharedState, h: &HostRow) -> ApiResult<Value> {
    let services = views::fetch_services(&state.db, h.id).await?;
    let mut v = views::host_summary(&state.db, h, &services).await?;
    let groups = h.servicegroups();
    let counts = views::event_counts(&state.db, h.id).await?;
    let url = h.monit_url(&url_template(state).await);
    let extra = json!({
        "controlfile": h.controlfile,
        "incarnation": h.incarnation,
        "startdelay": h.startdelay,
        "httpd": if h.httpd_port.is_some() || h.httpd_unixsocket.is_some() {
            json!({"address": h.httpd_address, "port": h.httpd_port, "ssl": h.httpd_ssl != 0, "unixsocket": h.httpd_unixsocket})
        } else { Value::Null },
        "remote_addr": h.remote_addr,
        "monit_url": url.as_ref().map(|(u, _)| u),
        "monit_url_source": url.map(|(_, s)| s.as_str()),
        "override_url": h.override_url,
        "override_username": h.override_username,
        "has_override_password": h.override_password.as_deref().is_some_and(|p| !p.is_empty()),
        "override_ssh": override_ssh_json(h),
        "has_reported_credentials": h.reported_username.is_some(),
        "tls_skip_verify": h.tls_skip_verify != 0,
        "servicegroups": groups,
        "services": services.iter()
            .map(|s| views::service_json(s, &groups, counts.get(&s.name).copied().unwrap_or(0)))
            .collect::<Vec<_>>(),
    });
    if let (Some(obj), Value::Object(extra)) = (v.as_object_mut(), extra) {
        obj.extend(extra);
    }
    if let Some(obj) = v.as_object_mut() {
        obj.extend(crate::policy::host_policy_json(state, h.id, &h.hostname).await?);
    }
    Ok(v)
}

pub async fn detail(
    State(state): State<SharedState>,
    _user: User,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let h = load_host(&state, id).await?;
    Ok(Json(host_detail(&state, &h).await?))
}

fn opt_string(v: &Value) -> ApiResult<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => Ok(Some(s.trim().to_owned())),
        _ => Err(ApiError::bad_request("expected a string")),
    }
}

pub async fn update(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
    Json(body): Json<Map<String, Value>>,
) -> ApiResult<Json<Value>> {
    user.require(Role::Admin)?;
    let existing = load_host(&state, id).await?;
    // Platform data of agent-less hosts; Monit agents report their own.
    let platform: Map<String, Value> = body
        .iter()
        .filter(|(k, _)| checkins::is_platform_field(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !platform.is_empty() {
        let values = checkins::parse_platform(&platform).map_err(ApiError::bad_request)?;
        if !checkins::set_platform(&state, id, &values).await? {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "this host has a Monit agent; its platform comes from the agent",
            ));
        }
    }

    // Validate override_url and override_ssh together before mutating the row.
    let mut prospective = existing.clone();
    let parsed_ssh = match body.get("override_ssh") {
        Some(v) => {
            let (dest, port) = parse_override_ssh(v)?;
            prospective.override_ssh_destination = dest.clone();
            prospective.override_ssh_port = port;
            Some((dest, port))
        }
        None => None,
    };
    if let Some(v) = body.get("override_url") {
        let mut u = opt_string(v)?;
        if let Some(raw) = &u {
            if !(raw.starts_with("http://") || raw.starts_with("https://")) {
                return Err(ApiError::bad_request(
                    "override_url must start with http:// or https://",
                ));
            }
            u = Some(raw.trim_end_matches('/').to_owned());
        }
        prospective.override_url = u;
    }
    if prospective
        .override_ssh_destination
        .as_deref()
        .is_some_and(|d| !d.is_empty())
        && prospective
            .monit_url(&url_template(&state).await)
            .is_some_and(|(u, _)| u.starts_with("https://"))
    {
        return Err(ApiError::bad_request(
            "use an http:// URL with SSH (the tunnel already encrypts)",
        ));
    }

    for (key, value) in body.iter().filter(|(k, _)| !checkins::is_platform_field(k)) {
        let column = match key.as_str() {
            "display_name" | "description" | "override_url" | "override_username"
            | "override_password" => key.as_str(),
            "override_ssh" => {
                let (dest, port) = parsed_ssh.clone().unwrap_or((None, None));
                sqlx::query(
                    "UPDATE hosts SET override_ssh_destination = ?, override_ssh_port = ? WHERE id = ?",
                )
                .bind(dest)
                .bind(port)
                .bind(id)
                .execute(&state.db)
                .await?;
                continue;
            }
            "ignored" => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| ApiError::bad_request("ignored must be a boolean"))?;
                sqlx::query("UPDATE hosts SET ignored = ? WHERE id = ?")
                    .bind(b as i64)
                    .bind(id)
                    .execute(&state.db)
                    .await?;
                continue;
            }
            "tls_skip_verify" => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| ApiError::bad_request("tls_skip_verify must be a boolean"))?;
                sqlx::query("UPDATE hosts SET tls_skip_verify = ? WHERE id = ?")
                    .bind(b as i64)
                    .bind(id)
                    .execute(&state.db)
                    .await?;
                continue;
            }
            "muted_until" => {
                let v = match value {
                    Value::Null => None,
                    Value::String(s) if s == "forever" => Some(i64::MAX),
                    v => Some(v.as_i64().ok_or_else(|| {
                        ApiError::bad_request(
                            "muted_until must be a timestamp, \"forever\", or null",
                        )
                    })?),
                };
                sqlx::query("UPDATE hosts SET muted_until = ? WHERE id = ?")
                    .bind(v)
                    .bind(id)
                    .execute(&state.db)
                    .await?;
                continue;
            }
            other => return Err(ApiError::bad_request(format!("unknown field {other}"))),
        };
        let mut v = opt_string(value)?;
        if column == "override_url"
            && let Some(u) = &v
        {
            v = Some(u.trim_end_matches('/').to_owned());
        }
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE hosts SET {column} = ? WHERE id = ?"
        )))
        .bind(v)
        .bind(id)
        .execute(&state.db)
        .await?;
    }
    let h = load_host(&state, id).await?;
    let detail = host_detail(&state, &h).await?;
    if let Some(summary) = views::host_summary_by_id(&state.db, id).await? {
        state.publish(json!({"type": "host", "host": summary}));
    }
    Ok(Json(detail))
}

pub async fn remove(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    user.require(Role::Admin)?;
    let h = load_host(&state, id).await?;
    sqlx::query("DELETE FROM hosts WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await?;
    state
        .series
        .lock()
        .unwrap()
        .retain(|(host, _, _), _| *host != id);
    state.publish(json!({"type": "host_removed", "id": id}));
    tracing::info!(host = %h.hostname, by = %user.username, "host deleted");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn test(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    user.require(Role::Operator)?;
    let h = load_host(&state, id).await?;
    let Some(target) =
        views::action_target(&state.db, &state.config, &url_template(&state).await, &h).await?
    else {
        return Ok(Json(json!({
            "ok": false, "latency_ms": null,
            "message": "No Monit HTTP interface known. Enable `set httpd` in monitrc or set a URL override.",
        })));
    };
    Ok(Json(match client::probe(&target).await {
        Ok(d) => json!({"ok": true, "latency_ms": d.as_secs_f64() * 1000.0,
                        "message": format!("Connected to {}", target.describe())}),
        Err(e) => json!({"ok": false, "latency_ms": null, "message": format!("{e:#}")}),
    }))
}

#[derive(Deserialize)]
pub struct ActionBody {
    action: String,
    #[serde(default)]
    services: Vec<String>,
}

async fn run_action(
    state: &SharedState,
    user: &User,
    h: &HostRow,
    services: Vec<String>,
    action: &str,
) -> ApiResult<Json<Value>> {
    user.require(Role::Operator)?;
    if !model::USER_ACTIONS.contains(&action) {
        return Err(ApiError::bad_request(format!("invalid action {action}")));
    }
    if services.is_empty() {
        return Err(ApiError::bad_request("no services given"));
    }
    let checkins: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM services WHERE host_id = ? AND type >= ?
         AND name IN (SELECT value FROM json_each(?))",
    )
    .bind(h.id)
    .bind(model::SERVICE_TYPE_SYNTHETIC)
    .bind(json!(services).to_string())
    .fetch_one(&state.db)
    .await?;
    if checkins > 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Check-ins and platform checks are not Monit services and cannot be controlled",
        ));
    }
    let Some(target) =
        views::action_target(&state.db, &state.config, &url_template(state).await, h).await?
    else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "No Monit HTTP interface known for this host. Enable `set httpd` in monitrc or set a URL override.",
        ));
    };
    match client::do_action(&target, &services, action).await {
        Ok(()) => {
            tracing::info!(host = %h.hostname, ?services, action, by = %user.username, "service action");
            let id = sqlx::query(
                "INSERT INTO events (host_id, service, service_type, event_type, state, action, message, created_at, source)
                 VALUES (?, ?, NULL, 131072, 2, 0, ?, ?, 'monarch')",
            )
            .bind(h.id)
            .bind(if services.len() == 1 { Some(services[0].clone()) } else { None })
            .bind(format!("{action} requested by {} for {}", user.username, services.join(", ")))
            .bind(crate::state::now_f())
            .execute(&state.db)
            .await?
            .last_insert_rowid();
            collector::publish_events(state, &[id]).await?;
            Ok(Json(json!({"ok": true})))
        }
        Err(e) => Err(ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:#}"))),
    }
}

pub async fn action(
    State(state): State<SharedState>,
    user: User,
    Path((id, name)): Path<(i64, String)>,
    Json(body): Json<ActionBody>,
) -> ApiResult<Json<Value>> {
    let h = load_host(&state, id).await?;
    run_action(&state, &user, &h, vec![name], &body.action).await
}

pub async fn bulk_action(
    State(state): State<SharedState>,
    user: User,
    Path(id): Path<i64>,
    Json(body): Json<ActionBody>,
) -> ApiResult<Json<Value>> {
    let h = load_host(&state, id).await?;
    run_action(&state, &user, &h, body.services, &body.action).await
}

/// Shared with the M/Monit compatibility layer.
pub async fn action_by_name(
    state: &SharedState,
    user: &User,
    host_id: i64,
    service: &str,
    action: &str,
) -> ApiResult<Json<Value>> {
    let h = load_host(state, host_id).await?;
    run_action(state, user, &h, vec![service.to_owned()], action).await
}

pub async fn service(
    State(state): State<SharedState>,
    _user: User,
    Path((id, name)): Path<(i64, String)>,
) -> ApiResult<Json<Value>> {
    let h = load_host(&state, id).await?;
    let services = views::fetch_services(&state.db, id).await?;
    let s = services
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| ApiError::not_found("service"))?;
    let counts = views::event_counts(&state.db, id).await?;
    let mut v = views::service_json(
        s,
        &h.servicegroups(),
        counts.get(&s.name).copied().unwrap_or(0),
    );
    let events: Vec<EventRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE e.host_id = ? AND e.service = ? ORDER BY e.created_at DESC LIMIT 25",
        views::EVENT_SELECT
    )))
    .bind(id)
    .bind(&name)
    .fetch_all(&state.db)
    .await?;
    v["host"] = views::host_summary(&state.db, &h, &services).await?;
    v["recent_events"] = Value::Array(events.iter().map(views::event_json).collect());
    Ok(Json(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Config, Settings},
        state::AppState,
    };

    #[tokio::test]
    async fn ignored_host_can_be_restored_to_fleet_health() {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        sqlx::query("INSERT INTO hosts (monit_id, hostname, first_seen, last_seen, online) VALUES ('one', 'one', 0, 0, 0)")
            .execute(&db).await.unwrap();
        let state = AppState::new(db, Config::default(), Settings::default()).unwrap();
        let user = User {
            id: 1,
            username: "admin".into(),
            role: "admin".into(),
            created_at: 0,
            last_login: None,
            auth_source: "local".into(),
            sso: false,
            email: None,
            avatar: None,
        };
        let body = |ignored| Json(serde_json::from_value(json!({"ignored": ignored})).unwrap());
        assert_eq!(
            overview(State(state.clone()), user.clone())
                .await
                .unwrap()
                .0["hosts"]["offline"],
            1
        );
        let ignored = update(State(state.clone()), user.clone(), Path(1), body(true))
            .await
            .unwrap()
            .0;
        assert_eq!(ignored["ignored"], true);
        assert_eq!(
            overview(State(state.clone()), user.clone())
                .await
                .unwrap()
                .0["hosts"]["offline"],
            0
        );
        assert_eq!(
            list(State(state.clone()), user.clone())
                .await
                .unwrap()
                .0
                .len(),
            1
        );
        let _ = update(State(state.clone()), user.clone(), Path(1), body(false))
            .await
            .unwrap();
        assert_eq!(
            overview(State(state), user).await.unwrap().0["hosts"]["offline"],
            1
        );
    }

    #[tokio::test]
    async fn host_override_ssh_configures_action_target() {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO hosts (monit_id, hostname, httpd_address, httpd_port, first_seen, last_seen, online)
             VALUES ('wwan', 'brkn-wwan', '0.0.0.0', 2812, 0, 0, 1)",
        )
        .execute(&db)
        .await
        .unwrap();
        let state = AppState::new(db, Config::default(), Settings::default()).unwrap();
        let user = User {
            id: 1,
            username: "admin".into(),
            role: "admin".into(),
            created_at: 0,
            last_login: None,
            auth_source: "local".into(),
            sso: false,
            email: None,
            avatar: None,
        };
        let patch = |v: Value| Json(serde_json::from_value(v).unwrap());

        // Rejects https:// when SSH jump host is set.
        let err = update(
            State(state.clone()),
            user.clone(),
            Path(1),
            patch(json!({
                "override_url": "https://10.20.0.1:2812",
                "override_ssh": {"destination": "monarch-pull@turris"}
            })),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);

        // Rejects option-like destination.
        let err = update(
            State(state.clone()),
            user.clone(),
            Path(1),
            patch(json!({
                "override_url": "http://10.20.0.1:2812",
                "override_ssh": {"destination": "-oProxyCommand=evil"}
            })),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);

        // Saves http:// URL + SSH jump host and exposes it in detail, access, and action_target.
        let updated = update(
            State(state.clone()),
            user.clone(),
            Path(1),
            patch(json!({
                "override_url": "http://10.20.0.1:2812/",
                "override_ssh": {"destination": "monarch-pull@turris", "port": 2222}
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(updated["override_url"], "http://10.20.0.1:2812");
        assert_eq!(
            updated["override_ssh"],
            json!({"destination": "monarch-pull@turris", "port": 2222})
        );

        let access_rows = access(State(state.clone()), user.clone()).await.unwrap().0;
        assert_eq!(
            access_rows[0]["override_ssh"],
            json!({"destination": "monarch-pull@turris", "port": 2222})
        );

        let host_row = load_host(&state, 1).await.unwrap();
        let target = views::action_target(&state.db, &state.config, "", &host_row)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(target.base_url, "http://10.20.0.1:2812");
        let ssh = target.ssh.expect("expected SSH jump host on action target");
        assert_eq!(ssh.destination, "monarch-pull@turris");
        assert_eq!(ssh.port, Some(2222));

        // Clearing with null restores direct connection.
        let cleared = update(
            State(state.clone()),
            user,
            Path(1),
            patch(json!({"override_ssh": null})),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(cleared["override_ssh"], Value::Null);
        let host_row = load_host(&state, 1).await.unwrap();
        let target = views::action_target(&state.db, &state.config, "", &host_row)
            .await
            .unwrap()
            .unwrap();
        assert!(target.ssh.is_none());
    }
}

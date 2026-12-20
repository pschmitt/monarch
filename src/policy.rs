//! What the rules file does at runtime: loading and applying it (managed check-ins,
//! hosts), the whitelist policy for Monit services and check-ins, expected services
//! and the platform rules. Parsing lives in `rules.rs`.
//!
//! Findings that stay true across many reports (an unexpected service, a missing
//! one) are kept in `rule_state` so each raises one event when it appears and one
//! recovery when it is gone, instead of one per report.

use std::collections::HashSet;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::SqliteConnection;

use crate::{
    checkins::{self, CheckinRow},
    collector,
    monit::model,
    rules::{self, Policy, Rules},
    state::{ActiveRules, SharedState, now},
};

/// A Monit service the whitelist turned away.
pub const KIND_UNEXPECTED: &str = "unexpected";
/// A check-in slug pinged through a host key that is not declared.
pub const KIND_UNEXPECTED_SLUG: &str = "unexpected_slug";
/// A service declared with `expect service` that is not reported.
pub const KIND_MISSING: &str = "missing";

#[derive(Debug, thiserror::Error)]
pub enum ReloadError {
    #[error("no rules_file is configured")]
    NotConfigured,
    /// The rules cannot be applied; the previous ones stay in force.
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for ReloadError {
    fn from(e: sqlx::Error) -> Self {
        Self::Internal(e.into())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReloadReport {
    pub created: usize,
    pub adopted: usize,
    pub updated: usize,
    pub removed: usize,
    pub hosts_created: usize,
}

/// Read and parse the rules file without applying it.
pub fn load_file(path: &std::path::Path) -> Result<(Rules, String), ReloadError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| ReloadError::Invalid(format!("reading {}: {e}", path.display())))?;
    let rules =
        rules::parse(&text).map_err(|e| ReloadError::Invalid(format!("{}:{e}", path.display())))?;
    Ok((rules, text))
}

/// A token read from a file: 20-256 URL-safe characters, so it can never collide
/// with the `k` of the ping-key route and is fit for a URL path. Errors name the
/// check-in and the file, never the token.
fn read_token(rule: &rules::CheckinRule, file: &std::path::Path) -> Result<String, ReloadError> {
    let bad = |why: &str| {
        ReloadError::Invalid(format!(
            "line {}: token file {} of check-in {:?}: {why}",
            rule.line,
            file.display(),
            rule.name
        ))
    };
    let raw = std::fs::read_to_string(file).map_err(|e| bad(&format!("cannot read it: {e}")))?;
    let token = raw.trim().to_owned();
    if !(20..=256).contains(&token.len())
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(bad(
            "the token must be 20-256 URL-safe characters (letters, digits, - and _)",
        ));
    }
    Ok(token)
}

/// Load the rules file and apply it. On an invalid file the previous rules stay in
/// force and the error is remembered for `GET /api/rules`.
pub async fn reload(state: &SharedState) -> Result<ReloadReport, ReloadError> {
    let Some(path) = state.config.rules_file.clone() else {
        return Err(ReloadError::NotConfigured);
    };
    let result = reload_from(state, &path).await;
    if let Err(ReloadError::Invalid(msg)) = &result {
        let old = state.active_rules();
        state.set_rules(ActiveRules {
            rules: old.rules.clone(),
            source: old.source.clone(),
            loaded_at: old.loaded_at,
            error: Some(msg.clone()),
            error_at: Some(now()),
        });
    }
    result
}

async fn reload_from(
    state: &SharedState,
    path: &std::path::Path,
) -> Result<ReloadReport, ReloadError> {
    let (rules, text) = load_file(path)?;
    let mut tokens = Vec::new();
    for c in &rules.checkins {
        tokens.push(match &c.token_file {
            Some(f) => Some(read_token(c, f)?),
            None => None,
        });
    }

    apply_rules(state, rules, text, tokens, &path.display().to_string()).await
}

/// Without a rules file nothing is managed: check-ins declared by an earlier one go.
pub async fn reload_empty(state: &SharedState) -> Result<(), ReloadError> {
    let managed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM checkins WHERE managed = 1")
        .fetch_one(&state.db)
        .await?;
    if managed > 0 {
        apply_rules(
            state,
            Rules::default(),
            String::new(),
            Vec::new(),
            "no rules file",
        )
        .await?;
    }
    Ok(())
}

async fn apply_rules(
    state: &SharedState,
    rules: Rules,
    text: String,
    tokens: Vec<Option<String>>,
    origin: &str,
) -> Result<ReloadReport, ReloadError> {
    let _guard = state.ingest_lock.lock().await;
    let ts = now();
    let mut report = ReloadReport::default();
    let mut events: Vec<i64> = Vec::new();
    let mut touched: HashSet<i64> = HashSet::new();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;

    let host_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hosts")
        .fetch_one(&mut *tx)
        .await?;
    for name in rules.host_names() {
        touched.insert(checkins::ensure_host_conn(&mut tx, name).await?);
    }
    let host_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hosts")
        .fetch_one(&mut *tx)
        .await?;
    report.hosts_created = usize::try_from(host_count_after - host_count_before).unwrap_or(0);

    let mut kept: Vec<i64> = Vec::new();
    for (rule, token) in rules.checkins.iter().zip(&tokens) {
        let host_id = checkins::ensure_host_conn(&mut tx, &rule.host).await?;
        let existing: Option<CheckinRow> =
            sqlx::query_as("SELECT * FROM checkins WHERE host_id = ? AND name = ?")
                .bind(host_id)
                .bind(&rule.name)
                .fetch_optional(&mut *tx)
                .await?;
        let taken: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM services WHERE host_id = ? AND name = ? AND type != ?",
        )
        .bind(host_id)
        .bind(&rule.name)
        .bind(model::SERVICE_TYPE_CHECKIN)
        .fetch_one(&mut *tx)
        .await?;
        if taken > 0 {
            return Err(ReloadError::Invalid(format!(
                "line {}: host {} already has a service named {:?}",
                rule.line, rule.host, rule.name
            )));
        }
        if let Some(token) = token {
            let hash = checkins::token_hash(token);
            let clash: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM checkins WHERE token_hash = ? AND NOT (host_id = ? AND name = ?)",
            )
            .bind(&hash)
            .bind(host_id)
            .bind(&rule.name)
            .fetch_optional(&mut *tx)
            .await?;
            if clash.is_some() {
                return Err(ReloadError::Invalid(format!(
                    "line {}: the token file of check-in {:?} holds a token another check-in uses",
                    rule.line, rule.name
                )));
            }
        }
        let id = match existing {
            Some(c) => {
                if c.managed != 0 {
                    report.updated += 1;
                } else {
                    report.adopted += 1;
                }
                sqlx::query(
                    "UPDATE checkins SET period = ?, grace = ?, managed = 1, token_from_file = ?
                     WHERE id = ?",
                )
                .bind(rule.period)
                .bind(rule.grace)
                .bind(i64::from(token.is_some()))
                .bind(c.id)
                .execute(&mut *tx)
                .await?;
                if let Some(token) = token {
                    sqlx::query("UPDATE checkins SET token_hash = ? WHERE id = ?")
                        .bind(checkins::token_hash(token))
                        .bind(c.id)
                        .execute(&mut *tx)
                        .await?;
                }
                c.id
            }
            None => {
                report.created += 1;
                // Without a token file the token is generated and never shown: an admin
                // rotates it to get one.
                let token = token.clone().unwrap_or_else(checkins::generate_token);
                sqlx::query(
                    "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at,
                        managed, token_from_file) VALUES (?, ?, ?, ?, ?, ?, 1, ?)",
                )
                .bind(host_id)
                .bind(&rule.name)
                .bind(checkins::token_hash(&token))
                .bind(rule.period)
                .bind(rule.grace)
                .bind(ts)
                .bind(i64::from(rule.token_file.is_some()))
                .execute(&mut *tx)
                .await?
                .last_insert_rowid()
            }
        };
        let row: CheckinRow = sqlx::query_as("SELECT * FROM checkins WHERE id = ?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        checkins::sync_service(&mut tx, &row).await?;
        kept.push(id);
        touched.insert(host_id);
    }

    // Managed check-ins that are no longer declared.
    let managed: Vec<CheckinRow> = sqlx::query_as("SELECT * FROM checkins WHERE managed = 1")
        .fetch_all(&mut *tx)
        .await?;
    let mut removed_hosts = Vec::new();
    for c in managed.into_iter().filter(|c| !kept.contains(&c.id)) {
        report.removed += 1;
        checkins::delete_checkin_rows(&mut tx, &c).await?;
        events.push(
            insert_rule_event(
                &mut tx,
                c.host_id,
                Some(&c.name),
                Some(model::SERVICE_TYPE_CHECKIN),
                2,
                format!("managed check-in {:?} removed from the rules", c.name),
                ts,
            )
            .await?,
        );
        removed_hosts.push(c.host_id);
        touched.insert(c.host_id);
    }
    for host_id in removed_hosts {
        let name: Option<String> = sqlx::query_scalar("SELECT hostname FROM hosts WHERE id = ?")
            .bind(host_id)
            .fetch_optional(&mut *tx)
            .await?;
        // A host the rules still name stays, even without check-ins.
        if name
            .is_some_and(|n| rules.host(&n).is_none() && !rules.host_names().contains(&n.as_str()))
            && checkins::delete_empty_agentless_host(&mut tx, host_id).await?
        {
            touched.remove(&host_id);
            state.publish(json!({"type": "host_removed", "id": host_id}));
        }
    }
    tx.commit().await?;

    state.set_rules(ActiveRules {
        rules,
        source: text,
        loaded_at: Some(now()),
        error: None,
        error_at: None,
    });
    tracing::info!(
        created = report.created,
        adopted = report.adopted,
        updated = report.updated,
        removed = report.removed,
        "rules loaded from {origin}"
    );

    events.extend(evaluate_all(state).await?);
    for id in touched {
        checkins::publish_host(state, id).await?;
    }
    collector::publish_events(state, &events).await?;
    Ok(report)
}

/// Check every host against the rules in force: platform rules, expected services and
/// standing findings that no longer apply. Returns the new events.
async fn evaluate_all(state: &SharedState) -> Result<Vec<i64>> {
    let rules = state.active_rules();
    let hosts: Vec<(i64, String, i64)> =
        sqlx::query_as("SELECT id, hostname, agentless FROM hosts")
            .fetch_all(&state.db)
            .await?;
    let mut events = Vec::new();
    for (id, hostname, agentless) in hosts {
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let ts = now();
        let r = &rules.rules;
        events.extend(evaluate_platform(&mut tx, r, id, &hostname, ts).await?);
        if agentless == 0 {
            let reported: Vec<String> =
                sqlx::query_scalar("SELECT name FROM services WHERE host_id = ? AND type < ?")
                    .bind(id)
                    .bind(model::SERVICE_TYPE_SYNTHETIC)
                    .fetch_all(&mut *tx)
                    .await?;
            events.extend(evaluate_expected(&mut tx, r, id, &hostname, &reported, ts).await?);
        }
        // Findings of an older rule set that the new one no longer makes.
        let whitelist = r.policy_of(&hostname).0 == Policy::Whitelist;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, name FROM rule_state WHERE host_id = ? AND kind IN (?, ?)",
        )
        .bind(id)
        .bind(KIND_UNEXPECTED)
        .bind(KIND_UNEXPECTED_SLUG)
        .fetch_all(&mut *tx)
        .await?;
        for kind in [KIND_UNEXPECTED, KIND_UNEXPECTED_SLUG] {
            let mut still = Vec::new();
            for (k, name) in rows.iter().filter(|(k, _)| k == kind) {
                let declared = if k == KIND_UNEXPECTED {
                    r.declares_service(&hostname, name)
                } else {
                    sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM checkins WHERE host_id = ? AND name = ?",
                    )
                    .bind(id)
                    .bind(name)
                    .fetch_one(&mut *tx)
                    .await?
                        > 0
                };
                if whitelist && !declared {
                    still.push(name.clone());
                }
            }
            events.extend(reconcile_rejected(&mut tx, id, &hostname, kind, &still, ts).await?);
        }
        tx.commit().await?;
    }
    Ok(events)
}

pub async fn insert_rule_event(
    conn: &mut SqliteConnection,
    host_id: i64,
    service: Option<&str>,
    service_type: Option<i64>,
    state: i64,
    message: String,
    ts: i64,
) -> Result<i64> {
    Ok(sqlx::query(
        "INSERT INTO events (host_id, service, service_type, event_type, state, action, message, created_at, source)
         VALUES (?, ?, ?, ?, ?, 1, ?, ?, 'monarch')",
    )
    .bind(host_id)
    .bind(service)
    .bind(service_type)
    .bind(model::EVENT_RULE)
    .bind(state)
    .bind(message)
    .bind(ts as f64)
    .execute(&mut *conn)
    .await?
    .last_insert_rowid())
}

/// Make the standing findings of `kind` equal `current`. Returns the names that
/// appeared and those that are gone.
pub async fn diff_state(
    conn: &mut SqliteConnection,
    host_id: i64,
    kind: &str,
    current: &[String],
    ts: i64,
) -> Result<(Vec<String>, Vec<String>)> {
    let existing: Vec<String> =
        sqlx::query_scalar("SELECT name FROM rule_state WHERE host_id = ? AND kind = ?")
            .bind(host_id)
            .bind(kind)
            .fetch_all(&mut *conn)
            .await?;
    let added: Vec<String> = current
        .iter()
        .filter(|n| !existing.contains(n))
        .cloned()
        .collect();
    let removed: Vec<String> = existing
        .iter()
        .filter(|n| !current.contains(n))
        .cloned()
        .collect();
    for name in &added {
        sqlx::query("INSERT INTO rule_state (host_id, kind, name, since) VALUES (?, ?, ?, ?)")
            .bind(host_id)
            .bind(kind)
            .bind(name)
            .bind(ts)
            .execute(&mut *conn)
            .await?;
    }
    for name in &removed {
        sqlx::query("DELETE FROM rule_state WHERE host_id = ? AND kind = ? AND name = ?")
            .bind(host_id)
            .bind(kind)
            .bind(name)
            .execute(&mut *conn)
            .await?;
    }
    Ok((added, removed))
}

/// Events for services or check-ins the whitelist turned away: a failure when one
/// appears (so it alerts) and a recovery when it is gone or allowed.
pub async fn reconcile_rejected(
    conn: &mut SqliteConnection,
    host_id: i64,
    hostname: &str,
    kind: &str,
    current: &[String],
    ts: i64,
) -> Result<Vec<i64>> {
    let (added, removed) = diff_state(conn, host_id, kind, current, ts).await?;
    let slug = kind == KIND_UNEXPECTED_SLUG;
    let mut events = Vec::new();
    for name in added {
        let message = if slug {
            format!("check-in {name:?} is not declared for host {hostname} (policy whitelist)")
        } else {
            format!(
                "{hostname} reports service {name:?}, which is not declared (policy whitelist); it is not stored"
            )
        };
        events.push(insert_rule_event(conn, host_id, Some(&name), None, 1, message, ts).await?);
    }
    for name in removed {
        let message = if slug {
            format!("check-in {name:?} is declared or allowed on {hostname} now")
        } else {
            format!("service {name:?} is no longer rejected on {hostname}")
        };
        events.push(insert_rule_event(conn, host_id, Some(&name), None, 0, message, ts).await?);
    }
    Ok(events)
}

/// Raise or clear "expected service missing" for a host that reported `reported`.
pub async fn evaluate_expected(
    conn: &mut SqliteConnection,
    rules: &Rules,
    host_id: i64,
    hostname: &str,
    reported: &[String],
    ts: i64,
) -> Result<Vec<i64>> {
    let missing: Vec<String> = rules
        .expected(hostname)
        .iter()
        .filter(|e| !reported.contains(e))
        .cloned()
        .collect();
    let (added, removed) = diff_state(conn, host_id, KIND_MISSING, &missing, ts).await?;
    let mut events = Vec::new();
    for name in added {
        let message = format!("expected service {name:?} missing on {hostname}");
        events.push(insert_rule_event(conn, host_id, Some(&name), None, 1, message, ts).await?);
    }
    for name in removed {
        let message = format!("expected service {name:?} is reported again on {hostname}");
        events.push(insert_rule_event(conn, host_id, Some(&name), None, 0, message, ts).await?);
    }
    Ok(events)
}

#[derive(sqlx::FromRow)]
struct PlatformRow {
    distro: Option<String>,
    os_name: Option<String>,
    os_release: Option<String>,
    os_version: Option<String>,
    machine: Option<String>,
}

pub const PLATFORM_SERVICE: &str = "platform";

/// Evaluate the platform rules of a host, keeping the synthetic `platform` service
/// in step. A violation raises a failed event, the rule holding again a recovery.
/// Without platform rules the service does not exist.
pub async fn evaluate_platform(
    conn: &mut SqliteConnection,
    rules: &Rules,
    host_id: i64,
    hostname: &str,
    ts: i64,
) -> Result<Vec<i64>> {
    let platform_rules = rules.platform_rules(hostname);
    if platform_rules.is_empty() {
        sqlx::query("DELETE FROM services WHERE host_id = ? AND name = ? AND type = ?")
            .bind(host_id)
            .bind(PLATFORM_SERVICE)
            .bind(model::SERVICE_TYPE_PLATFORM)
            .execute(&mut *conn)
            .await?;
        return Ok(Vec::new());
    }
    let row: PlatformRow = sqlx::query_as(
        "SELECT distro, os_name, os_release, os_version, machine FROM hosts WHERE id = ?",
    )
    .bind(host_id)
    .fetch_one(&mut *conn)
    .await?;
    let value = |f: rules::PlatformField| -> Option<&str> {
        match f {
            rules::PlatformField::Distro => row.distro.as_deref(),
            rules::PlatformField::OsName => row.os_name.as_deref(),
            rules::PlatformField::OsRelease => row.os_release.as_deref(),
            rules::PlatformField::OsVersion => row.os_version.as_deref(),
            rules::PlatformField::Machine => row.machine.as_deref(),
        }
    };
    let violations: Vec<String> = platform_rules
        .iter()
        .filter(|r| r.violated_by(value(r.field)))
        .map(|r| format!("{} (is {:?})", r.text, value(r.field).unwrap_or_default()))
        .collect();
    let new_state = if violations.is_empty() {
        "ok"
    } else {
        "failed"
    };
    let prev: Option<(String, Option<i64>)> =
        sqlx::query_as("SELECT state, state_since FROM services WHERE host_id = ? AND name = ?")
            .bind(host_id)
            .bind(PLATFORM_SERVICE)
            .fetch_optional(&mut *conn)
            .await?;
    let since = match &prev {
        Some((p, Some(s))) if p == new_state => *s,
        _ => ts,
    };
    let data = json!({
        "rules": platform_rules.iter().map(|r| r.text.clone()).collect::<Vec<_>>(),
        "violations": violations,
    });
    sqlx::query(
        "INSERT INTO services (host_id, name, type, status, status_hint, monitor, monitor_mode, onreboot,
            pending_action, every, collected_at, data, state, state_since, last_seen)
         VALUES (?, ?, ?, ?, 0, 1, 0, 0, 0, NULL, ?, ?, ?, ?, ?)
         ON CONFLICT (host_id, name) DO UPDATE SET
            type = excluded.type, status = excluded.status, monitor = 1,
            collected_at = excluded.collected_at, data = excluded.data, state = excluded.state,
            state_since = excluded.state_since, last_seen = excluded.last_seen",
    )
    .bind(host_id)
    .bind(PLATFORM_SERVICE)
    .bind(model::SERVICE_TYPE_PLATFORM)
    .bind(if violations.is_empty() { 0 } else { model::EVENT_RULE })
    .bind(ts as f64)
    .bind(data.to_string())
    .bind(new_state)
    .bind(since)
    .bind(ts)
    .execute(&mut *conn)
    .await?;
    let prev_state = prev.map(|p| p.0);
    let mut events = Vec::new();
    if new_state == "failed" && prev_state.as_deref() != Some("failed") {
        events.push(
            insert_rule_event(
                conn,
                host_id,
                Some(PLATFORM_SERVICE),
                Some(model::SERVICE_TYPE_PLATFORM),
                1,
                format!(
                    "{hostname}: platform rule violated: {}",
                    violations.join("; ")
                ),
                ts,
            )
            .await?,
        );
    } else if new_state == "ok" && prev_state.as_deref() == Some("failed") {
        events.push(
            insert_rule_event(
                conn,
                host_id,
                Some(PLATFORM_SERVICE),
                Some(model::SERVICE_TYPE_PLATFORM),
                0,
                format!("{hostname}: platform rules hold again"),
                ts,
            )
            .await?,
        );
    }
    Ok(events)
}

/// Evaluate the platform rules of a host on its own (after a meta upload or an
/// admin update). The caller holds the ingest lock.
pub async fn evaluate_platform_locked(state: &SharedState, host_id: i64) -> Result<Vec<i64>> {
    let rules = state.active_rules();
    let Some(hostname): Option<String> =
        sqlx::query_scalar("SELECT hostname FROM hosts WHERE id = ?")
            .bind(host_id)
            .fetch_optional(&state.db)
            .await?
    else {
        return Ok(Vec::new());
    };
    if rules.rules.platform_rules(&hostname).is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let events = evaluate_platform(&mut tx, &rules.rules, host_id, &hostname, now()).await?;
    tx.commit().await?;
    Ok(events)
}

/// The Monit services of a report that the host's policy does not allow, in report
/// order without duplicates. The `system` service (type 5) is always allowed: hosts
/// cannot do without it.
pub fn rejected_services<'a>(
    rules: &Rules,
    hostname: &str,
    services: impl Iterator<Item = (&'a str, i64)>,
) -> Vec<String> {
    if rules.policy_of(hostname).0 != Policy::Whitelist {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for (name, type_id) in services {
        if name.is_empty() || type_id == 5 || rules.declares_service(hostname, name) {
            continue;
        }
        if !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// Policy, effective ping authentication, ping key and rejected things of a host,
/// for the host payload.
pub async fn host_policy_json(
    state: &SharedState,
    host_id: i64,
    hostname: &str,
) -> Result<serde_json::Map<String, Value>> {
    let active = state.active_rules();
    let (policy, source) = active.rules.policy_of(hostname);
    let auth = active
        .rules
        .ping_auth_of(hostname)
        .unwrap_or(state.config.ping_auth);
    let key_set: bool =
        sqlx::query_scalar("SELECT ping_key_hash IS NOT NULL FROM hosts WHERE id = ?")
            .bind(host_id)
            .fetch_one(&state.db)
            .await
            .context("reading the ping key state")?;
    let rejected: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT kind, name, since FROM rule_state
         WHERE host_id = ? AND kind IN (?, ?) ORDER BY since, name",
    )
    .bind(host_id)
    .bind(KIND_UNEXPECTED)
    .bind(KIND_UNEXPECTED_SLUG)
    .fetch_all(&state.db)
    .await?;
    let mut m = serde_json::Map::new();
    m.insert("policy".into(), json!(policy.as_str()));
    m.insert("policy_source".into(), json!(source));
    m.insert("ping_auth".into(), json!(auth.as_str()));
    m.insert("ping_key_set".into(), json!(key_set));
    m.insert(
        "rejected".into(),
        json!(
            rejected
                .into_iter()
                .map(|(kind, name, since)| json!({
                    "kind": if kind == KIND_UNEXPECTED_SLUG { "checkin" } else { "service" },
                    "name": name,
                    "since": since,
                }))
                .collect::<Vec<_>>()
        ),
    );
    Ok(m)
}

/// `GET /api/rules`
pub fn rules_json(state: &SharedState) -> Value {
    let active = state.active_rules();
    let r = &active.rules;
    json!({
        "file": state.config.rules_file.as_ref().map(|p| p.display().to_string()),
        "source": active.source,
        "loaded_at": active.loaded_at,
        "error": active.error,
        "error_at": active.error_at,
        "policy": r.policy.as_str(),
        "ping_auth": state.config.ping_auth.as_str(),
        "hosts": r.hosts.iter().map(|h| json!({
            "name": h.name,
            "policy": h.policy.map(rules::Policy::as_str),
            "ping_auth": h.ping_auth.map(crate::config::PingAuth::as_str),
            "expect": h.expect,
            "platform": h.platform.iter().map(|p| p.text.clone()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "checkins": r.checkins.iter().map(|c| json!({
            "host": c.host,
            "name": c.name,
            "period": c.period,
            "grace": c.grace,
            "token_file": c.token_file.is_some(),
            "body": c.body.iter().map(|b| b.text.clone()).collect::<Vec<_>>(),
            "platform": c.platform.iter().map(|p| p.text.clone()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{
        checkins::{Kind, Received},
        config::{Config, Settings},
        state::AppState,
    };

    pub struct Fixture {
        pub state: SharedState,
        pub dir: PathBuf,
    }

    impl Fixture {
        pub fn file(&self, name: &str) -> PathBuf {
            self.dir.join(name)
        }

        pub fn write_rules(&self, text: &str) {
            std::fs::write(self.file("rules"), text).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    /// A state with an in-memory database and a rules file holding `rules`.
    pub async fn fixture(rules: &str, config: impl FnOnce(&mut Config)) -> Fixture {
        let dir =
            std::env::temp_dir().join(format!("monarch-rules-{}", checkins::generate_token()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("rules"), rules).unwrap();
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        let mut cfg = Config {
            rules_file: Some(dir.join("rules")),
            ..Config::default()
        };
        config(&mut cfg);
        let state = AppState::new(db, cfg, Settings::default()).unwrap();
        Fixture { state, dir }
    }

    pub async fn events(state: &SharedState) -> Vec<(i64, Option<String>, String)> {
        sqlx::query_as("SELECT state, service, message FROM events ORDER BY id")
            .fetch_all(&state.db)
            .await
            .unwrap()
    }

    async fn checkin(state: &SharedState, name: &str) -> Option<CheckinRow> {
        sqlx::query_as("SELECT * FROM checkins WHERE name = ?")
            .bind(name)
            .fetch_optional(&state.db)
            .await
            .unwrap()
    }

    fn token(n: char) -> String {
        std::iter::repeat_n(n, 32).collect()
    }

    fn doc() -> crate::monit::xml::Monit {
        crate::monit::xml::parse(include_bytes!("../tests/fixtures/status.xml")).unwrap()
    }

    #[tokio::test]
    async fn a_broken_file_keeps_the_previous_rules() {
        let f = fixture(
            "check checkin backup on laptop\n every 1d\ncheck host laptop\n policy whitelist\n",
            |_| {},
        )
        .await;
        let report = reload(&f.state).await.unwrap();
        assert_eq!((report.created, report.hosts_created), (1, 1));
        assert!(f.state.active_rules().error.is_none());
        assert_eq!(
            f.state.active_rules().rules.policy_of("laptop").0,
            Policy::Whitelist
        );

        f.write_rules("check checkin backup on laptop\n every soon\n");
        let err = reload(&f.state).await.unwrap_err();
        assert!(
            matches!(&err, ReloadError::Invalid(m) if m.contains(":2:8: ")),
            "{err}"
        );
        let active = f.state.active_rules();
        assert!(
            active
                .error
                .as_deref()
                .is_some_and(|e| e.contains("every soon") || e.contains(":2:8"))
        );
        // The old rules and the database are untouched.
        assert_eq!(active.rules.policy_of("laptop").0, Policy::Whitelist);
        assert!(checkin(&f.state, "backup").await.is_some());

        // A good file clears the error.
        f.write_rules("check checkin backup on laptop\n every 2d\n");
        reload(&f.state).await.unwrap();
        assert!(f.state.active_rules().error.is_none());
        assert_eq!(checkin(&f.state, "backup").await.unwrap().period, 2 * 86400);
    }

    #[tokio::test]
    async fn no_rules_file_is_an_error_for_reload() {
        let f = fixture("", |c| c.rules_file = None).await;
        assert!(matches!(
            reload(&f.state).await,
            Err(ReloadError::NotConfigured)
        ));
    }

    #[tokio::test]
    async fn adopts_an_existing_check_in_and_keeps_its_token() {
        let f = fixture(
            "check checkin backup on laptop\n every 2 days grace 1 day\n",
            |_| {},
        )
        .await;
        // An unmanaged check-in with a token somebody already deployed.
        let host_id = checkins::ensure_host(&f.state.db, "laptop").await.unwrap();
        let old = token('a');
        let id = sqlx::query(
            "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at)
             VALUES (?, 'backup', ?, 60, 60, ?)",
        )
        .bind(host_id)
        .bind(checkins::token_hash(&old))
        .bind(now())
        .execute(&f.state.db)
        .await
        .unwrap()
        .last_insert_rowid();
        let c = checkin(&f.state, "backup").await.unwrap();
        checkins::create_service(&f.state.db, &c).await.unwrap();

        let report = reload(&f.state).await.unwrap();
        assert_eq!((report.adopted, report.created), (1, 0));
        let c = checkin(&f.state, "backup").await.unwrap();
        assert_eq!(c.id, id);
        assert_eq!(
            (c.managed, c.period, c.grace, c.token_from_file),
            (1, 2 * 86400, 86400, 0)
        );
        // The deployed URL keeps working.
        assert!(
            checkins::ping(&f.state, &old, Received::new(Kind::Success, b""))
                .await
                .unwrap()
        );
        // Reloading again is an update, not a new adoption.
        let again = reload(&f.state).await.unwrap();
        assert_eq!((again.updated, again.adopted), (1, 0));
    }

    #[tokio::test]
    async fn token_from_a_file_and_its_rotation() {
        let f = fixture("", |_| {}).await;
        let file = f.file("tok");
        std::fs::write(&file, format!("{}\n", token('b'))).unwrap();
        f.write_rules(&format!(
            "check checkin backup on laptop\n every 1d\n with token file \"{}\"\n",
            file.display()
        ));
        reload(&f.state).await.unwrap();
        let c = checkin(&f.state, "backup").await.unwrap();
        assert_eq!((c.managed, c.token_from_file), (1, 1));
        let ping = |t: String| {
            let s = f.state.clone();
            async move {
                checkins::ping(&s, &t, Received::new(Kind::Success, b""))
                    .await
                    .unwrap()
            }
        };
        assert!(ping(token('b')).await);
        assert!(!ping(token('c')).await);

        // The secret changes: reload swaps the token.
        std::fs::write(&file, token('c')).unwrap();
        reload(&f.state).await.unwrap();
        assert!(ping(token('c')).await);
        assert!(!ping(token('b')).await);

        // A bad token is refused without echoing it, and nothing changes.
        std::fs::write(&file, "short secret").unwrap();
        let err = reload(&f.state).await.unwrap_err().to_string();
        assert!(
            err.contains("URL-safe") && !err.contains("short secret"),
            "{err}"
        );
        assert!(ping(token('c')).await);
        // A missing file is an error naming the file.
        std::fs::remove_file(&file).unwrap();
        let err = reload(&f.state).await.unwrap_err().to_string();
        assert!(err.contains(file.to_str().unwrap()), "{err}");
    }

    #[tokio::test]
    async fn generated_tokens_are_kept_across_reloads_and_rotatable() {
        let f = fixture("check checkin backup on laptop\n every 1d\n", |_| {}).await;
        reload(&f.state).await.unwrap();
        let hash = checkin(&f.state, "backup")
            .await
            .unwrap()
            .token_hash_for_test(&f.state)
            .await;
        reload(&f.state).await.unwrap();
        let again = checkin(&f.state, "backup")
            .await
            .unwrap()
            .token_hash_for_test(&f.state)
            .await;
        assert_eq!(hash, again);
    }

    impl CheckinRow {
        async fn token_hash_for_test(&self, state: &SharedState) -> String {
            sqlx::query_scalar("SELECT token_hash FROM checkins WHERE id = ?")
                .bind(self.id)
                .fetch_one(&state.db)
                .await
                .unwrap()
        }
    }

    #[tokio::test]
    async fn managed_check_ins_are_read_only_in_the_api() {
        use crate::api;
        use axum::extract::{Path, State};
        let f = fixture("", |_| {}).await;
        let file = f.file("tok");
        std::fs::write(&file, token('d')).unwrap();
        f.write_rules(&format!(
            "check checkin generated on laptop\n every 1d\n\
             check checkin pinned on laptop\n every 1d\n with token file \"{}\"\n",
            file.display()
        ));
        reload(&f.state).await.unwrap();
        let admin = crate::auth::User {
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
        let generated = checkin(&f.state, "generated").await.unwrap().id;
        let pinned = checkin(&f.state, "pinned").await.unwrap().id;
        let patch = || {
            axum::Json(
                serde_json::from_value::<api::CheckinPatchForTest>(json!({"period": "2d"}))
                    .unwrap(),
            )
        };
        for id in [generated, pinned] {
            let e = api::checkins_update(State(f.state.clone()), admin.clone(), Path(id), patch())
                .await
                .unwrap_err();
            assert_eq!(e.status, axum::http::StatusCode::CONFLICT);
            let e = api::checkins_remove(State(f.state.clone()), admin.clone(), Path(id))
                .await
                .unwrap_err();
            assert_eq!(e.status, axum::http::StatusCode::CONFLICT);
        }
        // Rotation works without a token file, and only then.
        let r = api::checkins_rotate(
            State(f.state.clone()),
            admin.clone(),
            axum::http::HeaderMap::new(),
            Path(generated),
        )
        .await
        .unwrap();
        assert!(r.0["token"].is_string());
        let e = api::checkins_rotate(
            State(f.state.clone()),
            admin,
            axum::http::HeaderMap::new(),
            Path(pinned),
        )
        .await
        .unwrap_err();
        assert_eq!(e.status, axum::http::StatusCode::CONFLICT);
        assert_eq!(checkin(&f.state, "generated").await.unwrap().period, 86400);
    }

    #[tokio::test]
    async fn a_check_in_dropped_from_the_rules_is_deleted_with_an_event() {
        let f = fixture(
            "check checkin keep on laptop\n every 1d\ncheck checkin drop on laptop\n every 1d\n\
             check checkin lonely on nas\n every 1d\n",
            |_| {},
        )
        .await;
        reload(&f.state).await.unwrap();
        // An unmanaged one is never touched by a reload.
        let host_id = checkins::ensure_host(&f.state.db, "laptop").await.unwrap();
        sqlx::query(
            "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at)
             VALUES (?, 'manual', 'h', 60, 60, ?)",
        )
        .bind(host_id)
        .bind(now())
        .execute(&f.state.db)
        .await
        .unwrap();
        f.write_rules("check checkin keep on laptop\n every 1d\n");
        let r = reload(&f.state).await.unwrap();
        assert_eq!(r.removed, 2);
        assert!(checkin(&f.state, "keep").await.is_some());
        assert!(checkin(&f.state, "manual").await.is_some());
        assert!(checkin(&f.state, "drop").await.is_none());
        let services: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM services WHERE name IN ('drop', 'lonely')")
                .fetch_one(&f.state.db)
                .await
                .unwrap();
        assert_eq!(services, 0);
        let ev = events(&f.state).await;
        // The event of the deleted agent-less host went with the host.
        assert_eq!(ev.len(), 1);
        assert!(
            ev.iter()
                .all(|e| e.0 == 2 && e.2.contains("removed from the rules")),
            "{ev:?}"
        );
        // The agent-less host that only had that check-in is gone, the other stays.
        let hosts: Vec<String> = sqlx::query_scalar("SELECT hostname FROM hosts ORDER BY hostname")
            .fetch_all(&f.state.db)
            .await
            .unwrap();
        assert_eq!(hosts, ["laptop"]);

        // No rules file at all: managed check-ins go, unmanaged stay.
        let g = fixture("check checkin x on laptop\n every 1d\n", |_| {}).await;
        reload(&g.state).await.unwrap();
        let g2 = AppState::new(g.state.db.clone(), Config::default(), Settings::default()).unwrap();
        reload_empty(&g2).await.unwrap();
        assert!(checkin(&g2, "x").await.is_none());
    }

    #[tokio::test]
    async fn body_rules_turn_a_matching_success_into_a_failure() {
        let f = fixture(
            "check checkin restic on laptop\n every 1d\n if body matches \"repo\\s+locked\" then alert\n",
            |_| {},
        )
        .await;
        let file = f.file("tok");
        std::fs::write(&file, token('e')).unwrap();
        f.write_rules(&format!(
            "check checkin restic on laptop\n every 1d\n with token file \"{}\"\n \
             if body matches \"repo\\s+locked\" then alert\n",
            file.display()
        ));
        reload(&f.state).await.unwrap();
        let t = token('e');
        let ping = |kind, body: &'static [u8]| {
            let s = f.state.clone();
            let t = t.clone();
            async move {
                checkins::ping(&s, &t, Received::new(kind, body))
                    .await
                    .unwrap()
            }
        };
        assert!(ping(Kind::Success, b"all good").await);
        assert!(events(&f.state).await.is_empty());
        assert!(ping(Kind::Success, b"fatal: repo   locked by x").await);
        let c = checkin(&f.state, "restic").await.unwrap();
        assert_eq!(c.last_result.as_deref(), Some("fail"));
        let ev = events(&f.state).await;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].0, 1);
        assert!(ev[0].2.contains("body matches"), "{}", ev[0].2);
        // A clean success recovers; the ping log still says what was received.
        assert!(ping(Kind::Success, b"fine").await);
        assert_eq!(events(&f.state).await.len(), 2);
        let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM checkin_pings ORDER BY id")
            .fetch_all(&f.state.db)
            .await
            .unwrap();
        assert_eq!(kinds, ["success", "success", "success"]);
    }

    async fn platform_state(state: &SharedState) -> Option<(String, Option<i64>)> {
        sqlx::query_as("SELECT state, state_since FROM services WHERE name = 'platform'")
            .fetch_optional(&state.db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn platform_rules_raise_and_clear_a_failure_on_the_platform_service() {
        let f = fixture(
            "check checkin backup on nas\n every 1d\n if distro != \"NixOS 25.11\" then alert\n\
             check host nas\n if kernel matches \"^5\\.\" then alert\n",
            |_| {},
        )
        .await;
        reload(&f.state).await.unwrap();
        // No platform data yet: nothing to judge, the service exists and is ok.
        assert_eq!(platform_state(&f.state).await.unwrap().0, "ok");
        assert!(events(&f.state).await.is_empty());

        let host_id: i64 = sqlx::query_scalar("SELECT id FROM hosts WHERE hostname = 'nas'")
            .fetch_one(&f.state.db)
            .await
            .unwrap();
        let set = |pairs: Vec<(&'static str, checkins::PlatformValue)>| {
            let s = f.state.clone();
            async move { assert!(checkins::set_platform(&s, host_id, &pairs).await.unwrap()) }
        };
        use checkins::PlatformValue::Text;
        set(vec![("distro", Text(Some("Debian 12".into())))]).await;
        assert_eq!(platform_state(&f.state).await.unwrap().0, "failed");
        let ev = events(&f.state).await;
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].0, ev[0].1.as_deref()), (1, Some("platform")));
        assert!(ev[0].2.contains("distro != \"NixOS 25.11\""), "{}", ev[0].2);

        // A second violation while failed is not a second event.
        set(vec![("os_release", Text(Some("5.10.0".into())))]).await;
        assert_eq!(events(&f.state).await.len(), 1);

        set(vec![
            ("distro", Text(Some("NixOS 25.11".into()))),
            ("os_release", Text(Some("6.12.1".into()))),
        ])
        .await;
        assert_eq!(platform_state(&f.state).await.unwrap().0, "ok");
        let ev = events(&f.state).await;
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[1].0, 0);

        // Rules that go away take the synthetic service along.
        f.write_rules("");
        reload(&f.state).await.unwrap();
        assert!(platform_state(&f.state).await.is_none());
    }

    #[tokio::test]
    async fn platform_rules_also_run_on_monit_reports() {
        let f = fixture(
            "check host testhost\n if os_name != \"Darwin\" then alert\n",
            |_| {},
        )
        .await;
        reload(&f.state).await.unwrap();
        collector::ingest(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert_eq!(platform_state(&f.state).await.unwrap().0, "failed");
        assert_eq!(
            events(&f.state)
                .await
                .iter()
                .filter(|e| e.1.as_deref() == Some("platform"))
                .count(),
            1
        );
        // The report removes no platform service, and repeats raise no event.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        collector::ingest(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert_eq!(platform_state(&f.state).await.unwrap().0, "failed");
        assert_eq!(
            events(&f.state)
                .await
                .iter()
                .filter(|e| e.1.as_deref() == Some("platform"))
                .count(),
            1
        );
    }

    async fn stored(state: &SharedState) -> Vec<String> {
        sqlx::query_scalar("SELECT name FROM services WHERE type < 100 ORDER BY name")
            .fetch_all(&state.db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn open_policy_accepts_every_service_without_findings() {
        let f = fixture("check host testhost\n expect service sshd\n", |_| {}).await;
        reload(&f.state).await.unwrap();
        let (_, rejected) = collector::ingest_report(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert!(rejected.is_empty());
        assert!(stored(&f.state).await.len() >= 10);
        assert!(
            events(&f.state)
                .await
                .iter()
                .all(|e| e.1.as_deref() != Some("nofifo"))
        );
    }

    #[tokio::test]
    async fn whitelist_drops_undeclared_services_and_reports_each_once() {
        let f = fixture(
            "set policy whitelist\ncheck host testhost\n expect service sshd\n expect service rootfs\n",
            |_| {},
        )
        .await;
        reload(&f.state).await.unwrap();
        let (_, rejected) = collector::ingest_report(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert!(rejected.contains(&"failing".to_owned()) && !rejected.contains(&"sshd".to_owned()));
        // Declared services and the system service only.
        assert_eq!(stored(&f.state).await, ["rootfs", "sshd", "testhost"]);
        let findings = |ev: Vec<(i64, Option<String>, String)>| {
            ev.into_iter()
                .filter(|e| e.2.contains("not declared"))
                .collect::<Vec<_>>()
        };
        let first = findings(events(&f.state).await);
        assert_eq!(first.len(), rejected.len());
        // They alert: state failed, one per service name.
        assert!(first.iter().all(|e| e.0 == 1));

        // Another report: no new events, even though the services are still turned away.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        collector::ingest(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert_eq!(findings(events(&f.state).await).len(), first.len());

        // Declaring one more service allows it and recovers its finding.
        f.write_rules(
            "set policy whitelist\ncheck host testhost\n expect service sshd\n expect service rootfs\n expect service failing\n",
        );
        reload(&f.state).await.unwrap();
        let ev = events(&f.state).await;
        let recovered: Vec<_> = ev
            .iter()
            .filter(|e| e.0 == 0 && e.1.as_deref() == Some("failing"))
            .collect();
        assert_eq!(recovered.len(), 1, "{ev:?}");
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        collector::ingest(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert!(stored(&f.state).await.contains(&"failing".to_owned()));

        // A per-host `open` policy overrides the global whitelist.
        f.write_rules("set policy whitelist\ncheck host testhost\n policy open\n");
        reload(&f.state).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let (_, rejected) = collector::ingest_report(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert!(rejected.is_empty());
        assert!(stored(&f.state).await.len() >= 10);
    }

    #[tokio::test]
    async fn an_expected_service_that_is_missing_fails_and_recovers() {
        let f = fixture(
            "check host testhost\n expect service sshd\n expect service backup-status\n",
            |_| {},
        )
        .await;
        reload(&f.state).await.unwrap();
        collector::ingest(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        let missing = |ev: &[(i64, Option<String>, String)]| {
            ev.iter()
                .filter(|e| e.2.contains("backup-status"))
                .map(|e| e.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(missing(&events(&f.state).await), [1]);
        let ev = events(&f.state).await;
        assert!(
            ev.iter()
                .any(|e| e.2.contains("expected service \"backup-status\" missing"))
        );
        // Not repeated by later reports.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        collector::ingest(&f.state, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert_eq!(missing(&events(&f.state).await), [1]);
        // It shows up: recovery. (Same report with one more service.)
        let mut with = doc();
        let svc = with
            .services
            .as_mut()
            .unwrap()
            .services
            .iter_mut()
            .find(|s| s.name() == "nofifo")
            .unwrap();
        svc.name_attr = Some("backup-status".into());
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        collector::ingest(&f.state, with, "127.0.0.1", None)
            .await
            .unwrap();
        assert_eq!(missing(&events(&f.state).await), [1, 0]);
    }
}

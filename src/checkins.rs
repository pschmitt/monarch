//! Check-ins: a dead man's switch for jobs and hosts without a Monit agent.
//!
//! A job calls `/ping/<token>` (success), `/ping/<token>/start`, `/fail` or
//! `/log`; Monarch alerts when it reports a failure or stays silent for longer
//! than `period + grace`. Every check-in is mirrored as a service of its host
//! (`model::SERVICE_TYPE_CHECKIN`) so host pages, events and notifications work
//! unchanged. The ping endpoint has no session: the token is the credential.

use anyhow::Result;
use std::net::SocketAddr;

use axum::{
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rand::Rng;
use serde_json::{Value, json};
use sqlx::{FromRow, SqliteConnection, SqlitePool};

use crate::{
    auth, collector,
    monit::model,
    state::{SharedState, now},
    tasks, views,
};

/// How much of a ping body is kept (the tail, where a log's errors are).
pub const MAX_BODY: usize = 10 * 1024;

#[derive(Debug, Clone, FromRow)]
pub struct CheckinRow {
    pub id: i64,
    pub host_id: i64,
    pub name: String,
    pub period: i64,
    pub grace: i64,
    pub last_ping: Option<i64>,
    pub last_start: Option<i64>,
    pub last_result: Option<String>,
    pub last_body: Option<String>,
    pub created_at: i64,
    /// Declared in the rules file (see `rules.rs`); read-only in the API.
    pub managed: i64,
    pub token_from_file: i64,
}

impl CheckinRow {
    /// When the next ping is due, excluding the grace time.
    pub fn due(&self) -> i64 {
        self.last_ping.unwrap_or(self.created_at) + self.period
    }

    /// When the check-in counts as overdue.
    pub fn deadline(&self) -> i64 {
        self.due() + self.grace
    }
}

/// A check-in with the host name and the state of its service.
#[derive(Debug, Clone, FromRow)]
pub struct CheckinFull {
    #[sqlx(flatten)]
    pub c: CheckinRow,
    pub host_name: String,
    pub state: String,
}

pub const FULL_SELECT: &str =
    "SELECT c.*, COALESCE(NULLIF(h.display_name, ''), h.hostname) AS host_name,
        COALESCE(s.state, 'init') AS state
     FROM checkins c JOIN hosts h ON h.id = c.host_id
     LEFT JOIN services s ON s.host_id = c.host_id AND s.name = c.name AND s.type = 100";

impl CheckinFull {
    pub fn json(&self) -> Value {
        let c = &self.c;
        json!({
            "id": c.id,
            "host_id": c.host_id,
            "host": self.host_name,
            "name": c.name,
            "period": c.period,
            "grace": c.grace,
            "state": self.state,
            "last_ping": c.last_ping,
            "last_start": c.last_start,
            "last_result": c.last_result,
            "last_body": c.last_body,
            "deadline": c.deadline(),
            "created_at": c.created_at,
            "managed": c.managed != 0,
            "token_from_file": c.token_from_file != 0,
        })
    }
}

pub async fn fetch_full(db: &SqlitePool, id: i64) -> Result<Option<CheckinFull>> {
    Ok(
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{FULL_SELECT} WHERE c.id = ?")))
            .bind(id)
            .fetch_optional(db)
            .await?,
    )
}

/// A new ping token: 24 random bytes, base64url. Only its hash is stored.
pub fn generate_token() -> String {
    let mut raw = [0u8; 24];
    rand::rng().fill_bytes(&mut raw);
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, raw)
}

pub fn token_hash(token: &str) -> String {
    auth::api_token_hash(token)
}

/// Seconds, or a number with a unit: `90`, `30m`, `26h`, `1d`, `2w`.
pub fn parse_duration(s: &str) -> Option<i64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: i64 = n.parse().ok()?;
    let mult = match unit.trim() {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 7 * 86400,
        _ => return None,
    };
    n.checked_mul(mult)
}

/// The last [`MAX_BODY`] bytes of a ping body as text.
pub fn tail_text(body: &[u8]) -> String {
    let mut start = body.len().saturating_sub(MAX_BODY);
    // Do not start in the middle of a UTF-8 sequence.
    while start < body.len() && body.len() > MAX_BODY && (body[start] & 0xC0) == 0x80 {
        start += 1;
    }
    String::from_utf8_lossy(&body[start..]).into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Success,
    Start,
    Fail,
    Log,
}

impl Kind {
    /// `start`, `fail`, `log`, or an exit status (0 = success), like healthchecks.io.
    /// A numeric kind also returns its exit status.
    pub fn parse_code(s: &str) -> Option<(Self, Option<i64>)> {
        match s {
            "start" => Some((Self::Start, None)),
            "fail" => Some((Self::Fail, None)),
            "log" => Some((Self::Log, None)),
            _ => match s.parse::<u8>() {
                Ok(0) => Some((Self::Success, Some(0))),
                Ok(n) => Some((Self::Fail, Some(i64::from(n)))),
                Err(_) => None,
            },
        }
    }

    /// The name stored in the ping log.
    pub fn log_name(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Start => "start",
            Self::Fail => "fail",
            Self::Log => "log",
        }
    }
}

/// A ping as received: what the log keeps.
#[derive(Debug, Clone, Copy)]
pub struct Received<'a> {
    pub kind: Kind,
    pub exit_code: Option<i64>,
    pub body: &'a [u8],
    pub remote: Option<&'a str>,
}

impl<'a> Received<'a> {
    pub fn new(kind: Kind, body: &'a [u8]) -> Self {
        Self {
            kind,
            exit_code: None,
            body,
            remote: None,
        }
    }
}

/// Append a row to the ping log and drop the rows beyond the newest `keep`.
pub async fn log_ping(
    conn: &mut SqliteConnection,
    checkin_id: i64,
    ts: i64,
    kind: &str,
    rec: &Received<'_>,
    keep: usize,
) -> Result<()> {
    let body = (!rec.body.is_empty()).then(|| tail_text(rec.body));
    sqlx::query(
        "INSERT INTO checkin_pings (checkin_id, ts, kind, exit_code, body, remote)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(checkin_id)
    .bind(ts)
    .bind(kind)
    .bind(rec.exit_code)
    .bind(body)
    .bind(rec.remote)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "DELETE FROM checkin_pings WHERE checkin_id = ?1 AND id NOT IN
         (SELECT id FROM checkin_pings WHERE checkin_id = ?1 ORDER BY id DESC LIMIT ?2)",
    )
    .bind(checkin_id)
    .bind(i64::try_from(keep).unwrap_or(i64::MAX))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Write the service row mirroring a check-in. Keeps `state_since` while the state is unchanged.
pub(crate) async fn upsert_service(
    conn: &mut SqliteConnection,
    c: &CheckinRow,
    state: &str,
    ts: i64,
) -> Result<()> {
    let since: Option<(String, Option<i64>)> =
        sqlx::query_as("SELECT state, state_since FROM services WHERE host_id = ? AND name = ?")
            .bind(c.host_id)
            .bind(&c.name)
            .fetch_optional(&mut *conn)
            .await?;
    let since = match since {
        Some((prev, Some(s))) if prev == state => s,
        _ => ts,
    };
    let data = json!({
        "checkin_id": c.id,
        "managed": c.managed != 0,
        "period": c.period,
        "grace": c.grace,
        "last_ping": c.last_ping,
        "last_start": c.last_start,
        "last_result": c.last_result,
        "last_body": c.last_body,
        "deadline": c.deadline(),
    });
    sqlx::query(
        "INSERT INTO services (host_id, name, type, status, status_hint, monitor, monitor_mode, onreboot,
            pending_action, every, collected_at, data, state, state_since, last_seen)
         VALUES (?, ?, ?, ?, 0, ?, 0, 0, 0, NULL, ?, ?, ?, ?, ?)
         ON CONFLICT (host_id, name) DO UPDATE SET
            type = excluded.type, status = excluded.status, monitor = excluded.monitor,
            collected_at = excluded.collected_at, data = excluded.data, state = excluded.state,
            state_since = excluded.state_since, last_seen = excluded.last_seen",
    )
    .bind(c.host_id)
    .bind(&c.name)
    .bind(model::SERVICE_TYPE_CHECKIN)
    .bind(if state == "failed" {
        model::EVENT_CHECKIN
    } else {
        0
    })
    // 1 = monitored, 3 = monitored and still initializing (no ping yet)
    .bind(if state == "init" { 3 } else { 1 })
    .bind(ts as f64)
    .bind(data.to_string())
    .bind(state)
    .bind(since)
    .bind(ts)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Create the service row of a new check-in.
pub async fn create_service(db: &SqlitePool, c: &CheckinRow) -> Result<()> {
    let mut conn = db.acquire().await?;
    upsert_service(&mut conn, c, "init", now()).await
}

/// Refresh the service row after period or grace changed, keeping its state.
pub async fn refresh_service(db: &SqlitePool, c: &CheckinRow) -> Result<()> {
    let mut conn = db.acquire().await?;
    sync_service(&mut conn, c).await
}

/// Write the service row of a check-in, keeping its state (`init` for a new one).
pub(crate) async fn sync_service(conn: &mut SqliteConnection, c: &CheckinRow) -> Result<()> {
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM services WHERE host_id = ? AND name = ?")
            .bind(c.host_id)
            .bind(&c.name)
            .fetch_optional(&mut *conn)
            .await?;
    upsert_service(conn, c, state.as_deref().unwrap_or("init"), now()).await
}

async fn insert_event(
    conn: &mut SqliteConnection,
    c: &CheckinRow,
    ev_state: i64,
    message: String,
    ts: i64,
) -> Result<i64> {
    Ok(sqlx::query(
        "INSERT INTO events (host_id, service, service_type, event_type, state, action, message, created_at, source)
         VALUES (?, ?, ?, ?, ?, 1, ?, ?, 'monarch')",
    )
    .bind(c.host_id)
    .bind(&c.name)
    .bind(model::SERVICE_TYPE_CHECKIN)
    .bind(model::EVENT_CHECKIN)
    .bind(ev_state)
    .bind(message)
    .bind(ts as f64)
    .execute(&mut *conn)
    .await?
    .last_insert_rowid())
}

/// Delete a check-in with its service and per-check alert settings.
pub(crate) async fn delete_checkin_rows(conn: &mut SqliteConnection, c: &CheckinRow) -> Result<()> {
    sqlx::query("DELETE FROM checkins WHERE id = ?")
        .bind(c.id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM services WHERE host_id = ? AND name = ? AND type = ?")
        .bind(c.host_id)
        .bind(&c.name)
        .bind(model::SERVICE_TYPE_CHECKIN)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM check_alerts WHERE host_id = ? AND service = ?")
        .bind(c.host_id)
        .bind(&c.name)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Delete an agent-less host that has no check-ins left. Returns whether it did.
pub(crate) async fn delete_empty_agentless_host(
    conn: &mut SqliteConnection,
    host_id: i64,
) -> Result<bool> {
    Ok(sqlx::query(
        "DELETE FROM hosts WHERE id = ? AND agentless = 1
         AND NOT EXISTS (SELECT 1 FROM checkins WHERE host_id = ?)",
    )
    .bind(host_id)
    .bind(host_id)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

pub async fn publish_host(state: &SharedState, host_id: i64) -> Result<()> {
    if let Some(summary) = views::host_summary_by_id(&state.db, host_id).await? {
        state.publish(json!({"type": "host", "host": summary}));
    }
    Ok(())
}

/// Handle a ping. Returns false for an unknown token.
pub async fn ping(state: &SharedState, token: &str, rec: Received<'_>) -> Result<bool> {
    let _guard = state.ingest_lock.lock().await;
    let hash = token_hash(token);
    let Some(c) = sqlx::query_as::<_, CheckinRow>("SELECT * FROM checkins WHERE token_hash = ?")
        .bind(&hash)
        .fetch_optional(&state.db)
        .await?
    else {
        return Ok(false);
    };
    ping_checkin(state, c, rec).await?;
    Ok(true)
}

/// Record a ping of a known check-in. The caller holds the ingest lock.
pub async fn ping_checkin(state: &SharedState, mut c: CheckinRow, rec: Received<'_>) -> Result<()> {
    let kind = rec.kind;
    let ts = now();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let prev: String = sqlx::query_scalar(
        "SELECT state FROM services WHERE host_id = ? AND name = ? AND type = 100",
    )
    .bind(c.host_id)
    .bind(&c.name)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_else(|| "init".to_owned());

    let text = (!rec.body.is_empty()).then(|| tail_text(rec.body));
    // `if body matches ... then alert`: a success whose body matches counts as a failure.
    let mut body_rule: Option<String> = None;
    if kind == Kind::Success {
        let hostname: Option<String> =
            sqlx::query_scalar("SELECT hostname FROM hosts WHERE id = ?")
                .bind(c.host_id)
                .fetch_optional(&mut *tx)
                .await?;
        let active = state.active_rules();
        body_rule = hostname
            .and_then(|h| active.rules.checkin(&h, &c.name).cloned())
            .and_then(|r| {
                let body = text.as_deref().unwrap_or_default();
                r.body
                    .into_iter()
                    .find(|b| b.regex.is_match(body))
                    .map(|b| b.text)
            });
    }
    let failed = kind == Kind::Fail || body_rule.is_some();
    let new_state = match kind {
        Kind::Success | Kind::Fail if failed => "failed",
        Kind::Success | Kind::Fail => "ok",
        Kind::Start | Kind::Log => prev.as_str(),
    }
    .to_owned();
    match kind {
        Kind::Success | Kind::Fail => {
            c.last_ping = Some(ts);
            c.last_result = Some(if failed { "fail" } else { "ok" }.to_owned());
            c.last_body = text;
        }
        Kind::Start => {
            c.last_start = Some(ts);
            if text.is_some() {
                c.last_body = text;
            }
        }
        Kind::Log => {
            if text.is_some() {
                c.last_body = text;
            }
        }
    }
    sqlx::query(
        "UPDATE checkins SET last_ping = ?, last_start = ?, last_result = ?, last_body = ? WHERE id = ?",
    )
    .bind(c.last_ping)
    .bind(c.last_start)
    .bind(&c.last_result)
    .bind(&c.last_body)
    .bind(c.id)
    .execute(&mut *tx)
    .await?;
    let keep = state.config.ping_log_keep;
    log_ping(&mut tx, c.id, ts, kind.log_name(), &rec, keep).await?;
    upsert_service(&mut tx, &c, &new_state, ts).await?;
    if matches!(kind, Kind::Success | Kind::Fail) {
        // An agent-less host has no other report; its last check-in is its last sign of life.
        sqlx::query("UPDATE hosts SET last_seen = ? WHERE id = ? AND agentless = 1")
            .bind(ts)
            .bind(c.host_id)
            .execute(&mut *tx)
            .await?;
    }

    let mut events = Vec::new();
    if new_state == "failed" && prev != "failed" {
        let message = match &body_rule {
            Some(rule) => format!("{} reported success, but its {rule}", c.name),
            None => format!("{} reported a failure", c.name),
        };
        events.push(insert_event(&mut tx, &c, 1, message, ts).await?);
    } else if new_state == "ok" && prev == "failed" {
        events
            .push(insert_event(&mut tx, &c, 0, format!("{} checked in again", c.name), ts).await?);
    }
    tx.commit().await?;

    if !events.is_empty() || prev != new_state {
        publish_host(state, c.host_id).await?;
    }
    collector::publish_events(state, &events).await?;
    Ok(())
}

/// Mark check-ins failed that were not pinged within `period + grace`.
pub async fn check_overdue(state: &SharedState) -> Result<()> {
    let _guard = state.ingest_lock.lock().await;
    let ts = now();
    let rows: Vec<CheckinFull> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{FULL_SELECT} WHERE COALESCE(s.state, 'init') != 'failed'"
    )))
    .fetch_all(&state.db)
    .await?;
    for row in rows.into_iter().filter(|r| ts > r.c.deadline()) {
        let c = &row.c;
        let silent = ts - c.last_ping.unwrap_or(c.created_at);
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        upsert_service(&mut tx, c, "failed", ts).await?;
        let ev = insert_event(
            &mut tx,
            c,
            1,
            format!(
                "No check-in from {}/{} for {}",
                row.host_name,
                c.name,
                tasks::human(silent)
            ),
            ts,
        )
        .await?;
        tx.commit().await?;
        tracing::warn!(host = %row.host_name, check = %c.name, silent_for = silent, "check-in overdue");
        publish_host(state, c.host_id).await?;
        collector::publish_events(state, &[ev]).await?;
    }
    Ok(())
}

const PING_REALM: &str = "Basic realm=\"monarch ping\"";

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(axum::http::header::WWW_AUTHENTICATE, PING_REALM)],
        "authentication required\n",
    )
        .into_response()
}

/// Whether the request carries basic credentials of a `collector` or `admin` user.
async fn ping_credentials_ok(state: &SharedState, headers: &HeaderMap) -> Result<bool> {
    use base64::Engine as _;
    use sha2::Digest as _;
    let Some(creds) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Basic ")
                .or_else(|| v.strip_prefix("basic "))
        })
        .and_then(|v| {
            base64::engine::general_purpose::STANDARD
                .decode(v.trim())
                .ok()
        })
        .and_then(|v| String::from_utf8(v).ok())
    else {
        return Ok(false);
    };
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"ping\0");
    hasher.update(creds.as_bytes());
    let key: [u8; 32] = hasher.finalize().into();
    {
        let mut cache = state.collector_auth.lock().unwrap();
        cache.retain(|_, t| t.elapsed() < std::time::Duration::from_secs(600));
        if cache.contains_key(&key) {
            return Ok(true);
        }
    }
    let (user, pass) = creds.split_once(':').unwrap_or((&creds, ""));
    let user = collector::percent_decode(user);
    let pass = collector::percent_decode(pass);
    match auth::check_credentials(&state.db, &user, &pass).await? {
        Some(u) if matches!(u.role.as_str(), "collector" | "admin") => {
            state
                .collector_auth
                .lock()
                .unwrap()
                .insert(key, std::time::Instant::now());
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Basic auth for `/ping/...`, when on for the host (the rules' `ping auth`) or
/// globally (`ping_auth`). `hostname` is `None` when the URL names no known host: the
/// global setting decides, so an unauthenticated client cannot probe for tokens.
/// Returns the answer to send when the request must not go on.
pub(crate) async fn ping_gate(
    state: &SharedState,
    headers: &HeaderMap,
    hostname: Option<&str>,
) -> Option<Response> {
    let mode = hostname
        .and_then(|h| state.active_rules().rules.ping_auth_of(h))
        .unwrap_or(state.config.ping_auth);
    if mode == crate::config::PingAuth::Off {
        return None;
    }
    match ping_credentials_ok(state, headers).await {
        Ok(true) => None,
        Ok(false) => Some(unauthorized()),
        Err(e) => Some(internal(e)),
    }
}

/// The host a ping token belongs to.
async fn host_of_token(state: &SharedState, token: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT h.hostname FROM checkins c JOIN hosts h ON h.id = c.host_id WHERE c.token_hash = ?",
    )
    .bind(token_hash(token))
    .fetch_optional(&state.db)
    .await?)
}

/// The address of the client: the first `X-Forwarded-For` entry, else the peer.
fn remote_of(headers: &HeaderMap, peer: SocketAddr) -> String {
    collector::client_ip(headers).unwrap_or_else(|| peer.ip().to_string())
}

/// The authentication gate of a token route; `Some` is the answer to send instead.
async fn gate_token(state: &SharedState, headers: &HeaderMap, token: &str) -> Option<Response> {
    match host_of_token(state, token).await {
        Ok(host) => ping_gate(state, headers, host.as_deref()).await,
        Err(e) => Some(internal(e)),
    }
}

/// `GET|POST /ping/{token}`
pub async fn ping_success(
    state: State<SharedState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let remote = remote_of(&headers, peer);
    let rec = Received {
        exit_code: None,
        remote: Some(&remote),
        ..Received::new(Kind::Success, &body)
    };
    if let Some(r) = gate_token(&state.0, &headers, &token).await {
        return r;
    }
    handle(state.0, &token, rec).await
}

/// `GET|POST /ping/{token}/{kind}`
pub async fn ping_kind(
    state: State<SharedState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((token, kind)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let remote = remote_of(&headers, peer);
    if let Some(r) = gate_token(&state.0, &headers, &token).await {
        return r;
    }
    match Kind::parse_code(&kind) {
        Some((k, code)) => {
            let rec = Received {
                kind: k,
                exit_code: code,
                body: &body,
                remote: Some(&remote),
            };
            handle(state.0, &token, rec).await
        }
        None => not_found(),
    }
}

/// Platform fields of an agent-less host, named after the `hosts` columns.
/// They mean what Monit's report means: `os_name` is the kernel name (`uname -s`),
/// `os_release` the kernel release (`uname -r`), `os_version` the kernel build
/// string (`uname -v`) and `machine` the architecture (`uname -m`). `distro` is
/// the distribution and has no Monit counterpart.
const PLATFORM_TEXT: [&str; 5] = ["distro", "os_name", "os_release", "os_version", "machine"];
const PLATFORM_INT: [(&str, i64); 3] = [
    ("cpu_count", 100_000),
    ("mem_total_kb", 1 << 40),
    ("swap_total_kb", 1 << 40),
];
const MAX_PLATFORM_TEXT: usize = 256;

/// A validated value for one platform column; `None` clears it.
#[derive(Debug, Clone, PartialEq)]
pub enum PlatformValue {
    Text(Option<String>),
    Int(Option<i64>),
}

pub fn is_platform_field(key: &str) -> bool {
    PLATFORM_TEXT.contains(&key) || PLATFORM_INT.iter().any(|(k, _)| *k == key)
}

/// Validate a platform update. Absent fields stay as they are, `null` and an
/// empty string clear a field.
pub fn parse_platform(
    body: &serde_json::Map<String, Value>,
) -> Result<Vec<(&'static str, PlatformValue)>, String> {
    let mut out = Vec::new();
    for (key, value) in body {
        if let Some(col) = PLATFORM_TEXT.iter().find(|k| **k == key) {
            let text = match value {
                Value::Null => None,
                Value::String(s) if s.trim().is_empty() => None,
                Value::String(s) => {
                    let s = s.trim();
                    if s.chars().count() > MAX_PLATFORM_TEXT {
                        return Err(format!(
                            "{key} must be at most {MAX_PLATFORM_TEXT} characters"
                        ));
                    }
                    if s.chars().any(char::is_control) {
                        return Err(format!("{key} must not contain control characters"));
                    }
                    Some(s.to_owned())
                }
                _ => return Err(format!("{key} must be a string")),
            };
            out.push((*col, PlatformValue::Text(text)));
        } else if let Some((col, max)) = PLATFORM_INT.iter().find(|(k, _)| *k == key) {
            let n = match value {
                Value::Null => None,
                v => {
                    let n = v
                        .as_i64()
                        .ok_or_else(|| format!("{key} must be a whole number"))?;
                    let min = i64::from(*col == "cpu_count");
                    if !(min..=*max).contains(&n) {
                        return Err(format!("{key} must be between {min} and {max}"));
                    }
                    Some(n)
                }
            };
            out.push((*col, PlatformValue::Int(n)));
        } else {
            return Err(format!(
                "unknown field {key}; use {}",
                PLATFORM_TEXT
                    .iter()
                    .copied()
                    .chain(PLATFORM_INT.iter().map(|(k, _)| *k))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if out.is_empty() {
        return Err("no platform fields given".to_owned());
    }
    Ok(out)
}

/// Store platform data on an agent-less host. Returns false, changing nothing,
/// when the host has a Monit agent: that data comes from its reports.
pub async fn set_platform(
    state: &SharedState,
    host_id: i64,
    values: &[(&'static str, PlatformValue)],
) -> Result<bool> {
    let _guard = state.ingest_lock.lock().await;
    let sets = values
        .iter()
        .map(|(col, _)| format!("{col} = ?"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "UPDATE hosts SET {sets}, platform_updated_at = ?
         WHERE id = ? AND agentless = 1 AND last_push IS NULL"
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
    for (_, v) in values {
        q = match v {
            PlatformValue::Text(t) => q.bind(t.clone()),
            PlatformValue::Int(n) => q.bind(*n),
        };
    }
    let changed = q
        .bind(now())
        .bind(host_id)
        .execute(&state.db)
        .await?
        .rows_affected();
    if changed == 0 {
        return Ok(false);
    }
    let events = crate::policy::evaluate_platform_locked(state, host_id).await?;
    publish_host(state, host_id).await?;
    collector::publish_events(state, &events).await?;
    Ok(true)
}

/// `POST /ping/{token}/meta`: platform data of the check-in's host. This is
/// not a ping: the check-in's state and deadline stay as they are.
pub async fn ping_meta(
    State(state): State<SharedState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let remote = remote_of(&headers, peer);
    if let Some(r) = gate_token(&state, &headers, &token).await {
        return r;
    }
    meta_for_token(&state, &token, &body, Some(&remote)).await
}

async fn meta_for_token(
    state: &SharedState,
    token: &str,
    body: &[u8],
    remote: Option<&str>,
) -> Response {
    let row: Option<(i64, i64)> =
        match sqlx::query_as("SELECT id, host_id FROM checkins WHERE token_hash = ?")
            .bind(token_hash(token))
            .fetch_optional(&state.db)
            .await
        {
            Ok(id) => id,
            Err(e) => return internal(e.into()),
        };
    let Some((checkin_id, host_id)) = row else {
        return not_found();
    };
    meta_for_checkin(state, checkin_id, host_id, body, remote).await
}

pub(crate) async fn meta_for_checkin(
    state: &SharedState,
    checkin_id: i64,
    host_id: i64,
    body: &[u8],
    remote: Option<&str>,
) -> Response {
    // The upload is logged whatever its outcome, so a misbehaving client shows up.
    let rec = Received {
        exit_code: None,
        remote,
        ..Received::new(Kind::Log, body)
    };
    let logged = async {
        let mut conn = state.db.acquire().await?;
        log_ping(
            &mut conn,
            checkin_id,
            now(),
            "meta",
            &rec,
            state.config.ping_log_keep,
        )
        .await
    }
    .await;
    if let Err(e) = logged {
        return internal(e);
    }
    let map = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(m)) => m,
        _ => {
            return (StatusCode::BAD_REQUEST, "body must be a JSON object\n").into_response();
        }
    };
    let values = match parse_platform(&map) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, format!("{e}\n")).into_response(),
    };
    match set_platform(state, host_id, &values).await {
        Ok(true) => "OK\n".into_response(),
        Ok(false) => (
            StatusCode::CONFLICT,
            "this host has a Monit agent; its platform comes from the agent\n",
        )
            .into_response(),
        Err(e) => internal(e),
    }
}

pub(crate) fn internal(e: anyhow::Error) -> Response {
    tracing::error!("check-in request failed: {e:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error\n").into_response()
}

pub(crate) fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found\n").into_response()
}

async fn handle(state: SharedState, token: &str, rec: Received<'_>) -> Response {
    match ping(&state, token, rec).await {
        Ok(true) => "OK\n".into_response(),
        Ok(false) => not_found(),
        Err(e) => internal(e),
    }
}

/// Find a host by hostname, or create an agent-less one.
pub async fn ensure_host(db: &SqlitePool, hostname: &str) -> Result<i64> {
    let mut conn = db.acquire().await?;
    ensure_host_conn(&mut conn, hostname).await
}

/// [`ensure_host`] on an open connection or transaction.
pub async fn ensure_host_conn(db: &mut SqliteConnection, hostname: &str) -> Result<i64> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM hosts WHERE lower(trim(hostname)) = lower(trim(?)) ORDER BY agentless, id LIMIT 1",
    )
    .bind(hostname)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let ts = now();
    Ok(sqlx::query(
        "INSERT INTO hosts (monit_id, hostname, first_seen, last_seen, online, agentless)
         VALUES (?, ?, ?, ?, 1, 1)",
    )
    .bind(format!("agentless:{hostname}"))
    .bind(hostname)
    .bind(ts)
    .bind(ts)
    .execute(&mut *db)
    .await?
    .last_insert_rowid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Settings};

    async fn state() -> SharedState {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        crate::state::AppState::new(db, Config::default(), Settings::default()).unwrap()
    }

    /// Create an agent-less host with one check-in; returns (token, checkin id).
    async fn make(state: &SharedState, period: i64, grace: i64) -> (String, i64) {
        let host_id = ensure_host(&state.db, "laptop").await.unwrap();
        let token = generate_token();
        let id = sqlx::query(
            "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at)
             VALUES (?, 'backup', ?, ?, ?, ?)",
        )
        .bind(host_id)
        .bind(token_hash(&token))
        .bind(period)
        .bind(grace)
        .bind(now())
        .execute(&state.db)
        .await
        .unwrap()
        .last_insert_rowid();
        let c = fetch_full(&state.db, id).await.unwrap().unwrap().c;
        create_service(&state.db, &c).await.unwrap();
        (token, id)
    }

    #[derive(sqlx::FromRow)]
    struct LogRow {
        kind: String,
        exit_code: Option<i64>,
        body: Option<String>,
        remote: Option<String>,
    }

    async fn svc_state(state: &SharedState) -> String {
        sqlx::query_scalar("SELECT state FROM services WHERE name = 'backup'")
            .fetch_one(&state.db)
            .await
            .unwrap()
    }

    async fn events(state: &SharedState) -> Vec<(i64, String)> {
        sqlx::query_as("SELECT state, message FROM events ORDER BY id")
            .fetch_all(&state.db)
            .await
            .unwrap()
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("90"), Some(90));
        assert_eq!(parse_duration("30m"), Some(1800));
        assert_eq!(parse_duration("26h"), Some(93600));
        assert_eq!(parse_duration("1d"), Some(86400));
        assert_eq!(parse_duration("2w"), Some(1209600));
        assert_eq!(parse_duration("x"), None);
        assert_eq!(parse_duration("5y"), None);
        assert_eq!(parse_duration(""), None);
    }

    #[test]
    fn keeps_the_tail_of_long_bodies() {
        let body = format!("{}{}", "a".repeat(20_000), "end");
        let t = tail_text(body.as_bytes());
        assert_eq!(t.len(), MAX_BODY);
        assert!(t.ends_with("end"));
        // Never starts inside a multi-byte character.
        let body = "é".repeat(MAX_BODY);
        assert!(!tail_text(body.as_bytes()).contains('\u{fffd}'));
        assert_eq!(Kind::parse_code("0"), Some((Kind::Success, Some(0))));
        assert_eq!(Kind::parse_code("2"), Some((Kind::Fail, Some(2))));
        assert_eq!(Kind::parse_code("start"), Some((Kind::Start, None)));
        assert_eq!(Kind::parse_code("nope"), None);
    }

    #[tokio::test]
    async fn ping_success_start_log_and_fail() {
        let s = state().await;
        let (token, id) = make(&s, 3600, 600).await;
        assert_eq!(svc_state(&s).await, "init");

        // /start and /log do not change the state.
        assert!(
            ping(&s, &token, Received::new(Kind::Start, b""))
                .await
                .unwrap()
        );
        assert!(
            ping(&s, &token, Received::new(Kind::Log, b"hello"))
                .await
                .unwrap()
        );
        assert_eq!(svc_state(&s).await, "init");
        let c = fetch_full(&s.db, id).await.unwrap().unwrap().c;
        assert!(c.last_start.is_some() && c.last_ping.is_none());
        assert_eq!(c.last_body.as_deref(), Some("hello"));
        assert!(events(&s).await.is_empty());

        assert!(
            ping(&s, &token, Received::new(Kind::Success, b"done"))
                .await
                .unwrap()
        );
        assert_eq!(svc_state(&s).await, "ok");
        let c = fetch_full(&s.db, id).await.unwrap().unwrap().c;
        assert_eq!(c.last_result.as_deref(), Some("ok"));
        assert_eq!(c.last_body.as_deref(), Some("done"));
        // init -> ok is not a recovery.
        assert!(events(&s).await.is_empty());

        assert!(
            ping(&s, &token, Received::new(Kind::Fail, b"boom"))
                .await
                .unwrap()
        );
        assert_eq!(svc_state(&s).await, "failed");
        let ev = events(&s).await;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].0, 1);

        // A second failure does not repeat the event; a success recovers.
        assert!(
            ping(&s, &token, Received::new(Kind::Fail, b""))
                .await
                .unwrap()
        );
        assert_eq!(events(&s).await.len(), 1);
        assert!(
            ping(&s, &token, Received::new(Kind::Success, b""))
                .await
                .unwrap()
        );
        assert_eq!(svc_state(&s).await, "ok");
        let ev = events(&s).await;
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[1].0, 0);

        let (ty, monitor): (i64, i64) =
            sqlx::query_as("SELECT type, monitor FROM services WHERE name = 'backup'")
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!((ty, monitor), (model::SERVICE_TYPE_CHECKIN, 1));
    }

    #[tokio::test]
    async fn ping_log_records_every_ping_and_keeps_the_newest() {
        let cfg = Config {
            ping_log_keep: 3,
            ..Config::default()
        };
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        let s = crate::state::AppState::new(db, cfg, Settings::default()).unwrap();
        let (token, id) = make(&s, 3600, 600).await;
        let rec = |kind, code, body: &'static [u8]| Received {
            kind,
            exit_code: code,
            body,
            remote: Some("192.0.2.1"),
        };
        assert!(ping(&s, &token, rec(Kind::Start, None, b"")).await.unwrap());
        assert!(
            ping(&s, &token, rec(Kind::Success, Some(0), b"one"))
                .await
                .unwrap()
        );
        assert!(
            ping(&s, &token, rec(Kind::Fail, Some(2), b"two"))
                .await
                .unwrap()
        );
        assert!(
            ping(&s, &token, rec(Kind::Log, None, b"three"))
                .await
                .unwrap()
        );
        assert_eq!(
            meta(&s, &token, r#"{"cpu_count":2}"#).await.status(),
            StatusCode::OK
        );
        let rows: Vec<LogRow> = sqlx::query_as(
            "SELECT kind, exit_code, body, remote FROM checkin_pings WHERE checkin_id = ? ORDER BY id",
        )
        .bind(id)
        .fetch_all(&s.db)
        .await
        .unwrap();
        // Only the newest three remain.
        let kinds: Vec<&str> = rows.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(kinds, ["fail", "log", "meta"]);
        assert_eq!(rows[0].exit_code, Some(2));
        assert_eq!(rows[0].body.as_deref(), Some("two"));
        assert_eq!(rows[0].remote.as_deref(), Some("192.0.2.1"));
        assert_eq!(rows[2].body.as_deref(), Some(r#"{"cpu_count":2}"#));
        // Events stay state transitions only: one failure, nothing per ping.
        assert_eq!(events(&s).await.len(), 1);
    }

    #[tokio::test]
    async fn unknown_token_is_not_found() {
        let s = state().await;
        let (_token, _) = make(&s, 3600, 600).await;
        assert!(
            !ping(&s, "nope", Received::new(Kind::Success, b""))
                .await
                .unwrap()
        );
        let r = handle(s.clone(), "nope", Received::new(Kind::Success, b"")).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let r = handle(s.clone(), &_token, Received::new(Kind::Success, b"")).await;
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn overdue_check_in_fails_and_recovers() {
        let s = state().await;
        let (token, id) = make(&s, 3600, 600).await;
        // Not overdue yet.
        check_overdue(&s).await.unwrap();
        assert_eq!(svc_state(&s).await, "init");

        sqlx::query("UPDATE checkins SET created_at = ? WHERE id = ?")
            .bind(now() - 3600 - 601)
            .bind(id)
            .execute(&s.db)
            .await
            .unwrap();
        check_overdue(&s).await.unwrap();
        assert_eq!(svc_state(&s).await, "failed");
        let ev = events(&s).await;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].0, 1);
        assert!(
            ev[0].1.starts_with("No check-in from laptop/backup for"),
            "{}",
            ev[0].1
        );

        // Already failed: no second event.
        check_overdue(&s).await.unwrap();
        assert_eq!(events(&s).await.len(), 1);

        assert!(
            ping(&s, &token, Received::new(Kind::Success, b""))
                .await
                .unwrap()
        );
        assert_eq!(svc_state(&s).await, "ok");
        let ev = events(&s).await;
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[1].0, 0);
        // The deadline restarts with the ping.
        check_overdue(&s).await.unwrap();
        assert_eq!(svc_state(&s).await, "ok");
    }

    #[tokio::test]
    async fn monit_reports_keep_check_in_services() {
        let s = state().await;
        let doc =
            || crate::monit::xml::parse(include_bytes!("../tests/fixtures/status.xml")).unwrap();
        let host_id = collector::ingest(&s, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        let c = CheckinRow {
            id: 0,
            host_id,
            name: "backup".into(),
            period: 3600,
            grace: 60,
            last_ping: None,
            last_start: None,
            last_result: None,
            last_body: None,
            created_at: now(),
            managed: 0,
            token_from_file: 0,
        };
        sqlx::query(
            "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at) VALUES (?, 'backup', ?, 3600, 60, ?)",
        )
        .bind(host_id)
        .bind(token_hash("t"))
        .bind(c.created_at)
        .execute(&s.db)
        .await
        .unwrap();
        create_service(&s.db, &c).await.unwrap();

        // A later report does not mention it: it must survive, Monit services do not.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        collector::ingest(&s, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        assert_eq!(svc_state(&s).await, "init");
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM services WHERE host_id = ? AND type != 100")
                .bind(host_id)
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert!(n >= 5);
    }

    #[tokio::test]
    async fn agentless_hosts_are_not_marked_offline() {
        let s = state().await;
        let (_token, _) = make(&s, 3600, 600).await;
        sqlx::query("UPDATE hosts SET last_seen = 0")
            .execute(&s.db)
            .await
            .unwrap();
        tasks::heartbeat(&s).await.unwrap();
        let online: i64 = sqlx::query_scalar("SELECT online FROM hosts WHERE hostname = 'laptop'")
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert_eq!(online, 1);
        // A host with an agent is still marked offline.
        sqlx::query("INSERT INTO hosts (monit_id, hostname, first_seen, last_seen, online) VALUES ('m', 'agent', 0, 0, 1)")
            .execute(&s.db)
            .await
            .unwrap();
        tasks::heartbeat(&s).await.unwrap();
        let online: i64 = sqlx::query_scalar("SELECT online FROM hosts WHERE hostname = 'agent'")
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert_eq!(online, 0);
    }

    async fn host_row(state: &SharedState, host_id: i64) -> crate::views::HostRow {
        sqlx::query_as("SELECT * FROM hosts WHERE id = ?")
            .bind(host_id)
            .fetch_one(&state.db)
            .await
            .unwrap()
    }

    async fn meta(state: &SharedState, token: &str, body: &str) -> Response {
        meta_for_token(state, token, body.as_bytes(), None).await
    }

    #[tokio::test]
    async fn meta_sets_platform_without_pinging() {
        let s = state().await;
        let (token, id) = make(&s, 3600, 600).await;
        let before = fetch_full(&s.db, id).await.unwrap().unwrap();
        let body = r##"{"distro":"NixOS 25.11","os_name":"Linux","os_release":"6.12.1","os_version":"#1-NixOS SMP","machine":"x86_64","cpu_count":8,"mem_total_kb":16384000,"swap_total_kb":0}"##;
        assert_eq!(meta(&s, &token, body).await.status(), StatusCode::OK);
        let h = host_row(&s, before.c.host_id).await;
        assert_eq!(h.distro.as_deref(), Some("NixOS 25.11"));
        assert_eq!(h.os_name.as_deref(), Some("Linux"));
        assert_eq!(h.os_release.as_deref(), Some("6.12.1"));
        assert_eq!(h.os_version.as_deref(), Some("#1-NixOS SMP"));
        assert_eq!(h.machine.as_deref(), Some("x86_64"));
        assert_eq!(
            (h.cpu_count, h.mem_total_kb, h.swap_total_kb),
            (Some(8), Some(16384000), Some(0))
        );
        assert!(h.platform_updated_at.is_some());
        // Not a ping: nothing about the check-in changed.
        let after = fetch_full(&s.db, id).await.unwrap().unwrap();
        assert_eq!(after.state, "init");
        assert_eq!(after.c.last_ping, None);
        assert_eq!(after.c.last_start, None);
        assert!(events(&s).await.is_empty());

        // Every field is optional: a partial update keeps the others, null clears.
        assert_eq!(
            meta(&s, &token, r#"{"cpu_count":16,"distro":null}"#)
                .await
                .status(),
            StatusCode::OK
        );
        let h = host_row(&s, before.c.host_id).await;
        assert_eq!((h.cpu_count, h.distro.clone()), (Some(16), None));
        assert_eq!(h.os_name.as_deref(), Some("Linux"));
    }

    #[tokio::test]
    async fn meta_rejects_unknown_tokens_and_bad_bodies() {
        let s = state().await;
        let (token, id) = make(&s, 3600, 600).await;
        assert_eq!(meta(&s, "nope", "{}").await.status(), StatusCode::NOT_FOUND);
        for bad in [
            "",
            "not json",
            "[1]",
            "{}",
            r#"{"hostname":"x"}"#,
            r#"{"cpu_count":"8"}"#,
            r#"{"cpu_count":0}"#,
            r#"{"mem_total_kb":-1}"#,
            r#"{"os_name":5}"#,
            r#"{"os_name":"a\nb"}"#,
        ] {
            let r = meta(&s, &token, bad).await;
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{bad}");
        }
        let long = format!(r#"{{"distro":"{}"}}"#, "x".repeat(MAX_PLATFORM_TEXT + 1));
        assert_eq!(
            meta(&s, &token, &long).await.status(),
            StatusCode::BAD_REQUEST
        );
        let host_id = fetch_full(&s.db, id).await.unwrap().unwrap().c.host_id;
        assert!(host_row(&s, host_id).await.platform_updated_at.is_none());
    }

    #[tokio::test]
    async fn meta_never_overwrites_a_monit_agent() {
        let s = state().await;
        let doc =
            || crate::monit::xml::parse(include_bytes!("../tests/fixtures/status.xml")).unwrap();
        let host_id = collector::ingest(&s, doc(), "127.0.0.1", None)
            .await
            .unwrap();
        let token = generate_token();
        sqlx::query(
            "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at) VALUES (?, 'backup', ?, 3600, 60, ?)",
        )
        .bind(host_id)
        .bind(token_hash(&token))
        .bind(now())
        .execute(&s.db)
        .await
        .unwrap();
        let before = host_row(&s, host_id).await;
        let r = meta(&s, &token, r#"{"os_name":"Hacked","cpu_count":1}"#).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let after = host_row(&s, host_id).await;
        assert_eq!(after.os_name, before.os_name);
        assert_eq!(after.cpu_count, before.cpu_count);
        assert!(after.platform_updated_at.is_none());
        assert!(
            !set_platform(
                &s,
                host_id,
                &[("os_name", PlatformValue::Text(Some("x".into())))]
            )
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn static_platform_update_through_the_host_api() {
        let s = state().await;
        let (_token, id) = make(&s, 3600, 600).await;
        let host_id = fetch_full(&s.db, id).await.unwrap().unwrap().c.host_id;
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
        let body = |v: Value| match v {
            Value::Object(m) => axum::Json(m),
            _ => unreachable!(),
        };
        let r = crate::api::hosts_update(
            State(s.clone()),
            admin.clone(),
            Path(host_id),
            body(json!({"os_name": "Linux", "os_release": "6.1.0", "cpu_count": 2, "description": "d"})),
        )
        .await
        .unwrap();
        assert_eq!(r.0["os"]["name"], "Linux");
        assert_eq!(r.0["os"]["release"], "6.1.0");
        assert_eq!(r.0["cpu_count"], 2);
        assert_eq!(r.0["description"], "d");
        assert!(r.0["platform_updated_at"].is_i64());
        let bad = crate::api::hosts_update(
            State(s.clone()),
            admin.clone(),
            Path(host_id),
            body(json!({"cpu_count": "many"})),
        )
        .await;
        assert!(bad.is_err());

        // A host with an agent is refused.
        sqlx::query("UPDATE hosts SET agentless = 0 WHERE id = ?")
            .bind(host_id)
            .execute(&s.db)
            .await
            .unwrap();
        let conflict = crate::api::hosts_update(
            State(s.clone()),
            admin,
            Path(host_id),
            body(json!({"os_name": "x"})),
        )
        .await;
        assert!(conflict.is_err());
        assert_eq!(
            host_row(&s, host_id).await.os_name.as_deref(),
            Some("Linux")
        );
    }

    fn basic(user: &str, pass: &str) -> HeaderMap {
        use base64::Engine as _;
        let mut h = HeaderMap::new();
        let v = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        h.insert(
            axum::http::header::AUTHORIZATION,
            format!("Basic {v}").parse().unwrap(),
        );
        h
    }

    async fn get(state: &SharedState, headers: HeaderMap, token: &str) -> Response {
        ping_success(
            State(state.clone()),
            ConnectInfo("192.0.2.1:1".parse().unwrap()),
            headers,
            Path(token.to_owned()),
            Bytes::new(),
        )
        .await
    }

    async fn users(state: &SharedState) {
        for (name, role) in [
            ("pinger", auth::Role::Collector),
            ("boss", auth::Role::Admin),
            ("reader", auth::Role::Viewer),
        ] {
            auth::create_user(&state.db, name, "password123", role)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn ping_auth_is_off_by_default() {
        let s = state().await;
        let (token, _) = make(&s, 3600, 600).await;
        assert_eq!(
            get(&s, HeaderMap::new(), &token).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            get(&s, HeaderMap::new(), "nope").await.status(),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn basic_auth_when_on_globally() {
        let f = crate::policy::tests::fixture("", |c| c.ping_auth = crate::config::PingAuth::Basic)
            .await;
        let s = &f.state;
        users(s).await;
        let (token, id) = make(s, 3600, 600).await;
        let r = get(s, HeaderMap::new(), &token).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert!(
            r.headers()
                .contains_key(axum::http::header::WWW_AUTHENTICATE)
        );
        for (u, p) in [
            ("pinger", "wrong-password"),
            ("nobody", "password123"),
            ("reader", "password123"),
        ] {
            assert_eq!(
                get(s, basic(u, p), &token).await.status(),
                StatusCode::UNAUTHORIZED,
                "{u}"
            );
        }
        // Nothing was recorded by the refused requests.
        assert!(
            fetch_full(&s.db, id)
                .await
                .unwrap()
                .unwrap()
                .c
                .last_ping
                .is_none()
        );
        for u in ["pinger", "boss"] {
            assert_eq!(
                get(s, basic(u, "password123"), &token).await.status(),
                StatusCode::OK,
                "{u}"
            );
        }
        // Unknown tokens are challenged too, so they cannot be probed anonymously.
        assert_eq!(
            get(s, HeaderMap::new(), "nope").await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get(s, basic("pinger", "password123"), "nope")
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        // The same for the kind and meta routes.
        let r = ping_kind(
            State(s.clone()),
            ConnectInfo("192.0.2.1:1".parse().unwrap()),
            HeaderMap::new(),
            Path((token.clone(), "fail".to_owned())),
            Bytes::new(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        let meta_call = |h: HeaderMap| {
            ping_meta(
                State(s.clone()),
                ConnectInfo("192.0.2.1:1".parse().unwrap()),
                h,
                Path(token.clone()),
                Bytes::from_static(br#"{"cpu_count":2}"#),
            )
        };
        assert_eq!(
            meta_call(HeaderMap::new()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            meta_call(basic("pinger", "password123")).await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn basic_auth_per_host_override() {
        // Off globally; required for laptop only.
        let f = crate::policy::tests::fixture(
            "check host laptop
 ping auth basic
",
            |_| {},
        )
        .await;
        crate::policy::reload(&f.state).await.unwrap();
        let s = &f.state;
        users(s).await;
        let (laptop, _) = make(s, 3600, 600).await;
        let nas_host = ensure_host(&s.db, "nas").await.unwrap();
        let nas = generate_token();
        sqlx::query("INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at) VALUES (?, 'x', ?, 60, 60, ?)")
            .bind(nas_host)
            .bind(token_hash(&nas))
            .bind(now())
            .execute(&s.db)
            .await
            .unwrap();
        assert_eq!(
            get(s, HeaderMap::new(), &laptop).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get(s, basic("pinger", "password123"), &laptop)
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            get(s, HeaderMap::new(), &nas).await.status(),
            StatusCode::OK
        );

        // On globally, switched off for one host.
        f.write_rules(
            "check host nas
 ping auth off
",
        );
        let g = crate::policy::tests::fixture("", |c| c.ping_auth = crate::config::PingAuth::Basic)
            .await;
        g.write_rules(
            "check host nas
 ping auth off
",
        );
        crate::policy::reload(&g.state).await.unwrap();
        let nas_host = ensure_host(&g.state.db, "nas").await.unwrap();
        let t = generate_token();
        sqlx::query("INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at) VALUES (?, 'x', ?, 60, 60, ?)")
            .bind(nas_host)
            .bind(token_hash(&t))
            .bind(now())
            .execute(&g.state.db)
            .await
            .unwrap();
        assert_eq!(
            get(&g.state, HeaderMap::new(), &t).await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn basic_auth_guards_the_ping_key_route_too() {
        let f = crate::policy::tests::fixture("", |c| c.ping_auth = crate::config::PingAuth::Basic)
            .await;
        let s = &f.state;
        users(s).await;
        let host_id = ensure_host(&s.db, "laptop").await.unwrap();
        let key = crate::pingkey::generate_key();
        sqlx::query("UPDATE hosts SET ping_key_hash = ? WHERE id = ?")
            .bind(crate::pingkey::key_hash(&key))
            .bind(host_id)
            .execute(&s.db)
            .await
            .unwrap();
        let call = |h: HeaderMap, key: String| {
            crate::pingkey::ping_success(
                State(s.clone()),
                ConnectInfo("192.0.2.1:1".parse().unwrap()),
                h,
                Path((key, "job".to_owned())),
                Bytes::new(),
            )
        };
        assert_eq!(
            call(HeaderMap::new(), key.clone()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(HeaderMap::new(), "mpk_nope".into()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(basic("pinger", "password123"), key).await.status(),
            StatusCode::OK
        );
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM checkins")
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert_eq!(n, 1);
    }
}

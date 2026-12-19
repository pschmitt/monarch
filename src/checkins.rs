//! Check-ins: a dead man's switch for jobs and hosts without a Monit agent.
//!
//! A job calls `/ping/<token>` (success), `/ping/<token>/start`, `/fail` or
//! `/log`; Monarch alerts when it reports a failure or stays silent for longer
//! than `period + grace`. Every check-in is mirrored as a service of its host
//! (`model::SERVICE_TYPE_CHECKIN`) so host pages, events and notifications work
//! unchanged. The ping endpoint has no session: the token is the credential.

use anyhow::Result;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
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
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "start" => Some(Self::Start),
            "fail" => Some(Self::Fail),
            "log" => Some(Self::Log),
            _ => match s.parse::<u8>() {
                Ok(0) => Some(Self::Success),
                Ok(_) => Some(Self::Fail),
                Err(_) => None,
            },
        }
    }
}

/// Write the service row mirroring a check-in. Keeps `state_since` while the state is unchanged.
async fn upsert_service(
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
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM services WHERE host_id = ? AND name = ?")
            .bind(c.host_id)
            .bind(&c.name)
            .fetch_optional(&mut *conn)
            .await?;
    upsert_service(&mut conn, c, state.as_deref().unwrap_or("init"), now()).await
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

pub async fn publish_host(state: &SharedState, host_id: i64) -> Result<()> {
    if let Some(summary) = views::host_summary_by_id(&state.db, host_id).await? {
        state.publish(json!({"type": "host", "host": summary}));
    }
    Ok(())
}

/// Handle a ping. Returns false for an unknown token.
pub async fn ping(state: &SharedState, token: &str, kind: Kind, body: &[u8]) -> Result<bool> {
    let _guard = state.ingest_lock.lock().await;
    let hash = token_hash(token);
    let Some(mut c) =
        sqlx::query_as::<_, CheckinRow>("SELECT * FROM checkins WHERE token_hash = ?")
            .bind(&hash)
            .fetch_optional(&state.db)
            .await?
    else {
        return Ok(false);
    };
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

    let text = (!body.is_empty()).then(|| tail_text(body));
    let new_state = match kind {
        Kind::Success => "ok",
        Kind::Fail => "failed",
        Kind::Start | Kind::Log => prev.as_str(),
    }
    .to_owned();
    match kind {
        Kind::Success | Kind::Fail => {
            c.last_ping = Some(ts);
            c.last_result = Some(if kind == Kind::Success { "ok" } else { "fail" }.to_owned());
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
        events.push(
            insert_event(&mut tx, &c, 1, format!("{} reported a failure", c.name), ts).await?,
        );
    } else if new_state == "ok" && prev == "failed" {
        events
            .push(insert_event(&mut tx, &c, 0, format!("{} checked in again", c.name), ts).await?);
    }
    tx.commit().await?;

    if !events.is_empty() || prev != new_state {
        publish_host(state, c.host_id).await?;
    }
    collector::publish_events(state, &events).await?;
    Ok(true)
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

/// `GET|POST /ping/{token}`
pub async fn ping_success(
    state: State<SharedState>,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    handle(state.0, &token, Kind::Success, &body).await
}

/// `GET|POST /ping/{token}/{kind}`
pub async fn ping_kind(
    state: State<SharedState>,
    Path((token, kind)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    match Kind::parse(&kind) {
        Some(k) => handle(state.0, &token, k, &body).await,
        None => not_found(),
    }
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found\n").into_response()
}

async fn handle(state: SharedState, token: &str, kind: Kind, body: &[u8]) -> Response {
    match ping(&state, token, kind, body).await {
        Ok(true) => "OK\n".into_response(),
        Ok(false) => not_found(),
        Err(e) => {
            tracing::error!("check-in ping failed: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error\n").into_response()
        }
    }
}

/// Find a host by hostname, or create an agent-less one.
pub async fn ensure_host(db: &SqlitePool, hostname: &str) -> Result<i64> {
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM hosts WHERE lower(trim(hostname)) = lower(trim(?)) ORDER BY agentless, id LIMIT 1",
    )
    .bind(hostname)
    .fetch_optional(db)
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
    .execute(db)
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
        assert_eq!(Kind::parse("0"), Some(Kind::Success));
        assert_eq!(Kind::parse("2"), Some(Kind::Fail));
        assert_eq!(Kind::parse("nope"), None);
    }

    #[tokio::test]
    async fn ping_success_start_log_and_fail() {
        let s = state().await;
        let (token, id) = make(&s, 3600, 600).await;
        assert_eq!(svc_state(&s).await, "init");

        // /start and /log do not change the state.
        assert!(ping(&s, &token, Kind::Start, b"").await.unwrap());
        assert!(ping(&s, &token, Kind::Log, b"hello").await.unwrap());
        assert_eq!(svc_state(&s).await, "init");
        let c = fetch_full(&s.db, id).await.unwrap().unwrap().c;
        assert!(c.last_start.is_some() && c.last_ping.is_none());
        assert_eq!(c.last_body.as_deref(), Some("hello"));
        assert!(events(&s).await.is_empty());

        assert!(ping(&s, &token, Kind::Success, b"done").await.unwrap());
        assert_eq!(svc_state(&s).await, "ok");
        let c = fetch_full(&s.db, id).await.unwrap().unwrap().c;
        assert_eq!(c.last_result.as_deref(), Some("ok"));
        assert_eq!(c.last_body.as_deref(), Some("done"));
        // init -> ok is not a recovery.
        assert!(events(&s).await.is_empty());

        assert!(ping(&s, &token, Kind::Fail, b"boom").await.unwrap());
        assert_eq!(svc_state(&s).await, "failed");
        let ev = events(&s).await;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].0, 1);

        // A second failure does not repeat the event; a success recovers.
        assert!(ping(&s, &token, Kind::Fail, b"").await.unwrap());
        assert_eq!(events(&s).await.len(), 1);
        assert!(ping(&s, &token, Kind::Success, b"").await.unwrap());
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
    async fn unknown_token_is_not_found() {
        let s = state().await;
        let (_token, _) = make(&s, 3600, 600).await;
        assert!(!ping(&s, "nope", Kind::Success, b"").await.unwrap());
        let r = handle(s.clone(), "nope", Kind::Success, b"").await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let r = handle(s.clone(), &_token, Kind::Success, b"").await;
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

        assert!(ping(&s, &token, Kind::Success, b"").await.unwrap());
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
}

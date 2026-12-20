//! Per-host ping keys: `POST /ping/k/<key>/<slug>` creates the check-in `<slug>` on the
//! key's host at its first ping (policy `open`) and behaves like a normal check-in
//! afterwards. With the `whitelist` policy only declared check-ins answer; any other
//! slug gets `403` with the reason, and raises one event.
//!
//! The path cannot be confused with `/ping/<token>/<kind>`: it has a literal `k`
//! segment, and tokens are at least 20 characters long (a token file holding a
//! shorter one is refused). Keys also start with `mpk_`.

use std::net::SocketAddr;

use anyhow::Result;
use axum::{
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rand::Rng;

use crate::{
    checkins::{self, CheckinRow, Kind, Received, internal, not_found},
    policy::{self, KIND_UNEXPECTED_SLUG},
    rules::Policy,
    state::{SharedState, now},
};

pub const KEY_PREFIX: &str = "mpk_";

/// The most undeclared slugs remembered per host (and so reported as events): a leaked
/// key must not be able to fill the events.
const MAX_REJECTED_SLUGS: usize = 50;

/// A new ping key: `mpk_` and 24 random bytes, base64url. Only its hash is stored.
pub fn generate_key() -> String {
    let mut raw = [0u8; 24];
    rand::rng().fill_bytes(&mut raw);
    format!(
        "{KEY_PREFIX}{}",
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, raw)
    )
}

pub fn key_hash(key: &str) -> String {
    checkins::token_hash(key)
}

/// `[a-z0-9][a-z0-9._-]{0,63}`
pub fn valid_slug(s: &str) -> bool {
    let mut chars = s.chars();
    s.len() <= 64
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Words that are ping kinds in the URL after the slug; as a slug they would only confuse.
const RESERVED: [&str; 4] = ["start", "fail", "log", "meta"];

fn text(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, format!("{}\n", msg.into())).into_response()
}

enum Action {
    Ping(Kind, Option<i64>),
    Meta,
}

/// `GET|POST /ping/k/{key}/{slug}`
pub async fn ping_success(
    state: State<SharedState>,
    peer: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((key, slug)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    handle(
        &state.0,
        peer.0,
        &headers,
        &key,
        &slug,
        Action::Ping(Kind::Success, None),
        &body,
    )
    .await
}

/// `GET|POST /ping/k/{key}/{slug}/{kind}`
pub async fn ping_kind(
    state: State<SharedState>,
    peer: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((key, slug, kind)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let action = if kind == "meta" {
        Action::Meta
    } else {
        match Kind::parse_code(&kind) {
            Some((k, code)) => Action::Ping(k, code),
            None => return not_found(),
        }
    };
    handle(&state.0, peer.0, &headers, &key, &slug, action, &body).await
}

async fn handle(
    state: &SharedState,
    peer: SocketAddr,
    headers: &HeaderMap,
    key: &str,
    slug: &str,
    action: Action,
    body: &[u8],
) -> Response {
    let host: Option<(i64, String)> =
        match sqlx::query_as("SELECT id, hostname FROM hosts WHERE ping_key_hash = ?")
            .bind(key_hash(key))
            .fetch_optional(&state.db)
            .await
        {
            Ok(h) => h,
            Err(e) => return internal(e.into()),
        };
    if let Some(r) = checkins::ping_gate(state, headers, host.as_ref().map(|h| h.1.as_str())).await
    {
        return r;
    }
    let Some((host_id, hostname)) = host else {
        return not_found();
    };
    if !valid_slug(slug) || RESERVED.contains(&slug) {
        return text(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid check-in name {slug:?}: use 1-64 characters from a-z, 0-9, . _ - \
                 starting with a letter or digit (not start, fail, log or meta)"
            ),
        );
    }
    let remote = crate::collector::client_ip(headers).unwrap_or_else(|| peer.ip().to_string());
    let checkin = match find_or_create(state, host_id, &hostname, slug).await {
        Ok(Ok(c)) => c,
        Ok(Err(response)) => return response,
        Err(e) => return internal(e),
    };
    match action {
        Action::Ping(kind, exit_code) => {
            let rec = Received {
                kind,
                exit_code,
                body,
                remote: Some(&remote),
            };
            let _guard = state.ingest_lock.lock().await;
            match checkins::ping_checkin(state, checkin, rec).await {
                Ok(()) => "OK\n".into_response(),
                Err(e) => internal(e),
            }
        }
        Action::Meta => {
            checkins::meta_for_checkin(state, checkin.id, host_id, body, Some(&remote)).await
        }
    }
}

/// The check-in `slug` of the host: the existing one, a new one under the `open`
/// policy, or the answer to send (`403` under `whitelist`, `409` on a name clash).
async fn find_or_create(
    state: &SharedState,
    host_id: i64,
    hostname: &str,
    slug: &str,
) -> Result<std::result::Result<CheckinRow, Response>> {
    let _guard = state.ingest_lock.lock().await;
    let existing: Option<CheckinRow> =
        sqlx::query_as("SELECT * FROM checkins WHERE host_id = ? AND name = ?")
            .bind(host_id)
            .bind(slug)
            .fetch_optional(&state.db)
            .await?;
    if let Some(c) = existing {
        return Ok(Ok(c));
    }
    let rules = state.active_rules();
    if rules.rules.policy_of(hostname).0 == Policy::Whitelist {
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let mut current: Vec<String> =
            sqlx::query_scalar("SELECT name FROM rule_state WHERE host_id = ? AND kind = ?")
                .bind(host_id)
                .bind(KIND_UNEXPECTED_SLUG)
                .fetch_all(&mut *tx)
                .await?;
        let events = if current.len() < MAX_REJECTED_SLUGS || current.iter().any(|n| n == slug) {
            if !current.iter().any(|n| n == slug) {
                current.push(slug.to_owned());
            }
            policy::reconcile_rejected(
                &mut tx,
                host_id,
                hostname,
                KIND_UNEXPECTED_SLUG,
                &current,
                now(),
            )
            .await?
        } else {
            Vec::new()
        };
        tx.commit().await?;
        if !events.is_empty() {
            checkins::publish_host(state, host_id).await?;
            crate::collector::publish_events(state, &events).await?;
        }
        return Ok(Err(text(
            StatusCode::FORBIDDEN,
            format!("check-in '{slug}' is not declared for host {hostname} (policy whitelist)"),
        )));
    }
    let taken: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM services WHERE host_id = ? AND name = ?")
            .bind(host_id)
            .bind(slug)
            .fetch_one(&state.db)
            .await?;
    if taken > 0 {
        return Ok(Err(text(
            StatusCode::CONFLICT,
            format!("host {hostname} already has a service named '{slug}'"),
        )));
    }
    let (period, grace) = state.config.autocreate_secs()?;
    let id = sqlx::query(
        "INSERT INTO checkins (host_id, name, token_hash, period, grace, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(host_id)
    .bind(slug)
    .bind(checkins::token_hash(&checkins::generate_token()))
    .bind(period)
    .bind(grace)
    .bind(now())
    .execute(&state.db)
    .await?
    .last_insert_rowid();
    let row: CheckinRow = sqlx::query_as("SELECT * FROM checkins WHERE id = ?")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    checkins::create_service(&state.db, &row).await?;
    checkins::publish_host(state, host_id).await?;
    tracing::info!(host = %hostname, check = %slug, "check-in created by its first ping");
    Ok(Ok(row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tests::{events, fixture};

    fn peer() -> SocketAddr {
        "192.0.2.7:4000".parse().unwrap()
    }

    async fn host_key(state: &SharedState, host: &str) -> String {
        let id = checkins::ensure_host(&state.db, host).await.unwrap();
        let key = generate_key();
        sqlx::query("UPDATE hosts SET ping_key_hash = ? WHERE id = ?")
            .bind(key_hash(&key))
            .bind(id)
            .execute(&state.db)
            .await
            .unwrap();
        key
    }

    async fn call(
        state: &SharedState,
        key: &str,
        slug: &str,
        action: Action,
    ) -> (StatusCode, String) {
        let r = handle(
            state,
            peer(),
            &HeaderMap::new(),
            key,
            slug,
            action,
            b"hello",
        )
        .await;
        let status = r.status();
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    async fn checkin_rows(state: &SharedState) -> Vec<(String, i64, i64)> {
        sqlx::query_as("SELECT name, period, grace FROM checkins ORDER BY name")
            .fetch_all(&state.db)
            .await
            .unwrap()
    }

    #[test]
    fn slugs_and_keys() {
        for ok in ["a", "0", "restic-backup", "a.b_c-d", &"x".repeat(64)] {
            assert!(valid_slug(ok), "{ok}");
        }
        for bad in [
            "",
            "-a",
            ".a",
            "_a",
            "A",
            "a b",
            "a/b",
            "ä",
            &"x".repeat(65),
        ] {
            assert!(!valid_slug(bad), "{bad}");
        }
        let k = generate_key();
        assert!(k.starts_with(KEY_PREFIX) && k.len() > 20);
        assert_ne!(k, generate_key());
    }

    #[tokio::test]
    async fn open_policy_creates_the_check_in_on_the_first_ping() {
        let f = fixture("", |c| {
            c.autocreate_period = "2d".into();
            c.autocreate_grace = "30m".into();
        })
        .await;
        let s = &f.state;
        let key = host_key(s, "laptop").await;
        assert!(checkin_rows(s).await.is_empty());

        let (st, body) = call(s, &key, "nightly-backup", Action::Ping(Kind::Success, None)).await;
        assert_eq!((st, body.as_str()), (StatusCode::OK, "OK\n"));
        assert_eq!(
            checkin_rows(s).await,
            [("nightly-backup".to_owned(), 2 * 86400, 1800)]
        );
        let state: String =
            sqlx::query_scalar("SELECT state FROM services WHERE name = 'nightly-backup'")
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!(state, "ok");

        // It behaves like any check-in: start, failure with exit code, meta.
        for action in [
            Action::Ping(Kind::Start, None),
            Action::Ping(Kind::Fail, Some(3)),
        ] {
            assert_eq!(
                call(s, &key, "nightly-backup", action).await.0,
                StatusCode::OK
            );
        }
        assert_eq!(checkin_rows(s).await.len(), 1);
        let ev = events(s).await;
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].0, 1);
        let (st, _) = call(s, &key, "nightly-backup", Action::Meta).await;
        assert_eq!(st, StatusCode::BAD_REQUEST); // "hello" is not JSON
        let rows: Vec<(String, Option<i64>, Option<String>)> =
            sqlx::query_as("SELECT kind, exit_code, remote FROM checkin_pings ORDER BY id")
                .fetch_all(&s.db)
                .await
                .unwrap();
        assert_eq!(
            rows[2],
            ("fail".to_owned(), Some(3), Some("192.0.2.7".to_owned()))
        );
        assert_eq!(rows[3].0, "meta");
    }

    #[tokio::test]
    async fn bad_keys_slugs_and_clashes() {
        let f = fixture("", |_| {}).await;
        let s = &f.state;
        let key = host_key(s, "laptop").await;
        assert_eq!(
            call(s, "mpk_nope", "a", Action::Ping(Kind::Success, None))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        for slug in ["A", "a b", "start", "meta", "fail", "log"] {
            let (st, body) = call(s, &key, slug, Action::Ping(Kind::Success, None)).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{slug}");
            assert!(body.contains("invalid check-in name"), "{body}");
        }
        assert!(checkin_rows(s).await.is_empty());
        // A Monit service of that name on the host: no check-in is made over it.
        let host_id = checkins::ensure_host(&s.db, "laptop").await.unwrap();
        sqlx::query(
            "INSERT INTO services (host_id, name, type, status, status_hint, monitor, monitor_mode, onreboot,
                pending_action, collected_at, data, state, last_seen)
             VALUES (?, 'sshd', 3, 0, 0, 1, 0, 0, 0, 0, '{}', 'ok', 0)",
        )
        .bind(host_id)
        .execute(&s.db)
        .await
        .unwrap();
        assert_eq!(
            call(s, &key, "sshd", Action::Ping(Kind::Success, None))
                .await
                .0,
            StatusCode::CONFLICT
        );
        // A revoked key no longer works.
        sqlx::query("UPDATE hosts SET ping_key_hash = NULL")
            .execute(&s.db)
            .await
            .unwrap();
        assert_eq!(
            call(s, &key, "x", Action::Ping(Kind::Success, None))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn whitelist_answers_403_for_undeclared_slugs_and_records_one_event() {
        let f = fixture(
            "set policy whitelist\ncheck checkin declared on laptop\n every 1d\n",
            |_| {},
        )
        .await;
        crate::policy::reload(&f.state).await.unwrap();
        let s = &f.state;
        let key = host_key(s, "laptop").await;

        let (st, body) = call(s, &key, "foo", Action::Ping(Kind::Success, None)).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(
            body,
            "check-in 'foo' is not declared for host laptop (policy whitelist)\n"
        );
        for _ in 0..3 {
            assert_eq!(
                call(s, &key, "foo", Action::Ping(Kind::Fail, None)).await.0,
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            call(s, &key, "foo", Action::Meta).await.0,
            StatusCode::FORBIDDEN
        );
        // Nothing was created; one alerting event, not one per ping.
        assert_eq!(checkin_rows(s).await.len(), 1);
        let ev = events(s).await;
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].0, ev[0].1.as_deref()), (1, Some("foo")));
        // A second unknown slug is its own finding.
        assert_eq!(
            call(s, &key, "bar", Action::Ping(Kind::Success, None))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(events(s).await.len(), 2);

        // The declared check-in answers through the key.
        let (st, _) = call(s, &key, "declared", Action::Ping(Kind::Success, None)).await;
        assert_eq!(st, StatusCode::OK);
        let state: String =
            sqlx::query_scalar("SELECT state FROM services WHERE name = 'declared'")
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!(state, "ok");

        // Declaring `foo` allows it and recovers the finding.
        f.write_rules(
            "set policy whitelist\ncheck checkin declared on laptop\n every 1d\ncheck checkin foo on laptop\n every 1d\n",
        );
        crate::policy::reload(&f.state).await.unwrap();
        assert_eq!(
            call(s, &key, "foo", Action::Ping(Kind::Success, None))
                .await
                .0,
            StatusCode::OK
        );
        let ev = events(s).await;
        assert!(
            ev.iter().any(|e| e.0 == 0 && e.1.as_deref() == Some("foo")),
            "{ev:?}"
        );
    }
}

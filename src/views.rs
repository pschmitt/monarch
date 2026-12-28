//! Database rows and their JSON representations (see `docs/API.md`).

use std::collections::HashMap;

use anyhow::Result;
use serde_json::{Value, json};
use sqlx::{FromRow, SqlitePool};

use crate::monit::{client::Target, model};

#[derive(Debug, Clone, FromRow)]
pub struct HostRow {
    pub id: i64,
    pub monit_id: String,
    pub hostname: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub monit_version: Option<String>,
    pub incarnation: Option<i64>,
    pub monit_uptime: Option<i64>,
    pub poll: i64,
    pub startdelay: Option<i64>,
    pub controlfile: Option<String>,
    pub os_name: Option<String>,
    pub os_release: Option<String>,
    pub os_version: Option<String>,
    pub machine: Option<String>,
    pub cpu_count: Option<i64>,
    pub mem_total_kb: Option<i64>,
    pub swap_total_kb: Option<i64>,
    /// Distribution name; only set for agent-less hosts.
    pub distro: Option<String>,
    /// When an agent-less host's platform was last set.
    pub platform_updated_at: Option<i64>,
    pub httpd_address: Option<String>,
    pub httpd_port: Option<i64>,
    pub httpd_ssl: i64,
    pub httpd_unixsocket: Option<String>,
    pub reported_username: Option<String>,
    pub reported_password: Option<String>,
    pub override_url: Option<String>,
    pub override_username: Option<String>,
    pub override_password: Option<String>,
    pub override_ssh_destination: Option<String>,
    pub override_ssh_port: Option<i64>,
    pub tls_skip_verify: i64,
    pub hostgroups: String,
    pub servicegroups: String,
    pub remote_addr: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
    pub online: i64,
    pub ignored: i64,
    /// No Monit agent: the host exists for its check-ins only.
    pub agentless: i64,
    pub muted_until: Option<i64>,
    pub target_id: Option<i64>,
    pub last_push: Option<i64>,
    pub replacement_of: Option<i64>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ServiceRow {
    pub id: i64,
    pub host_id: i64,
    pub name: String,
    #[sqlx(rename = "type")]
    pub type_id: i64,
    pub status: i64,
    pub monitor: i64,
    pub monitor_mode: i64,
    pub onreboot: i64,
    pub pending_action: i64,
    pub every: Option<String>,
    pub collected_at: f64,
    pub data: String,
    pub state: String,
    pub state_since: Option<i64>,
}

impl HostRow {
    pub fn name(&self) -> &str {
        self.display_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.hostname)
    }

    /// Where Monarch reaches the agent's Monit HTTP interface, and how that
    /// was decided: a per-host override, the global URL template (`template`,
    /// empty when unset), the address Monit reports, or — when it listens on
    /// all interfaces — a guess from the address the agent pushed from.
    pub fn monit_url(&self, template: &str) -> Option<(String, UrlSource)> {
        if let Some(u) = self.override_url.as_deref().filter(|s| !s.is_empty()) {
            return Some((u.trim_end_matches('/').to_owned(), UrlSource::Override));
        }
        let port = self.httpd_port.filter(|p| *p > 0)?;
        let scheme = if self.httpd_ssl != 0 { "https" } else { "http" };
        let reported = self
            .httpd_address
            .as_deref()
            .filter(|a| !a.is_empty() && *a != "0.0.0.0" && *a != "::");
        let address = reported.or(self.remote_addr.as_deref());
        if !template.is_empty() {
            let url = expand_url_template(template, &self.hostname, scheme, port, address);
            return Some((url.trim_end_matches('/').to_owned(), UrlSource::Template));
        }
        let source = if reported.is_some() {
            UrlSource::Reported
        } else {
            UrlSource::RemoteAddr
        };
        Some((
            format!("{scheme}://{}:{port}", bracket_ipv6(address?)),
            source,
        ))
    }

    /// Whether actions can be attempted at all (an override, an httpd with a
    /// TCP port, or a pull connection), independent of the URL template.
    pub fn can_act(&self) -> bool {
        self.override_url.as_deref().is_some_and(|s| !s.is_empty())
            || self.httpd_port.is_some_and(|p| p > 0)
            || self.target_id.is_some()
    }

    pub fn override_ssh(
        &self,
        config: &crate::config::Config,
    ) -> Option<crate::monit::client::Ssh> {
        self.override_ssh_destination
            .clone()
            .filter(|d| !d.is_empty())
            .map(|destination| crate::monit::client::Ssh {
                destination,
                port: self.override_ssh_port,
                binary: config.ssh_binary.clone(),
                identity_file: config.ssh_identity_file.clone(),
                known_hosts_file: Some(config.known_hosts_file()),
            })
    }

    pub fn target(&self, config: &crate::config::Config, template: &str) -> Option<Target> {
        let (username, password) = match self.override_username.as_deref().filter(|s| !s.is_empty())
        {
            Some(u) => (Some(u.to_owned()), self.override_password.clone()),
            None => (
                self.reported_username.clone(),
                self.reported_password.clone(),
            ),
        };
        Some(Target {
            base_url: self.monit_url(template)?.0,
            username,
            password,
            tls_skip_verify: self.tls_skip_verify != 0,
            ssh: self.override_ssh(config),
        })
    }

    /// Whether the agent itself reports to the collector (and sends events).
    pub fn recently_pushed(&self) -> bool {
        self.last_push
            .is_some_and(|p| crate::state::now() - p <= (self.poll * 3).max(180))
    }

    pub fn hostgroups(&self) -> Vec<String> {
        serde_json::from_str(&self.hostgroups).unwrap_or_default()
    }

    pub fn servicegroups(&self) -> HashMap<String, Vec<String>> {
        serde_json::from_str(&self.servicegroups).unwrap_or_default()
    }
}

/// See [`HostRow::monit_url`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlSource {
    Override,
    Template,
    Reported,
    RemoteAddr,
}

impl UrlSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Template => "template",
            Self::Reported => "reported",
            Self::RemoteAddr => "remote_addr",
        }
    }
}

/// Placeholders understood by the action URL template.
pub const URL_TEMPLATE_PLACEHOLDERS: &[&str] =
    &["hostname", "short_hostname", "scheme", "port", "address"];

fn bracket_ipv6(addr: &str) -> String {
    if addr.contains(':') && !addr.starts_with('[') {
        format!("[{addr}]")
    } else {
        addr.to_owned()
    }
}

/// Fills in `{hostname}`, `{short_hostname}`, `{scheme}`, `{port}` and
/// `{address}` (reported httpd address, else the push source address).
pub fn expand_url_template(
    template: &str,
    hostname: &str,
    scheme: &str,
    port: i64,
    address: Option<&str>,
) -> String {
    let short = hostname.split('.').next().unwrap_or(hostname);
    template
        .replace("{hostname}", hostname)
        .replace("{short_hostname}", short)
        .replace("{scheme}", scheme)
        .replace("{port}", &port.to_string())
        .replace("{address}", &address.map(bracket_ipv6).unwrap_or_default())
}

/// Rejects templates that are not http(s) URLs or use unknown placeholders.
pub fn validate_url_template(template: &str) -> Result<(), String> {
    if !(template.starts_with("http://")
        || template.starts_with("https://")
        || template.starts_with("{scheme}://"))
    {
        return Err("must start with http://, https:// or {scheme}://".into());
    }
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or_else(|| "unterminated placeholder".to_owned())?;
        let name = &after[..close];
        if !URL_TEMPLATE_PLACEHOLDERS.contains(&name) {
            return Err(format!(
                "unknown placeholder {{{name}}} (known: {})",
                URL_TEMPLATE_PLACEHOLDERS
                    .iter()
                    .map(|p| format!("{{{p}}}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        rest = &after[close + 1..];
    }
    Ok(())
}

pub struct Counts {
    pub total: i64,
    pub ok: i64,
    pub failed: i64,
    pub unmonitored: i64,
    pub pending: i64,
}

pub fn counts(services: &[ServiceRow]) -> Counts {
    let mut c = Counts {
        total: services.len() as i64,
        ok: 0,
        failed: 0,
        unmonitored: 0,
        pending: 0,
    };
    for s in services {
        match s.state.as_str() {
            "ok" => c.ok += 1,
            "failed" => c.failed += 1,
            "unmonitored" => c.unmonitored += 1,
            _ => c.pending += 1,
        }
    }
    c
}

pub fn host_state(h: &HostRow, services: &[ServiceRow]) -> &'static str {
    if h.online == 0 {
        "offline"
    } else if services.iter().any(|s| s.state == "failed") {
        "degraded"
    } else {
        "ok"
    }
}

fn system_json(services: &[ServiceRow]) -> Value {
    let Some(sys) = services.iter().find(|s| s.type_id == 5) else {
        return json!({
            "uptime": null, "cpu": null, "cpu_user": null, "cpu_system": null, "cpu_wait": null,
            "mem_percent": null, "mem_kb": null, "swap_percent": null, "swap_kb": null, "load": null,
        });
    };
    let d: Value = serde_json::from_str(&sys.data).unwrap_or_default();
    json!({
        "uptime": d["uptime"],
        "cpu": d["cpu"]["total"],
        "cpu_user": d["cpu"]["user"],
        "cpu_system": d["cpu"]["system"],
        "cpu_wait": d["cpu"]["wait"],
        "mem_percent": d["memory"]["percent"],
        "mem_kb": d["memory"]["kb"],
        "swap_percent": d["swap"]["percent"],
        "swap_kb": d["swap"]["kb"],
        "load": d["load"],
    })
}

pub fn system_service_name(services: &[ServiceRow]) -> Option<&str> {
    services
        .iter()
        .find(|s| s.type_id == 5)
        .map(|s| s.name.as_str())
}

async fn sparkline(db: &SqlitePool, host_id: i64, service: &str, metric: &str) -> Result<Vec<f64>> {
    let rows: Vec<(f64,)> = sqlx::query_as(
        "SELECT value FROM (
            SELECT s.ts, s.value FROM samples s JOIN series r ON r.id = s.series_id
            WHERE r.host_id = ? AND r.service = ? AND r.metric = ?
            ORDER BY s.ts DESC LIMIT 60
         ) ORDER BY ts ASC",
    )
    .bind(host_id)
    .bind(service)
    .bind(metric)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|(v,)| v).collect())
}

pub async fn host_summary(db: &SqlitePool, h: &HostRow, services: &[ServiceRow]) -> Result<Value> {
    let c = counts(services);
    let muted_services: Vec<String> = sqlx::query_scalar(
        "SELECT service FROM check_alerts WHERE host_id = ? AND muted != 0 ORDER BY service",
    )
    .bind(h.id)
    .fetch_all(db)
    .await?;
    let (cpu, mem) = match system_service_name(services) {
        Some(name) => (
            sparkline(db, h.id, name, "cpu").await?,
            sparkline(db, h.id, name, "mem_percent").await?,
        ),
        None => (vec![], vec![]),
    };
    let failing: Vec<&str> = services
        .iter()
        .filter(|s| s.state == "failed")
        .map(|s| s.name.as_str())
        .collect();
    let muted_until = match h.muted_until {
        Some(i64::MAX) => json!("forever"),
        until => json!(until),
    };
    Ok(json!({
        "id": h.id,
        "monit_id": h.monit_id,
        "hostname": h.hostname,
        "display_name": h.display_name,
        "description": h.description,
        "state": host_state(h, services),
        "online": h.online != 0,
        "ignored": h.ignored != 0,
        "agentless": h.agentless != 0,
        "last_seen": h.last_seen,
        "first_seen": h.first_seen,
        "poll": h.poll,
        "monit_version": h.monit_version,
        "monit_uptime": h.monit_uptime,
        "os": {"name": h.os_name, "release": h.os_release, "version": h.os_version, "machine": h.machine, "distro": h.distro},
        "platform_updated_at": h.platform_updated_at,
        "cpu_count": h.cpu_count,
        "mem_total_kb": h.mem_total_kb,
        "swap_total_kb": h.swap_total_kb,
        "hostgroups": h.hostgroups(),
        "services": {"total": c.total, "ok": c.ok, "failed": c.failed, "unmonitored": c.unmonitored, "pending": c.pending},
        "system": system_json(services),
        "sparkline": {"cpu": cpu, "mem": mem},
        "failing": failing,
        "muted_services": muted_services,
        "muted_until": muted_until,
        "can_act": h.can_act(),
        "source": if h.target_id.is_some() && !h.recently_pushed() { "pull" } else { "push" },
        "target_id": h.target_id,
    }))
}

pub fn service_json(s: &ServiceRow, groups: &HashMap<String, Vec<String>>, events: i64) -> Value {
    let mut in_groups: Vec<&str> = groups
        .iter()
        .filter(|(_, members)| members.contains(&s.name))
        .map(|(g, _)| g.as_str())
        .collect();
    in_groups.sort();
    json!({
        "id": s.id,
        "host_id": s.host_id,
        "name": s.name,
        "type": model::service_type_name(s.type_id),
        "type_id": s.type_id,
        "state": s.state,
        "status_text": model::status_text(s.type_id, s.status, s.monitor, s.pending_action),
        "status": s.status,
        "monitor": s.monitor,
        "monitor_mode": if s.monitor_mode == 1 { "passive" } else { "active" },
        "pending_action": if s.pending_action != 0 { model::action_name(s.pending_action) } else { None },
        "every": s.every,
        "collected_at": s.collected_at,
        "state_since": s.state_since,
        "groups": in_groups,
        "events": events,
        "data": serde_json::from_str::<Value>(&s.data).unwrap_or_default(),
    })
}

pub async fn fetch_host(db: &SqlitePool, id: i64) -> Result<Option<HostRow>> {
    Ok(sqlx::query_as("SELECT * FROM hosts WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await?)
}

pub async fn fetch_services(db: &SqlitePool, host_id: i64) -> Result<Vec<ServiceRow>> {
    Ok(
        sqlx::query_as("SELECT * FROM services WHERE host_id = ? ORDER BY type DESC, name")
            .bind(host_id)
            .fetch_all(db)
            .await?,
    )
}

pub async fn all_hosts(db: &SqlitePool) -> Result<Vec<(HostRow, Vec<ServiceRow>)>> {
    let hosts: Vec<HostRow> =
        sqlx::query_as("SELECT * FROM hosts ORDER BY hostname COLLATE NOCASE")
            .fetch_all(db)
            .await?;
    let services: Vec<ServiceRow> =
        sqlx::query_as("SELECT * FROM services ORDER BY type DESC, name")
            .fetch_all(db)
            .await?;
    let mut by_host: HashMap<i64, Vec<ServiceRow>> = HashMap::new();
    for s in services {
        by_host.entry(s.host_id).or_default().push(s);
    }
    Ok(hosts
        .into_iter()
        .map(|h| {
            let s = by_host.remove(&h.id).unwrap_or_default();
            (h, s)
        })
        .collect())
}

pub async fn host_summary_by_id(db: &SqlitePool, id: i64) -> Result<Option<Value>> {
    let Some(h) = fetch_host(db, id).await? else {
        return Ok(None);
    };
    let services = fetch_services(db, id).await?;
    Ok(Some(host_summary(db, &h, &services).await?))
}

pub async fn event_counts(db: &SqlitePool, host_id: i64) -> Result<HashMap<String, i64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT service, COUNT(*) FROM events WHERE host_id = ? AND service IS NOT NULL GROUP BY service",
    )
    .bind(host_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

#[derive(Debug, Clone, FromRow)]
pub struct EventRow {
    pub id: i64,
    pub host_id: Option<i64>,
    pub host: Option<String>,
    pub service: Option<String>,
    pub service_type: Option<i64>,
    pub event_type: i64,
    pub state: i64,
    pub action: i64,
    pub message: String,
    pub created_at: f64,
    pub source: String,
    pub acked_by: Option<String>,
    pub acked_at: Option<i64>,
}

pub const EVENT_SELECT: &str =
    "SELECT e.id, e.host_id, COALESCE(NULLIF(h.display_name, ''), h.hostname) AS host,
    e.service, e.service_type, e.event_type, e.state, e.action, e.message, e.created_at, e.source,
    e.acked_by, e.acked_at FROM events e LEFT JOIN hosts h ON h.id = e.host_id";

pub fn event_json(e: &EventRow) -> Value {
    json!({
        "id": e.id,
        "host_id": e.host_id,
        "host": e.host,
        "service": e.service,
        "service_type": e.service_type.map(model::service_type_name),
        "kind": model::event_kind(e.event_type),
        "kind_label": model::event_label(e.event_type, e.state),
        "state": model::event_state_name(e.state),
        "action": model::action_name(e.action).filter(|a| *a != "ignore"),
        "message": e.message,
        "created_at": e.created_at,
        "source": e.source,
        "acked_by": e.acked_by,
        "acked_at": e.acked_at,
    })
}

pub async fn fetch_event(db: &SqlitePool, id: i64) -> Result<Option<EventRow>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{EVENT_SELECT} WHERE e.id = ?"
    )))
    .bind(id)
    .fetch_optional(db)
    .await?)
}

#[derive(Debug, Clone, FromRow)]
pub struct TargetRow {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub ssh_destination: Option<String>,
    pub ssh_port: Option<i64>,
    pub interval: i64,
    pub tls_skip_verify: i64,
    pub enabled: i64,
    pub managed: i64,
    pub host_id: Option<i64>,
    pub last_status: Option<String>,
    pub last_polled_at: Option<i64>,
    pub created_at: i64,
}

impl TargetRow {
    pub fn client_target(&self, config: &crate::config::Config) -> Target {
        Target {
            base_url: self.url.trim_end_matches('/').to_owned(),
            username: self.username.clone().filter(|u| !u.is_empty()),
            password: self.password.clone(),
            tls_skip_verify: self.tls_skip_verify != 0,
            ssh: self
                .ssh_destination
                .clone()
                .filter(|d| !d.is_empty())
                .map(|destination| crate::monit::client::Ssh {
                    destination,
                    port: self.ssh_port,
                    binary: config.ssh_binary.clone(),
                    identity_file: config.ssh_identity_file.clone(),
                    known_hosts_file: Some(config.known_hosts_file()),
                }),
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "url": self.url,
            "username": self.username,
            "has_password": self.password.as_deref().is_some_and(|p| !p.is_empty()),
            "ssh": self.ssh_destination.as_deref().filter(|d| !d.is_empty())
                .map(|d| json!({"destination": d, "port": self.ssh_port})),
            "interval": self.interval,
            "tls_skip_verify": self.tls_skip_verify != 0,
            "enabled": self.enabled != 0,
            "managed": self.managed != 0,
            "host_id": self.host_id,
            "last_status": self.last_status,
            "last_polled_at": self.last_polled_at,
            "created_at": self.created_at,
        })
    }
}

pub async fn fetch_target(db: &SqlitePool, id: i64) -> Result<Option<TargetRow>> {
    Ok(sqlx::query_as("SELECT * FROM targets WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await?)
}

/// How to reach a host's Monit HTTP interface for actions: through its pull
/// connection when it has one, otherwise via what the agent announced.
pub async fn action_target(
    db: &SqlitePool,
    config: &crate::config::Config,
    url_template: &str,
    h: &HostRow,
) -> Result<Option<Target>> {
    if let Some(tid) = h.target_id
        && let Some(t) = fetch_target(db, tid).await?
    {
        return Ok(Some(t.client_target(config)));
    }
    Ok(h.target(config, url_template))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_url_template() {
        assert_eq!(
            expand_url_template(
                "{scheme}://{short_hostname}.ts.net:{port}",
                "web-01.example.com",
                "https",
                2812,
                None,
            ),
            "https://web-01.ts.net:2812"
        );
        assert_eq!(
            expand_url_template(
                "http://{address}:{port}",
                "h",
                "http",
                2812,
                Some("fd00::1")
            ),
            "http://[fd00::1]:2812"
        );
    }

    #[test]
    fn validates_url_template() {
        assert!(validate_url_template("http://{hostname}:{port}").is_ok());
        assert!(validate_url_template("{scheme}://{address}:2812").is_ok());
        assert!(validate_url_template("ftp://{hostname}").is_err());
        assert!(validate_url_template("http://{host}:2812").is_err());
        assert!(validate_url_template("http://{hostname:2812").is_err());
    }
}

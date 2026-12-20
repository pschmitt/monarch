use std::{net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Static configuration, from an optional TOML file and the environment.
/// Everything that can be changed at runtime lives in [`Settings`] instead.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address to listen on.
    pub listen: SocketAddr,
    /// Path of the SQLite database.
    pub database: PathBuf,
    /// Externally reachable base URL; seeds the corresponding setting.
    pub public_url: Option<String>,
    /// Pins the action URL template setting (read only in the UI when set).
    pub action_url_template: Option<String>,
    /// Create this admin user on startup if no user exists yet.
    pub initial_admin_user: Option<String>,
    /// File containing the password for `initial_admin_user`.
    pub initial_admin_password_file: Option<PathBuf>,
    /// Accept collector posts without (valid) credentials.
    pub collector_allow_anonymous: bool,
    /// Optional collector sender allowlist. Entries can be IPs, CIDRs,
    /// hostnames, or domains (which also match subdomains).
    pub collector_allowlist: Vec<String>,
    /// Collector senders matching these entries are always rejected.
    pub collector_denylist: Vec<String>,
    /// Session lifetime in days.
    pub session_days: i64,
    /// Users that are created (or whose password and role are reset) on startup.
    pub ensure_users: Vec<EnsureUser>,
    /// SSH client used for connections with an SSH destination.
    pub ssh_binary: String,
    /// Private key for SSH connections (default: ssh's own defaults).
    pub ssh_identity_file: Option<PathBuf>,
    /// known_hosts file for SSH connections (default: next to the database).
    pub ssh_known_hosts_file: Option<PathBuf>,
    /// Monit agents to poll, managed declaratively (read only in the UI).
    pub targets: Vec<TargetConfig>,
    /// Single sign-on via OpenID Connect (e.g. Authelia, Authentik, Keycloak).
    pub oidc: Option<OidcConfig>,
    /// Only allow OIDC sign-in in the UI (collector credentials still work).
    pub disable_password_login: bool,
    /// Allow admins to create "exec" notification channels, which run a command
    /// on the server. Off by default: it turns an admin login into code execution.
    pub allow_exec_channels: bool,
    /// Pings kept per check-in in the ping log (the newest ones).
    pub ping_log_keep: usize,
    /// Optional declarative rules file (see `rules.rs`), read at startup, on SIGHUP and
    /// `POST /api/rules/reload`.
    pub rules_file: Option<PathBuf>,
    /// Whether `/ping/...` requires HTTP basic auth of a collector or admin user.
    /// Hosts can override it in the rules file.
    pub ping_auth: PingAuth,
    /// Period and grace of check-ins created on first ping through a host's ping key:
    /// seconds, or text such as `30m`, `1d`.
    pub autocreate_period: String,
    pub autocreate_grace: String,
}

/// Whether pings need HTTP basic auth.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PingAuth {
    #[default]
    Off,
    Basic,
}

impl PingAuth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Basic => "basic",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret_file: Option<PathBuf>,
    /// Label of the sign-in button.
    #[serde(default = "default_oidc_name")]
    pub display_name: String,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    #[serde(default = "default_username_claim")]
    pub username_claim: String,
    #[serde(default = "default_groups_claim")]
    pub groups_claim: String,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    #[serde(default)]
    pub operator_groups: Vec<String>,
    /// Role for users in none of the groups above; "none" denies access.
    #[serde(default = "default_oidc_role")]
    pub default_role: String,
    /// Link a first sign-in to the existing local account with the same
    /// username (keeping its role and password) instead of creating a separate
    /// SSO account. Only enable this when the identity provider controls who
    /// can hold a given username.
    #[serde(default)]
    pub link_local_users: bool,
}

fn default_oidc_name() -> String {
    "Single sign-on".into()
}
fn default_scopes() -> Vec<String> {
    ["openid", "profile", "email", "groups"]
        .map(String::from)
        .to_vec()
}
fn default_username_claim() -> String {
    "preferred_username".into()
}
fn default_groups_claim() -> String {
    "groups".into()
}
fn default_oidc_role() -> String {
    "viewer".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetConfig {
    pub name: String,
    pub url: String,
    pub username: Option<String>,
    pub password_file: Option<PathBuf>,
    pub ssh_destination: Option<String>,
    pub ssh_port: Option<i64>,
    #[serde(default = "default_interval")]
    pub interval: i64,
    #[serde(default = "default_true")]
    pub tls_skip_verify: bool,
}

fn default_interval() -> i64 {
    30
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnsureUser {
    pub username: Option<String>,
    /// Alternative to `username`, e.g. when the name is kept in a secret store.
    pub username_file: Option<PathBuf>,
    #[serde(default = "default_role")]
    pub role: String,
    pub password_file: PathBuf,
    pub email: Option<String>,
    /// Alternative to `email`, e.g. when the address is kept in a secret store.
    pub email_file: Option<PathBuf>,
    /// API tokens provisioned from files; shown as managed and not revocable in the UI.
    #[serde(default)]
    pub api_tokens: Vec<EnsureApiToken>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnsureApiToken {
    /// Token name, unique per user (1-64 characters).
    pub name: String,
    /// File containing the token (`mnr_…`).
    pub token_file: PathBuf,
}

fn default_role() -> String {
    "collector".into()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8080".parse().unwrap(),
            database: PathBuf::from("monarch.db"),
            public_url: None,
            action_url_template: None,
            initial_admin_user: None,
            initial_admin_password_file: None,
            collector_allow_anonymous: false,
            collector_allowlist: Vec::new(),
            collector_denylist: Vec::new(),
            session_days: 30,
            ensure_users: Vec::new(),
            ssh_binary: "ssh".into(),
            ssh_identity_file: None,
            ssh_known_hosts_file: None,
            targets: Vec::new(),
            oidc: None,
            disable_password_login: false,
            allow_exec_channels: false,
            ping_log_keep: 100,
            rules_file: None,
            ping_auth: PingAuth::Off,
            autocreate_period: "1d".into(),
            autocreate_grace: "1h".into(),
        }
    }
}

impl Config {
    pub fn known_hosts_file(&self) -> PathBuf {
        self.ssh_known_hosts_file.clone().unwrap_or_else(|| {
            self.database
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.join("known_hosts"))
                .unwrap_or_else(|| PathBuf::from("known_hosts"))
        })
    }

    pub fn load(path: Option<&PathBuf>) -> Result<Self> {
        let mut cfg = match path {
            Some(p) => {
                let raw = std::fs::read_to_string(p)
                    .with_context(|| format!("reading config {}", p.display()))?;
                toml::from_str(&raw).with_context(|| format!("parsing config {}", p.display()))?
            }
            None => Config::default(),
        };
        if let Ok(v) = std::env::var("MONARCH_LISTEN") {
            cfg.listen = v.parse().context("MONARCH_LISTEN")?;
        }
        if let Ok(v) = std::env::var("MONARCH_DATABASE") {
            cfg.database = v.into();
        }
        if let Ok(v) = std::env::var("MONARCH_PUBLIC_URL") {
            cfg.public_url = Some(v);
        }
        if let Ok(v) = std::env::var("MONARCH_ACTION_URL_TEMPLATE") {
            cfg.action_url_template = Some(v);
        }
        if let Ok(v) = std::env::var("MONARCH_INITIAL_ADMIN_USER") {
            cfg.initial_admin_user = Some(v);
        }
        if let Ok(v) = std::env::var("MONARCH_INITIAL_ADMIN_PASSWORD_FILE") {
            cfg.initial_admin_password_file = Some(v.into());
        }
        if let Ok(v) = std::env::var("MONARCH_RULES_FILE")
            && !v.is_empty()
        {
            cfg.rules_file = Some(v.into());
        }
        cfg.autocreate_secs()?;
        Ok(cfg)
    }

    /// Period and grace for check-ins created on first ping, in seconds.
    pub fn autocreate_secs(&self) -> Result<(i64, i64)> {
        let parse = |key: &str, v: &str| {
            crate::checkins::parse_duration(v)
                .with_context(|| format!("{key}: use seconds or text such as 30m, 1d"))
        };
        let period = parse("autocreate_period", &self.autocreate_period)?;
        let grace = parse("autocreate_grace", &self.autocreate_grace)?;
        if !(60..=crate::rules::MAX_PERIOD).contains(&period) {
            anyhow::bail!("autocreate_period must be between 1 minute and 366 days");
        }
        if !(0..=crate::rules::MAX_PERIOD).contains(&grace) {
            anyhow::bail!("autocreate_grace must be at most 366 days");
        }
        Ok((period, grace))
    }
}

/// Runtime settings, editable from the UI and persisted in the database.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub public_url: String,
    pub retention: Retention,
    /// Multiples of a host's poll interval without report before it is offline.
    pub heartbeat_grace: f64,
    /// Event kinds (see `GET /api/events/kinds`) that never trigger notifications.
    pub disabled_events: Vec<String>,
    /// How long notifications for a channel are collected into one message
    /// (minutes); 0 sends each event immediately. Channels can override it.
    pub group_minutes: u32,
    /// How to reach a pushing agent's Monit HTTP interface when the host has
    /// no URL override, e.g. `http://{short_hostname}.tailnet.ts.net:{port}`.
    /// Empty: use the reported httpd address (or the push source address).
    pub action_url_template: String,
    /// Fall back to Gravatar (fetched by the server) for users with an email
    /// address and no uploaded profile picture. On by default.
    pub gravatar: bool,
    /// How to handle a new Monit ID for a host that has been silent long enough.
    pub host_deduplication: HostDeduplication,
    /// Minutes a host must be silent before it can be considered replaced.
    pub host_deduplication_delay_minutes: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostDeduplication {
    #[default]
    Auto,
    Confirm,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Retention {
    pub raw_hours: i64,
    pub rollup_5m_days: i64,
    pub rollup_1h_days: i64,
    pub events_days: i64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            raw_hours: 48,
            rollup_5m_days: 30,
            rollup_1h_days: 400,
            events_days: 180,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            public_url: "http://localhost:8080".into(),
            retention: Retention::default(),
            heartbeat_grace: 3.0,
            disabled_events: Vec::new(),
            group_minutes: 10,
            action_url_template: String::new(),
            gravatar: true,
            host_deduplication: HostDeduplication::Auto,
            host_deduplication_delay_minutes: 60,
        }
    }
}

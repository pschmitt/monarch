//! Command line definition.

use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;

const AFTER_HELP: &str = "\
Configuration (highest precedence first):
  flags            --url, --token-file
  environment      MONARCH_URL, MONARCH_TOKEN, MONARCH_TOKEN_FILE
  user config      $XDG_CONFIG_HOME/monarchctl/config.toml
  system config    /etc/monarchctl/config.toml

Config keys: url, token_file, token_command, tls_skip_verify, timeout.
Without a subcommand, monarchctl opens the TUI on a terminal and prints `status` otherwise.";

#[derive(Debug, Parser)]
#[command(
    name = "monarchctl",
    version,
    about = "Administer Monarch hosts and see their status",
    after_help = AFTER_HELP,
    propagate_version = true
)]
pub struct Cli {
    /// Base URL of the Monarch server (e.g. https://monarch.example.com)
    #[arg(long, global = true, value_name = "URL")]
    pub url: Option<String>,

    /// File holding the API token (an `mnr_...` token)
    #[arg(long, global = true, value_name = "FILE")]
    pub token_file: Option<PathBuf>,

    /// Do not verify the server's TLS certificate
    #[arg(short = 'k', long, global = true)]
    pub insecure: bool,

    /// Print the raw JSON of the API instead of formatted text
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Fleet overview: hosts, failing services and recent events
    Status(StatusArgs),
    /// List hosts
    Hosts,
    /// Show one host with its services, or manage its ping key
    Host(HostArgs),
    /// List services of all hosts
    Services(ServicesArgs),
    /// List events
    Events(EventsArgs),
    /// Acknowledge events
    Ack {
        /// Event ids (see `monarchctl events`)
        #[arg(required = true)]
        ids: Vec<u64>,
    },
    /// Start, stop, restart or (un)monitor services of a host
    #[command(override_usage = "monarchctl action <HOST> <SERVICE>... <ACTION>")]
    Action {
        /// Host id, hostname or display name
        host: String,
        /// One or more service names followed by the action
        /// (start, stop, restart, monitor, unmonitor or remonitor)
        #[arg(required = true, num_args = 2.., value_name = "SERVICE... ACTION")]
        args: Vec<String>,
    },
    /// Silence the notifications of a host
    #[command(group(ArgGroup::new("when").required(true).args(["duration", "forever"])))]
    Mute {
        /// Host id, hostname or display name
        host: String,
        /// Mute for a while, e.g. 90m, 2h or 1d12h
        #[arg(long = "for", value_name = "DURATION")]
        duration: Option<String>,
        /// Mute until it is unmuted manually
        #[arg(long)]
        forever: bool,
    },
    /// Resume the notifications of a host
    Unmute {
        /// Host id, hostname or display name
        host: String,
    },
    /// List pull-mode targets, or poll one
    Targets {
        #[command(subcommand)]
        command: Option<TargetsCommand>,
    },
    /// Manage check-ins (dead man's switches for jobs and agent-less hosts)
    Checkin {
        #[command(subcommand)]
        command: Option<CheckinCommand>,
    },
    /// Show the active rules file, or reload it
    Rules {
        #[command(subcommand)]
        command: Option<RulesCommand>,
    },
    /// Set the platform of an agent-less host (OS, kernel, CPUs, memory)
    Platform(PlatformArgs),
    /// Print a shell completion script
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
    /// Open the terminal UI
    Tui,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Exit with status 1 when a host is offline or degraded or a service is failing
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StateFilter {
    Failed,
    Ok,
    Unmonitored,
    Pending,
    Init,
    Stale,
}

impl StateFilter {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Ok => "ok",
            Self::Unmonitored => "unmonitored",
            Self::Pending => "pending",
            Self::Init => "init",
            Self::Stale => "stale",
        }
    }
}

#[derive(Debug, Args)]
pub struct ServicesArgs {
    /// Only services in this state
    #[arg(long, value_enum)]
    pub state: Option<StateFilter>,
    /// Only services of this host (id, hostname or display name)
    #[arg(long)]
    pub host: Option<String>,
    /// Only service or host names containing this text
    #[arg(short, long, value_name = "TEXT")]
    pub query: Option<String>,
}

#[derive(Debug, Args)]
pub struct EventsArgs {
    /// Only events that nobody acknowledged yet
    #[arg(long)]
    pub unacked: bool,
    /// Only events of this host (id, hostname or display name)
    #[arg(long)]
    pub host: Option<String>,
    /// How many events to show
    #[arg(long, short = 'n', default_value_t = 50)]
    pub limit: usize,
    /// Keep running and print new events as they arrive
    #[arg(long, short = 'f')]
    pub follow: bool,
}

/// Each flag is optional; an empty value (`--distro ""`) clears that field.
#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("fields").required(true).multiple(true).args([
        "distro", "os_name", "os_release", "os_version", "machine", "cpus", "mem_kb", "swap_kb",
    ])
))]
pub struct PlatformArgs {
    /// Host id, hostname or display name (a host without Monit agent)
    pub host: String,
    /// Distribution, e.g. "NixOS 25.11 (Xantusia)"
    #[arg(long, value_name = "TEXT")]
    pub distro: Option<String>,
    /// Kernel name, as `uname -s` prints it (Linux)
    #[arg(long, value_name = "TEXT")]
    pub os_name: Option<String>,
    /// Kernel release, as `uname -r` prints it
    #[arg(long, alias = "kernel", value_name = "TEXT")]
    pub os_release: Option<String>,
    /// Kernel build string, as `uname -v` prints it
    #[arg(long, value_name = "TEXT")]
    pub os_version: Option<String>,
    /// Architecture, as `uname -m` prints it
    #[arg(long, value_name = "TEXT")]
    pub machine: Option<String>,
    /// Number of CPUs
    #[arg(long, value_name = "N")]
    pub cpus: Option<u32>,
    /// Memory in KiB (as in /proc/meminfo)
    #[arg(long, value_name = "KIB")]
    pub mem_kb: Option<u64>,
    /// Swap in KiB
    #[arg(long, value_name = "KIB")]
    pub swap_kb: Option<u64>,
}

impl PlatformArgs {
    /// The `PATCH /api/hosts/{id}` body for the flags that were given.
    pub fn body(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        let mut put = |k: &str, v: serde_json::Value| {
            m.insert(k.to_owned(), v);
        };
        for (k, v) in [
            ("distro", &self.distro),
            ("os_name", &self.os_name),
            ("os_release", &self.os_release),
            ("os_version", &self.os_version),
            ("machine", &self.machine),
        ] {
            if let Some(v) = v {
                put(k, serde_json::Value::from(v.as_str()));
            }
        }
        for (k, v) in [
            ("cpu_count", self.cpus.map(u64::from)),
            ("mem_total_kb", self.mem_kb),
            ("swap_total_kb", self.swap_kb),
        ] {
            if let Some(v) = v {
                put(k, serde_json::Value::from(v));
            }
        }
        serde_json::Value::Object(m)
    }
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct HostArgs {
    /// Host id, hostname or display name
    pub host: Option<String>,
    #[command(subcommand)]
    pub command: Option<HostCommand>,
}

#[derive(Debug, Subcommand)]
pub enum HostCommand {
    /// Create or replace the ping key of a host (shown only once)
    ///
    /// With the key, jobs create check-ins on first use through
    /// `POST /ping/k/<key>/<slug>` (hosts with the `open` policy).
    PingKey {
        /// Host id, hostname or display name
        host: String,
        /// Replace the existing key
        #[arg(long)]
        rotate: bool,
        /// Remove the key
        #[arg(long, conflicts_with = "rotate")]
        revoke: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CheckinCommand {
    /// List check-ins (the default)
    List,
    /// Create a check-in and print its ping URL (shown only once)
    Create {
        /// Hostname; an agent-less host is created when no host has that name
        host: String,
        /// Name of the check-in, e.g. the job
        name: String,
        /// Expected time between pings, e.g. 30m, 1d or 1d12h
        #[arg(long, value_name = "DURATION")]
        period: String,
        /// How long to wait beyond the period before alerting
        #[arg(long, value_name = "DURATION", default_value = "1h")]
        grace: String,
    },
    /// Show a check-in
    Show {
        /// Check-in id or name
        check: String,
        /// Hostname, to tell apart check-ins of the same name
        #[arg(long)]
        host: Option<String>,
    },
    /// Show the ping log of a check-in
    Log {
        /// Check-in id or name
        check: String,
        /// Hostname, to tell apart check-ins of the same name
        #[arg(long)]
        host: Option<String>,
        /// Number of pings to show
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: u32,
        /// Also print the body of each ping
        #[arg(long)]
        bodies: bool,
    },
    /// Delete a check-in
    Rm {
        /// Check-in id (see `monarchctl checkin list`)
        id: u64,
    },
    /// Replace the ping URL of a check-in and print the new one
    Rotate {
        /// Check-in id (see `monarchctl checkin list`)
        id: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum TargetsCommand {
    /// Poll a target now
    Poll {
        /// Target id or name
        target: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn mute_needs_a_duration_or_forever() {
        assert!(Cli::try_parse_from(["monarchctl", "mute", "web"]).is_err());
        assert!(Cli::try_parse_from(["monarchctl", "mute", "web", "--for", "2h"]).is_ok());
        assert!(Cli::try_parse_from(["monarchctl", "mute", "web", "--forever"]).is_ok());
        assert!(
            Cli::try_parse_from(["monarchctl", "mute", "web", "--forever", "--for", "1h"]).is_err()
        );
    }

    #[test]
    fn action_takes_services_then_the_action() {
        let cli = Cli::try_parse_from(["monarchctl", "action", "web", "nginx", "sshd", "restart"])
            .unwrap();
        let Some(Command::Action { host, args }) = cli.command else {
            panic!("not an action")
        };
        assert_eq!(host, "web");
        assert_eq!(args, ["nginx", "sshd", "restart"]);
        assert!(Cli::try_parse_from(["monarchctl", "action", "web", "restart"]).is_err());
    }

    #[test]
    fn platform_needs_a_field_and_builds_a_patch() {
        assert!(Cli::try_parse_from(["monarchctl", "platform", "nas"]).is_err());
        let cli = Cli::try_parse_from([
            "monarchctl",
            "platform",
            "nas",
            "--distro",
            "Debian 12",
            "--kernel",
            "6.1.0",
            "--cpus",
            "4",
            "--swap-kb",
            "0",
            "--os-version",
            "",
        ])
        .unwrap();
        let Some(Command::Platform(args)) = cli.command else {
            panic!("not a platform command")
        };
        assert_eq!(args.host, "nas");
        assert_eq!(
            args.body(),
            serde_json::json!({
                "distro": "Debian 12", "os_release": "6.1.0", "os_version": "",
                "cpu_count": 4, "swap_total_kb": 0
            })
        );
    }

    #[test]
    fn global_flags_work_after_the_subcommand() {
        let cli =
            Cli::try_parse_from(["monarchctl", "hosts", "--json", "--url", "http://m"]).unwrap();
        assert!(cli.json);
        assert_eq!(cli.url.as_deref(), Some("http://m"));
    }
}

#[derive(Debug, Subcommand)]
pub enum RulesCommand {
    /// Re-read the rules file now (admin); an invalid file keeps the previous rules
    Reload,
}

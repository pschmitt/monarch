//! Command line definition.

use std::{ffi::OsString, path::PathBuf};

use anyhow::{Context, Result, bail};
use clap::Parser;

const AFTER_HELP: &str = "\
Examples:
  monarch-ping --url-file /run/secrets/backup-ping -- restic backup /srv
  monarch-ping --url https://monarch.example.com/ping/TOKEN --fail
  MONARCH_PING_URL=https://monarch.example.com/ping/TOKEN monarch-ping
  monarch-ping --meta --url-file /run/secrets/backup-ping -- backup.sh

The ping URL is a secret. Prefer --url-file or MONARCH_PING_URL over --url,
which shows up in the process list. Order of precedence: --url, --url-file,
MONARCH_PING_URL.

When the server requires HTTP basic auth for pings, give --user and --password-file
(or MONARCH_PING_USER and MONARCH_PING_PASSWORD_FILE), or put the credentials in the URL:
https://user:password@host/ping/TOKEN. The password is never printed.

With a host's ping key the URL is https://HOST/ping/k/KEY/JOB: the check-in JOB is created
on its first ping, unless the host's policy is `whitelist` and JOB is not declared; the
server's reason is then printed as a warning.";

#[derive(Debug, Parser)]
#[command(
    name = "monarch-ping",
    version,
    about = "Ping a Monarch check-in around a command and report the host's platform",
    after_help = AFTER_HELP
)]
pub struct Args {
    /// Ping URL of the check-in (https://HOST/ping/TOKEN)
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,

    /// Read the ping URL from this file (keeps the token off the command line)
    #[arg(long, value_name = "FILE")]
    pub url_file: Option<PathBuf>,

    /// User for HTTP basic auth, when the server requires it (or MONARCH_PING_USER)
    #[arg(long, value_name = "NAME")]
    pub user: Option<String>,

    /// Read the basic auth password from this file (or MONARCH_PING_PASSWORD_FILE)
    #[arg(long, value_name = "FILE")]
    pub password_file: Option<PathBuf>,

    /// Also send the host's platform to /meta (or set MONARCH_PING_META=1)
    #[arg(long)]
    pub meta: bool,

    /// Do not send the host's platform, even if MONARCH_PING_META is set
    #[arg(long, conflicts_with = "meta")]
    pub no_meta: bool,

    /// Timeout of each request in seconds
    #[arg(long, value_name = "SECS", default_value_t = 10)]
    pub timeout: u64,

    /// How often to retry a ping that failed on the network or with a 5xx error
    #[arg(long, value_name = "N", default_value_t = 3)]
    pub retries: u32,

    /// Report a failure (without a command)
    #[arg(long, conflicts_with_all = ["command", "exit_code"])]
    pub fail: bool,

    /// Report this exit status; 0 is a success (without a command)
    #[arg(long, value_name = "N", conflicts_with = "command")]
    pub exit_code: Option<u8>,

    /// Send the end of this file with the ping, `-` for stdin (without a command)
    #[arg(long, value_name = "FILE", conflicts_with = "command")]
    pub body_file: Option<PathBuf>,

    /// Command to run between the start and the result ping
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<OsString>,
}

impl Args {
    /// Metadata is optional and off unless asked for: `--meta` or `MONARCH_PING_META=1`.
    pub fn send_meta(&self, env: Option<&str>) -> bool {
        let env = env.is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
        !self.no_meta && (self.meta || env)
    }

    /// Basic auth credentials: the flags or their environment variables win over the
    /// URL's `user:password@`. The URL comes back without userinfo. The password file's
    /// content is never shown in an error.
    pub fn resolve_credentials(
        &self,
        url: &str,
        env_user: Option<String>,
        env_password_file: Option<String>,
    ) -> Result<(String, Option<crate::client::Credentials>)> {
        let (clean, from_url) = crate::client::split_userinfo(url);
        let user = self.user.clone().or(env_user).filter(|u| !u.is_empty());
        let file = self.password_file.clone().or(env_password_file
            .filter(|f| !f.is_empty())
            .map(PathBuf::from));
        let creds = match (user, file) {
            (Some(user), Some(file)) => {
                let raw = std::fs::read_to_string(&file)
                    .with_context(|| format!("cannot read {}", file.display()))?;
                Some(crate::client::Credentials {
                    user,
                    password: raw.trim_end_matches(['\n', '\r']).to_owned(),
                })
            }
            (Some(_), None) => {
                bail!("--user needs --password-file (or MONARCH_PING_PASSWORD_FILE)")
            }
            (None, Some(_)) => bail!("--password-file needs --user (or MONARCH_PING_USER)"),
            (None, None) => from_url,
        };
        Ok((clean, creds))
    }

    /// The ping URL from the flag, the file or the environment, without a trailing `/`.
    pub fn resolve_url(&self, env: Option<String>) -> Result<String> {
        let url = if let Some(url) = &self.url {
            url.clone()
        } else if let Some(path) = &self.url_file {
            std::fs::read_to_string(path)
                .with_context(|| format!("cannot read {}", path.display()))?
        } else if let Some(url) = env {
            url
        } else {
            bail!("no ping URL: use --url, --url-file or MONARCH_PING_URL");
        };
        let url = url.trim().trim_end_matches('/');
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            bail!("the ping URL must start with http:// or https://");
        }
        Ok(url.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("monarch-ping").chain(args.iter().copied()))
    }

    #[test]
    fn definition_is_valid() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }

    #[test]
    fn wraps_a_command_after_the_separator() {
        let a = parse(&[
            "--url",
            "http://m/ping/t",
            "--",
            "backup.sh",
            "--full",
            "-x",
        ])
        .unwrap();
        assert_eq!(a.command, ["backup.sh", "--full", "-x"]);
        assert!(!a.send_meta(None));
        assert_eq!(a.timeout, 10);
        assert_eq!(a.retries, 3);
    }

    #[test]
    fn single_ping_options_exclude_a_command() {
        let a = parse(&["--url", "http://m/ping/t", "--exit-code", "3"]).unwrap();
        assert_eq!(a.exit_code, Some(3));
        assert!(parse(&["--fail", "--exit-code", "1"]).is_err());
        assert!(parse(&["--fail", "--", "true"]).is_err());
        assert!(parse(&["--body-file", "x", "--", "true"]).is_err());
        assert!(parse(&["--meta", "--no-meta"]).is_err());
        assert!(parse(&["--meta"]).unwrap().send_meta(None));
        assert!(parse(&[]).unwrap().send_meta(Some("1")));
        assert!(!parse(&[]).unwrap().send_meta(Some("0")));
        assert!(!parse(&["--no-meta"]).unwrap().send_meta(Some("1")));
    }

    #[test]
    fn url_precedence_and_cleanup() {
        let env = Some("http://env/ping/e".to_owned());
        let a = parse(&["--url", "https://flag/ping/f/"]).unwrap();
        assert_eq!(a.resolve_url(env.clone()).unwrap(), "https://flag/ping/f");
        assert_eq!(
            parse(&[]).unwrap().resolve_url(env).unwrap(),
            "http://env/ping/e"
        );
        assert!(parse(&[]).unwrap().resolve_url(None).is_err());
        assert!(
            parse(&["--url", "ftp://x"])
                .unwrap()
                .resolve_url(None)
                .is_err()
        );
    }

    #[test]
    fn credentials_from_flags_env_or_the_url() {
        let dir = std::env::temp_dir().join(format!("monarch-ping-pw-{}", std::process::id()));
        std::fs::write(&dir, "s3cret-pass\n").unwrap();
        let a = parse(&["--user", "pinger", "--password-file", dir.to_str().unwrap()]).unwrap();
        let (url, c) = a
            .resolve_credentials("https://other:x@m.example/ping/t", None, None)
            .unwrap();
        // Flags win over the URL, which loses its userinfo either way.
        assert_eq!(url, "https://m.example/ping/t");
        let c = c.unwrap();
        assert_eq!(
            (c.user.as_str(), c.password.as_str()),
            ("pinger", "s3cret-pass")
        );
        let a = parse(&[]).unwrap();
        let (_, c) = a
            .resolve_credentials(
                "http://m.example/ping/t",
                Some("envuser".into()),
                Some(dir.to_str().unwrap().into()),
            )
            .unwrap();
        assert_eq!(c.unwrap().user, "envuser");
        let (_, c) = a
            .resolve_credentials("https://u:p%21@m.example/ping/t", None, None)
            .unwrap();
        assert_eq!(c.unwrap().password, "p!");
        assert!(
            a.resolve_credentials("http://m/ping/t", None, None)
                .unwrap()
                .1
                .is_none()
        );
        // Half a pair is an error, and the message holds no password.
        assert!(
            a.resolve_credentials("http://m/ping/t", Some("u".into()), None)
                .is_err()
        );
        let b = parse(&["--password-file", "/nonexistent/pw"]).unwrap();
        assert!(
            b.resolve_credentials("http://m/ping/t", None, None)
                .is_err()
        );
        std::fs::remove_file(&dir).unwrap();
    }

    #[test]
    fn url_file_is_read_and_trimmed() {
        let dir = std::env::temp_dir().join(format!("monarch-ping-url-{}", std::process::id()));
        std::fs::write(&dir, "https://file/ping/t\n").unwrap();
        let a = parse(&["--url-file", dir.to_str().unwrap()]).unwrap();
        let got = a.resolve_url(Some("http://env/ping/e".into()));
        std::fs::remove_file(&dir).unwrap();
        assert_eq!(got.unwrap(), "https://file/ping/t");
    }
}

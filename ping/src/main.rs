//! `monarch-ping`: report a job or host to a Monarch check-in.
//!
//! Wrapped (`monarch-ping --url U -- backup.sh`) it pings `/start`, runs the command,
//! then pings `/<exit code>` with the tail of its output. Without a command it sends
//! a single ping. Platform metadata goes to `/meta` once per run. A failing ping or
//! metadata upload is a warning: it never changes the wrapped command's exit code.

mod cli;
mod client;
mod meta;
mod runner;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;

use cli::Args;
use client::Pinger;

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("monarch-ping: error: {err:#}");
            ExitCode::from(2)
        }
    }
}

fn run(args: Args) -> Result<u8> {
    let url = args.resolve_url(std::env::var("MONARCH_PING_URL").ok())?;
    let (url, credentials) = args.resolve_credentials(
        &url,
        std::env::var("MONARCH_PING_USER").ok(),
        std::env::var("MONARCH_PING_PASSWORD_FILE").ok(),
    )?;
    let send_meta = args.send_meta(std::env::var("MONARCH_PING_META").ok().as_deref());
    let pinger = Pinger::new(&url, args.timeout, args.retries, credentials);

    if args.command.is_empty() {
        let kind = match (args.fail, args.exit_code) {
            (true, _) => "fail".to_owned(),
            (_, Some(code)) => code.to_string(),
            _ => "0".to_owned(),
        };
        let body = match &args.body_file {
            Some(path) => runner::read_tail_of(path)
                .with_context(|| format!("cannot read {}", path.display()))?,
            None => Vec::new(),
        };
        if send_meta {
            pinger.warn_on_error("metadata", pinger.post("meta", &meta::collect().to_json()));
        }
        // A failed ping is a failed run of this tool, unlike the wrapped mode.
        let result = pinger.post(&kind, &body);
        if let Err(e) = &result {
            bail!("ping failed: {e}");
        }
        return Ok(0);
    }

    pinger.warn_on_error("start ping", pinger.post("start", b""));
    if send_meta {
        pinger.warn_on_error("metadata", pinger.post("meta", &meta::collect().to_json()));
    }
    let outcome = runner::run(&args.command);
    pinger.warn_on_error(
        "result ping",
        pinger.post(&outcome.code.to_string(), &outcome.tail),
    );
    Ok(outcome.code)
}

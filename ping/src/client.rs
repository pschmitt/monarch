//! HTTP side: POSTs below the ping URL with timeouts and retries.

use std::{thread::sleep, time::Duration};

pub struct Pinger {
    agent: ureq::Agent,
    base: String,
    retries: u32,
}

impl Pinger {
    pub fn new(base: &str, timeout_secs: u64, retries: u32) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(timeout_secs.max(1))))
            .http_status_as_error(false)
            .user_agent(concat!("monarch-ping/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            base: base.to_owned(),
            retries,
        }
    }

    /// POST `body` to `<url>/<suffix>`. Network errors and 5xx answers are retried
    /// with a growing pause; other answers are final.
    pub fn post(&self, suffix: &str, body: &[u8]) -> Result<(), String> {
        let url = format!("{}/{suffix}", self.base);
        let content_type = if suffix == "meta" {
            "application/json"
        } else {
            "text/plain; charset=utf-8"
        };
        let mut last = String::new();
        for attempt in 0..=self.retries {
            if attempt > 0 {
                sleep(Duration::from_millis(500 * (1 << attempt.min(5))));
            }
            match self
                .agent
                .post(&url)
                .header("Content-Type", content_type)
                .send(body)
            {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if status < 300 {
                        return Ok(());
                    }
                    let text = resp.body_mut().read_to_string().unwrap_or_default();
                    last = format!("HTTP {status}: {}", text.trim());
                    if status < 500 {
                        break;
                    }
                }
                Err(e) => last = self.redact(&e.to_string()),
            }
        }
        Err(last)
    }

    /// Never print the token: it is part of the URL.
    fn redact(&self, text: &str) -> String {
        let token = self.base.rsplit('/').next().unwrap_or_default();
        let text = text.replace(&self.base, "<url>");
        if token.is_empty() {
            text
        } else {
            text.replace(token, "***")
        }
    }

    pub fn warn_on_error(&self, what: &str, result: Result<(), String>) {
        if let Err(e) = result {
            eprintln!("monarch-ping: warning: {what} failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_the_token() {
        let p = Pinger::new("http://m.example/ping/SECRET", 5, 0);
        let msg = p.redact("failed to connect to http://m.example/ping/SECRET/start (SECRET)");
        assert!(!msg.contains("SECRET"), "{msg}");
    }

    #[test]
    fn unreachable_server_is_an_error_not_a_panic() {
        // Port 9 on localhost: nothing listens.
        let p = Pinger::new("http://127.0.0.1:9/ping/t", 2, 0);
        assert!(p.post("start", b"").is_err());
    }
}

//! HTTP side: POSTs below the ping URL with timeouts and retries.

use std::{thread::sleep, time::Duration};

/// Credentials for HTTP basic auth, when the server requires it for pings.
#[derive(Clone)]
pub struct Credentials {
    pub user: String,
    pub password: String,
}

impl Credentials {
    fn header(&self) -> String {
        format!(
            "Basic {}",
            base64(format!("{}:{}", self.user, self.password).as_bytes())
        )
    }
}

/// Standard base64 with padding; the only place this tool needs it.
fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Split `user:password@` off a URL. Both parts are percent-decoded. The URL that
/// comes back has no userinfo.
pub fn split_userinfo(url: &str) -> (String, Option<Credentials>) {
    let Some((scheme, rest)) = url.split_once("://") else {
        return (url.to_owned(), None);
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return (url.to_owned(), None);
    };
    let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
    (
        format!("{scheme}://{host}{path}"),
        Some(Credentials {
            user: percent_decode(user),
            password: percent_decode(password),
        }),
    )
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub struct Pinger {
    agent: ureq::Agent,
    base: String,
    retries: u32,
    credentials: Option<Credentials>,
    /// Never printed: the token or ping key in the URL, and the password.
    secrets: Vec<String>,
}

impl Pinger {
    pub fn new(
        base: &str,
        timeout_secs: u64,
        retries: u32,
        credentials: Option<Credentials>,
    ) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(timeout_secs.max(1))))
            .http_status_as_error(false)
            .user_agent(concat!("monarch-ping/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        // `/ping/<token>[/...]` or `/ping/k/<key>/<slug>`: what follows `ping` is a secret.
        let mut secrets: Vec<String> = Vec::new();
        let mut segments = base.split('/').skip_while(|s| *s != "ping").skip(1);
        match segments.next() {
            Some("k") => secrets.extend(segments.next().map(str::to_owned)),
            Some(token) => secrets.push(token.to_owned()),
            None => {}
        }
        if let Some(c) = &credentials
            && !c.password.is_empty()
        {
            secrets.push(c.password.clone());
        }
        secrets.retain(|s| !s.is_empty());
        Self {
            agent,
            base: base.to_owned(),
            retries,
            credentials,
            secrets,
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
            let mut request = self.agent.post(&url).header("Content-Type", content_type);
            if let Some(c) = &self.credentials {
                request = request.header("Authorization", c.header());
            }
            match request.send(body) {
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

    /// Never print the token, the key or the password.
    fn redact(&self, text: &str) -> String {
        let mut text = text.replace(&self.base, "<url>");
        for secret in &self.secrets {
            text = text.replace(secret.as_str(), "***");
        }
        text
    }

    pub fn warn_on_error(&self, what: &str, result: Result<(), String>) {
        if let Err(e) = result {
            eprintln!("monarch-ping: warning: {what} failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn redacts_the_token_the_key_and_the_password() {
        let p = Pinger::new("http://m.example/ping/SECRET", 5, 0, None);
        let msg = p.redact("failed to connect to http://m.example/ping/SECRET/start (SECRET)");
        assert!(!msg.contains("SECRET"), "{msg}");
        let c = Credentials {
            user: "u".into(),
            password: "hunter2hunter2".into(),
        };
        let p = Pinger::new("http://m.example/ping/k/KEYKEYKEY/job", 5, 0, Some(c));
        let msg =
            p.redact("KEYKEYKEY and hunter2hunter2 and http://m.example/ping/k/KEYKEYKEY/job/0");
        assert!(
            !msg.contains("KEYKEYKEY") && !msg.contains("hunter2"),
            "{msg}"
        );
    }

    #[test]
    fn unreachable_server_is_an_error_not_a_panic() {
        // Port 9 on localhost: nothing listens.
        let p = Pinger::new("http://127.0.0.1:9/ping/t", 2, 0, None);
        assert!(p.post("start", b"").is_err());
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
    }

    #[test]
    fn userinfo_is_split_and_decoded() {
        let (url, c) = split_userinfo("https://pinger:p%40ss%3Aw@monarch.example:8443/ping/TOKEN");
        assert_eq!(url, "https://monarch.example:8443/ping/TOKEN");
        let c = c.unwrap();
        assert_eq!((c.user.as_str(), c.password.as_str()), ("pinger", "p@ss:w"));
        let (url, c) = split_userinfo("https://monarch.example/ping/a@b");
        assert_eq!(url, "https://monarch.example/ping/a@b");
        assert!(c.is_none());
        assert!(
            split_userinfo("http://u@h/ping/t")
                .1
                .unwrap()
                .password
                .is_empty()
        );
    }

    /// One-shot HTTP server: answers with `status`/`reason`, hands back the request text.
    fn serve_once(
        status: &'static str,
        reason: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).unwrap();
            let body = format!("{reason}\n");
            write!(
                sock,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (format!("http://{addr}/ping/k/KEY/job"), handle)
    }

    #[test]
    fn sends_basic_auth_when_configured() {
        let (url, server) = serve_once("200 OK", "OK");
        let c = Credentials {
            user: "pinger".into(),
            password: "password123".into(),
        };
        let p = Pinger::new(&url, 5, 0, Some(c));
        assert!(p.post("0", b"").is_ok());
        let request = server.join().unwrap().to_lowercase();
        assert!(
            request.contains("authorization: basic cgluz2vyonbhc3n3b3jkmtiz"),
            "{request}"
        );
        let (url, server) = serve_once("200 OK", "OK");
        assert!(Pinger::new(&url, 5, 0, None).post("0", b"").is_ok());
        assert!(
            !server
                .join()
                .unwrap()
                .to_lowercase()
                .contains("authorization")
        );
    }

    #[test]
    fn the_reason_of_a_refusal_reaches_the_caller_without_secrets() {
        let reason = "check-in 'job' is not declared for host gk4 (policy whitelist)";
        let (url, server) = serve_once("403 Forbidden", reason);
        let err = Pinger::new(&url, 5, 3, None).post("0", b"").unwrap_err();
        server.join().unwrap();
        // A 4xx answer is final: no retries (the one-shot server would hang the second).
        assert_eq!(err, format!("HTTP 403: {reason}"));
    }
}

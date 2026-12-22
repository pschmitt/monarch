//! End-to-end: the binary against a tiny local HTTP server.

#![cfg(unix)]

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
};

/// Serves `status` to every request and records `METHOD path body`.
fn server(status: u16) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/ping/tok", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            let (head_end, len) = loop {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break (data.len(), 0);
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(p) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&data[..p]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0usize);
                    break (p + 4, len);
                }
            };
            while data.len() < head_end + len {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
            }
            let head = String::from_utf8_lossy(&data[..head_end.min(data.len())]).into_owned();
            let mut first = head.lines().next().unwrap_or("").split_whitespace();
            let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
            let body = String::from_utf8_lossy(&data[head_end.min(data.len())..]).into_owned();
            seen.lock().unwrap().push(format!("{method} {path} {body}"));
            let _ = write!(
                s,
                "HTTP/1.1 {status} X\r\nContent-Length: 3\r\nConnection: close\r\n\r\nOK\n"
            );
        }
    });
    (url, log)
}

fn ping(url: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_monarch-ping"))
        .env_remove("MONARCH_PING_URL")
        .env_remove("MONARCH_PING_META")
        .args(["--retries", "0", "--timeout", "5", "--url", url])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn wraps_a_command_and_passes_its_exit_code() {
    let (url, log) = server(200);
    let out = ping(
        &url,
        &[
            "--no-meta",
            "--",
            "sh",
            "-c",
            "echo hi; echo oops >&2; exit 3",
        ],
    );
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "oops\n");
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0], "POST /ping/tok/start ");
    assert!(log[1].starts_with("POST /ping/tok/3 "));
    assert!(log[1].contains("hi") && log[1].contains("oops"));
}

#[test]
fn sends_no_metadata_unless_asked() {
    let (url, log) = server(200);
    assert_eq!(ping(&url, &["--", "true"]).status.code(), Some(0));
    let paths: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .map(|l| l.split(' ').nth(1).unwrap().to_owned())
        .collect();
    assert_eq!(paths, ["/ping/tok/start", "/ping/tok/0"]);
}

#[test]
fn sends_metadata_once_with_the_flag_or_env() {
    let (url, log) = server(200);
    let out = ping(&url, &["--meta", "--", "true"]);
    assert_eq!(out.status.code(), Some(0));
    let log = log.lock().unwrap();
    let paths: Vec<_> = log.iter().map(|l| l.split(' ').nth(1).unwrap()).collect();
    assert_eq!(paths, ["/ping/tok/start", "/ping/tok/meta", "/ping/tok/0"]);
    let body = log[1].splitn(3, ' ').nth(2).unwrap();
    let v: serde_json::Value = serde_json::from_str(body).unwrap();
    assert!(
        v.get("os_name").is_some() && v.get("cpu_count").is_some(),
        "{body}"
    );

    let (url, log) = server(200);
    let out = Command::new(env!("CARGO_BIN_EXE_monarch-ping"))
        .env("MONARCH_PING_META", "1")
        .env("MONARCH_PING_URL", &url)
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(log.lock().unwrap().len(), 3);
}

#[test]
fn a_broken_server_never_changes_the_exit_code() {
    let (url, log) = server(500);
    let out = ping(&url, &["--meta", "--", "sh", "-c", "exit 7"]);
    assert_eq!(out.status.code(), Some(7));
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning"));
    assert!(!log.lock().unwrap().is_empty());
    // Nothing listens at all.
    let out = ping(
        "http://127.0.0.1:9/ping/tok",
        &["--no-meta", "--", "sh", "-c", "exit 5"],
    );
    assert_eq!(out.status.code(), Some(5));
}

#[test]
fn single_pings() {
    let (url, log) = server(200);
    assert_eq!(ping(&url, &["--no-meta"]).status.code(), Some(0));
    assert_eq!(ping(&url, &["--no-meta", "--fail"]).status.code(), Some(0));
    assert_eq!(
        ping(&url, &["--no-meta", "--exit-code", "2"]).status.code(),
        Some(0)
    );
    let file = std::env::temp_dir().join(format!("monarch-ping-body-{}", std::process::id()));
    std::fs::write(&file, "some log").unwrap();
    ping(&url, &["--no-meta", "--body-file", file.to_str().unwrap()]);
    std::fs::remove_file(&file).unwrap();
    let log = log.lock().unwrap();
    assert_eq!(
        *log,
        [
            "POST /ping/tok/0 ",
            "POST /ping/tok/fail ",
            "POST /ping/tok/2 ",
            "POST /ping/tok/0 some log"
        ]
    );
}

#[test]
fn a_failed_single_ping_is_an_error_and_keeps_the_token_secret() {
    let out = ping("http://127.0.0.1:9/ping/supersecret", &["--no-meta"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("supersecret"));
}

#[test]
fn missing_url_is_an_error() {
    let out = Command::new(env!("CARGO_BIN_EXE_monarch-ping"))
        .env_remove("MONARCH_PING_URL")
        .arg("--no-meta")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

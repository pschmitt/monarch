//! Run the wrapped command, pass its output through and keep the tail of it.

use std::{
    ffi::OsString,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};

/// How much output goes to the server (the server keeps the same amount).
pub const MAX_BODY: usize = 10 * 1024;

pub struct Outcome {
    pub code: u8,
    pub tail: Vec<u8>,
}

/// The last [`MAX_BODY`] bytes written to it.
#[derive(Default)]
struct Tail(Vec<u8>);

impl Tail {
    fn push(&mut self, chunk: &[u8]) {
        self.0.extend_from_slice(chunk);
        // Trim in batches, not on every chunk.
        if self.0.len() > MAX_BODY * 2 {
            let cut = self.0.len() - MAX_BODY;
            self.0.drain(..cut);
        }
    }

    fn into_tail(mut self) -> Vec<u8> {
        let cut = self.0.len().saturating_sub(MAX_BODY);
        self.0.drain(..cut);
        self.0
    }
}

/// Copy a pipe to `out` and into the shared tail.
fn pump(mut from: impl Read, mut out: impl Write, tail: &Mutex<Tail>) {
    let mut buf = [0u8; 8192];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 {
            break;
        }
        let _ = out.write_all(&buf[..n]).and_then(|()| out.flush());
        tail.lock().unwrap().push(&buf[..n]);
    }
}

/// Run `command`, forwarding stdout and stderr. The exit code is the command's, 128 plus
/// the signal if it was killed, or 127 when it cannot be started.
pub fn run(command: &[OsString]) -> Outcome {
    let tail = Arc::new(Mutex::new(Tail::default()));
    let mut child = match Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            let msg = format!("cannot run {}: {e}\n", command[0].to_string_lossy());
            eprint!("monarch-ping: {msg}");
            return Outcome {
                code: 127,
                tail: msg.into_bytes(),
            };
        }
    };
    let out = child.stdout.take().expect("piped");
    let err = child.stderr.take().expect("piped");
    let t1 = Arc::clone(&tail);
    let t2 = Arc::clone(&tail);
    let h1 = thread::spawn(move || pump(out, std::io::stdout(), &t1));
    let h2 = thread::spawn(move || pump(err, std::io::stderr(), &t2));
    let status = child.wait();
    let _ = h1.join();
    let _ = h2.join();
    let code = match status {
        Ok(s) => exit_code(s),
        Err(e) => {
            eprintln!("monarch-ping: waiting for the command failed: {e}");
            1
        }
    };
    let tail = Arc::try_unwrap(tail)
        .map(|m| m.into_inner().unwrap().into_tail())
        .unwrap_or_default();
    Outcome { code, tail }
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .map(|c| c as u8)
        .or_else(|| status.signal().map(|s| 128u8.saturating_add(s as u8)))
        .unwrap_or(1)
}

#[cfg(not(unix))]
fn exit_code(status: std::process::ExitStatus) -> u8 {
    status.code().map_or(1, |c| c as u8)
}

/// The last [`MAX_BODY`] bytes of a file, or of stdin for `-`.
pub fn read_tail_of(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut tail = Tail::default();
    let mut buf = [0u8; 8192];
    let mut input: Box<dyn Read> = if path == Path::new("-") {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(path)?)
    };
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            return Ok(tail.into_tail());
        }
        tail.push(&buf[..n]);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Outcome {
        run(&["sh".into(), "-c".into(), script.into()])
    }

    #[test]
    fn passes_the_exit_code_through() {
        assert_eq!(sh("exit 0").code, 0);
        assert_eq!(sh("exit 3").code, 3);
        assert_eq!(sh("kill -TERM $$").code, 128 + 15);
    }

    #[test]
    fn missing_command_is_127() {
        let o = run(&["/nonexistent/monarch-ping-test".into()]);
        assert_eq!(o.code, 127);
        assert!(String::from_utf8_lossy(&o.tail).contains("cannot run"));
    }

    #[test]
    fn captures_both_streams() {
        let o = sh("echo out; echo err >&2");
        let text = String::from_utf8(o.tail).unwrap();
        assert!(text.contains("out") && text.contains("err"), "{text}");
    }

    #[test]
    fn keeps_only_the_tail() {
        let o = sh("head -c 50000 /dev/zero | tr '\\0' a; echo end");
        assert_eq!(o.tail.len(), MAX_BODY);
        assert!(o.tail.ends_with(b"end\n"));
    }
}

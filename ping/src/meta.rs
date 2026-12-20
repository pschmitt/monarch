//! The host's platform, in the columns Monarch uses for Monit agents:
//! `os_name` is the kernel name (`uname -s`), `os_release` the kernel release
//! (`uname -r`), `os_version` the kernel build string (`uname -v`), `machine` the
//! architecture (`uname -m`); `distro` is the distribution from os-release.

use serde_json::{Map, Value};

#[derive(Debug, Default, PartialEq)]
pub struct Meta {
    pub distro: Option<String>,
    pub os_name: Option<String>,
    pub os_release: Option<String>,
    pub os_version: Option<String>,
    pub machine: Option<String>,
    pub cpu_count: Option<u64>,
    pub mem_total_kb: Option<u64>,
    pub swap_total_kb: Option<u64>,
}

impl Meta {
    /// JSON body for `POST <url>/meta`; fields that could not be found are left out.
    pub fn to_json(&self) -> Vec<u8> {
        let mut m = Map::new();
        let mut text = |k: &str, v: &Option<String>| {
            if let Some(v) = v {
                m.insert(k.to_owned(), Value::from(v.as_str()));
            }
        };
        text("distro", &self.distro);
        text("os_name", &self.os_name);
        text("os_release", &self.os_release);
        text("os_version", &self.os_version);
        text("machine", &self.machine);
        for (k, v) in [
            ("cpu_count", self.cpu_count),
            ("mem_total_kb", self.mem_total_kb),
            ("swap_total_kb", self.swap_total_kb),
        ] {
            if let Some(v) = v {
                m.insert(k.to_owned(), Value::from(v));
            }
        }
        Value::Object(m).to_string().into_bytes()
    }
}

/// The value of `key` in an os-release file, unquoted.
fn os_release_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix(key)?.strip_prefix('=')?.trim();
        let value = match value.as_bytes() {
            [b'"', .., b'"'] | [b'\'', .., b'\''] => &value[1..value.len() - 1],
            _ => value,
        };
        // The shell escapes of os-release(5).
        let mut out = String::new();
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            match (c, chars.clone().next()) {
                ('\\', Some(n @ ('"' | '\\' | '$' | '`'))) => {
                    out.push(n);
                    chars.next();
                }
                _ => out.push(c),
            }
        }
        (!out.is_empty()).then_some(out)
    })
}

/// `PRETTY_NAME`, or else `NAME` and `VERSION`.
pub fn parse_distro(os_release: &str) -> Option<String> {
    os_release_value(os_release, "PRETTY_NAME").or_else(|| {
        let name = os_release_value(os_release, "NAME")?;
        Some(match os_release_value(os_release, "VERSION") {
            Some(v) => format!("{name} {v}"),
            None => name,
        })
    })
}

/// `(MemTotal, SwapTotal)` in kB from `/proc/meminfo`.
pub fn parse_meminfo(text: &str) -> (Option<u64>, Option<u64>) {
    let kb = |key: &str| {
        text.lines().find_map(|l| {
            l.strip_prefix(key)?
                .strip_prefix(':')?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    };
    (kb("MemTotal"), kb("SwapTotal"))
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

pub fn collect() -> Meta {
    let uname = rustix::system::uname();
    let text =
        |s: &std::ffi::CStr| Some(s.to_string_lossy().into_owned()).filter(|s| !s.is_empty());
    let (mem, swap) = read("/proc/meminfo")
        .map(|t| parse_meminfo(&t))
        .unwrap_or_default();
    Meta {
        distro: read("/etc/os-release")
            .or_else(|| read("/usr/lib/os-release"))
            .and_then(|t| parse_distro(&t)),
        os_name: text(uname.sysname()),
        os_release: text(uname.release()),
        os_version: text(uname.version()),
        machine: text(uname.machine()),
        cpu_count: std::thread::available_parallelism()
            .ok()
            .map(|n| n.get() as u64),
        mem_total_kb: mem,
        swap_total_kb: swap,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIXOS: &str = include_str!("../tests/fixtures/os-release.nixos");
    const DEBIAN: &str = include_str!("../tests/fixtures/os-release.debian");
    const NO_PRETTY: &str = include_str!("../tests/fixtures/os-release.no-pretty");
    const MEMINFO: &str = include_str!("../tests/fixtures/meminfo");

    #[test]
    fn pretty_name_wins() {
        assert_eq!(
            parse_distro(NIXOS).as_deref(),
            Some("NixOS 25.11 (Xantusia)")
        );
        assert_eq!(
            parse_distro(DEBIAN).as_deref(),
            Some("Debian GNU/Linux 12 (bookworm)")
        );
    }

    #[test]
    fn falls_back_to_name_and_version() {
        assert_eq!(
            parse_distro(NO_PRETTY).as_deref(),
            Some("Alpine Linux 3.20.3")
        );
        assert_eq!(parse_distro("NAME=Foo\n").as_deref(), Some("Foo"));
        assert_eq!(parse_distro("ID=foo\n"), None);
        assert_eq!(parse_distro(""), None);
    }

    #[test]
    fn unescapes_quoted_values() {
        assert_eq!(
            os_release_value("PRETTY_NAME=\"A \\\"b\\\" c\"\n", "PRETTY_NAME").as_deref(),
            Some("A \"b\" c")
        );
    }

    #[test]
    fn reads_meminfo() {
        assert_eq!(parse_meminfo(MEMINFO), (Some(16_314_388), Some(8_388_604)));
        assert_eq!(parse_meminfo("MemTotal: 5 kB\n"), (Some(5), None));
        assert_eq!(parse_meminfo(""), (None, None));
    }

    #[test]
    fn json_leaves_out_unknown_fields() {
        let m = Meta {
            distro: Some("X".into()),
            cpu_count: Some(4),
            ..Meta::default()
        };
        let v: Value = serde_json::from_slice(&m.to_json()).unwrap();
        assert_eq!(v, serde_json::json!({"distro": "X", "cpu_count": 4}));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn collects_this_host() {
        let m = collect();
        assert_eq!(m.os_name.as_deref(), Some("Linux"));
        assert!(m.os_release.is_some() && m.machine.is_some());
        assert!(m.cpu_count.unwrap_or(0) >= 1);
    }
}

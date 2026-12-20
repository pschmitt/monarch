//! The declarative rules file: a small subset in the style of monitrc.
//!
//! ```text
//! set policy open|whitelist
//!
//! check host gk4
//!   policy whitelist
//!   ping auth basic
//!   expect service "restic backup status"
//!   if distro != "NixOS 25.11 (Xantusia)" then alert
//!
//! check checkin "restic backup" on gk4
//!   every 2 days grace 1 day
//!   with token file "/run/secrets/monarch/checkins/gk4-restic"
//!   if failed then alert
//!   if body matches "repo locked" then alert
//! ```
//!
//! The file is line based: every statement is one line, and a `check` line opens
//! a block that lasts until the next `check` or `set` line. Keywords are case
//! insensitive, `#` starts a comment, strings are quoted with `"` (a backslash
//! escapes only `"` and `\`; any other backslash is literal, so regular
//! expressions need no doubling). Parsing is pure: nothing here touches the
//! database or the files named in the rules; see `policy.rs` for that.

use std::{fmt, path::PathBuf};

use regex::Regex;
use serde::Serialize;

use crate::config::PingAuth;

pub const MAX_PERIOD: i64 = 366 * 86400;

/// What a host may report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    /// Any Monit service is accepted, and check-ins can be created on first ping.
    #[default]
    Open,
    /// Only declared services and check-ins count.
    Whitelist,
}

impl Policy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Whitelist => "whitelist",
        }
    }
}

/// The platform fields a rule can test, named after the `hosts` columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformField {
    Distro,
    OsName,
    OsRelease,
    OsVersion,
    Machine,
}

impl PlatformField {
    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "distro" => Self::Distro,
            "os_name" => Self::OsName,
            // The kernel release, as everywhere else in Monarch.
            "os_release" | "kernel" => Self::OsRelease,
            "os_version" => Self::OsVersion,
            "machine" => Self::Machine,
            _ => return None,
        })
    }
}

const FIELD_WORDS: &str = "distro, os_name, os_release, kernel, os_version, machine";

#[derive(Debug, Clone)]
pub enum Condition {
    /// The regular expression is found in the value.
    Matches(Regex),
    /// The value differs, character for character.
    Differs(String),
}

/// `if <field> matches|!= "…" then alert`: a violation while the condition holds.
#[derive(Debug, Clone)]
pub struct PlatformRule {
    pub field: PlatformField,
    pub condition: Condition,
    /// The rule as written, for event messages.
    pub text: String,
}

impl PlatformRule {
    /// Whether `value` violates the rule. An unknown value never does: there is
    /// nothing to judge.
    pub fn violated_by(&self, value: Option<&str>) -> bool {
        let Some(value) = value else { return false };
        match &self.condition {
            Condition::Matches(re) => re.is_match(value),
            Condition::Differs(expected) => value != expected,
        }
    }
}

/// `if body matches "…" then alert`: a success ping with such a body counts as a failure.
#[derive(Debug, Clone)]
pub struct BodyRule {
    pub regex: Regex,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct HostRule {
    pub name: String,
    pub policy: Option<Policy>,
    pub ping_auth: Option<PingAuth>,
    pub expect: Vec<String>,
    pub platform: Vec<PlatformRule>,
}

#[derive(Debug, Clone)]
pub struct CheckinRule {
    pub host: String,
    pub name: String,
    pub line: usize,
    pub period: i64,
    pub grace: i64,
    pub token_file: Option<PathBuf>,
    pub body: Vec<BodyRule>,
    pub platform: Vec<PlatformRule>,
}

#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub policy: Policy,
    pub hosts: Vec<HostRule>,
    pub checkins: Vec<CheckinRule>,
}

impl Rules {
    pub fn host(&self, hostname: &str) -> Option<&HostRule> {
        self.hosts
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(hostname.trim()))
    }

    pub fn checkin(&self, hostname: &str, name: &str) -> Option<&CheckinRule> {
        self.checkins
            .iter()
            .find(|c| c.host.eq_ignore_ascii_case(hostname.trim()) && c.name == name)
    }

    /// The policy of a host: its own, else the global one.
    pub fn policy_of(&self, hostname: &str) -> (Policy, &'static str) {
        match self.host(hostname).and_then(|h| h.policy) {
            Some(p) => (p, "rules"),
            None => (self.policy, "default"),
        }
    }

    /// Services the host's agent is expected to report.
    pub fn expected(&self, hostname: &str) -> &[String] {
        self.host(hostname).map_or(&[], |h| h.expect.as_slice())
    }

    /// Whether the host declares a Monit service of that name.
    pub fn declares_service(&self, hostname: &str, service: &str) -> bool {
        self.expected(hostname).iter().any(|s| s == service)
    }

    /// Per-host override of the ping authentication.
    pub fn ping_auth_of(&self, hostname: &str) -> Option<PingAuth> {
        self.host(hostname).and_then(|h| h.ping_auth)
    }

    /// All platform rules of a host: its own and those of its check-in blocks.
    pub fn platform_rules(&self, hostname: &str) -> Vec<&PlatformRule> {
        let host = hostname.trim();
        self.host(host)
            .into_iter()
            .flat_map(|h| h.platform.iter())
            .chain(
                self.checkins
                    .iter()
                    .filter(|c| c.host.eq_ignore_ascii_case(host))
                    .flat_map(|c| c.platform.iter()),
            )
            .collect()
    }

    /// Every host name the rules mention, in order of first appearance.
    pub fn host_names(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for name in self
            .hosts
            .iter()
            .map(|h| h.name.as_str())
            .chain(self.checkins.iter().map(|c| c.host.as_str()))
        {
            if !out.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                out.push(name);
            }
        }
        out
    }
}

/// A syntax or semantic error with its position (1-based line and column).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone)]
struct Tok {
    text: String,
    quoted: bool,
    col: usize,
}

impl Tok {
    /// The lowercase keyword of an unquoted token.
    fn word(&self) -> Option<String> {
        (!self.quoted).then(|| self.text.to_ascii_lowercase())
    }

    fn describe(&self) -> String {
        if self.quoted {
            format!("string {:?}", self.text)
        } else {
            format!("`{}`", self.text)
        }
    }
}

fn err<T>(line: usize, col: usize, message: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError {
        line,
        col,
        message: message.into(),
    })
}

/// Split one line into tokens. Columns count characters.
fn tokenize(line_no: usize, line: &str) -> Result<Vec<Tok>, ParseError> {
    let chars: Vec<char> = line.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '#' {
            break;
        } else if c == '"' {
            let col = i + 1;
            let mut text = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    None => return err(line_no, col, "unterminated string"),
                    Some('"') => {
                        i += 1;
                        break;
                    }
                    Some('\\') if matches!(chars.get(i + 1), Some('"' | '\\')) => {
                        text.push(chars[i + 1]);
                        i += 2;
                    }
                    Some(&ch) => {
                        text.push(ch);
                        i += 1;
                    }
                }
            }
            toks.push(Tok {
                text,
                quoted: true,
                col,
            });
        } else {
            let col = i + 1;
            let mut text = String::new();
            while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '#' {
                if chars[i] == '"' {
                    return err(line_no, i + 1, "unexpected quote inside a word");
                }
                text.push(chars[i]);
                i += 1;
            }
            toks.push(Tok {
                text,
                quoted: false,
                col,
            });
        }
    }
    Ok(toks)
}

/// A cursor over the tokens of one line.
struct Cur<'a> {
    line: usize,
    toks: &'a [Tok],
    pos: usize,
    /// Column just past the last token, where a missing one would go.
    end_col: usize,
}

impl<'a> Cur<'a> {
    fn new(line: usize, toks: &'a [Tok]) -> Self {
        let end_col = toks.last().map_or(1, |t| {
            t.col + t.text.chars().count() + if t.quoted { 2 } else { 0 }
        });
        Self {
            line,
            toks,
            pos: 0,
            end_col,
        }
    }

    fn peek(&self) -> Option<&'a Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Tok> {
        let t = self.toks.get(self.pos);
        self.pos += 1;
        t
    }

    fn fail<T>(&self, col: usize, message: impl Into<String>) -> Result<T, ParseError> {
        err(self.line, col, message)
    }

    fn need(&mut self, what: &str) -> Result<&'a Tok, ParseError> {
        match self.next() {
            Some(t) => Ok(t),
            None => self.fail(self.end_col, format!("expected {what}")),
        }
    }

    /// An unquoted keyword, case insensitive.
    fn keyword(&mut self, expected: &str) -> Result<(), ParseError> {
        let t = self.need(&format!("`{expected}`"))?;
        if t.word().as_deref() == Some(expected) {
            Ok(())
        } else {
            self.fail(
                t.col,
                format!("expected `{expected}`, found {}", t.describe()),
            )
        }
    }

    fn optional_keyword(&mut self, expected: &str) -> bool {
        if self.peek().and_then(Tok::word).as_deref() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// A quoted or bare string.
    fn string(&mut self, what: &str) -> Result<&'a Tok, ParseError> {
        self.need(what)
    }

    /// A quoted string only (regular expressions and paths).
    fn quoted(&mut self, what: &str) -> Result<&'a Tok, ParseError> {
        let t = self.need(what)?;
        if t.quoted {
            Ok(t)
        } else {
            self.fail(
                t.col,
                format!("expected {what} in double quotes, found {}", t.describe()),
            )
        }
    }

    fn finish(&self) -> Result<(), ParseError> {
        match self.toks.get(self.pos) {
            None => Ok(()),
            Some(t) => self.fail(t.col, format!("unexpected {}", t.describe())),
        }
    }

    /// `30 minutes`, `2 days`, or `30m` / `2d`.
    fn duration(&mut self, what: &str) -> Result<(i64, usize), ParseError> {
        let t = self.need(what)?;
        if t.quoted {
            return self.fail(t.col, format!("expected {what}, found {}", t.describe()));
        }
        // Glued form, like the API: `30m`, `1d`.
        if t.text.chars().any(|c| c.is_ascii_alphabetic())
            && let Some(secs) = crate::checkins::parse_duration(&t.text)
        {
            return Ok((secs, t.col));
        }
        let Ok(n) = t.text.parse::<i64>() else {
            return self.fail(
                t.col,
                format!(
                    "expected {what} such as `30 minutes` or `2 days`, found {}",
                    t.describe()
                ),
            );
        };
        let unit = self.need("a unit (seconds, minutes, hours, days, weeks)")?;
        let mult = match unit.word().as_deref() {
            Some("s" | "sec" | "secs" | "second" | "seconds") => 1,
            Some("m" | "min" | "mins" | "minute" | "minutes") => 60,
            Some("h" | "hour" | "hours") => 3600,
            Some("d" | "day" | "days") => 86400,
            Some("w" | "week" | "weeks") => 7 * 86400,
            _ => {
                return self.fail(
                    unit.col,
                    format!(
                        "unknown unit {}; use seconds, minutes, hours, days or weeks",
                        unit.describe()
                    ),
                );
            }
        };
        match n.checked_mul(mult) {
            Some(secs) if n >= 0 => Ok((secs, t.col)),
            _ => self.fail(t.col, "duration out of range"),
        }
    }
}

enum Block {
    None,
    Host(usize),
    Checkin(usize),
}

/// What a block has seen, to detect repeated statements.
#[derive(Default)]
struct Seen {
    every: bool,
    token_file: bool,
    policy: bool,
    ping_auth: bool,
}

fn parse_policy(cur: &mut Cur) -> Result<Policy, ParseError> {
    let t = cur.need("`open` or `whitelist`")?;
    match t.word().as_deref() {
        Some("open") => Ok(Policy::Open),
        Some("whitelist") => Ok(Policy::Whitelist),
        _ => cur.fail(
            t.col,
            format!("unknown policy {}; use `open` or `whitelist`", t.describe()),
        ),
    }
}

fn check_name(
    line: usize,
    t: &Tok,
    what: &str,
    max: usize,
    forbid_slash: bool,
) -> Result<(), ParseError> {
    let n = t.text.chars().count();
    if n == 0 || n > max {
        return err(line, t.col, format!("{what} must be 1-{max} characters"));
    }
    if t.text.chars().any(char::is_control) || (forbid_slash && t.text.contains('/')) {
        return err(
            line,
            t.col,
            format!(
                "{what} must not contain control characters{}",
                if forbid_slash { " or /" } else { "" }
            ),
        );
    }
    Ok(())
}

/// A platform condition after `if`, positioned on the field word.
fn parse_platform_rule(cur: &mut Cur, field_tok: &Tok) -> Result<PlatformRule, ParseError> {
    let word = field_tok.word().unwrap_or_default();
    let field = PlatformField::parse(&word).ok_or_else(|| ParseError {
        line: cur.line,
        col: field_tok.col,
        message: format!(
            "unknown condition {}; use `failed`, `body` or one of {FIELD_WORDS}",
            field_tok.describe()
        ),
    })?;
    let op = cur.need("`matches` or `!=`")?;
    let is_match = match op.word().as_deref() {
        Some("matches") => true,
        Some("!=") => false,
        _ => {
            return cur.fail(
                op.col,
                format!("expected `matches` or `!=`, found {}", op.describe()),
            );
        }
    };
    let value = cur.quoted("a string")?;
    cur.keyword("then")?;
    cur.keyword("alert")?;
    cur.finish()?;
    let condition = if is_match {
        match Regex::new(&value.text) {
            Ok(re) => Condition::Matches(re),
            Err(e) => return cur.fail(value.col, format!("invalid regular expression: {e}")),
        }
    } else {
        Condition::Differs(value.text.clone())
    };
    Ok(PlatformRule {
        field,
        condition,
        text: format!(
            "{word} {} {:?}",
            if is_match { "matches" } else { "!=" },
            value.text
        ),
    })
}

/// Parse a rules file. Positions refer to the text as given.
pub fn parse(text: &str) -> Result<Rules, ParseError> {
    let mut rules = Rules::default();
    let mut block = Block::None;
    let mut seen = Seen::default();
    // Where each check-in block started, to report a missing `every` there.
    let mut set_policy_seen = false;

    let finish_block = |rules: &Rules, block: &Block| -> Result<(), ParseError> {
        if let Block::Checkin(i) = block {
            let c = &rules.checkins[*i];
            if c.period == 0 {
                return err(
                    c.line,
                    1,
                    format!("check checkin {:?} needs `every`", c.name),
                );
            }
        }
        Ok(())
    };

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let toks = tokenize(line_no, raw)?;
        let Some(first) = toks.first() else { continue };
        let mut cur = Cur::new(line_no, &toks);
        cur.pos = 1;
        let Some(word) = first.word() else {
            return err(
                line_no,
                first.col,
                format!("a statement cannot start with {}", first.describe()),
            );
        };
        match word.as_str() {
            "set" => {
                finish_block(&rules, &block)?;
                block = Block::None;
                let what = cur.need("a setting (`policy`)")?;
                match what.word().as_deref() {
                    Some("policy") => {
                        if set_policy_seen {
                            return err(line_no, what.col, "`set policy` given twice");
                        }
                        set_policy_seen = true;
                        rules.policy = parse_policy(&mut cur)?;
                        cur.finish()?;
                    }
                    _ => {
                        return err(
                            line_no,
                            what.col,
                            format!("unknown setting {}; known: policy", what.describe()),
                        );
                    }
                }
            }
            "check" => {
                finish_block(&rules, &block)?;
                seen = Seen::default();
                let kind = cur.need("`host` or `checkin`")?;
                match kind.word().as_deref() {
                    Some("host") => {
                        let name = cur.string("a host name")?;
                        check_name(line_no, name, "host name", 255, false)?;
                        cur.finish()?;
                        if rules.host(&name.text).is_some() {
                            return err(
                                line_no,
                                name.col,
                                format!("host {:?} is already declared", name.text),
                            );
                        }
                        rules.hosts.push(HostRule {
                            name: name.text.clone(),
                            ..HostRule::default()
                        });
                        block = Block::Host(rules.hosts.len() - 1);
                    }
                    Some("checkin") => {
                        let name = cur.string("a check-in name")?;
                        check_name(line_no, name, "check-in name", 128, true)?;
                        cur.keyword("on")?;
                        let host = cur.string("a host name")?;
                        check_name(line_no, host, "host name", 255, false)?;
                        cur.finish()?;
                        if rules.checkin(&host.text, &name.text).is_some() {
                            return err(
                                line_no,
                                name.col,
                                format!(
                                    "check-in {:?} on {} is already declared",
                                    name.text, host.text
                                ),
                            );
                        }
                        rules.checkins.push(CheckinRule {
                            host: host.text.clone(),
                            name: name.text.clone(),
                            line: line_no,
                            // 0 until `every` is seen.
                            period: 0,
                            grace: 3600,
                            token_file: None,
                            body: Vec::new(),
                            platform: Vec::new(),
                        });
                        block = Block::Checkin(rules.checkins.len() - 1);
                    }
                    _ => {
                        return err(
                            line_no,
                            kind.col,
                            format!("expected `host` or `checkin`, found {}", kind.describe()),
                        );
                    }
                }
            }
            "policy" | "ping" | "expect" | "every" | "grace" | "with" | "if" => {
                parse_in_block(&word, &mut cur, first, &mut rules, &block, &mut seen)?;
            }
            _ => {
                return err(
                    line_no,
                    first.col,
                    format!(
                        "unknown statement {}; expected set, check, policy, ping, expect, every, grace, with or if",
                        first.describe()
                    ),
                );
            }
        }
    }
    finish_block(&rules, &block)?;

    // Tokens must be distinct, or two check-ins would share one URL; names are checked here
    // because they only collide across blocks.
    let mut files: Vec<(&PathBuf, usize)> = Vec::new();
    for c in &rules.checkins {
        if let Some(f) = &c.token_file {
            if let Some((_, first)) = files.iter().find(|(p, _)| *p == f) {
                return err(
                    c.line,
                    1,
                    format!(
                        "token file {} is already used by the check-in at line {first}",
                        f.display()
                    ),
                );
            }
            files.push((f, c.line));
        }
    }
    Ok(rules)
}

fn parse_in_block(
    word: &str,
    cur: &mut Cur,
    first: &Tok,
    rules: &mut Rules,
    block: &Block,
    seen: &mut Seen,
) -> Result<(), ParseError> {
    let line = cur.line;
    let wrong_block = |needs: &str| -> Result<(), ParseError> {
        err(
            line,
            first.col,
            match block {
                Block::None => format!("`{word}` must follow a `check {needs}` line"),
                _ => format!("`{word}` is only valid in a `check {needs}` block"),
            },
        )
    };
    match (word, block) {
        ("policy", Block::Host(i)) => {
            if std::mem::replace(&mut seen.policy, true) {
                return err(line, first.col, "`policy` given twice");
            }
            rules.hosts[*i].policy = Some(parse_policy(cur)?);
            cur.finish()
        }
        ("policy", _) => wrong_block("host"),
        ("ping", Block::Host(i)) => {
            cur.keyword("auth")?;
            let t = cur.need("`basic` or `off`")?;
            let auth = match t.word().as_deref() {
                Some("basic") => PingAuth::Basic,
                Some("off") => PingAuth::Off,
                _ => {
                    return cur.fail(
                        t.col,
                        format!("expected `basic` or `off`, found {}", t.describe()),
                    );
                }
            };
            if std::mem::replace(&mut seen.ping_auth, true) {
                return err(line, first.col, "`ping auth` given twice");
            }
            cur.finish()?;
            rules.hosts[*i].ping_auth = Some(auth);
            Ok(())
        }
        ("ping", _) => wrong_block("host"),
        ("expect", Block::Host(i)) => {
            cur.keyword("service")?;
            let name = cur.string("a service name")?;
            check_name(line, name, "service name", 256, false)?;
            cur.finish()?;
            let host = &mut rules.hosts[*i];
            if host.expect.contains(&name.text) {
                return err(
                    line,
                    name.col,
                    format!("service {:?} is already expected", name.text),
                );
            }
            host.expect.push(name.text.clone());
            Ok(())
        }
        ("expect", _) => wrong_block("host"),
        ("every", Block::Checkin(i)) => {
            if std::mem::replace(&mut seen.every, true) {
                return err(line, first.col, "`every` given twice");
            }
            let (period, col) = cur.duration("a period")?;
            if !(60..=MAX_PERIOD).contains(&period) {
                return err(
                    line,
                    col,
                    "the period must be between 1 minute and 366 days",
                );
            }
            rules.checkins[*i].period = period;
            if cur.optional_keyword("grace") {
                rules.checkins[*i].grace = parse_grace(cur)?;
            }
            cur.finish()
        }
        ("grace", Block::Checkin(i)) => {
            rules.checkins[*i].grace = parse_grace(cur)?;
            cur.finish()
        }
        ("every" | "grace", _) => wrong_block("checkin"),
        ("with", Block::Checkin(i)) => {
            cur.keyword("token")?;
            cur.keyword("file")?;
            let path = cur.quoted("a file path")?;
            cur.finish()?;
            if std::mem::replace(&mut seen.token_file, true) {
                return err(line, first.col, "`with token file` given twice");
            }
            if !path.text.starts_with('/') {
                return err(line, path.col, "the token file must be an absolute path");
            }
            rules.checkins[*i].token_file = Some(PathBuf::from(&path.text));
            Ok(())
        }
        ("with", _) => wrong_block("checkin"),
        ("if", Block::None) => wrong_block("host` or `check checkin"),
        ("if", block) => {
            let cond = cur.need("`failed`, `body` or a platform field")?;
            let cword = cond.word().unwrap_or_default();
            match (cword.as_str(), block) {
                ("failed", Block::Checkin(_)) => {
                    cur.keyword("then")?;
                    cur.keyword("alert")?;
                    cur.finish()
                }
                ("body", Block::Checkin(i)) => {
                    cur.keyword("matches")?;
                    let pat = cur.quoted("a regular expression")?;
                    cur.keyword("then")?;
                    cur.keyword("alert")?;
                    cur.finish()?;
                    let regex = Regex::new(&pat.text).map_err(|e| ParseError {
                        line,
                        col: pat.col,
                        message: format!("invalid regular expression: {e}"),
                    })?;
                    rules.checkins[*i].body.push(BodyRule {
                        regex,
                        text: format!("body matches {:?}", pat.text),
                    });
                    Ok(())
                }
                ("failed" | "body", _) => err(
                    line,
                    cond.col,
                    format!("`if {cword}` is only valid in a `check checkin` block"),
                ),
                _ => {
                    let rule = parse_platform_rule(cur, cond)?;
                    match block {
                        Block::Host(i) => rules.hosts[*i].platform.push(rule),
                        Block::Checkin(i) => rules.checkins[*i].platform.push(rule),
                        Block::None => unreachable!(),
                    }
                    Ok(())
                }
            }
        }
        _ => unreachable!("dispatched keywords"),
    }
}

fn parse_grace(cur: &mut Cur) -> Result<i64, ParseError> {
    let (grace, col) = cur.duration("a grace time")?;
    if !(0..=MAX_PERIOD).contains(&grace) {
        return err(cur.line, col, "the grace time must be at most 366 days");
    }
    Ok(grace)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
# the fleet
set policy open

check host gk4
  policy whitelist
  ping auth basic
  expect service "restic backup status"
  expect service nginx
  IF distro != "NixOS 25.11"  then alert

CHECK CHECKIN "restic backup" ON gk4   # trailing comment
  every 2 days grace 1 day
  with token file "/run/secrets/monarch/checkins/gk4-restic"
  if failed then alert
  if body matches "repo\s+locked" then alert
  if kernel matches "^6\.1\." then alert

check checkin nightly on nas
  every 90 minutes
  grace 10 minutes
"#;

    #[test]
    fn parses_the_full_grammar() {
        let r = parse(FULL).unwrap();
        assert_eq!(r.policy, Policy::Open);
        let gk4 = r.host("GK4").unwrap();
        assert_eq!(gk4.policy, Some(Policy::Whitelist));
        assert_eq!(gk4.ping_auth, Some(PingAuth::Basic));
        assert_eq!(gk4.expect, ["restic backup status", "nginx"]);
        assert_eq!(r.policy_of("gk4"), (Policy::Whitelist, "rules"));
        assert_eq!(r.policy_of("nas"), (Policy::Open, "default"));
        assert!(r.declares_service("gk4", "nginx"));
        let c = r.checkin("gk4", "restic backup").unwrap();
        assert_eq!((c.period, c.grace), (2 * 86400, 86400));
        assert_eq!(
            c.token_file.as_deref(),
            Some(std::path::Path::new(
                "/run/secrets/monarch/checkins/gk4-restic"
            ))
        );
        assert_eq!(c.body.len(), 1);
        assert!(c.body[0].regex.is_match("error: repo   locked"));
        let n = r.checkin("nas", "nightly").unwrap();
        assert_eq!((n.period, n.grace), (5400, 600));
        assert_eq!(n.token_file, None);
        // Platform rules of the host block and of its check-in blocks come together.
        let rules = r.platform_rules("gk4");
        assert_eq!(rules.len(), 2);
        assert!(rules[0].violated_by(Some("Debian")));
        assert!(!rules[0].violated_by(Some("NixOS 25.11")));
        assert!(!rules[0].violated_by(None));
        assert_eq!(rules[1].field, PlatformField::OsRelease);
        assert!(rules[1].violated_by(Some("6.1.4")));
        assert!(!rules[1].violated_by(Some("6.12.1")));
        assert_eq!(r.host_names(), ["gk4", "nas"]);
    }

    #[test]
    fn empty_and_comment_only_files_are_valid() {
        let r = parse("").unwrap();
        assert!(r.hosts.is_empty() && r.checkins.is_empty());
        assert_eq!(r.policy, Policy::Open);
        assert!(parse("# nothing\n\n   \n").is_ok());
        assert_eq!(
            parse("set policy whitelist").unwrap().policy,
            Policy::Whitelist
        );
    }

    #[test]
    fn glued_durations_and_units() {
        let r = parse("check checkin a on h\n every 30m grace 1h\n").unwrap();
        assert_eq!((r.checkins[0].period, r.checkins[0].grace), (1800, 3600));
        let r = parse("check checkin a on h\n every 1 week\n grace 0 seconds").unwrap();
        assert_eq!((r.checkins[0].period, r.checkins[0].grace), (604_800, 0));
    }

    #[test]
    fn strings_escape_quote_and_backslash_only() {
        let r = parse(
            "check checkin a on h\n every 1d\n if body matches \"say \\\"hi\\\" \\\\ \\d\" then alert",
        )
        .unwrap();
        assert_eq!(r.checkins[0].body[0].regex.as_str(), "say \"hi\" \\ \\d");
        // A `#` inside a string is not a comment.
        let r = parse("check checkin \"a # b\" on h\n every 1d").unwrap();
        assert_eq!(r.checkins[0].name, "a # b");
    }

    thread_local! {
        static MISMATCHES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn fails(text: &str, line: usize, col: usize, needle: &str) {
        let problem = match parse(text) {
            Ok(_) => Some("parsed".to_owned()),
            Err(e) if (e.line, e.col) != (line, col) => {
                Some(format!("at {}:{}: {}", e.line, e.col, e.message))
            }
            Err(e) if !e.message.contains(needle) => Some(format!("message {:?}", e.message)),
            Err(_) => None,
        };
        if let Some(p) = problem {
            MISMATCHES.with(|m| {
                m.borrow_mut().push(format!(
                    "{text:?}: expected {line}:{col} {needle:?}, got {p}"
                ))
            });
        }
    }

    #[test]
    fn errors_carry_line_and_column() {
        fails("set policy maybe", 1, 12, "unknown policy");
        fails("\n\nset colour red", 3, 5, "unknown setting");
        fails("set policy open\nset policy open", 2, 5, "twice");
        fails("frobnicate", 1, 1, "unknown statement");
        fails("\"set\" policy open", 1, 1, "cannot start with");
        fails("check", 1, 6, "expected `host` or `checkin`");
        fails("check cluster x", 1, 7, "expected `host` or `checkin`");
        fails("check checkin a", 1, 16, "expected `on`");
        fails("check checkin a at h", 1, 17, "expected `on`");
        fails("check host \"abc", 1, 12, "unterminated string");
        fails("check host a\ncheck host A", 2, 12, "already declared");
        fails(
            "check checkin a on h\n every 1d\ncheck checkin a on H\n every 1d",
            3,
            15,
            "already declared",
        );
        fails("check checkin a on h", 1, 1, "needs `every`");
        fails(
            "check checkin a on h\n every 1d\ncheck checkin b on h",
            3,
            1,
            "needs `every`",
        );
        fails(
            "check checkin a on h\n every soon",
            2,
            8,
            "expected a period",
        );
        fails(
            "check checkin a on h\n every 5 fortnights",
            2,
            10,
            "unknown unit",
        );
        fails(
            "check checkin a on h\n every 10 seconds",
            2,
            8,
            "between 1 minute",
        );
        fails(
            "check checkin a on h\n every 400 days",
            2,
            8,
            "between 1 minute",
        );
        fails("check checkin a on h\n every 1d\n every 2d", 3, 2, "twice");
        fails(
            "check checkin a on h\n every 1d grace",
            2,
            16,
            "expected a grace time",
        );
        fails(
            "check checkin a on h\n every 1d extra",
            2,
            11,
            "unexpected `extra`",
        );
        fails("policy open", 1, 1, "must follow a `check host` line");
        fails(
            "check checkin a on h\n every 1d\n policy open",
            3,
            2,
            "only valid in a `check host` block",
        );
        fails(
            "check host h\n every 1d",
            2,
            2,
            "only valid in a `check checkin` block",
        );
        fails("check host h\n expect nginx", 2, 9, "expected `service`");
        fails(
            "check host h\n expect service a\n expect service a",
            3,
            17,
            "already expected",
        );
        fails(
            "check host h\n ping auth digest",
            2,
            12,
            "expected `basic` or `off`",
        );
        fails(
            "check checkin a on h\n every 1d\n with token file secret",
            3,
            18,
            "double quotes",
        );
        fails(
            "check checkin a on h\n every 1d\n with token file \"rel/path\"",
            3,
            18,
            "absolute",
        );
        fails(
            "check checkin a on h\n every 1d\n if body matches \"(\" then alert",
            3,
            18,
            "invalid regular expression",
        );
        fails(
            "check checkin a on h\n every 1d\n if body matches \"x\" then page",
            3,
            27,
            "expected `alert`",
        );
        fails(
            "check checkin a on h\n every 1d\n if body matches \"x\" then alert now",
            3,
            33,
            "unexpected",
        );
        fails(
            "check host h\n if body matches \"x\" then alert",
            2,
            5,
            "only valid in a `check checkin`",
        );
        fails(
            "check host h\n if failed then alert",
            2,
            5,
            "only valid in a `check checkin`",
        );
        fails(
            "check host h\n if hostname matches \"x\" then alert",
            2,
            5,
            "unknown condition",
        );
        fails(
            "check host h\n if distro = \"x\" then alert",
            2,
            12,
            "expected `matches` or `!=`",
        );
        fails(
            "check host h\n if distro != x then alert",
            2,
            15,
            "double quotes",
        );
        fails("if failed then alert", 1, 1, "must follow");
        fails(
            "check host \"a/b\"\ncheck checkin \"a/b\" on h\n every 1d",
            2,
            15,
            "must not contain",
        );
        fails("check host a\"b", 1, 13, "unexpected quote");
        let problems = MISMATCHES.with(|m| m.take());
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn duplicate_token_files_are_refused() {
        let text = "check checkin a on h\n every 1d\n with token file \"/x\"\ncheck checkin b on h\n every 1d\n with token file \"/x\"\n";
        let e = parse(text).unwrap_err();
        assert_eq!(e.line, 4);
        assert!(e.message.contains("already used"), "{e}");
    }

    #[test]
    fn error_text_has_line_and_column() {
        let e = parse("set policy maybe").unwrap_err();
        assert!(e.to_string().starts_with("1:12: "), "{e}");
    }
}

//! Performance data in program check output, in the Nagios plugin format:
//!
//! ```text
//! 1 running, 0 waiting | running=1 waiting=0 kv=72%;90;95;0;100 'gen rate'=18tok/s
//! ```
//!
//! Everything after the first `|` on the first line is a space-separated list
//! of `label=value[unit][;warn[;crit[;min[;max]]]]`. A label containing spaces
//! is quoted with single quotes (`''` is a literal quote). Unlike Nagios, any
//! unit made of letters, `%` and `/` is accepted (`tok/s`, `req`). Entries
//! that do not parse are skipped.

/// Most entries kept per check, so that a misbehaving script cannot create
/// an unbounded number of series.
pub const MAX_ENTRIES: usize = 24;
/// Longest label kept, in characters.
pub const MAX_LABEL: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct Perf {
    pub label: String,
    pub value: f64,
    pub unit: String,
    pub warn: Option<f64>,
    pub crit: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl Perf {
    /// Name of the time series this entry is stored as.
    pub fn metric(&self) -> String {
        format!("perf:{}", self.label)
    }
}

/// Parse the performance data of a program's output.
pub fn parse(output: &str) -> Vec<Perf> {
    let first_line = output.lines().next().unwrap_or("");
    let Some((_, data)) = first_line.split_once('|') else {
        return Vec::new();
    };
    let mut out: Vec<Perf> = Vec::new();
    for token in tokens(data) {
        if out.len() == MAX_ENTRIES {
            break;
        }
        if let Some(p) = entry(&token)
            && !out.iter().any(|o| o.label == p.label)
        {
            out.push(p);
        }
    }
    out
}

/// Split on whitespace, keeping single-quoted labels (with spaces) intact.
fn tokens(data: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = data.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if quoted && chars.peek() == Some(&'\'') => {
                chars.next();
                cur.push('\'');
            }
            '\'' => {
                quoted = !quoted;
                cur.push(c);
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn entry(token: &str) -> Option<Perf> {
    let (label, rest) = token.rsplit_once('=')?;
    let label = label
        .strip_prefix('\'')
        .and_then(|l| l.strip_suffix('\''))
        .unwrap_or(label)
        .trim();
    if label.is_empty() || label.chars().count() > MAX_LABEL || label.chars().any(char::is_control)
    {
        return None;
    }
    let mut fields = rest.split(';');
    let (value, unit) = value_and_unit(fields.next()?)?;
    let mut threshold = || {
        fields
            .next()
            .and_then(|f| f.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    let (warn, crit, min, max) = (threshold(), threshold(), threshold(), threshold());
    Some(Perf {
        label: label.to_owned(),
        value,
        unit,
        warn,
        crit,
        min,
        max,
    })
}

fn value_and_unit(s: &str) -> Option<(f64, String)> {
    let split = s
        .find(|c: char| c.is_ascii_alphabetic() || c == '%' || c == '/')
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let value = num.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
    if unit.len() > 16
        || !unit
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == '%' || c == '/')
    {
        return None;
    }
    Some((value, unit.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(p: &[Perf]) -> Vec<&str> {
        p.iter().map(|p| p.label.as_str()).collect()
    }

    #[test]
    fn no_perfdata() {
        assert!(parse("all good").is_empty());
        assert!(parse("").is_empty());
        assert!(parse("a | b").is_empty());
    }

    #[test]
    fn values_units_and_thresholds() {
        let p = parse("1 running | running=1 kv=72.5%;90;95;0;100 gen=18tok/s time=0.25s");
        assert_eq!(labels(&p), ["running", "kv", "gen", "time"]);
        assert_eq!(p[0].value, 1.0);
        assert_eq!(p[0].unit, "");
        assert_eq!(p[1].value, 72.5);
        assert_eq!(p[1].unit, "%");
        assert_eq!(
            (p[1].warn, p[1].crit, p[1].min, p[1].max),
            (Some(90.0), Some(95.0), Some(0.0), Some(100.0))
        );
        assert_eq!(p[2].unit, "tok/s");
        assert_eq!(p[3].unit, "s");
        assert_eq!(p[0].metric(), "perf:running");
    }

    #[test]
    fn quoted_labels_and_empty_thresholds() {
        let p = parse("x | 'gen rate'=3;;5 'it''s'=1");
        assert_eq!(labels(&p), ["gen rate", "it's"]);
        assert_eq!((p[0].warn, p[0].crit), (None, Some(5.0)));
    }

    #[test]
    fn only_first_line_and_bad_entries_skipped() {
        let p = parse("ok | a=1 b=x c=2junk! =3 d=nan e=4\nmore | f=5");
        assert_eq!(labels(&p), ["a", "e"]);
    }

    #[test]
    fn duplicates_and_limit() {
        let many: String = (0..40).map(|i| format!(" m{i}={i}")).collect();
        let p = parse(&format!("x |{many} m0=99"));
        assert_eq!(p.len(), MAX_ENTRIES);
        assert_eq!(p[0].value, 0.0);
    }
}

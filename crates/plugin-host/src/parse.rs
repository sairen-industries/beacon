//! Prometheus text format 0.0.4, parsed into samples by metric name.
//!
//! Rationale: every exporter the host plugin reads (node_exporter,
//! windows_exporter, nginx's, an app's own `/metrics`) serves this format
//! when asked for `text/plain;version=0.0.4`, and the plugin needs only
//! each sample's name, labels and value. The format is a few lines of
//! grammar, so it is parsed here by hand rather than through a new
//! dependency (spec ruling B1).
//!
//! What 0.0.4 allows, and this accepts:
//! - `name{label="value",…} value [timestamp]`, with blanks or tabs
//!   between the parts and around `=` and `,` inside the braces, a
//!   trailing comma before `}`, and empty braces;
//! - label escapes `\\`, `\"` and `\n`;
//! - any value Rust reads as an `f64`, including `NaN`, `+Inf` and `-Inf`;
//! - an optional integer timestamp in milliseconds, which is ignored: the
//!   host metrics time their readings by BEACON's own clock;
//! - blank lines, `# HELP`, `# TYPE` and any other `#` comment.
//!
//! A line that breaks the grammar (an unclosed brace, a missing or
//! non-numeric value, an unknown escape, a repeated label, anything after
//! the timestamp) is skipped and counted in [`Families::skipped`], so one
//! odd series never costs the rest of the scrape. The scraper logs the
//! count at debug, which is where an operator finds why a series a check
//! wanted is missing. Parsing never fails; the
//! scraper decides that a body with no samples at all is not Prometheus
//! text.
//!
//! Not supported: the quoted (UTF-8) metric and label name syntax, since
//! asking for version 0.0.4 makes exporters send underscore names;
//! OpenMetrics extras such as exemplars and `# EOF`; the protobuf format.
//! `HELP` and `TYPE` metadata are not kept: the metrics know which
//! families they read.

use std::collections::BTreeMap;

/// One sample: its labels and its value.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub labels: BTreeMap<String, String>,
    pub value: f64,
}

/// Every parsed sample by metric name, plus how many lines could not be parsed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Families {
    families: BTreeMap<String, Vec<Sample>>,
    pub skipped: usize,
}

impl Families {
    /// Parse text format 0.0.4 (spec §3). Never fails: bad lines are counted.
    pub fn parse(body: &str) -> Families {
        let mut out = Families::default();
        // `lines` also strips a `\r` before each `\n`.
        for line in body.lines() {
            let line = line.trim_start_matches([' ', '\t']);
            if line.trim_end_matches([' ', '\t']).is_empty() || line.starts_with('#') {
                continue;
            }
            match sample_line(line) {
                Some((name, sample)) => out.families.entry(name).or_default().push(sample),
                None => out.skipped += 1,
            }
        }
        out
    }

    /// The samples of `name`; empty when absent.
    pub fn get(&self, name: &str) -> &[Sample] {
        self.families.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn has(&self, name: &str) -> bool {
        self.families.contains_key(name)
    }

    /// True when any family name starts with `prefix` (platform detection).
    pub fn has_prefix(&self, prefix: &str) -> bool {
        self.families
            .range::<str, _>((
                std::ops::Bound::Included(prefix),
                std::ops::Bound::Unbounded,
            ))
            .next()
            .is_some_and(|(name, _)| name.starts_with(prefix))
    }

    /// Total samples across all families.
    pub fn sample_count(&self) -> usize {
        self.families.values().map(Vec::len).sum()
    }
}

/// One sample line, or None when it breaks the grammar.
fn sample_line(line: &str) -> Option<(String, Sample)> {
    let mut c = Cursor { rest: line };
    let name = c.name(is_metric_name_start, is_metric_name_char)?;
    c.skip_blank();
    let mut labels = BTreeMap::new();
    if c.eat('{') {
        loop {
            c.skip_blank();
            if c.eat('}') {
                break;
            }
            let key = c.name(is_label_name_start, is_label_name_char)?;
            c.skip_blank();
            if !c.eat('=') {
                return None;
            }
            c.skip_blank();
            let value = c.quoted()?;
            if labels.insert(key.to_string(), value).is_some() {
                return None;
            }
            c.skip_blank();
            if c.eat(',') {
                continue;
            }
            if c.eat('}') {
                break;
            }
            return None;
        }
        c.skip_blank();
    }
    let value: f64 = c.token().parse().ok()?;
    c.skip_blank();
    if !c.rest.is_empty() {
        let _timestamp: i64 = c.token().parse().ok()?;
        c.skip_blank();
        if !c.rest.is_empty() {
            return None;
        }
    }
    Some((name.to_string(), Sample { labels, value }))
}

fn is_metric_name_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == ':'
}

fn is_metric_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == ':'
}

fn is_label_name_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_label_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// The unread rest of one line.
struct Cursor<'a> {
    rest: &'a str,
}

impl<'a> Cursor<'a> {
    fn skip_blank(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t']);
    }

    /// Consume `ch` when it comes next.
    fn eat(&mut self, ch: char) -> bool {
        match self.rest.strip_prefix(ch) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// A name whose first character passes `start` and the rest `more`.
    fn name(&mut self, start: fn(char) -> bool, more: fn(char) -> bool) -> Option<&'a str> {
        if !self.rest.starts_with(start) {
            return None;
        }
        let end = self
            .rest
            .char_indices()
            .skip(1)
            .find(|&(_, ch)| !more(ch))
            .map_or(self.rest.len(), |(i, _)| i);
        let (name, rest) = self.rest.split_at(end);
        self.rest = rest;
        Some(name)
    }

    /// Everything up to the next blank (possibly nothing).
    fn token(&mut self) -> &'a str {
        let end = self.rest.find([' ', '\t']).unwrap_or(self.rest.len());
        let (token, rest) = self.rest.split_at(end);
        self.rest = rest;
        token
    }

    /// A double-quoted label value with its escapes resolved.
    fn quoted(&mut self) -> Option<String> {
        if !self.eat('"') {
            return None;
        }
        let mut out = String::new();
        let mut chars = self.rest.char_indices();
        while let Some((i, ch)) = chars.next() {
            match ch {
                '"' => {
                    self.rest = &self.rest[i + 1..];
                    return Some(out);
                }
                '\\' => match chars.next()?.1 {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    _ => return None,
                },
                ch => out.push(ch),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_plain_sample() {
        let f = Families::parse("node_load1 0.42\n");
        assert_eq!(f.skipped, 0);
        assert_eq!(
            f.get("node_load1"),
            &[Sample {
                labels: BTreeMap::new(),
                value: 0.42
            }]
        );
        assert!(f.has("node_load1"));
        assert_eq!(f.sample_count(), 1);
    }

    #[test]
    fn labels_with_escapes_and_a_trailing_comma() {
        let body = concat!(
            r#"odd{path="C:\\Temp",quote="say \"hi\"",text="two\nlines",} 7"#,
            "\n",
            r#"spaced{ a = "1" , b="2" } 8"#,
            "\n",
        );
        let f = Families::parse(body);
        assert_eq!(f.skipped, 0);
        assert_eq!(
            f.get("odd"),
            &[Sample {
                labels: labels(&[
                    ("path", r"C:\Temp"),
                    ("quote", r#"say "hi""#),
                    ("text", "two\nlines"),
                ]),
                value: 7.0
            }]
        );
        assert_eq!(
            f.get("spaced"),
            &[Sample {
                labels: labels(&[("a", "1"), ("b", "2")]),
                value: 8.0
            }]
        );
    }

    #[test]
    fn special_values() {
        let f = Families::parse("a NaN\nb +Inf\nc -Inf\nd 1.5e+09\ne -0.25\n");
        assert_eq!(f.skipped, 0);
        assert!(f.get("a")[0].value.is_nan());
        assert_eq!(f.get("b")[0].value, f64::INFINITY);
        assert_eq!(f.get("c")[0].value, f64::NEG_INFINITY);
        assert_eq!(f.get("d")[0].value, 1.5e9);
        assert_eq!(f.get("e")[0].value, -0.25);
    }

    #[test]
    fn a_timestamp_is_accepted_and_ignored() {
        let f =
            Families::parse("http_requests_total{code=\"200\"} 1027 1395066363000\nneg 3 -1000\n");
        assert_eq!(f.skipped, 0);
        assert_eq!(f.get("http_requests_total")[0].value, 1027.0);
        assert_eq!(f.get("neg")[0].value, 3.0);
    }

    #[test]
    fn help_type_and_comments_are_not_samples() {
        let body = "\
# HELP node_load1 1m load average.
# TYPE node_load1 gauge
# just a comment
   # an indented comment
#

node_load1 0.5
";
        let f = Families::parse(body);
        assert_eq!(f.skipped, 0);
        assert_eq!(f.sample_count(), 1);
        assert_eq!(f.get("node_load1")[0].value, 0.5);
    }

    #[test]
    fn a_malformed_line_is_skipped_and_counted() {
        let body = "\
unclosed{mode=\"idle\" 1
missing_value{mode=\"idle\"}
bad_value abc
good 2
";
        let f = Families::parse(body);
        assert_eq!(f.skipped, 3);
        assert_eq!(f.sample_count(), 1);
        assert_eq!(f.get("good")[0].value, 2.0);
        assert!(!f.has("unclosed"));
        assert!(!f.has("missing_value"));
        assert!(!f.has("bad_value"));
    }

    #[test]
    fn get_of_an_absent_family_is_empty() {
        let f = Families::parse("present 1\n");
        assert!(f.has("present"));
        assert!(f.get("absent").is_empty());
        assert!(!f.has("absent"));
        assert!(f.has_prefix("pre"));
        assert!(!f.has_prefix("abs"));
    }
}

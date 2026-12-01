//! Parsing protocol adapted from dotenv 17.4.2 (BSD-2-Clause); see notices.
use super::EnvironmentError;
use regex::Regex;
use std::sync::OnceLock;
fn space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}
pub(super) fn parse(
    source: &str,
    max_entries: usize,
) -> Result<Vec<(String, String)>, EnvironmentError> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    let regex = LINE.get_or_init(|| {
        let pattern = r#"(?m)^\s*(?:export\s+)?([A-Za-z0-9_.-]+)(?:\s*=\s*?|:\s+?)(\s*'(?:\\'|[^'])*'|\s*"(?:\\"|[^"])*"|\s*`(?:\\`|[^`])*`|[^#\r\n]+)?\s*(?:#.*)?$"#;
        let whitespace = r"[\t\n\v\f\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}]";
        Regex::new(&pattern.replace(r"\s", whitespace)).expect("fixed dotenv grammar")
    });
    let source = source.replace("\r\n", "\n").replace('\r', "\n");
    let mut count = 0;
    regex
        .captures_iter(&source)
        .map(|capture| {
            let key = capture[1].to_owned();
            let raw = capture
                .get(2)
                .map_or("", |m| m.as_str())
                .trim_matches(space);
            let first = raw.as_bytes().first().copied();
            let quoted = raw.len() >= 2
                && matches!(first, Some(b'\'' | b'"' | b'`'))
                && raw.as_bytes().last().copied() == first;
            let mut value = if quoted {
                raw[1..raw.len() - 1].to_owned()
            } else {
                raw.to_owned()
            };
            if first == Some(b'"') {
                value = value.replace(r"\n", "\n").replace(r"\r", "\r");
            }
            count += 1;
            if count > max_entries {
                Err(EnvironmentError::EntryLimit)
            } else {
                Ok((key, value))
            }
        })
        .collect()
}

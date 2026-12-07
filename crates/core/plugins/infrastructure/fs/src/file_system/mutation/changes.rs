//! Match text on an LF view while retaining untouched storage bytes.
use fs_contracts::{FsEditRequest, FsError, FsErrorCode, FsPatchHunk};

pub(super) fn lf(raw: &str) -> String {
    raw.replace("\r\n", "\n")
}

/// Reuse the already allocated write buffer to build its receipt after commit.
pub(super) fn lf_owned(text: String) -> String {
    if !text.contains("\r\n") {
        return text;
    }
    let mut bytes = text.into_bytes();
    let mut destination = 0;
    for source in 0..bytes.len() {
        if bytes[source] == b'\r' && bytes.get(source + 1) == Some(&b'\n') {
            continue;
        }
        bytes[destination] = bytes[source];
        destination += 1;
    }
    bytes.truncate(destination);
    String::from_utf8(bytes).expect("removing ASCII carriage returns preserves UTF-8")
}

fn too_large() -> FsError {
    FsError::new(
        FsErrorCode::TooLarge,
        "changed text exceeds the configured limit",
    )
}

fn append(out: &mut String, value: &str, limit: usize) -> Result<(), FsError> {
    if value.len() > limit.saturating_sub(out.len()) {
        return Err(too_large());
    }
    out.try_reserve(value.len()).map_err(|_| too_large())?;
    out.push_str(value);
    Ok(())
}

/// Literal matches arrive in increasing byte order, so line-ending discovery only scans forward.
struct Newlines<'a> {
    positions: std::iter::Peekable<std::str::MatchIndices<'a, char>>,
    previous: Option<usize>,
}

impl<'a> Newlines<'a> {
    fn new(raw: &'a str) -> Self {
        Self {
            positions: raw.match_indices('\n').peekable(),
            previous: None,
        }
    }

    fn style(&mut self, raw: &str, position: usize) -> &'static str {
        while self
            .positions
            .peek()
            .is_some_and(|(next, _)| *next < position)
        {
            self.previous = self.positions.next().map(|(i, _)| i);
        }
        let nearest = self.positions.peek().map(|(i, _)| *i).or(self.previous);
        if nearest.is_some_and(|i| i > 0 && raw.as_bytes()[i - 1] == b'\r') {
            "\r\n"
        } else {
            "\n"
        }
    }
}

/// Consume a span in the normalized view and return its end in the raw string.
fn advance(raw: &[u8], mut pos: usize, normalized_bytes: usize) -> usize {
    for _ in 0..normalized_bytes {
        if raw[pos..].starts_with(b"\r\n") {
            pos += 1;
        }
        pos += 1;
    }
    pos
}

/// Byte length of a shared prefix (or a suffix when both iterators are reversed).
fn common_bytes(a: impl Iterator<Item = char>, b: impl Iterator<Item = char>) -> usize {
    a.zip(b)
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum()
}

pub(super) fn edit(
    raw: &str,
    request: &FsEditRequest,
    limit: usize,
) -> Result<(String, usize), FsError> {
    let content = lf(raw);
    let old = lf(&request.old_string);
    if old.is_empty() {
        return Err(FsError::new(FsErrorCode::EditNotFound, "empty search text"));
    }
    let count = content.matches(&old).count();
    if count == 0 {
        return Err(FsError::new(
            FsErrorCode::EditNotFound,
            "search text was not found",
        ));
    }
    if !request.replace_all && count != 1 {
        return Err(FsError::new(
            FsErrorCode::AmbiguousEdit,
            "search text matches multiple locations",
        ));
    }
    let replacement = lf(&request.new_string);
    // Shared context can contain mixed line endings. Copy it from storage verbatim.
    let prefix = common_bytes(old.chars(), replacement.chars());
    let suffix = common_bytes(
        old[prefix..].chars().rev(),
        replacement[prefix..].chars().rev(),
    );
    let inserted = &replacement[prefix..replacement.len() - suffix];
    let removed = old.len() - prefix - suffix;
    let mut breaks = inserted.contains('\n').then(|| Newlines::new(raw));
    let mut out = String::new();
    let mut cursor = 0;
    let mut raw_cursor = 0;
    for (pos, _) in content.match_indices(&old) {
        let pos = pos + prefix;
        let start = advance(raw.as_bytes(), raw_cursor, pos - cursor);
        append(&mut out, &raw[raw_cursor..start], limit)?;
        if breaks
            .as_mut()
            .is_some_and(|b| b.style(raw, start) == "\r\n")
        {
            let mut fragments = inserted.split('\n');
            append(&mut out, fragments.next().unwrap_or_default(), limit)?;
            for fragment in fragments {
                append(&mut out, "\r\n", limit)?;
                append(&mut out, fragment, limit)?;
            }
        } else {
            append(&mut out, inserted, limit)?;
        }
        raw_cursor = advance(raw.as_bytes(), start, removed);
        cursor = pos + removed;
    }
    append(&mut out, &raw[raw_cursor..], limit)?;
    Ok((out, count))
}

#[derive(Clone, Copy)]
struct Line<'a> {
    text: &'a str,
    ending: &'static str,
}

fn lines(raw: &str) -> Vec<Line<'_>> {
    raw.split_inclusive('\n')
        .map(|s| {
            if let Some(text) = s.strip_suffix("\r\n") {
                Line {
                    text,
                    ending: "\r\n",
                }
            } else if let Some(text) = s.strip_suffix('\n') {
                Line { text, ending: "\n" }
            } else {
                Line {
                    text: s,
                    ending: "",
                }
            }
        })
        .collect()
}

fn punctuation(c: char) -> char {
    match c {
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{2018}'..='\u{201b}' => '\'',
        '\u{201c}'..='\u{201f}' => '"',
        '\u{00a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        other => other,
    }
}

fn line_matches(actual: &str, expected: &str, pass: u8) -> bool {
    match pass {
        0 => actual == expected,
        1 => actual.trim_end() == expected.trim_end(),
        2 => actual.trim() == expected.trim(),
        _ => actual
            .trim()
            .chars()
            .map(punctuation)
            .eq(expected.trim().chars().map(punctuation)),
    }
}

fn seek(lines: &[Line<'_>], pattern: &[String], start: usize, eof: bool) -> Option<usize> {
    if pattern.is_empty() {
        return Some(start);
    }
    let last = lines.len().checked_sub(pattern.len())?;
    let first = if eof { last } else { start };
    for pass in 0..4 {
        if let Some(index) = (first..=last).find(|&i| {
            lines[i..i + pattern.len()]
                .iter()
                .zip(pattern)
                .all(|(a, b)| line_matches(a.text, b, pass))
        }) {
            return Some(index);
        }
    }
    None
}

fn mismatch(line: usize, stage: &str) -> FsError {
    FsError::new(
        FsErrorCode::PatchMismatch,
        format!("patch hunk at line {line}: {stage}"),
    )
}

struct Replacement<'a> {
    start: usize,
    old_lines: &'a [String],
    new_lines: &'a [String],
}

/// Keep the endings of context lines even when insertions shift their positions.
/// A changed line inherits the ending of the line it replaces. Extra inserted
/// lines use the nearest available ending.
fn replacement_lines<'a>(
    original: &[Line<'_>],
    old: &[String],
    new: &'a [String],
    nearby: &'static str,
) -> Vec<Line<'a>> {
    use std::collections::HashMap;

    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let prefix = old[..old.len() - suffix]
        .iter()
        .zip(new)
        .take_while(|(a, b)| a == b)
        .count();
    let mut positions = HashMap::<&str, Vec<usize>>::new();
    for (i, text) in old.iter().enumerate().take(old.len() - suffix).skip(prefix) {
        positions.entry(text).or_default().push(i);
    }
    let mut next_old = 0;
    let mut unmatched = 0;
    let mut last_ending = nearby;
    new.iter()
        .enumerate()
        .map(|(i, text)| {
            let matched = if i < prefix {
                Some(i)
            } else if i >= new.len() - suffix {
                Some(old.len() - (new.len() - i))
            } else {
                positions.get(text.as_str()).and_then(|indices| {
                    indices
                        .get(indices.partition_point(|&index| index < next_old))
                        .copied()
                })
            };
            let old_index = match matched {
                Some(index) => {
                    next_old = index + 1;
                    unmatched = 0;
                    index
                }
                None => {
                    let index = next_old + unmatched;
                    unmatched += 1;
                    index
                }
            };
            if let Some(line) = original.get(old_index).filter(|l| !l.ending.is_empty()) {
                last_ending = line.ending;
            }
            Line {
                text,
                ending: last_ending,
            }
        })
        .collect()
}

pub(super) fn patch(raw: &str, hunks: &[FsPatchHunk], limit: usize) -> Result<String, FsError> {
    let mut lines = lines(raw);
    let mut cursor = 0;
    let mut edits = Vec::new();
    for hunk in hunks {
        if hunk
            .old_lines
            .iter()
            .chain(&hunk.new_lines)
            .any(|s| s.contains(['\n', '\0']))
        {
            return Err(mismatch(hunk.line_number, "invalid hunk line"));
        }
        if let Some(anchor) = &hunk.context {
            cursor = seek(&lines, std::slice::from_ref(anchor), cursor, false)
                .ok_or_else(|| mismatch(hunk.line_number, "context not found"))?
                + 1;
        }
        let mut old = hunk.old_lines.as_slice();
        let mut new_lines = hunk.new_lines.as_slice();
        let pos = if old.is_empty() {
            lines.len() - usize::from(lines.last().is_some_and(|line| line.text.is_empty()))
        } else {
            let mut found = seek(&lines, old, cursor, hunk.is_end_of_file);
            if found.is_none() && old.last().is_some_and(String::is_empty) {
                old = &old[..old.len() - 1];
                if new_lines.last().is_some_and(String::is_empty) {
                    new_lines = &new_lines[..new_lines.len() - 1];
                }
                found = seek(&lines, old, cursor, hunk.is_end_of_file);
            }
            let found = found.ok_or_else(|| mismatch(hunk.line_number, "old lines not found"))?;
            cursor = found + old.len();
            found
        };
        edits.push(Replacement {
            start: pos,
            old_lines: old,
            new_lines,
        });
    }
    edits.sort_by_key(|e| e.start);
    for e in edits.into_iter().rev() {
        let index = e.start.min(lines.len());
        let end = (index + e.old_lines.len()).min(lines.len());
        let ending = lines
            .get(index)
            .map(|l| l.ending)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                lines[..index]
                    .last()
                    .map(|l| l.ending)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("\n");
        if e.new_lines.len() > limit.saturating_add(1) {
            return Err(too_large());
        }
        let replacement = replacement_lines(&lines[index..end], e.old_lines, e.new_lines, ending);
        lines.splice(index..end, replacement);
    }
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        append(&mut out, line.text, limit)?;
        if index + 1 < lines.len() || !line.text.is_empty() {
            let ending = if line.ending.is_empty() {
                lines
                    .get(index.wrapping_sub(1))
                    .map(|l| l.ending)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("\n")
            } else {
                line.ending
            };
            append(&mut out, ending, limit)?;
        }
    }
    Ok(out)
}

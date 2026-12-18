//! A private, bounded projection. Only these values can become observation I/O.
//! Never serialize the event, transport headers or hidden model reasoning.
use crate::trace::{Details, Operation, Outcome, Run};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
};

pub(crate) const LIMIT: usize = 128 * 1024;
const BUDGET: usize = 16 * 1024 * 1024;
static HELD: AtomicUsize = AtomicUsize::new(0);

struct Text(String);
impl Drop for Text {
    fn drop(&mut self) {
        HELD.fetch_sub(self.0.len(), Ordering::Relaxed);
    }
}

#[derive(Clone, Default)]
pub(crate) struct Body {
    data: Option<Arc<Text>>,
    pub truncated: bool,
}

impl Body {
    pub fn get(&self) -> Option<&str> {
        self.data.as_ref().map(|v| v.0.as_str())
    }
    fn hold(mut value: String, mut truncated: bool) -> Self {
        if value.len() > LIMIT {
            value.truncate(value.floor_char_boundary(LIMIT));
            truncated = true;
        }
        value.shrink_to_fit();
        let n = value.len();
        if HELD
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                (old + n <= BUDGET).then_some(old + n)
            })
            .is_err()
        {
            return Self {
                data: None,
                truncated: true,
            };
        }
        Self {
            data: Some(Arc::new(Text(value))),
            truncated,
        }
    }
    pub fn raw(s: &str) -> Self {
        let end = s.floor_char_boundary(s.len().min(LIMIT));
        Self::hold(s[..end].to_owned(), s.len() > end)
    }
    pub fn json(value: &Value) -> Self {
        // Bound serialization even for arbitrarily large structured results.
        struct Limited(Vec<u8>);
        impl std::io::Write for Limited {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if buf.len() + self.0.len() > LIMIT {
                    return Err(std::io::ErrorKind::FileTooLarge.into());
                }
                self.0.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut writer = Limited(Vec::new());
        if serde_json::to_writer(&mut writer, value).is_err() {
            return Self {
                data: None,
                truncated: true,
            };
        }
        Self::hold(String::from_utf8(writer.0).expect("JSON is UTF-8"), false)
    }
    // Only run on the asynchronous projection worker after correlating the event.
    pub fn render(&self, json: bool) -> Option<String> {
        let raw = self.get()?;
        if json {
            let mut value: Value = serde_json::from_str(raw).ok()?;
            scrub_value(&mut value);
            Some(value.to_string())
        } else {
            // A tool may return a serialized object as ordinary result text.
            // Preserve the original formatting if no secret was found.
            if raw.trim_start().starts_with(['{', '['])
                && let Ok(mut object) = serde_json::from_str::<Value>(raw)
            {
                let original = object.clone();
                scrub_value(&mut object);
                if object != original {
                    return Some(object.to_string());
                }
            }
            Some(scrub(raw))
        }
    }
}

static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:proxy[-_]?authorization|authorization|cookie|set-cookie|x-api-key|api[-_]?key|(?:access|refresh|id|auth|session)[-_]?token|token|password|passwd|secret|client[-_]?secret|private[-_]?key)$").unwrap()
});
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)(?:\b(?:bearer|basic)\s+[a-z0-9._~+/=-]{8,}|\b(?:sk-(?:lf-|proj-)?|ghp_|github_pat_)[a-z0-9_-]{12,}|(?:api[-_]?key|authorization|password|passwd|token|secret)["']?\s*[:=]\s*["']?(?:(?:bearer|basic)\s+)?[^"'\s,;}]+|(?s:-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)))"#).unwrap()
});
fn scrub(s: &str) -> String {
    CREDENTIAL.replace_all(s, "[REDACTED]").into_owned()
}
fn scrub_value(v: &mut Value) {
    match v {
        Value::Object(fields) => {
            for (k, item) in fields {
                if SENSITIVE.is_match(k) {
                    *item = Value::String("[REDACTED]".into());
                } else {
                    scrub_value(item);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(scrub_value),
        Value::String(s) => *s = scrub(s),
        _ => {}
    }
}

pub(crate) enum Notice {
    Submission {
        session: String,
        id: String,
    },
    User {
        session: String,
        id: String,
        text: Body,
        prompt: bool,
    },
    Turn(Run, String),
    Block {
        run: Run,
        op: Operation,
        index: u32,
        text: Body,
    },
    Tool {
        run: Run,
        op: Operation,
        outcome: Outcome,
        details: Details,
        input: Body,
        output: Option<Body>,
    },
    StartTool {
        run: Run,
        op: Operation,
        name: Option<String>,
        input: Body,
    },
    Running {
        session: String,
        call: String,
        name: Option<String>,
        invocation: tool_execution_contracts::ToolInvocationReference,
        input: Body,
    },
    Returned {
        session: String,
        call: String,
        outcome: Outcome,
        details: Details,
        input: Body,
        output: Option<Body>,
        invocation: tool_execution_contracts::ToolInvocationReference,
    },
}

#[derive(Default)]
pub(crate) struct Blocks {
    parts: BTreeMap<u32, Body>,
    bytes: usize,
    incomplete: bool,
}

impl Blocks {
    pub fn insert(&mut self, index: u32, text: Body) {
        if let Some(old) = self.parts.get(&index) {
            self.incomplete |= old.get() != text.get() || text.truncated;
            return;
        }
        if self.parts.len() >= 1024 || self.bytes >= LIMIT {
            self.incomplete = true;
            return;
        }
        self.bytes += text.get().map_or(0, str::len);
        self.incomplete |= text.truncated;
        self.parts.insert(index, text);
    }
    pub fn finish(self) -> Option<Body> {
        if self.parts.is_empty() && !self.incomplete {
            return None;
        }
        let mut data = String::new();
        for v in self.parts.values() {
            if let Some(s) = v.get() {
                data.push_str(s);
            }
        }
        let incomplete = self.incomplete;
        drop(self);
        Some(Body::hold(data, incomplete))
    }
}

#[cfg(test)]
#[path = "../tests/unit/content.rs"]
mod tests;

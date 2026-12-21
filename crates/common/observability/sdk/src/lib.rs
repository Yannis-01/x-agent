//! W3C propagation and operation observation shared by agent applications.
#[cfg(feature = "runtime")]
mod runtime;
#[cfg(feature = "runtime")]
pub use runtime::*;

/// Propagation headers shared by transport adapters until core-wire exports them.
pub mod headers {
    pub const TRACEPARENT: &str = "traceparent";
    pub const TRACESTATE: &str = "tracestate";
    pub const JOURNEY_ID: &str = "x-codeagent-journey-id";
    pub const SSE_TRACE_CONTEXT: &str = "x-codeagent-trace-context";
    pub const SSE_TRACE_CONTEXT_V1: &str = "1";
}

pub fn new_trace_id() -> String {
    format!("{:032x}", rand::random_range(1..=u128::MAX))
}

pub fn new_span_id() -> String {
    format!("{:016x}", rand::random_range(1..=u64::MAX))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceParent {
    trace_id: String,
    span_id: String,
    flags: u8,
    tracestate: Option<String>,
}

impl TraceParent {
    pub fn root() -> Self {
        Self {
            trace_id: new_trace_id(),
            span_id: new_span_id(),
            flags: 1,
            tracestate: None,
        }
    }

    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }
    pub fn span_id(&self) -> &str {
        &self.span_id
    }

    pub fn sampled(&self) -> bool {
        self.flags & 1 != 0
    }

    pub fn tracestate(&self) -> Option<&str> {
        self.tracestate.as_deref()
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::parse_with_tracestate(value, None)
    }

    /// Extract one trusted parent and its ordered state. Invalid state is discarded independently.
    /// The transport must reject duplicate parent fields and decide whether the source is trusted.
    pub fn parse_with_tracestate(value: &str, tracestate: Option<&str>) -> Option<Self> {
        let value = value.trim_matches([' ', '\t']);
        let prefix = value.get(..55)?;
        let mut parts = prefix.split('-');
        let (version, trace, span, flags) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some()
            || ![(version, 2), (trace, 32), (span, 16), (flags, 2)]
                .into_iter()
                .all(|(s, len)| is_hex(s, len))
            || version == "ff"
            || (value.len() > 55
                && (version == "00" || value.as_bytes()[55] != b'-' || value.contains(',')))
            || trace.bytes().all(|b| b == b'0')
            || span.bytes().all(|b| b == b'0')
        {
            return None;
        }
        Some(Self {
            trace_id: trace.to_owned(),
            span_id: span.to_owned(),
            flags: u8::from_str_radix(flags, 16).ok()?,
            tracestate: tracestate.and_then(parse_tracestate),
        })
    }
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn parse_tracestate(value: &str) -> Option<String> {
    if value.len() > 512 {
        return None;
    }
    let mut members = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (index, member) in value.split(',').enumerate() {
        if index >= 32 {
            return None;
        }
        let member = member.trim_matches([' ', '\t']);
        if member.is_empty() {
            continue;
        }
        let (key, value) = member.split_once('=')?;
        if !valid_state_key(key)
            || value.is_empty()
            || value.len() > 256
            || !value.bytes().all(|b| matches!(b, 0x20..=0x7e) && b != b'=')
            || !seen.insert(key)
        {
            return None;
        }
        members.push(member);
    }
    (!members.is_empty()).then(|| members.join(","))
}

fn valid_state_key(key: &str) -> bool {
    fn part(value: &str, max: usize, digit_first: bool) -> bool {
        let mut chars = value.bytes();
        value.len() <= max
            && chars.next().is_some_and(|first| {
                first.is_ascii_lowercase() || (digit_first && first.is_ascii_digit())
            })
            && chars.all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'_' | b'-' | b'*' | b'/')
            })
    }
    match key.split_once('@') {
        Some((tenant, system)) => part(tenant, 241, true) && part(system, 14, false),
        None => part(key, 256, false),
    }
}

impl std::fmt::Display for TraceParent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "00-{}-{}-{:02x}",
            self.trace_id, self.span_id, self.flags
        )
    }
}

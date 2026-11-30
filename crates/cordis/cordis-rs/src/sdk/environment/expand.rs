//! Bounded, explicit-input counterpart of dotenv-expand 13's progressive rules.
use super::{Environment, EnvironmentError, EnvironmentLimits};
use std::collections::{BTreeMap, BTreeSet};
pub(super) struct Budget {
    steps: usize,
    bytes: usize,
}
impl Budget {
    pub(super) fn new(limits: EnvironmentLimits) -> Self {
        Self {
            steps: limits.max_expansions,
            bytes: limits.max_work_bytes,
        }
    }
    fn charge(&mut self, bytes: usize) -> Result<(), EnvironmentError> {
        self.steps = self
            .steps
            .checked_sub(1)
            .ok_or(EnvironmentError::ExpansionLimit)?;
        self.bytes = self
            .bytes
            .checked_sub(bytes)
            .ok_or(EnvironmentError::ExpansionLimit)?;
        Ok(())
    }
}
pub(super) fn unescape(value: &str) -> String {
    value.replace(r"\$", "$")
}
fn template(value: &str) -> Option<(std::ops::Range<usize>, &str)> {
    let bytes = value.as_bytes();
    let mut braces = value.match_indices(['{', '}']).peekable();
    for (at, byte) in bytes.iter().enumerate() {
        if *byte != b'$' || (at > 0 && bytes[at - 1] == b'\\') {
            continue;
        }
        if bytes.get(at + 1) == Some(&b'{') {
            while braces
                .peek()
                .is_some_and(|(position, _)| *position < at + 2)
            {
                braces.next();
            }
            if let Some((end, "}")) = braces.peek().copied()
                && end > at + 2
            {
                return Some((at..end + 1, &value[at + 2..end]));
            }
        } else if bytes
            .get(at + 1)
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        {
            let mut end = at + 2;
            while bytes
                .get(end)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
            {
                end += 1;
            }
            return Some((at..end, &value[at + 1..end]));
        }
    }
    None
}
pub(super) fn value(
    raw: &str,
    base: &Environment,
    running: &BTreeMap<String, String>,
    limits: EnvironmentLimits,
    budget: &mut Budget,
) -> Result<String, EnvironmentError> {
    if raw.len() > limits.max_output_bytes {
        return Err(EnvironmentError::ExpansionLimit);
    }
    let mut result = raw.to_owned();
    let mut seen = BTreeSet::new();
    while let Some((range, expression)) = template(&result) {
        budget.charge(result.len())?;
        seen.insert(result.clone());
        let operator = expression
            .char_indices()
            .find(|(_, c)| *c == '+' || *c == '-')
            .map(|(i, c)| {
                (
                    if i > 0 && expression.as_bytes()[i - 1] == b':' {
                        i - 1
                    } else {
                        i
                    },
                    i + 1,
                    c,
                )
            });
        let (key, fallback, plus) = operator.map_or((expression, "", false), |(start, end, c)| {
            (&expression[..start], &expression[end..], c == '+')
        });
        let existing = base
            .get(key)
            .or_else(|| running.get(key).map(String::as_str))
            .filter(|v| !v.is_empty());
        let replacement = if plus {
            if existing.is_some() { fallback } else { "" }
        } else {
            existing
                .filter(|value| !seen.contains(*value))
                .unwrap_or(fallback)
        };
        let stop = running.get(key).cloned();
        let new_len = result
            .len()
            .saturating_sub(range.len())
            .saturating_add(replacement.len());
        if new_len > limits.max_output_bytes {
            return Err(EnvironmentError::ExpansionLimit);
        }
        let replacement = replacement.to_owned();
        result.replace_range(range, &replacement);
        if stop.as_deref() == Some(result.as_str()) {
            break;
        }
    }
    Ok(result)
}

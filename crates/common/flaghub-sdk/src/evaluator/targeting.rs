use crate::{
    attribute_store::Values,
    model::{
        ConditionsMatchType, MatchType, SavedGroupEntry, SavedGroupTargeting, SimpleCondition,
        TargetingRuleRef, ValueMatchType,
    },
};
use regex::Regex;
use serde_json::Value;
use std::{borrow::Cow, collections::HashMap};

/// Evaluate one condition against the attributes (detailed design §4.4).
pub fn match_condition(condition: &SimpleCondition, attrs: &Values) -> bool {
    Condition::from(condition).matches(attrs)
}

/// Evaluate several conditions combined by `mode` (detailed design §4.5).
pub fn match_conditions(
    conditions: &[SimpleCondition],
    attrs: &Values,
    mode: ConditionsMatchType,
) -> bool {
    combine_conditions(
        conditions
            .iter()
            .map(|condition| match_condition(condition, attrs)),
        conditions.is_empty(),
        mode,
    )
}

/// Evaluate one saved group; a group of unknown type does not match (detailed design §4.6).
pub fn match_saved_group(group: &SavedGroupEntry, attrs: &Values) -> bool {
    SavedGroup::new(group).matches(attrs)
}

/// Resolve and evaluate saved group targeting; a missing group counts as a match (§4.5).
pub fn match_saved_group_targeting(
    target: &SavedGroupTargeting,
    attrs: &Values,
    groups: Option<&HashMap<i64, SavedGroupEntry>>,
) -> bool {
    combine_groups(target, |id| {
        groups
            .and_then(|groups| groups.get(id))
            .is_none_or(|group| match_saved_group(group, attrs))
    })
}

/// Evaluate the conditions and saved groups of a rule or experiment (detailed design §4.9).
pub fn targeting_matches(
    rule: &TargetingRuleRef<'_>,
    attrs: &Values,
    groups: Option<&HashMap<i64, SavedGroupEntry>>,
) -> bool {
    match_conditions(
        rule.conditions.unwrap_or_default(),
        attrs,
        rule.conditions_match_type.unwrap_or_default(),
    ) && rule
        .saved_groups
        .unwrap_or_default()
        .iter()
        .all(|target| match_saved_group_targeting(target, attrs, groups))
}

pub(crate) struct Targeting {
    conditions: Vec<Condition>,
    mode: ConditionsMatchType,
    saved_groups: Vec<SavedGroupTargeting>,
}

impl From<TargetingRuleRef<'_>> for Targeting {
    fn from(rule: TargetingRuleRef<'_>) -> Self {
        Self {
            conditions: rule
                .conditions
                .unwrap_or_default()
                .iter()
                .map(Condition::from)
                .collect(),
            mode: rule.conditions_match_type.unwrap_or_default(),
            saved_groups: rule.saved_groups.unwrap_or_default().to_vec(),
        }
    }
}

impl Targeting {
    pub(super) fn matches(&self, attrs: &Values, groups: &HashMap<i64, SavedGroup>) -> bool {
        combine_conditions(
            self.conditions
                .iter()
                .map(|condition| condition.matches(attrs)),
            self.conditions.is_empty(),
            self.mode,
        ) && self.saved_groups.iter().all(|target| {
            combine_groups(target, |id| {
                groups.get(id).is_none_or(|group| group.matches(attrs))
            })
        })
    }
}

fn combine_conditions(
    mut hits: impl Iterator<Item = bool>,
    empty: bool,
    mode: ConditionsMatchType,
) -> bool {
    match mode {
        ConditionsMatchType::All => hits.all(|hit| hit),
        ConditionsMatchType::Any => empty || hits.any(|hit| hit),
        ConditionsMatchType::None => !empty && !hits.any(|hit| hit),
    }
}

fn combine_groups(target: &SavedGroupTargeting, test: impl FnMut(&i64) -> bool) -> bool {
    let mut hits = target.saved_groups.iter().map(test);
    match target.match_type {
        MatchType::All => hits.all(|hit| hit),
        MatchType::Any => hits.any(|hit| hit),
        MatchType::None => !hits.any(|hit| hit),
    }
}

pub(crate) enum SavedGroup {
    List {
        attribute_key: Option<String>,
        values: Vec<String>,
        mode: ValueMatchType,
    },
    Conditions(Targeting),
    Unsupported,
}

impl SavedGroup {
    pub(crate) fn new(entry: &SavedGroupEntry) -> Self {
        match entry.group_type.as_str() {
            "conditions" => Self::Conditions(Targeting::from(TargetingRuleRef {
                conditions: entry.conditions.as_deref(),
                conditions_match_type: entry.conditions_match_type,
                saved_groups: None,
            })),
            "list" => Self::List {
                attribute_key: entry.attribute_key.clone(),
                values: entry.values.clone().unwrap_or_default(),
                mode: entry.value_match_type.unwrap_or_default(),
            },
            _ => Self::Unsupported,
        }
    }

    fn matches(&self, attrs: &Values) -> bool {
        match self {
            Self::Conditions(target) => {
                target.conditions.is_empty()
                    || combine_conditions(
                        target
                            .conditions
                            .iter()
                            .map(|condition| condition.matches(attrs)),
                        false,
                        target.mode,
                    )
            }
            Self::List {
                attribute_key,
                values,
                mode,
            } => {
                let Some(raw) = attribute_key
                    .as_ref()
                    .and_then(|key| attrs.get(key))
                    .filter(|value| present(value))
                else {
                    return false;
                };
                any_value(raw, |raw| {
                    let raw = text(raw);
                    match mode {
                        ValueMatchType::In => values.iter().any(|value| raw == *value),
                        ValueMatchType::Belongs => values
                            .iter()
                            .any(|value| !value.is_empty() && raw.starts_with(value)),
                    }
                })
            }
            Self::Unsupported => false,
        }
    }
}

struct Condition {
    attribute: String,
    matcher: Matcher,
    negated: bool,
}

enum Matcher {
    Equal(String),
    Contains(String),
    In(Vec<String>),
    Prefix(Vec<String>),
    Regex(Regex),
    Numeric {
        expected: f64,
        compare: fn(f64, f64) -> bool,
    },
    Invalid,
}

impl From<&SimpleCondition> for Condition {
    fn from(wire: &SimpleCondition) -> Self {
        let value = text(&wire.value);
        let (operator, negated) = match wire.operator.as_str() {
            "!=" => ("=", true),
            operator => match operator.strip_prefix("not ") {
                Some(operator) => (operator, true),
                None => (operator, false),
            },
        };
        let matcher = match operator {
            "=" => Matcher::Equal(value.into_owned()),
            "contains" => Matcher::Contains(value.into_owned()),
            "in" => Matcher::In(value.split(',').map(str::to_owned).collect()),
            "belongs" => Matcher::Prefix(
                value
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ),
            "regex" => Regex::new(&value).map_or(Matcher::Invalid, Matcher::Regex),
            ">" | ">=" | "<" | "<=" => numeric(operator, &value),
            _ => Matcher::Invalid,
        };
        Self {
            attribute: wire.attribute.clone(),
            matcher,
            negated,
        }
    }
}

impl Condition {
    fn matches(&self, attrs: &Values) -> bool {
        let Some(raw) = attrs.get(&self.attribute).filter(|value| present(value)) else {
            return false;
        };
        let hit = match &self.matcher {
            Matcher::Invalid => return false,
            Matcher::Numeric { expected, compare } => {
                return !self.negated
                    && !raw.is_array()
                    && number(&text(raw)).is_some_and(|n| compare(n, *expected));
            }
            matcher => any_value(raw, |value| matcher.matches_text(&text(value))),
        };
        hit != self.negated
    }
}

impl Matcher {
    fn matches_text(&self, value: &str) -> bool {
        match self {
            Self::Equal(expected) => value == expected,
            Self::Contains(expected) => value.contains(expected),
            Self::In(expected) => expected.iter().any(|entry| value == entry),
            Self::Prefix(expected) => expected.iter().any(|entry| value.starts_with(entry)),
            Self::Regex(regex) => regex.is_match(value),
            // Numeric and invalid conditions are decided before any text matching.
            Self::Numeric { .. } | Self::Invalid => false,
        }
    }
}

fn numeric(operator: &str, value: &str) -> Matcher {
    let compare: fn(f64, f64) -> bool = match operator {
        ">" => |lhs, rhs| lhs > rhs,
        ">=" => |lhs, rhs| lhs >= rhs,
        "<" => |lhs, rhs| lhs < rhs,
        "<=" => |lhs, rhs| lhs <= rhs,
        _ => return Matcher::Invalid,
    };
    number(value).map_or(Matcher::Invalid, |expected| Matcher::Numeric {
        expected,
        compare,
    })
}

pub(super) fn number(value: &str) -> Option<f64> {
    let value = value.trim();
    if value.is_empty() {
        return Some(0.0);
    }
    for (prefix, base) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if value
            .get(..2)
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        {
            return u64::from_str_radix(&value[2..], base)
                .ok()
                .map(|number| number as f64);
        }
    }
    value
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}

fn any_value(raw: &Value, mut test: impl FnMut(&Value) -> bool) -> bool {
    match raw {
        Value::Array(values) => values.iter().any(test),
        value => test(value),
    }
}

pub(super) fn present(value: &Value) -> bool {
    !value.is_null() && value.as_str() != Some("")
}

pub(super) fn text(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        Value::Object(_) => Cow::Borrowed("[object Object]"),
        Value::Array(values) => Cow::Owned(
            values
                .iter()
                .map(|value| {
                    if value.is_null() {
                        String::new()
                    } else {
                        text(value).into_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(","),
        ),
        value => Cow::Owned(value.to_string()),
    }
}

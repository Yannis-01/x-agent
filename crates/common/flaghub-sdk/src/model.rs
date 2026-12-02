//! FlagHub JSON payloads and the typed evaluator input.

use crate::attribute_store::Values;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Attribute values an evaluation runs against, keyed by registered attribute name.
pub type Attributes = Values;

/// How a rule picks its value (detailed design §3.2).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    /// Serve the rule value to everyone who matches.
    Force,
    /// Serve the rule value inside the hashed rollout range.
    Rollout,
    /// Allocate a variation from the referenced experiment.
    Experiment,
}

/// How several conditions or saved groups combine (detailed design §3.2).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConditionsMatchType {
    /// Every item must match.
    #[default]
    All,
    /// At least one item must match.
    Any,
    /// No item may match.
    None,
}

/// Alias kept for the detailed design's `matchType` field name.
pub type MatchType = ConditionsMatchType;

/// How a saved list group compares attribute values (detailed design §3.2).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueMatchType {
    /// The attribute is one of the listed values.
    #[default]
    In,
    /// The attribute belongs under one of the listed department prefixes.
    Belongs,
}

/// One condition of a rule or saved group.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SimpleCondition {
    /// Registered attribute name the condition reads.
    pub attribute: String,
    /// Operator such as `=`, `in`, `belongs` or `contains` (detailed design §4.4).
    pub operator: String,
    /// Literal the attribute is compared against.
    pub value: Value,
}

/// Saved groups a rule or experiment is targeted at (detailed design §4.5).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedGroupTargeting {
    /// Saved group identifier, absent when the group is inlined.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    /// How the listed groups combine.
    #[serde(deserialize_with = "default_on_null")]
    pub match_type: MatchType,
    /// Identifiers of the saved groups to resolve.
    pub saved_groups: Vec<i64>,
}

/// One variation of a rule's experiment reference.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Variation {
    /// Variation key reported as the evaluation variant.
    pub key: String,
    /// Serialized value served when the variation is selected.
    #[serde(default)]
    pub value: String,
    /// Human readable name, when the server provides one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// One weighted variation of an experiment.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ExperimentVariation {
    /// Variation key reported as the evaluation variant.
    pub key: String,
    /// Serialized value served when the variation is selected.
    pub value: String,
    /// Human readable name, when the server provides one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Relative allocation weight; zero-weight variations are skipped (detailed design §4.3).
    pub weight: f64,
}

/// Experiment definition referenced by `RuleKind::Experiment` rules (detailed design §3.2).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperimentEntity {
    /// Experiment identifier.
    pub id: i64,
    /// Experiment key.
    pub key: String,
    /// Lifecycle status such as `running` or `stopped`; only running experiments allocate.
    pub status: String,
    /// Attribute hashed for allocation; defaults to `userId` (detailed design §4.3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash_attribute: Option<String>,
    /// Fraction of the hash space that enters the experiment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<f64>,
    /// Conditions an experiment must match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<SimpleCondition>>,
    /// How the experiment conditions combine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions_match_type: Option<ConditionsMatchType>,
    /// Saved groups an experiment must match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_groups: Option<Vec<SavedGroupTargeting>>,
    /// Weighted variations; missing or `null` means no allocation.
    #[serde(default, deserialize_with = "default_on_null")]
    pub variations: Vec<ExperimentVariation>,
    /// Declared value type of the variations, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_type: Option<String>,
}

/// Saved group entry as cached from the configuration (detailed design §4.5).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedGroupEntry {
    /// Group identifier, absent for inlined groups.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    /// `list` for value membership or `conditions` for a condition tree.
    #[serde(rename = "type")]
    pub group_type: String,
    /// Attribute a list group reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute_key: Option<String>,
    /// Values a list group matches against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    /// Comparison a list group applies to its values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_match_type: Option<ValueMatchType>,
    /// Conditions a `conditions` group evaluates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<SimpleCondition>>,
    /// How a `conditions` group combines its conditions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions_match_type: Option<ConditionsMatchType>,
}

/// One rule of a feature, evaluated in order until one matches (detailed design §4.1).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureRule {
    /// Rule type; `type` and `ruleType` are accepted as aliases.
    #[serde(alias = "type", alias = "ruleType")]
    pub kind: RuleKind,
    /// Server side description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Disabled rules are skipped; the default is `false`.
    #[serde(default)]
    pub enabled: bool,
    /// Conditions the rule requires.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<SimpleCondition>>,
    /// How the rule conditions combine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions_match_type: Option<ConditionsMatchType>,
    /// Saved groups the rule requires.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_groups: Option<Vec<SavedGroupTargeting>>,
    /// Serialized value for force and rollout rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Fraction of the hash space a rollout rule covers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<f64>,
    /// Attribute hashed for rollout; defaults to `userId` (detailed design §5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash_attribute: Option<String>,
    /// Hash seed; defaults to the feature key (detailed design §5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// Hash version; defaults to `DEFAULT_HASH_VERSION` (detailed design §5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash_version: Option<u32>,
    /// Experiment an experiment rule allocates from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experiment_id: Option<i64>,
    /// Inline variations overriding the experiment's own list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variations: Option<Vec<Variation>>,
    /// Inline weights overriding the experiment's own weights.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weights: Option<Vec<f64>>,
    /// Server side tracking key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracking_key: Option<String>,
}

/// Typed feature definition after rules have been parsed (detailed design §3.1).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureDefinition {
    /// Serialized value served when no rule matches.
    pub default_value: String,
    /// One of `boolean`, `number`, `string`, `json` or `unknown` (detailed design §10.4).
    pub value_type: String,
    /// Server side key name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_name: Option<String>,
    /// Rules in evaluation order; unparsable rules are dropped.
    #[serde(default, deserialize_with = "supported_rules")]
    pub rules: Vec<FeatureRule>,
}

/// Input to the standalone evaluation functions (detailed design §4.9).
#[derive(Clone, Debug, Default)]
pub struct EvalContext {
    /// Identity used as the default hash attribute.
    pub user_id: String,
    /// Attribute values for this evaluation.
    pub attributes: Attributes,
}

/// Borrowed targeting of a rule or experiment (detailed design §4.9).
#[derive(Clone, Copy, Debug, Default)]
pub struct TargetingRuleRef<'a> {
    /// Conditions to evaluate.
    pub conditions: Option<&'a [SimpleCondition]>,
    /// How the conditions combine.
    pub conditions_match_type: Option<ConditionsMatchType>,
    /// Saved groups to resolve.
    pub saved_groups: Option<&'a [SavedGroupTargeting]>,
}

/// Feature definition as received on the wire, with rules left untyped.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureDefinitionPayload {
    /// Serialized value served when no rule matches.
    pub default_value: String,
    /// Declared value type.
    pub value_type: String,
    /// Server side key name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_name: Option<String>,
    /// Raw rule objects; entries with an unsupported shape are skipped.
    #[serde(default, deserialize_with = "default_on_null")]
    pub rules: Vec<Value>,
}

impl From<&FeatureDefinitionPayload> for FeatureDefinition {
    fn from(payload: &FeatureDefinitionPayload) -> Self {
        Self {
            default_value: payload.default_value.clone(),
            value_type: payload.value_type.clone(),
            key_name: payload.key_name.clone(),
            rules: parse_rules(payload.rules.iter().cloned()),
        }
    }
}

/// Saved group as received on the wire (detailed design §3.2).
pub type SavedGroupPayload = SavedGroupEntry;
/// Saved group as kept in the cache.
pub type SavedGroupCache = SavedGroupEntry;
/// Saved group targeting as received on the wire.
pub type RuleTargetingPayload = SavedGroupTargeting;
/// Condition as received on the wire.
pub type SimpleConditionPayload = SimpleCondition;
/// Experiment as received on the wire.
pub type ExperimentPayload = ExperimentEntity;
/// Experiment variation as received on the wire.
pub type ExperimentVariationPayload = ExperimentVariation;

/// Configuration document exchanged with FlagHub and stored on disk (detailed design §7.5).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigPayload {
    /// Monotonic configuration version.
    pub version: i64,
    /// RFC 3339 timestamp of the last successful refresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_refresh_at: Option<String>,
    /// Features keyed by flag key; unparsable entries are skipped.
    #[serde(default, deserialize_with = "valid_entries")]
    pub features: BTreeMap<String, FeatureDefinitionPayload>,
    /// Saved groups keyed by group key; unparsable entries are skipped.
    #[serde(default, deserialize_with = "valid_entries")]
    pub saved_groups: BTreeMap<String, SavedGroupPayload>,
    /// Experiments keyed by experiment key; `null` keeps the field absent.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "optional_entries"
    )]
    pub experiments: Option<BTreeMap<String, ExperimentPayload>>,
}

/// Shape of the on-disk cache file (detailed design §7.5).
pub type FeatureFlagCacheData = ConfigPayload;

fn optional_entries<'de, D, T>(deserializer: D) -> Result<Option<BTreeMap<String, T>>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Option::<BTreeMap<String, Value>>::deserialize(deserializer).map(|entries| {
        entries.map(|entries| {
            entries
                .into_iter()
                .filter_map(|(key, value)| Some((key, serde_json::from_value(value).ok()?)))
                .collect()
        })
    })
}

fn valid_entries<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(optional_entries(deserializer)?.unwrap_or_default())
}

fn supported_rules<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<FeatureRule>, D::Error> {
    let rules: Vec<Value> = default_on_null(deserializer)?;
    Ok(parse_rules(rules))
}

fn parse_rules(rules: impl IntoIterator<Item = Value>) -> Vec<FeatureRule> {
    rules
        .into_iter()
        .filter_map(|rule| serde_json::from_value(rule).ok())
        .collect()
}

fn default_on_null<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}
